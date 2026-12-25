import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessPullRequestChecksEngine

/// Pull Request CI/CD 检查状态机：薄桥接至 Rust ``FfiPullRequestChecksEngine``。
@MainActor
public final class HeadlessPullRequestChecksEngine {
    /// 底层 Rust CI 检查状态机。
    package let ffi: FfiPullRequestChecksEngine

    /// 当前完整只读检查快照。
    public var snapshot: HeadlessPullRequestChecksSnapshot {
        HeadlessPullRequestChecksSnapshot(ffi: ffi.snapshot())
    }

    /// 创建独立的 CI 检查状态机。
    public init() {
        ffi = FfiPullRequestChecksEngine()
    }

    /// 使用既有 Rust CI 检查状态机构造无头封装。
    package init(ffi: FfiPullRequestChecksEngine) {
        self.ffi = ffi
    }

    /// 查询单个请求最新的整体 CI 状态。
    public func state(for id: PullRequestID) -> PullRequestCheckState? {
        ffi.stateFor(id: id.ffi).map(PullRequestCheckState.init(ffi:))
    }

    /// 立即收起单项检查并取消其读取任务。
    public func collapse(checkID: String) {
        // swiftformat:disable:next acronyms
        ffi.collapse(checkId: checkID)
    }

    /// 切换请求或离开 CI/CD 分段时清空所选请求状态。
    public func clearSelected() {
        ffi.clearSelected()
    }

    /// 注册状态变更监听，返回释放时自动注销的订阅句柄。
    public func subscribeChanges(
        _ handler: @escaping @MainActor @Sendable (UInt64) -> Void
    ) -> HeadlessPullRequestSubscription {
        let ffiEngine = ffi
        let id = ffiEngine.subscribeChanges(listener: PullRequestChangeListenerBridge(handler: handler))
        return HeadlessPullRequestSubscription { ffiEngine.unsubscribeChanges(id: id) }
    }

    /// 注入自定义轮询等待闭包；传入 `nil` 时恢复默认 15 秒 Rust 原生定时器。
    public func setPollSleeper(_ wait: (@Sendable () async throws -> Void)?) {
        ffi.setPollSleeper(sleeper: wait.map(PullRequestPollSleeperBridge.init(wait:)))
    }

    /// 等待所有由自动刷新派发的后台展开项读取任务结束。
    public func drainExpandedTasks() async {
        await ffi.drainExpandedTasks()
    }

    /// 关闭或切换远端时取消并清空全部检查状态。
    public func close() {
        ffi.close()
    }

    /// 并发读取一页请求的整体 CI 状态（上限 4 并发、60 秒缓存、整页 1 条 Activity）。
    public func executeLoadStates(
        requests: [PullRequest],
        restarts: Bool,
        client: HostingClient,
        repository: RepositoryLocation? = nil,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async {
        let ffiEngine = ffi
        let ffiRequests = requests.map(\.ffi)
        let ffiClient = client.ffi
        let ffiRepo = repository.map(EngineFFI.toFFI)
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        try? await withRustCancellation { token in
            await ffiEngine.executeLoadStates(
                requests: ffiRequests,
                restarts: restarts,
                client: ffiClient,
                repository: ffiRepo,
                activitySink: ffiSink,
                cancelToken: token
            )
        }
    }

    /// 持续监视所选请求的 CI/CD 状态，每 15 秒轮询直到全部完成或被取消。
    public func executeWatchChecks(
        request: PullRequest,
        client: HostingClient,
        repository: RepositoryLocation? = nil,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async {
        let ffiEngine = ffi
        let ffiRequest = request.ffi
        let ffiClient = client.ffi
        let ffiRepo = repository.map(EngineFFI.toFFI)
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        try? await withRustCancellation { token in
            await ffiEngine.executeWatchChecks(
                request: ffiRequest,
                client: ffiClient,
                repository: ffiRepo,
                activitySink: ffiSink,
                cancelToken: token
            )
        }
    }

    /// 展开或收起所选请求中的一项检查。
    public func executeSetExpanded(
        checkID: String,
        expanded: Bool,
        client: HostingClient,
        repository: RepositoryLocation? = nil,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async {
        let ffiEngine = ffi
        let ffiClient = client.ffi
        let ffiRepo = repository.map(EngineFFI.toFFI)
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        try? await withRustCancellation { token in
            await ffiEngine.executeSetExpanded(
                // swiftformat:disable:next acronyms
                checkId: checkID,
                expanded: expanded,
                client: ffiClient,
                repository: ffiRepo,
                activitySink: ffiSink,
                cancelToken: token
            )
        }
    }
}
