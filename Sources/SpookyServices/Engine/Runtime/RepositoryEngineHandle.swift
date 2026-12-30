import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - RepositoryEngineHandle

/// 单个仓库会话的无头句柄：薄桥接至 Rust ``FfiRepositoryEngineHandle``，
/// 承载仓库身份代次、工作区乐观暂存、补丁行选区、本机文件监听令牌与增量事件流。
@MainActor
public final class RepositoryEngineHandle {
    /// 底层 Rust 仓库句柄对象。
    package let ffi: FfiRepositoryEngineHandle

    /// 句柄唯一标识，同时用作写队列归属会话标识。
    public let id: UUID

    /// 所属无头应用引擎。
    public let engine: CoreEngine

    /// 工作区乐观暂存状态机。
    public let staging: WorkingCopyStagingEngine

    /// 补丁按块原文字节指纹复用的行选区存储。
    public let diffSelections: DiffSelectionStoreCore

    /// 历史与文件历史搜索补全缓存引擎。
    public let suggestions: HeadlessHistorySearchSuggestions

    /// 提交与标签签名校验状态机。
    public let signatures: HeadlessCommitSignatureEngine

    /// 仓库历史列表、引用刷新合并、范围记忆与提交详情状态机。
    public let history: HeadlessHistoryStateEngine

    /// 双版本比较无头状态机。
    public let comparison: HeadlessRevisionComparisonEngine

    /// 文件历史无头状态机。
    public let fileHistory: HeadlessFileHistoryStateEngine

    /// 文件原文与 Blame 无头状态机。
    public let fileContent: HeadlessFileContentStateEngine

    /// 储藏列表、选择与储藏详情无头状态机。
    public let stashes: HeadlessStashStateEngine

    /// 引用日志与右栏详情无头状态机。
    public let reflog: HeadlessReflogStateEngine

    /// 子模块清单与概况无头状态机。
    public let submodules: HeadlessSubmoduleStateEngine

    /// 工作树清单无头状态机。
    public let worktrees: HeadlessWorktreeStateEngine

    /// 嵌套仓库清单无头状态机。
    public let nestedRepositories: HeadlessNestedRepositoryStateEngine

    /// 分支整理无头状态机。
    public let branchesReview: HeadlessBranchesReviewStateEngine

    /// 仓库级 Pull Request / Merge Request 无头状态机。
    public let pullRequests: HeadlessPullRequestStateEngine

    /// 当前打开的仓库位置；关闭或尚未打开时为 `nil`。
    public private(set) var location: RepositoryLocation? = nil

    /// 仓库切换代次，用于丢弃迟到异步结果。
    public private(set) var generation: Int

    /// 最新工作区快照的递增修订号，表现层据此决定是否按需读取完整条目。
    public var workingCopyRevision: UInt64 {
        ffi.workingCopyRevision()
    }

    /// 最近一次记录的远端连接状态。
    public private(set) var connectionState: RemoteConnectionState? = nil

    /// 仓库当前是否具备写入前提：本机仓库直接可写，远端仓库需已建立连接。
    public var canWrite: Bool {
        ffi.canWrite()
    }

    /// 当前仓库写队列中是否存在用户发起的写操作。
    public var hasUserWrite: Bool {
        ffi.hasUserWrite()
    }

    /// 是否有涉及工作区或索引的其它写操作正在执行。
    public var isWorkingCopyLocked: Bool {
        ffi.isWorkingCopyLocked()
    }

    /// 当前是否允许发起修改工作区文件或索引的写操作。
    public var canWriteFiles: Bool {
        ffi.canWriteFiles()
    }

    /// 当前是否允许点击文件列表的暂存勾选框（允许在暂存进行中继续合并排队）。
    public var canToggleStaging: Bool {
        ffi.canToggleStaging()
    }

    /// 当前工作区文件监听令牌。
    private var watcherToken: (any FileWatcherToken)? = nil

    /// Rust 事件订阅句柄。
    private let ffiSubscriptionID = Mutex<UInt64>(0)

    /// Rust 轮询到期请求订阅句柄。
    private let pollSubscriptionID = Mutex<UInt64>(0)

    /// 异步事件流续体表。
    private var continuations: [UUID: AsyncStream<RepositoryEngineEvent>.Continuation] = [:]

    /// 远端轮询请求流续体表。
    private var pollContinuations: [UUID: AsyncStream<HeadlessPollRefreshRequested>.Continuation] = [:]

    /// 句柄是否已显式关闭。
    private var isClosed = false

