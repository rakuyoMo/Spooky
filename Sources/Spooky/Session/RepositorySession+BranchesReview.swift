import Foundation
import SpookyKit

// MARK: - Branches Review

extension RepositorySession {
    /// 陈旧阈值的月数，与侧边栏视图设置共用。
    var staleMonths: Int {
        SidebarPreferences.integer(SidebarPreferences.staleIntervalKey)
    }

    /// 建议归档的分支；自动归档时还要跳过勾了 “自动归档时跳过” 的分支。
    ///
    /// - Parameter staleMonths: 陈旧阈值的月数；省略时读偏好。
    func archiveCandidates(automatic: Bool, staleMonths months: Int? = nil) -> [RepositoryReference] {
        guard let snapshot = history.snapshot else {
            return []
        }

        return BranchArchiving.candidates(
            in: snapshot,
            conditions: history.conditions,
            staleMonths: months ?? staleMonths,
            automatic: automatic,
            mergedOnServer: Set(snapshot.references.filter { mergedPullRequest(of: $0) != nil }.map(\.id))
        )
    }

    /// 本地分支已在托管服务上合并、此后没有新提交的请求；没有或不知道时为 nil。
    func mergedPullRequest(of reference: RepositoryReference) -> PullRequest? {
        let name = BranchesReviewState.remoteBranchName(of: reference, in: history.snapshot)

        guard reference.isLocal, let request = pullRequests.branchRequests?[name] else {
            return nil
        }

        return request.state == .merged && request.source.sha == reference.objectID ? request : nil
    }

    /// 本地分支设置的父分支；父分支已删除或没有设置时为 nil。
    func parentBranch(of reference: RepositoryReference) -> RepositoryReference? {
        guard let parent = history.snapshot?.metadata(for: reference.id).parent else {
            return nil
        }

        return history.branches.first { $0.id == parent }
    }

    /// Update Branch 需要有父分支、且落后父分支的本地分支，且没有进行中的操作。
    func canUpdateBranch(_ reference: RepositoryReference) -> Bool {
        canWrite
            && context?.operation == nil
            && reference.isLocal
            && parentBranch(of: reference) != nil
            && (history.parentDivergence[reference.id]?.behind ?? 0) > 0
    }

    /// 归档若干分支；完成后在侧边栏说明归档了几个分支，并可以撤销。
    ///
    /// - Parameters:
    ///   - branches: 要归档的本地分支。
    ///   - automatic: 自动归档：分支记上待审阅标记，Activity 用自动归档的名称，完成后另发系统通知。
    func archive(_ branches: [RepositoryReference], automatic: Bool) {
        guard canSetArchived(branches) else {
            return
        }

        let ids = branches.map(\.id)
        let review = branchesReview
        let audit = branches.map(archiveReason).joined(separator: "\n") + "\n"

        performGit(
            { runner, output in
                // 每个分支为什么被归档写进 Activity 的日志，留作审计
                output.receive(.standardOutput(Data(audit.utf8)))

                try await RepositoryReferences(runner: runner)
                    .setArchived(true, branches: ids, review: automatic)
            },
            title: AppLocalization.text(automatic ? "review.autoArchive" : "branch.archive"),
            touchesWorkingCopy: false,
            undo: .reversible,
            success: {
                review.archivedBranches = ids

                if automatic {
                    SystemNotifications.shared.postBranchesArchived(count: ids.count)
                }
            },
            available: { $0.canSetArchived(branches) }
        )
    }

    /// 一个分支被归档的原因：哪个请求已合并、多久没有更新，或是手动归档。
    private func archiveReason(_ reference: RepositoryReference) -> String {
        let condition = history.conditions[reference.id]

        if let request = mergedPullRequest(of: reference) {
            return AppLocalization.text(
                "review.audit.pullRequest",
                reference.name,
                request.id.reference,
                request.id.instance.displayName
            )
        }

        if condition?.isStale(months: staleMonths) ?? false, let date = condition?.lastUpdated {
            return AppLocalization.text("review.audit.stale", reference.name, date.formatted(date: .abbreviated, time: .omitted))
        }

        return AppLocalization.text("review.audit.manual", reference.name)
    }

