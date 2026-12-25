import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - HeadlessPullRequestFailureReason

/// Pull Request / CI 状态机结构化失败原因，对应 Rust ``FfiPullRequestFailureReason``。
public enum HeadlessPullRequestFailureReason: Sendable, Equatable, Hashable {
    /// 令牌无效、过期或已撤销。
    case unauthorized

    /// 缺少访问权限。
    case forbidden

    /// 触发服务端速率限制（可选限制解除时刻）。
    case rateLimited(reset: Date?)

    /// 目标资源不存在或不可见。
    case notFound

    /// 服务端因业务校验拒绝请求。
    case rejected

    /// 合并接口报告代码冲突。
    case mergeConflict

    /// 合并接口返回失败。
    case mergeFailed

    /// 服务端 5xx 内部错误。
    case server

    /// 托管服务不可达或网络错误。
    case unreachable

    /// TLS 证书不受信任。
    case certificate

    /// 托管实例 API 不兼容或响应无法解析。
    case incompatible

    /// 设备授权验证码已过期。
    case authorizationExpired

    /// 用户拒绝授权。
    case authorizationDenied

    /// 重新认证得到的账号与原账号不同。
    case differentUser

    /// GitLab 密码授权被拒。
    case passwordRejected

    /// 实例要求 OAuth 客户端凭据。
    case clientCredentialsRequired

    /// 实例不支持密码授权方式。
    case passwordGrantUnsupported

    /// 操作被协作取消。
    case cancelled

    /// 底层 Git / 引用操作或宿主不透明错误。
    case other

    /// 从 Rust FFI 失败原因枚举构造。
    package init(ffi: FfiPullRequestFailureReason) {
        switch ffi {
        case .unauthorized: self = .unauthorized
        case .forbidden: self = .forbidden
        case .rateLimited(let resetEpochSecs):
            self = .rateLimited(reset: resetEpochSecs.map(Date.init(timeIntervalSince1970:)))
        case .notFound: self = .notFound
        case .rejected: self = .rejected
        case .mergeConflict: self = .mergeConflict
        case .mergeFailed: self = .mergeFailed
        case .server: self = .server
        case .unreachable: self = .unreachable
        case .certificate: self = .certificate
        case .incompatible: self = .incompatible
        case .authorizationExpired: self = .authorizationExpired
        case .authorizationDenied: self = .authorizationDenied
        case .differentUser: self = .differentUser
        case .passwordRejected: self = .passwordRejected
        case .clientCredentialsRequired: self = .clientCredentialsRequired
        case .passwordGrantUnsupported: self = .passwordGrantUnsupported
        case .cancelled: self = .cancelled
        case .other: self = .other
        }
    }
}

// MARK: - HeadlessPullRequestFailure

/// Pull Request / CI 状态机结构化失败记录，对应 Rust ``FfiPullRequestFailure``。
public struct HeadlessPullRequestFailure: Sendable, Equatable {
    /// 错误类别。
    public let kind: FailureKind

    /// 结构化错误原因。
    public let reason: HeadlessPullRequestFailureReason

    /// 补充原始诊断文本。
    public let diagnostic: String?

    /// 关联的仓库位置（若有）。
    public let location: RepositoryLocation?

    /// 原始托管错误（若有）。
    public let hostingError: HostingError?

