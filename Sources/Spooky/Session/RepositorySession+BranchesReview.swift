import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - Branches Review

extension RepositorySession {
    /// 陈旧阈值的月数，读取自引擎运行配置。
    var staleMonths: Int {
        EngineSettings.load(from: engine.persistence).staleBranchMonths
    }

    /// 建议归档的分支；自动归档时还要跳过勾了 “自动归档时跳过” 的分支。
    ///
    /// - Parameters:
    ///   - automatic: 是否为自动归档筛选。
    ///   - months: 陈旧阈值的月数；省略时读偏好。
    ///   - now: 判断陈旧的基准时刻。
    func archiveCandidates(
        automatic: Bool,
        staleMonths months: Int? = nil,
        now: Date = Date()
    ) -> [RepositoryReference] {
        branchesReview.archiveCandidates(
            in: history.snapshot,
            automatic: automatic,
            conditions: history.conditions,
            staleMonths: months ?? staleMonths,
            pullRequests: pullRequests.branchRequests,
            now: now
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
        let audits = branches.map(archiveAudit)

        performGit(
            { runner, output in
                // 每个分支为什么被归档以结构化审计条目写进 Activity 日志
                output.send(.note(.branchArchiveAudit(audits), isError: false, trailingNewline: true))

                try await RepositoryReferences(runner: runner)
                    .setArchived(true, branches: ids, review: automatic)
            },
            operation: automatic ? .branch(.autoArchive) : .branch(.archive),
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

    /// 一个分支被归档的结构化审计原因：哪个请求已合并、多久没有更新，或是手动归档。
    private func archiveAudit(_ reference: RepositoryReference) -> BranchArchiveAudit {
        let condition = history.conditions[reference.id]

        if let request = mergedPullRequest(of: reference) {
            return .pullRequest(
                branch: reference.name,
                reference: request.id.reference,
                instanceName: request.id.instance.displayName
            )
        }

        if condition?.isStale(months: staleMonths) ?? false, let date = condition?.lastUpdated {
            return .stale(branch: reference.name, lastUpdated: date)
        }

        return .manual(branch: reference.name)
    }

    /// 撤销刚才的归档：把这批分支恢复到 Branches 分组。
    func undoArchive() {
        guard let ids = branchesReview.archivedBranches, canWrite else {
            return
        }

        branchesReview.archivedBranches = nil

        let audits = ids.map { BranchArchiveAudit.restored(branch: BranchesReviewRow.shortName($0)) }

        performGit(
            { runner, output in
                output.send(.note(.branchArchiveAudit(audits), isError: false, trailingNewline: true))
                try await RepositoryReferences(runner: runner).setArchived(false, branches: ids)
            },
            operation: .branch(.unarchive),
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
            operation: .branch(.skipAutoArchive),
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
            operation: .branch(.markReviewed),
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
    ///   - options: 合并的提交方式、签名校验与跳过钩子；为 nil 时取引擎运行配置中的默认合并偏好。
    func updateBranch(
        _ reference: RepositoryReference,
        rebase: Bool,
        options: MergeOptions? = nil
    ) {
        guard canUpdateBranch(reference), let parent = parentBranch(of: reference) else {
            return
        }

        let resolvedOptions = options ?? SyncPreferences.merge(in: engine.persistence)

        performGit(
            { runner, output in
                try await RepositorySync(runner: runner)
                    .updateBranch(
                        reference.id,
                        from: parent.id,
                        rebase: rebase,
                        options: resolvedOptions,
                        onOutput: output.receive
                    )
            },
            operation: .branch(.updateBranch),
            progress: rebase ? .rebase : .merge,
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

        let options = SyncPreferences.merge(in: engine.persistence)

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
            operation: .branch(.resolveConflicts),
            progress: .merge,
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.context?.operation == nil }
        )
    }
}