    /// 创建绑定到指定核心引擎的仓库句柄；事件订阅按需惰性注册。
    package init(engine: CoreEngine, ffi: FfiRepositoryEngineHandle) {
        self.engine = engine
        self.ffi = ffi
        id = UUID(uuidString: ffi.id()) ?? UUID()
        staging = WorkingCopyStagingEngine(ffi: ffi.staging())
        diffSelections = DiffSelectionStoreCore(ffi: ffi.diffSelections())
        suggestions = HeadlessHistorySearchSuggestions(ffi: ffi.suggestions())
        signatures = HeadlessCommitSignatureEngine(ffi: ffi.signatures())
        history = HeadlessHistoryStateEngine(ffi: ffi.history())
        comparison = HeadlessRevisionComparisonEngine(ffi: ffi.comparison())
        fileHistory = HeadlessFileHistoryStateEngine(ffi: ffi.fileHistory())
        fileContent = HeadlessFileContentStateEngine(ffi: ffi.fileContent())
        stashes = HeadlessStashStateEngine(ffi: ffi.stashes())
        reflog = HeadlessReflogStateEngine(ffi: ffi.reflog())
        submodules = HeadlessSubmoduleStateEngine(ffi: ffi.submodules())
        worktrees = HeadlessWorktreeStateEngine(ffi: ffi.worktrees())
        nestedRepositories = HeadlessNestedRepositoryStateEngine(ffi: ffi.nestedRepositories())
        branchesReview = HeadlessBranchesReviewStateEngine(ffi: ffi.branchesReview())
        pullRequests = HeadlessPullRequestStateEngine(ffi: ffi.pullRequests())
        location = ffi.location().map(EngineFFI.fromFFI)
        generation = Int(ffi.generation())
        connectionState = ffi.connectionState().map(EngineFFI.fromFFI)
    }

    deinit {
        let subID = ffiSubscriptionID.withLock { $0 }

        if subID != 0 {
            ffi.unsubscribeEvents(id: subID)
        }

        let pollSubID = pollSubscriptionID.withLock { $0 }

        if pollSubID != 0 {
            ffi.unsubscribePollRequests(id: pollSubID)
        }
    }

    /// 订阅该仓库句柄发出的增量事件流；流取消时自动回收订阅。
    public func events() -> AsyncStream<RepositoryEngineEvent> {
        ensureFFISubscription()
        let token = UUID()
        let (stream, continuation) = AsyncStream<RepositoryEngineEvent>.makeStream()
        continuations[token] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.continuations.removeValue(forKey: token)
            }
        }
        return stream
    }

    /// 订阅远端后台轮询到期触发请求流；流取消时自动回收订阅。
    public func pollRequests() -> AsyncStream<HeadlessPollRefreshRequested> {
        ensurePollSubscription()
        let token = UUID()
        let (stream, continuation) = AsyncStream<HeadlessPollRefreshRequested>.makeStream()
        pollContinuations[token] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.pollContinuations.removeValue(forKey: token)
            }
        }
        return stream
    }

    /// 返回当前打开仓库对应的跨关窗撤销栈引擎句柄（未打开仓库时为 `nil`）。
    public func undoHistory() -> HeadlessRepositoryUndoEngine? {
        location.map { engine.undoHistory(for: $0) }
    }

    /// 打开指定仓库，切换前先清理上一仓库的排队写操作与监听资源。
    ///
    /// - Parameters:
    ///   - repository: 目标仓库位置。
    ///   - onLocalFileChange: 本机仓库文件变更时的防抖回调。
    public func open(
        _ repository: RepositoryLocation,
        onLocalFileChange: (@MainActor @Sendable () -> Void)? = nil
    ) {
        watcherToken?.stop()
        watcherToken = nil

        let outcome = ffi.open(repository: EngineFFI.toFFI(repository))
        location = repository
        generation = Int(outcome.generation)
        connectionState = nil

        engine.writeQueue.handleOutcome(outcome.writeOutcome)
        diffSelections.retireModels(outcome.retiredDiffModels)

        if repository.host == nil, let onLocalFileChange {
            watcherToken = engine.fileWatcher.watch(path: repository.path, onChange: onLocalFileChange)
        }
    }

    /// 记录一次工作区状态快照更新并发布增量修订事件（不拷贝整份状态列表）。
    public func recordWorkingCopySnapshot(entryCount: Int) {
        _ = ffi.recordWorkingCopySnapshot(entryCount: UInt64(max(0, entryCount)))
    }

    /// 更新远端连接状态并广播增量事件；从已连接切到断线时同步取消未执行写队列条目。
    public func updateConnectionState(_ state: RemoteConnectionState?) {
        guard connectionState != state else { return }

        connectionState = state

        if let outcome = ffi.updateConnectionState(state: state.map(EngineFFI.toFFI)) {
            engine.writeQueue.handleOutcome(outcome)
        }
    }

    /// 分离当前仓库并释放文件监听与内存状态，同时保留句柄及外层事件流以便切换到下一仓库。
    public func detachRepository() {
        watcherToken?.stop()
        watcherToken = nil

        let outcome = ffi.detachRepository()
        location = nil
        connectionState = nil
        generation = Int(outcome.generation)

        engine.writeQueue.handleOutcome(outcome.writeOutcome)
        diffSelections.retireModels(outcome.retiredDiffModels)
    }

    /// 显式关闭仓库句柄：释放文件监听、取消该句柄排队的写操作、退役选区模型并结束事件流。
    public func close() {
        isClosed = true
        watcherToken?.stop()
        watcherToken = nil

        guard let outcome = ffi.close() else {
            return
        }

        unsubscribeAllCallbacks()

        location = nil
        connectionState = nil
        generation = Int(outcome.generation)

        engine.writeQueue.handleOutcome(outcome.writeOutcome)
        diffSelections.retireModels(outcome.retiredDiffModels)

        for continuation in continuations.values {
            continuation.finish()
        }

        continuations.removeAll()

        for continuation in pollContinuations.values {
            continuation.finish()
        }

        pollContinuations.removeAll()
        engine.detachHandle(id)
    }
}