    /// 转换为通用结构化 ``CoreFailure``（携带托管错误时走原生分类，其余按结构化原因无损映射）。
    public var coreFailure: CoreFailure {
        if let hostingError {
            return CoreFailure(error: hostingError, opening: false, location: location)
        }

        let mappedReason: FailureReason =
            switch reason {
            case .unauthorized: .hosting(.unauthorized)
            case .forbidden: .hosting(.forbidden)
            case .rateLimited(let reset): .hosting(.rateLimited(resetAt: reset))
            case .notFound: .hosting(.notFound)
            case .rejected: .hosting(.rejected)
            case .mergeConflict: .hosting(.mergeConflict)
            case .mergeFailed: .hosting(.mergeFailed)
            case .server: .hosting(.server)
            case .unreachable: .hosting(.unreachable)
            case .certificate: .hosting(.certificate)
            case .incompatible: .hosting(.incompatible)
            case .authorizationExpired: .hosting(.authorizationExpired)
            case .authorizationDenied: .hosting(.authorizationDenied)
            case .differentUser: .hosting(.differentUser)
            case .passwordRejected: .hosting(.passwordRejected)
            case .clientCredentialsRequired: .hosting(.clientCredentialsRequired)
            case .passwordGrantUnsupported: .hosting(.passwordGrantUnsupported)
            case .cancelled: .cancelled
            case .other:
                switch kind {
                case .connection: .git(.connectionUnavailable)
                case .output: .parseFailure
                case .cancelled: .cancelled
                case .version: .git(.unsupportedGitVersion)
                case .git, .repository, .environment: .git(.commandFailed)
                }
            }

        return CoreFailure(
            kind: kind,
            reason: mappedReason,
            diagnostic: diagnostic,
            location: location,
            isOpeningFailure: false,
            isRemoteFailure: kind == .connection && location?.host != nil,
            isWritingFailure: false
        )
    }

    /// 从 Rust FFI 失败记录构造。
    package init(ffi: FfiPullRequestFailure) {
        kind = EngineFFI.fromFFI(ffi.kind)
        reason = HeadlessPullRequestFailureReason(ffi: ffi.reason)
        diagnostic = ffi.diagnostic
        location = ffi.location.map(EngineFFI.fromFFI)
        hostingError = ffi.hostingError.flatMap {
            RustErrorMapping.mapHostingError($0) as? HostingError
        }
    }
}

// MARK: - HeadlessPullRequestDetailPage

/// Pull Request 详情四段当前页，对应 Rust ``FfiPullRequestDetailPage``。
public enum HeadlessPullRequestDetailPage: Sendable, Equatable, Hashable, CaseIterable {
    /// 对话与时间线页。
    case conversation

    /// 提交列表页。
    case commits

    /// 变更集页。
    case changeset

    /// CI/CD 检查页。
    case checks

    /// 转换为 Rust FFI 详情页枚举。
    package var ffiValue: FfiPullRequestDetailPage {
        switch self {
        case .conversation: .conversation
        case .commits: .commits
        case .changeset: .changeset
        case .checks: .checks
        }
    }

    /// 从 Rust FFI 详情页枚举构造。
    package init(ffi: FfiPullRequestDetailPage) {
        switch ffi {
        case .conversation: self = .conversation
        case .commits: self = .commits
        case .changeset: self = .changeset
        case .checks: self = .checks
        }
    }
}

// MARK: - HeadlessPullRequestRemotesChangeAction

/// 仓库远端摘要变化后请求状态机应执行的动作，对应 Rust ``FfiPullRequestRemotesChangeAction``。
public enum HeadlessPullRequestRemotesChangeAction: Sendable, Equatable, Hashable {
    /// 远端摘要未变化，无需处理。
    case noAction

    /// 仅静默重新读取远端并解析目标。
    case readRemotesOnly

    /// 需要重新加载请求列表。
    case reloadList

    /// 从 Rust FFI 动作枚举构造。
    package init(ffi: FfiPullRequestRemotesChangeAction) {
        switch ffi {
        case .none: self = .noAction
        case .readRemotesOnly: self = .readRemotesOnly
        case .reloadList: self = .reloadList
        }
    }
}

// MARK: - HeadlessPullRequestChecksSnapshot

/// CI/CD 检查状态机只读快照，对应 Rust ``FfiPullRequestChecksSnapshot``。
public struct HeadlessPullRequestChecksSnapshot: Sendable, Equatable {
    /// 单调递增修订号。
    public let revision: UInt64

