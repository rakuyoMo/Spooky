import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Pull Request Discussion FFI Conversions

// swiftformat:disable acronyms

extension PullRequestReviewState {
    /// 从 Rust FFI 代码评审状态枚举构造领域模型。
    package init(ffi state: FfiPullRequestReviewState) {
        switch state {
        case .approved: self = .approved
        case .changesRequested: self = .changesRequested
        case .commented: self = .commented
        case .dismissed: self = .dismissed
        }
    }
}

extension PullRequestEventKind {
    /// 从 Rust FFI 讨论时间线事件类型枚举构造领域模型。
    package init(ffi kind: FfiPullRequestEventKind) {
        if let metadata = Self.mapMetadataEvent(kind) {
            self = metadata

            return
        }

        self = Self.mapLifecycleOrReviewEvent(kind)
    }

    /// 映射标签、里程碑、指派与评审人变更等元数据事件。
    private static func mapMetadataEvent(_ kind: FfiPullRequestEventKind) -> Self? {
        switch kind {
        case .labeled(let label):
            .labeled(PullRequestLabel(ffi: label))

        case .unlabeled(let label):
            .unlabeled(PullRequestLabel(ffi: label))

        case .milestoned(let title):
            .milestoned(title)

        case .demilestoned(let title):
            .demilestoned(title)

        case .assigned(let user):
            .assigned(HostingUser(ffi: user))

        case .unassigned(let user):
            .unassigned(HostingUser(ffi: user))

        case .reviewRequested(let reviewer):
            .reviewRequested(reviewer)

        case .reviewRequestRemoved(let reviewer):
            .reviewRequestRemoved(reviewer)

        case .renamed(let from, let to):
            .renamed(from: from, to: to)

        default:
            nil
        }
    }

    /// 映射请求生命周期、分支变更、锁定、代码评审与系统说明事件。
    private static func mapLifecycleOrReviewEvent(_ kind: FfiPullRequestEventKind) -> Self {
        switch kind {
        case .closed:
            .closed

        case .reopened:
            .reopened

        case .merged:
            .merged

        case .markedDraft:
            .markedDraft

        case .markedReady:
            .markedReady

        case .targetBranchChanged(let from, let to):
            .targetBranchChanged(from: from, to: to)

        case .forcePushed:
            .forcePushed

        case .sourceBranchDeleted:
            .sourceBranchDeleted

        case .sourceBranchRestored:
            .sourceBranchRestored

        case .locked(let reason):
            .locked(reason: reason)

        case .unlocked:
            .unlocked

        case .reviewSubmitted(let state, let body):
            .reviewSubmitted(state: PullRequestReviewState(ffi: state), body: body)

        case .systemNote(let body):
            .systemNote(body)

        case .labeled,
             .unlabeled,
             .milestoned,
             .demilestoned,
             .assigned,
             .unassigned,
             .reviewRequested,
             .reviewRequestRemoved,
             .renamed:
            preconditionFailure("元数据事件已在上一步处理")
        }
    }
}

extension PullRequestEvent {
    /// 从 Rust FFI 时间线事件记录构造领域模型。
    package init(ffi event: FfiPullRequestEvent) {
        self.init(
            id: event.id,
            actor: event.actor.map(HostingUser.init(ffi:)),
            createdAt: Date(timeIntervalSince1970: event.createdAtEpochSecs),
            kind: PullRequestEventKind(ffi: event.kind)
        )
    }
}

extension PullRequestDiffSide {
    /// 从 Rust FFI Diff 侧别枚举构造领域模型。
    package init(ffi side: FfiPullRequestDiffSide) {
        switch side {
        case .left: self = .left
        case .right: self = .right
        }
    }
}

extension PullRequestCodeLocation {
    /// 从 Rust FFI 代码位置记录构造领域模型。
    package init(ffi location: FfiPullRequestCodeLocation) {
        self.init(
            path: location.path,
            originalPath: location.originalPath,
            startLine: location.startLine.map(Int.init),
            endLine: location.endLine.map(Int.init),
            side: PullRequestDiffSide(ffi: location.side),
            startSide: location.startSide.map(PullRequestDiffSide.init(ffi:)),
            diffHunk: location.diffHunk,
            isOutdated: location.isOutdated,
            isFileLevel: location.isFileLevel
        )
    }
}

extension PullRequestReviewThread {
    /// 从 Rust FFI 代码评审评论线程记录构造领域模型。
    package init(ffi thread: FfiPullRequestReviewThread) {
        self.init(
            id: thread.id,
            location: PullRequestCodeLocation(ffi: thread.location),
            isResolved: thread.isResolved,
            comments: thread.comments.map(PullRequestComment.init(ffi:))
        )
    }
}

extension PullRequestDiscussion {
    /// 从 Rust FFI 请求讨论区记录构造领域模型。
    package init(ffi discussion: FfiPullRequestDiscussion) {
        self.init(
            comments: discussion.comments.map(PullRequestComment.init(ffi:)),
            events: discussion.events.map(PullRequestEvent.init(ffi:)),
            reviewThreads: discussion.reviewThreads.map(PullRequestReviewThread.init(ffi:))
        )
    }
}

// swiftformat:enable acronyms
