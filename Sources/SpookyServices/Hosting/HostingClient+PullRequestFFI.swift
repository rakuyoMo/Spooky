import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Pull Request FFI Conversions

// swiftformat:disable acronyms

extension HostingService {
    /// 从 Rust FFI 托管服务枚举构造领域模型。
    package init(ffi service: FfiHostingService) {
        switch service {
        case .gitHub: self = .github
        case .gitLab: self = .gitlab
        }
    }
}

extension HostingInstance {
    /// 从 Rust FFI 实例记录构造领域模型。
    package init(ffi instance: FfiHostingInstance) {
        let mappedService = HostingService(ffi: instance.service)

        if let url = URL(string: instance.webUrl) {
            self.init(service: mappedService, webURL: url)
        } else {
            self = mappedService == .github ? .github : .gitlabCom
        }
    }
}

extension PullRequestID {
    /// 转换为 Rust FFI 请求身份记录。
    package var ffi: FfiPullRequestId {
        FfiPullRequestId(
            instance: instance.ffi,
            project: project,
            number: Int64(number)
        )
    }

    /// 从 Rust FFI 请求身份记录构造领域模型。
    package init(ffi id: FfiPullRequestId) {
        self.init(
            instance: HostingInstance(ffi: id.instance),
            project: id.project,
            number: Int(id.number)
        )
    }
}

extension PullRequestState {
    /// 转换为 Rust FFI 请求状态枚举。
    package var ffi: FfiPullRequestState {
        switch self {
        case .open: .open
        case .closed: .closed
        case .merged: .merged
        }
    }

    /// 从 Rust FFI 请求状态枚举构造领域模型。
    package init(ffi state: FfiPullRequestState) {
        switch state {
        case .open: self = .open
        case .closed: self = .closed
        case .merged: self = .merged
        }
    }
}

extension PullRequestConflictStatus {
    /// 转换为 Rust FFI 合并冲突状态枚举。
    package var ffi: FfiPullRequestConflictStatus {
        switch self {
        case .clean: .clean
        case .conflicts: .conflicts
        case .checking: .checking
        case .unknown: .unknown
        }
    }

    /// 从 Rust FFI 合并冲突状态枚举构造领域模型。
    package init(ffi status: FfiPullRequestConflictStatus) {
        switch status {
        case .clean: self = .clean
        case .conflicts: self = .conflicts
        case .checking: self = .checking
        case .unknown: self = .unknown
        }
    }
}

extension PullRequestBranch {
    /// 转换为 Rust FFI 请求分支记录。
    package var ffi: FfiPullRequestBranch {
        FfiPullRequestBranch(project: project, branch: branch, sha: sha)
    }

    /// 从 Rust FFI 请求分支记录构造领域模型。
    package init(ffi branch: FfiPullRequestBranch) {
        self.init(project: branch.project, branch: branch.branch, sha: branch.sha)
    }
}

extension PullRequestLabel {
    /// 转换为 Rust FFI 标签记录。
    package var ffi: FfiPullRequestLabel {
        FfiPullRequestLabel(name: name, color: color, description: description)
    }

    /// 从 Rust FFI 标签记录构造领域模型。
    package init(ffi label: FfiPullRequestLabel) {
        self.init(name: label.name, color: label.color, description: label.description)
    }
}

extension PullRequest {
    /// 转换为 Rust FFI 请求记录。
    package var ffi: FfiPullRequest {
        FfiPullRequest(
            id: id.ffi,
            title: title,
            body: body,
            state: state.ffi,
            isDraft: isDraft,
            author: author.ffi,
            createdAtEpochSecs: createdAt.timeIntervalSince1970,
            updatedAtEpochSecs: updatedAt.timeIntervalSince1970,
            source: source.ffi,
            target: target.ffi,
            assignees: assignees.map(\.ffi),
            labels: labels.map(\.ffi),
            webUrl: webURL?.absoluteString,
            mergeBase: mergeBase,
            conflictStatus: conflictStatus.ffi
        )
    }

    /// 从 Rust FFI 请求记录构造领域模型。
    package init(ffi request: FfiPullRequest) {
        self.init(
            id: PullRequestID(ffi: request.id),
            title: request.title,
            body: request.body,
            state: PullRequestState(ffi: request.state),
            isDraft: request.isDraft,
            author: HostingUser(ffi: request.author),
            createdAt: Date(timeIntervalSince1970: request.createdAtEpochSecs),
            updatedAt: Date(timeIntervalSince1970: request.updatedAtEpochSecs),
            source: PullRequestBranch(ffi: request.source),
            target: PullRequestBranch(ffi: request.target),
            assignees: request.assignees.map(HostingUser.init(ffi:)),
            labels: request.labels.map(PullRequestLabel.init(ffi:)),
            webURL: request.webUrl.flatMap { URL(string: $0) },
            mergeBase: request.mergeBase,
            conflictStatus: PullRequestConflictStatus(ffi: request.conflictStatus)
        )
    }
}

extension PullRequestComment {
    /// 转换为 Rust FFI 评论记录。
    package var ffi: FfiPullRequestComment {
        FfiPullRequestComment(
            id: Int64(id),
            author: author.ffi,
            body: body,
            createdAtEpochSecs: createdAt.timeIntervalSince1970,
            updatedAtEpochSecs: updatedAt?.timeIntervalSince1970,
            isReviewComment: isReviewComment,
            discussionId: discussionID
        )
    }