    /// 各请求整体 CI 状态映射。
    public let states: [PullRequestID: PullRequestCheckState]

    /// 当前所选请求的完整检查汇总。
    public let selected: PullRequestChecks?

    /// 读取所选请求检查汇总的最近一次失败。
    public let failure: HeadlessPullRequestFailure?

    /// 当前已展开的检查项 ID 集合。
    public let expandedChecks: Set<String>

    /// 已缓存的各检查项清洗日志行列表。
    public let logs: [String: [String]]

    /// 各检查项日志读取失败记录。
    public let logFailures: [String: HeadlessPullRequestFailure]

    /// 已缓存的各检查项作业步骤列表。
    public let steps: [String: [PullRequestCheckStep]]

    /// 各检查项步骤读取失败记录。
    public let stepFailures: [String: HeadlessPullRequestFailure]

    /// 当前正在读取步骤的检查项 ID 集合。
    public let activeStepIDs: Set<String>

    /// 当前正在读取日志的检查项 ID 集合。
    public let activeLogIDs: Set<String>

    /// 从 Rust FFI 检查快照构造。
    package init(ffi: FfiPullRequestChecksSnapshot) {
        revision = ffi.revision
        states = Dictionary(
            uniqueKeysWithValues: ffi.states.map { entry in
                (PullRequestID(ffi: entry.id), PullRequestCheckState(ffi: entry.state))
            }
        )
        selected = ffi.selected.map(PullRequestChecks.init(ffi:))
        failure = ffi.failure.map(HeadlessPullRequestFailure.init(ffi:))
        expandedChecks = Set(ffi.expandedChecks)
        logs = ffi.logs
        logFailures = ffi.logFailures.mapValues(HeadlessPullRequestFailure.init(ffi:))
        steps = ffi.steps.mapValues { $0.map(PullRequestCheckStep.init(ffi:)) }
        stepFailures = ffi.stepFailures.mapValues(HeadlessPullRequestFailure.init(ffi:))

        // swiftformat:disable acronyms
        activeStepIDs = Set(ffi.activeStepIds)
        activeLogIDs = Set(ffi.activeLogIds)
        // swiftformat:enable acronyms
    }
}

// MARK: - HeadlessPullRequestStateSnapshot

/// 仓库级 Pull Request 主干状态机只读快照，对应 Rust ``FfiPullRequestStateSnapshot``。
public struct HeadlessPullRequestStateSnapshot: Sendable, Equatable {
    /// 单调递增修订号。
    public let revision: UInt64

    /// 关联仓库位置。
    public let location: RepositoryLocation?

    /// 已读出的远端配置列表。
    public let remotes: [RemoteConfiguration]

    /// 当前选中的远端名。
    public let selectedRemote: String?

    /// 选中远端解析结果。
    public let target: PullRequestTarget?

    /// 是否已读出过远端配置。
    public let hasReadRemotes: Bool

    /// 是否包含已关闭与已合并请求。
    public let includesClosed: Bool

    /// 已加载的请求列表。
    public let items: [PullRequest]

    /// 下一页页码。
    public let nextPage: Int?

    /// 是否正在加载列表。
    public let isLoading: Bool

    /// 是否已完成过首次加载。
    public let isLoaded: Bool

    /// 列表读取最近一次失败。
    public let failure: HeadlessPullRequestFailure?

    /// 列表读取失败时的原始托管错误。
    public let failureError: HostingError?

    /// 当前选中的请求 ID。
    public let selectedID: PullRequestID?

    /// 当前选中请求的详情。
    public let detail: PullRequest?

    /// 当前选中请求的普通评论。
    public let comments: [PullRequestComment]

    /// 当前选中请求的时间线事件。
    public let events: [PullRequestEvent]

    /// 当前选中请求的代码评审线程。
    public let reviewThreads: [PullRequestReviewThread]

    /// 是否正在加载详情。
    public let isLoadingDetail: Bool