    /// 撤销刚才的归档：把这批分支恢复到 Branches 分组。
    func undoArchive() {
        guard let ids = branchesReview.archivedBranches, canWrite else {
            return
        }

        branchesReview.archivedBranches = nil

        let audit = ids.map { AppLocalization.text("review.audit.restored", BranchesReviewRow.shortName($0)) }
            .joined(separator: "\n") + "\n"

        performGit(
            { runner, output in
                output.receive(.standardOutput(Data(audit.utf8)))
                try await RepositoryReferences(runner: runner).setArchived(false, branches: ids)
            },
            title: AppLocalization.text("branch.unarchive"),
            touchesWorkingCopy: false,
            undo: .reversible
        )
    }

    /// 设置或取消 “自动归档时跳过”。
    func setSkipsAutoArchive(_ skips: Bool, branches: [RepositoryReference]) {
        guard canSetArchived(branches) else {
            return
        }

        let ids = branches.map(\.id)

        performGit(
            { runner, _ in
                try await RepositoryReferences(runner: runner).setSkipsAutoArchive(skips, branches: ids)
            },
            title: AppLocalization.text("review.skipAutoArchive"),
            touchesWorkingCopy: false,
            undo: .reversible,
            available: { $0.canSetArchived(branches) }
        )
    }

    /// 清除自动归档分支的待审阅标记；不记入 Activity。
    func markArchiveReviewed(_ branches: [RepositoryReference]) {
        let ids = branches.map(\.id)

        guard !ids.isEmpty, canWrite else {
            return
        }

        performGit(
            { runner, _ in
                try await RepositoryReferences(runner: runner).markArchiveReviewed(branches: ids)
            },
            title: AppLocalization.text("review.markReviewed"),
            recordsActivity: false,
            touchesWorkingCopy: false,
            undo: .reversible
        )
    }

    /// 用父分支更新一个本地分支：先检出它，再合并父分支或变基到父分支上；被本地改动挡住时询问是否先储藏。
    ///
    /// - Parameters:
    ///   - reference: 要更新的本地分支。
    ///   - rebase: 为 true 时变基到父分支上，否则合并父分支。
    ///   - options: 合并的提交方式、签名校验与跳过钩子；默认取全局的合并偏好，Quick Update 与快捷操作直接使用。
    func updateBranch(
        _ reference: RepositoryReference,
        rebase: Bool,
        options: MergeOptions = SyncPreferences.merge
    ) {
        guard canUpdateBranch(reference), let parent = parentBranch(of: reference) else {
            return
        }

        performGit(
            { runner, output in
                try await RepositorySync(runner: runner)
                    .updateBranch(
                        reference.id,
                        from: parent.id,
                        rebase: rebase,
                        options: options,
                        onOutput: output.receive
                    )
            },
            title: AppLocalization.text("review.updateBranch"),
            progress: AppLocalization.text(rebase ? "workspaceProgress.rebase" : "workspaceProgress.merge"),
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.canUpdateBranch(reference) }
        )
    }

    /// 把基准分支并入所选分支，解决分支整理里看到的冲突；冲突留给进行中操作的横幅与冲突向导。
    func mergeBase(_ base: RepositoryReference, into reference: RepositoryReference) {
        guard canWrite, context?.operation == nil, reference.isLocal, base.id != reference.id else {
            return
        }

        let options = SyncPreferences.merge

        performGit(
            { runner, output in
                try await RepositorySync(runner: runner)
                    .updateBranch(
                        reference.id,
                        from: base.id,
                        rebase: false,
                        options: options,
                        onOutput: output.receive
                    )
            },
            title: AppLocalization.text("review.resolveConflicts"),
            progress: AppLocalization.text("workspaceProgress.merge"),
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.context?.operation == nil }
        )
    }
}