    /// 从 Rust FFI 评论记录构造领域模型。
    package init(ffi comment: FfiPullRequestComment) {
        self.init(
            id: Int(comment.id),
            author: HostingUser(ffi: comment.author),
            body: comment.body,
            createdAt: Date(timeIntervalSince1970: comment.createdAtEpochSecs),
            updatedAt: comment.updatedAtEpochSecs.map { Date(timeIntervalSince1970: $0) },
            isReviewComment: comment.isReviewComment,
            discussionID: comment.discussionId
        )
    }
}

extension PullRequestDraft {
    /// 转换为 Rust FFI 新建请求草稿记录。
    package var ffi: FfiPullRequestDraft {
        FfiPullRequestDraft(
            sourceProject: sourceProject,
            sourceBranch: sourceBranch,
            targetProject: targetProject,
            targetBranch: targetBranch,
            title: title,
            body: body
        )
    }
}

extension PullRequestMergeMethod {
    /// 转换为 Rust FFI 合并方式枚举。
    package var ffi: FfiPullRequestMergeMethod {
        switch self {
        case .merge: .merge
        case .rebase: .rebase
        case .squash: .squash
        }
    }

    /// 从 Rust FFI 合并方式枚举构造领域模型。
    package init(ffi method: FfiPullRequestMergeMethod) {
        switch method {
        case .merge: self = .merge
        case .rebase: self = .rebase
        case .squash: self = .squash
        }
    }
}

extension PullRequestMergeBlock {
    /// 从 Rust FFI 合并阻塞原因枚举构造领域模型。
    package init(ffi block: FfiPullRequestMergeBlock) {
        switch block {
        case .notOpen: self = .notOpen
        case .permission: self = .permission
        case .draft: self = .draft
        case .conflicts: self = .conflicts
        case .policy(let status): self = .policy(status)
        case .checking: self = .checking
        }
    }
}

extension PullRequestMergeOptions {
    /// 从 Rust FFI 合并选项记录构造领域模型。
    package init(ffi options: FfiPullRequestMergeOptions) {
        self.init(
            methods: options.methods.map(PullRequestMergeMethod.init(ffi:)),
            allowsSquashOption: options.allowsSquashOption,
            squashesByDefault: options.squashesByDefault,
            requiresSquash: options.requiresSquash,
            deletesSourceBranchByDefault: options.deletesSourceBranchByDefault,
            canDeleteSourceBranch: options.canDeleteSourceBranch,
            projectMergeMethod: options.projectMergeMethod,
            block: options.block.map(PullRequestMergeBlock.init(ffi:))
        )
    }
}

extension PullRequestMergeResult {
    /// 从 Rust FFI 合并结果记录构造领域模型。
    package init(ffi result: FfiPullRequestMergeResult) {
        self.init(sha: result.sha, message: result.message)
    }
}

extension PullRequestCheckState {
    /// 转换为 Rust FFI 检查状态枚举。
    package var ffi: FfiPullRequestCheckState {
        switch self {
        case .failure: .failure
        case .cancelled: .cancelled
        case .manual: .manual
        case .running: .running
        case .pending: .pending
        case .success: .success
        case .neutral: .neutral
        case .skipped: .skipped
        }
    }

    /// 从 Rust FFI 检查状态枚举构造领域模型。
    package init(ffi state: FfiPullRequestCheckState) {
        switch state {
        case .failure: self = .failure
        case .cancelled: self = .cancelled
        case .manual: self = .manual
        case .running: self = .running
        case .pending: self = .pending
        case .success: self = .success
        case .neutral: self = .neutral
        case .skipped: self = .skipped
        }
    }
}

extension PullRequestCheck {
    /// 转换为 Rust FFI 检查项记录。
    package var ffi: FfiPullRequestCheck {
        FfiPullRequestCheck(
            id: id,
            name: name,
            group: group,
            state: state.ffi,
            logPath: logPath,
            stepsPath: stepsPath,
            webUrl: webURL?.absoluteString
        )
    }

    /// 从 Rust FFI 检查项记录构造领域模型。
    package init(ffi check: FfiPullRequestCheck) {
        self.init(
            id: check.id,
            name: check.name,
            group: check.group,
            state: PullRequestCheckState(ffi: check.state),
            logPath: check.logPath,
            stepsPath: check.stepsPath,
            webURL: check.webUrl.flatMap { URL(string: $0) }
        )
    }
}

extension PullRequestCheckStep {
    /// 从 Rust FFI 作业步骤记录构造领域模型。
    package init(ffi step: FfiPullRequestCheckStep) {
        self.init(
            number: Int(step.number),
            name: step.name,
            state: PullRequestCheckState(ffi: step.state),
            startedAt: step.startedAtEpochSecs.map { Date(timeIntervalSince1970: $0) },
            completedAt: step.completedAtEpochSecs.map { Date(timeIntervalSince1970: $0) }
        )
    }
}

extension PullRequestChecks {
    /// 从 Rust FFI 请求检查汇总记录构造领域模型。
    package init(ffi checks: FfiPullRequestChecks) {
        self.init(
            state: checks.state.map(PullRequestCheckState.init(ffi:)),
            items: checks.items.map(PullRequestCheck.init(ffi:))
        )
    }
}

extension PullRequestCheckLog {
    /// 从 Rust FFI 清理后日志记录构造领域模型。
    package init(ffi log: FfiPullRequestCheckLog) {
        self.init(lines: log.lines)
    }
}

// swiftformat:enable acronyms