    /// 详情读取最近一次失败。
    public let detailFailure: HeadlessPullRequestFailure?

    /// 详情成功读取次数。
    public let detailRevision: UInt64

    /// 是否正在增删标签。
    public let isEditingLabels: Bool

    /// 源分支提交尚未在本地仓库中。
    public let needsFetch: Bool

    /// 详情当前分页。
    public let page: HeadlessPullRequestDetailPage

    /// 已知的各请求合并冲突状态映射。
    public let conflictStatuses: [PullRequestID: PullRequestConflictStatus]

    /// 分支整理用的各源分支最近请求映射。
    public let branchRequests: [String: PullRequest]?

    /// 分支整理请求读取失败。
    public let branchRequestsFailure: HeadlessPullRequestFailure?

    /// 从 Rust FFI 主干快照构造。
    package init(ffi: FfiPullRequestStateSnapshot) {
        revision = ffi.revision
        location = ffi.location.map(EngineFFI.fromFFI)
        remotes = ffi.remotes.map(EngineFFI.fromFFI)
        selectedRemote = ffi.selectedRemote
        target = ffi.target.map(EngineFFI.fromFFI)
        hasReadRemotes = ffi.hasReadRemotes
        includesClosed = ffi.includesClosed
        items = ffi.items.map(PullRequest.init(ffi:))
        nextPage = ffi.nextPage.map(Int.init)
        isLoading = ffi.isLoading
        isLoaded = ffi.isLoaded
        failure = ffi.failure.map(HeadlessPullRequestFailure.init(ffi:))
        failureError = ffi.failureError.flatMap {
            RustErrorMapping.mapHostingError($0) as? HostingError
        }

        // swiftformat:disable:next acronyms
        selectedID = ffi.selectedId.map(PullRequestID.init(ffi:))
        detail = ffi.detail.map(PullRequest.init(ffi:))
        comments = ffi.comments.map(PullRequestComment.init(ffi:))
        events = ffi.events.map(PullRequestEvent.init(ffi:))
        reviewThreads = ffi.reviewThreads.map(PullRequestReviewThread.init(ffi:))
        isLoadingDetail = ffi.isLoadingDetail
        detailFailure = ffi.detailFailure.map(HeadlessPullRequestFailure.init(ffi:))
        detailRevision = ffi.detailRevision
        isEditingLabels = ffi.isEditingLabels
        needsFetch = ffi.needsFetch
        page = HeadlessPullRequestDetailPage(ffi: ffi.page)
        conflictStatuses = Dictionary(
            uniqueKeysWithValues: ffi.conflictStatuses.map { entry in
                (PullRequestID(ffi: entry.id), PullRequestConflictStatus(ffi: entry.status))
            }
        )
        branchRequests = ffi.branchRequests?.mapValues(PullRequest.init(ffi:))
        branchRequestsFailure = ffi.branchRequestsFailure.map(HeadlessPullRequestFailure.init(ffi:))
    }
}

// MARK: - PullRequestActivitySink

/// 宿主侧实现的 PR / CI 异步活动记账回调端口，对应 Rust ``FfiPullRequestActivitySink``。
public protocol PullRequestActivitySink: AnyObject, Sendable {
    /// 开始一条托管服务活动记录并返回不透明令牌。
    func begin(operation: OperationDescriptor, repository: RepositoryLocation?) -> UInt64

    /// 结束一条托管服务活动记录。
    func finish(token: UInt64, cancelled: Bool, failure: HeadlessPullRequestFailure?)
}

// MARK: - PullRequestActivitySinkBridge