// MARK: - Private Subscriptions & Dispatch

extension RepositoryEngineHandle {
    /// 仅在存在外部流消费者时向 Rust 注册反向回调，避免常规运行期触发冗余序列化开销。
    private func ensureFFISubscription() {
        guard !isClosed else {
            return
        }

        let alreadySubscribed = ffiSubscriptionID.withLock { $0 != 0 }

        guard !alreadySubscribed else {
            return
        }

        let sink = RepositoryEventSinkBridge { [weak self] event in
            self?.emit(event)
        }

        let subID = ffi.subscribeEvents(sink: sink)

        ffiSubscriptionID.withLock { current in
            if current == 0 {
                current = subID
            } else if subID != 0 {
                ffi.unsubscribeEvents(id: subID)
            }
        }
    }

    /// 仅在存在外部流消费者时向 Rust 注册轮询请求回调。
    private func ensurePollSubscription() {
        guard !isClosed else {
            return
        }

        let alreadySubscribed = pollSubscriptionID.withLock { $0 != 0 }

        guard !alreadySubscribed else {
            return
        }

        let sink = PollRefreshSinkBridge { [weak self] request in
            self?.emitPollRequest(request)
        }

        let subID = ffi.subscribePollRequests(sink: sink)

        pollSubscriptionID.withLock { current in
            if current == 0 {
                current = subID
            } else if subID != 0 {
                ffi.unsubscribePollRequests(id: subID)
            }
        }
    }

    /// 注销全部内部 Rust 回调订阅。
    private func unsubscribeAllCallbacks() {
        let subID = ffiSubscriptionID.withLock { id in
            let current = id
            id = 0
            return current
        }

        if subID != 0 {
            ffi.unsubscribeEvents(id: subID)
        }

        let pollSubID = pollSubscriptionID.withLock { id in
            let current = id
            id = 0
            return current
        }

        if pollSubID != 0 {
            ffi.unsubscribePollRequests(id: pollSubID)
        }
    }

    /// 广播增量事件到所有活跃订阅流。
    private func emit(_ event: RepositoryEngineEvent) {
        for continuation in continuations.values {
            continuation.yield(event)
        }
    }

    /// 广播轮询到期请求到所有活跃订阅流。
    private func emitPollRequest(_ request: HeadlessPollRefreshRequested) {
        for continuation in pollContinuations.values {
            continuation.yield(request)
        }
    }
}

// MARK: - RepositoryEventSinkBridge

/// 将 Rust ``FfiRepositoryEventSink`` 回调安全转发至 `@MainActor`。
private final class RepositoryEventSinkBridge: FfiRepositoryEventSink, Sendable {
    /// 主线程事件处理器。
    private let handler: @MainActor @Sendable (RepositoryEngineEvent) -> Void

    /// 创建桥接监听器。
    init(handler: @escaping @MainActor @Sendable (RepositoryEngineEvent) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 仓库句柄事件并安全派发至主线程。
    func onEvent(event: FfiRepositoryEngineEvent) {
        let mapped = EngineFFI.fromFFI(event)

        if Thread.isMainThread {
            MainActor.assumeIsolated {
                handler(mapped)
            }
        } else {
            Task { @MainActor [handler] in
                handler(mapped)
            }
        }
    }
}

// MARK: - PollRefreshSinkBridge

/// 将 Rust ``FfiPollRefreshSink`` 回调安全转发至 `@MainActor`。
private final class PollRefreshSinkBridge: FfiPollRefreshSink, Sendable {
    /// 主线程轮询请求处理器。
    private let handler: @MainActor @Sendable (HeadlessPollRefreshRequested) -> Void

    /// 创建轮询桥接监听器。
    init(handler: @escaping @MainActor @Sendable (HeadlessPollRefreshRequested) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 轮询到期请求并安全派发至主线程。
    func onPollRequested(request: FfiPollRefreshRequested) {
        let mapped = HeadlessPollRefreshRequested(
            generation: Int(request.generation),
            epoch: request.epoch
        )

        if Thread.isMainThread {
            MainActor.assumeIsolated {
                handler(mapped)
            }
        } else {
            Task { @MainActor [handler] in
                handler(mapped)
            }
        }
    }
}
