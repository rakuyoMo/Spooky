import Foundation
import SpookyDomain

// MARK: - OperationLocalizer

/// 表现层操作描述符本地化器：将核心层结构化的操作、进度、状态、日志说明与撤销阻塞原因渲染为当前语言文案。
enum OperationLocalizer {
    /// 渲染操作描述符对应的显示名称。
    @MainActor
    static func title(of operation: OperationDescriptor) -> String {
        switch operation {
        case .workingCopy(let kind):
            workingCopyTitle(kind)

        case .files(let kind):
            fileTitle(kind)

        case .branch(let kind):
            branchTitle(kind)

        case .tag(let kind):
            tagTitle(kind)

        case .remote(let kind):
            remoteTitle(kind)

        case .sync(let kind):
            syncTitle(kind)

        case .svn(let kind):
            AppLocalization.text("svn." + kind.rawValue)

        case .rewrite(let kind):
            rewriteTitle(kind)

        case .stash(let kind):
            stashTitle(kind)

        case .submodule(let kind):
            submoduleTitle(kind)

        case .worktree(let kind):
            worktreeTitle(kind)

        case .lfs(let kind):
            lfsTitle(kind)

        case .settings(let kind):
            settingsTitle(kind)

        case .hosting(let kind):
            hostingTitle(kind)

        case .read(let kind):
            readTitle(kind)

        case .undo(let inner):
            UndoManager().undoMenuTitle(forUndoActionName: title(of: inner))

        case .redo(let inner):
            UndoManager().redoMenuTitle(forUndoActionName: title(of: inner))

        case .custom(let raw):
            raw
        }
    }

    /// 渲染占用工作区时的整页进度标题。
    static func progress(of descriptor: WorkspaceProgressDescriptor) -> String {
        switch descriptor {
        case .checkoutBranch(let name):
            AppLocalization.text("workspaceProgress.checkoutBranch", name)

        case .checkoutRevision(let revision):
            AppLocalization.text("workspaceProgress.checkoutRevision", revision)

        case .merge:
            AppLocalization.text("workspaceProgress.merge")

        case .rebase:
            AppLocalization.text("workspaceProgress.rebase")

        case .svn(let kind):
            AppLocalization.text("svn." + kind.rawValue)

        case .reset:
            AppLocalization.text("workspaceProgress.reset")

        case .syncPull:
            AppLocalization.text("sync.step.pull")
        }
    }

    /// 渲染同步步骤名称。
    static func syncStep(_ step: SyncStep) -> String {
        switch step {
        case .fetch: AppLocalization.text("sync.fetch")
        case .pull: AppLocalization.text("sync.pull")
        case .push: AppLocalization.text("sync.push")
        }
    }

    /// 渲染附在写操作失败前的补充说明。
    static func failureNote(_ note: FailureNoteDescriptor) -> String {
        switch note {
        case .syncStoppedFirst(let step):
            return AppLocalization.text("sync.stoppedFirst", syncStep(step))

        case .syncStopped(let step, let completed):
            let names = completed.map(syncStep)

            return AppLocalization.text(
                "sync.stopped",
                syncStep(step),
                ListFormatter.localizedString(byJoining: names)
            )
        }
    }

    /// 渲染 Activity 状态对应的本地化文案。
    static func status(_ status: ActivityStatus) -> String {
        AppLocalization.text(statusKey(status))
    }

    /// 返回 Activity 状态对应的资源键（供 UI 与测试使用）。
    static func statusKey(_ status: ActivityStatus) -> String {
        switch status {
        case .waiting: "activity.waiting"
        case .running: "activity.running"
        case .syncStep(.fetch): "sync.step.fetch"
        case .syncStep(.pull): "sync.step.pull"
        case .syncStep(.push): "sync.step.push"
        case .finished: "activity.finished"
        case .failed: "activity.failed"
        case .cancelled: "activity.cancelled"
        case .skipped: "activity.skipped"
        }
    }

    /// 渲染撤销 / 重做阻塞原因的本地化文案。
    static func undoBlockedReason(_ reason: UndoBlockedReason) -> String {
        AppLocalization.text(undoBlockedReasonKey(reason))
    }

    /// 返回撤销 / 重做阻塞原因的资源键。
    static func undoBlockedReasonKey(_ reason: UndoBlockedReason) -> String {
        switch reason {
        case .busy: "undo.reason.busy"
        case .disconnected: "undo.reason.disconnected"
        case .changed: "undo.reason.changed"
        }
    }

    /// 渲染冲突来源标签。
    static func conflictSide(_ side: ConflictSideLabel) -> String {
        switch side {
        case .named(let name): name
        case .applied: AppLocalization.text("conflict.applied")
        case .noHead: AppLocalization.text("branch.noHead")
        }
    }

    /// 渲染附加在 Activity 日志中的结构化条目。
    @MainActor
    static func logNote(_ note: ActivityLogNote) -> String {
        switch note {
        case .readEntries(let count):
            AppLocalization.text("activity.result.entries", count)

        case .readCommits(let count):
            AppLocalization.text("activity.result.commits", count)

        case .readChanges(let counts):
            AppLocalization.text("activity.result.changes", counts.updated, counts.added, counts.deleted)

        case .queueCancelledAfterFailure(let operation):
            AppLocalization.text("queue.cancelledAfterFailure", title(of: operation))

        case .queueSkipped:
            AppLocalization.text("queue.notRun")

        case .queueCancelledDisconnected:
            AppLocalization.text("queue.cancelledDisconnected")

        case .autoFetchYielded(let operation):
            AppLocalization.text("sync.autoFetch.yielded", title(of: operation))

        case .svnVerification(let revisions, let remaining):
            [
                revisions.isEmpty
                    ? nil
                    : AppLocalization.text(
                        "svn.result.revisions",
                        revisions.map { "r" + String($0) }.joined(separator: ", ")
                    ),
                remaining.map { AppLocalization.text("svn.result.remaining", $0) }
                    ?? AppLocalization.text("svn.result.unknown"),
            ].compactMap { $0 }.joined(separator: "\n")

        case .failure(let failure):
            FailureLocalizer.details(of: failure)

        case .quietFailure(let failure, let includesDetails):
            FailureLocalizer.title(of: failure)
                + (includesDetails ? "\n" + FailureLocalizer.details(of: failure) : "")

        case .branchArchiveAudit(let entries):
            entries.map(archiveAuditLine).joined(separator: "\n")

        case .raw(let text):
            text
        }
    }

    /// 渲染分支归档审计单行文案。
    private static func archiveAuditLine(_ entry: BranchArchiveAudit) -> String {
        switch entry {
        case .pullRequest(let branch, let reference, let instanceName):
            AppLocalization.text("review.audit.pullRequest", branch, reference, instanceName)

        case .stale(let branch, let date):
            AppLocalization.text("review.audit.stale", branch, date.formatted(date: .abbreviated, time: .omitted))

        case .manual(let branch):
            AppLocalization.text("review.audit.manual", branch)

        case .restored(let branch):
            AppLocalization.text("review.audit.restored", branch)
        }
    }
}