/// 将领域层 ``PullRequestActivitySink`` 桥接为 Rust ``FfiPullRequestActivitySink``。
package final class PullRequestActivitySinkBridge: FfiPullRequestActivitySink, Sendable {
    /// 宿主活动记账实现。
    private let sink: any PullRequestActivitySink

    /// 创建桥接对象。
    package init(sink: any PullRequestActivitySink) {
        self.sink = sink
    }

    /// 转发活动开始回调。
    package func begin(
        operation: FfiOperationDescriptor,
        repository: FfiEngineRepositoryLocation?
    ) -> UInt64 {
        sink.begin(
            operation: EngineFFI.fromFFI(operation),
            repository: repository.map(EngineFFI.fromFFI)
        )
    }

    /// 转发活动结束回调。
    package func finish(
        token: UInt64,
        cancelled: Bool,
        failure: FfiPullRequestFailure?
    ) {
        sink.finish(
            token: token,
            cancelled: cancelled,
            failure: failure.map(HeadlessPullRequestFailure.init(ffi:))
        )
    }
}

// MARK: - HeadlessPullRequestSubscription

/// Rust Pull Request / CI / 讨论状态变更监听的 RAII 订阅句柄，释放时自动注销。
public final class HeadlessPullRequestSubscription: Sendable {
    /// 注销动作（执行一次后置空以保证幂等）。
    private let cancelAction: Mutex<(@Sendable () -> Void)?>

    /// 创建订阅句柄。
    package init(_ action: @escaping @Sendable () -> Void) {
        cancelAction = Mutex(action)
    }

    deinit {
        cancel()
    }

    /// 显式注销底层监听器（幂等）。
    public func cancel() {
        let action = cancelAction.withLock { current -> (@Sendable () -> Void)? in
            let saved = current
            current = nil
            return saved
        }

        action?()
    }
}

// MARK: - PullRequestChangeListenerBridge

/// 将 Rust ``FfiPullRequestChangeListener`` 回调安全派发到 `@MainActor`。
package final class PullRequestChangeListenerBridge: FfiPullRequestChangeListener, Sendable {
    /// 主线程变更处理器。
    private let handler: @MainActor @Sendable (UInt64) -> Void

    /// 创建监听桥接。
    package init(handler: @escaping @MainActor @Sendable (UInt64) -> Void) {
        self.handler = handler
    }

    /// 收到修订号变化时切回主线程触发回调。
    package func onChange(revision: UInt64) {
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                handler(revision)
            }
        } else {
            Task { @MainActor [handler] in
                handler(revision)
            }
        }
    }
}

// MARK: - PullRequestPollSleeperBridge

/// 将 Swift 异步轮询等待闭包桥接为 Rust ``FfiPullRequestPollSleeper``（支持可取消门控）。
package final class PullRequestPollSleeperBridge: FfiPullRequestPollSleeper, Sendable {
    /// 自定义异步等待动作。
    private let wait: @Sendable () async throws -> Void

    /// 在途等待任务表（按请求编号索引以便精确取消）。
    private let tasks = Mutex<[UInt64: Task<Void, Never>]>([:])

    /// 创建轮询等待桥接。
    package init(wait: @escaping @Sendable () async throws -> Void) {
        self.wait = wait
    }

    // swiftformat:disable acronyms

    /// 启动异步等待，正常完成调用 `responder.resume()`，取消或出错调用 `responder.cancel()`。
    package func sleep(
        requestId requestID: UInt64,
        seconds _: UInt64,
        responder: FfiPullRequestPollSleepResponder
    ) {
        let wait = wait

        let task = Task { [weak self] in
            defer {
                _ = self?.tasks.withLock { $0.removeValue(forKey: requestID) }
            }

            do {
                try await wait()

                if Task.isCancelled {
                    responder.cancel()
                } else {
                    responder.resume()
                }
            } catch {
                responder.cancel()
            }
        }

        tasks.withLock { $0[requestID] = task }
    }

    /// 取消对应请求编号关联的在途等待任务。
    package func cancel(requestId requestID: UInt64) {
        let task = tasks.withLock { $0.removeValue(forKey: requestID) }
        task?.cancel()
    }

    // swiftformat:enable acronyms
}
