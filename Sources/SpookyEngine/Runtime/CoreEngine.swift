import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - CoreEngine

/// 无头核心应用引擎根容器：收编 Rust ``FfiCoreEngine`` 及其全部跨窗口子引擎、写队列、撤销栈注册表、
/// 语法协调器与增量事件流，不依赖任何 UI 框架、Apple 专属框架或隐式全局态，测试可并行创建多个互不干扰的实例。
@MainActor
public final class CoreEngine {
    /// 底层 Rust 核心引擎根容器句柄。
    package let ffi: FfiCoreEngine

    /// 跨平台键值存储与数据目录端口。
    public let persistence: any PersistencePort

    /// 敏感凭据存储端口。
    public let secrets: any SecretStorePort

    /// 核心运行配置快照与显式订阅存储。
    public let settings: EngineSettingsStore

    /// 跨窗口共享的无头仓库写队列。
    public let writeQueue: WriteQueueEngine

    /// 全部窗口共用的无头书签引擎。
    public let bookmarks: BookmarkEngine

    /// 仓库管理列表工作树协调引擎。
    public let worktrees: BookmarkWorktreesEngine

    /// 用户提交身份档案引擎。
    public let userProfiles: UserProfilesEngine

    /// 文本区主题存储引擎。
    public let themes: HeadlessThemeEngine

    /// 工具栏自定义按钮无头存储引擎。
    public let toolbarButtons: CustomToolbarButtonEngine

    /// 跨窗口活动记录与增减计数基准引擎。
    public let activities: HeadlessActivityEngine

    /// 托管服务账号与 OAuth 串行续期引擎。
    public let hostingAccounts: HeadlessHostingAccountsEngine

    /// 托管账号 Git 凭据匹配与作用域同步引擎。
    public let credentials: HeadlessAccountGitCredentialsEngine

    /// 本机工作区递归文件监听端口。
    package let fileWatcher: any FileWatcherPort

    /// 系统网络路径可用性探测端口。
    package let networkMonitor: any NetworkMonitorPort

    /// 系统网络卷挂载观察端口。
    package let volumeObserver: any VolumeObserverPort

    /// 宿主桌面交互端口。
    package let hostInteraction: any HostInteractionPort

    /// 语法识别与着色协调器。
    public let syntax: SyntaxHighlightCoordinator

    /// 结构化诊断日志端口。
    package let diagnostics: any DiagnosticsPort

    /// 已打开的无头仓库句柄表，关闭引擎时统一回收。
    private var handles: [UUID: RepositoryEngineHandle] = [:]

    /// 按仓库位置缓存的无头撤销栈引擎表，跨关窗保留。
    private var undoHistories: [RepositoryLocation: HeadlessRepositoryUndoEngine] = [:]

    /// Rust 事件总线订阅句柄。
    private var ffiSubscriptionID: UInt64? = nil

    /// 面向外部监听方的核心增量事件流续体表。
    private var coreEventContinuations: [UUID: AsyncStream<CoreEngineDeltaEvent>.Continuation] = [:]

    /// 创建独立的无头核心引擎实例。
    package init(
        persistence: any PersistencePort = InMemoryPersistence(),
        secrets: any SecretStorePort = InMemorySecretStore(),
        fileWatcher: any FileWatcherPort = NoopFileWatcher(),
        networkMonitor: any NetworkMonitorPort = StaticNetworkMonitor(),
        volumeObserver: any VolumeObserverPort = NoopVolumeObserver(),
        hostInteraction: any HostInteractionPort = NoopHostInteraction(),
        diagnostics: any DiagnosticsPort = NoopDiagnostics(),
        worktreeReader: (@Sendable (RepositoryLocation, Bool) async throws -> [Worktree])? = nil,
        worktreeOnFinish: (@Sendable (RepositoryLocation) -> Void)? = nil,
        additionalThemePresets: [TextTheme] = [],
        themesDirectory: URL? = nil,
        activityDirectory: URL? = nil,
        baselinesDirectory: URL? = nil,
        copyNameFormatter: (@Sendable (String) -> String)? = nil,
        hostingRuntime: FfiHostingRuntime? = nil,
        githubClientID: String? = nil,
        oauthRenewer: (@Sendable (HostingInstance, String) async throws -> OAuthToken)? = nil,
        clock: (@Sendable () -> Date)? = nil
    ) {
        let options = FfiCoreEngineOptions(
            additionalThemePresets: additionalThemePresets.map(EngineFFI.toFFI),
            themesDirectory: themesDirectory?.path,
            activityDirectory: activityDirectory?.path,
            baselinesDirectory: baselinesDirectory?.path,

            // swiftformat:disable:next acronyms
            githubClientId: githubClientID
        )

        let coreFFI = FfiCoreEngine(
            persistence: PersistencePortBridge(persistence: persistence),
            secrets: SecretStorePortBridge(secrets: secrets),
            worktreeReader: WorktreeReaderBridge(reader: worktreeReader ?? { _, _ in [] }),
            options: options,
            copyNameFormatter: copyNameFormatter.map(CopyNameFormatterBridge.init),
            worktreeOnFinish: worktreeOnFinish.map(WorktreeFinishListenerBridge.init),
            hostingRuntime: hostingRuntime,
            oauthRenewer: oauthRenewer.map(OAuthRenewerBridge.init),
            clock: clock.map(EngineClockBridge.init)
        )

        ffi = coreFFI
        self.persistence = persistence
        self.secrets = secrets
        settings = EngineSettingsStore(ffi: coreFFI.settings(), persistence: persistence)
        writeQueue = WriteQueueEngine(ffi: coreFFI.writeQueue())
        bookmarks = BookmarkEngine(ffi: coreFFI.bookmarks(), persistence: persistence)
        worktrees = BookmarkWorktreesEngine(ffi: coreFFI.worktrees())
        userProfiles = UserProfilesEngine(ffi: coreFFI.profiles())
        themes = HeadlessThemeEngine(ffi: coreFFI.themes())
        toolbarButtons = CustomToolbarButtonEngine(ffi: coreFFI.toolbarButtons())
        activities = HeadlessActivityEngine(
            ffi: coreFFI.activities(),
            archiveDirectory: activityDirectory,
            baselineDirectory: baselinesDirectory
        )
        hostingAccounts = HeadlessHostingAccountsEngine(ffi: coreFFI.hostingAccounts())
        credentials = HeadlessAccountGitCredentialsEngine(ffi: coreFFI.credentials())
        self.fileWatcher = fileWatcher
        self.networkMonitor = networkMonitor
        self.volumeObserver = volumeObserver
        self.hostInteraction = hostInteraction
        syntax = SyntaxHighlightCoordinator()
        self.diagnostics = diagnostics

        ffiSubscriptionID = coreFFI.subscribeEvents(
            sink: EngineEventSinkBridge { [weak self] event in
                self?.dispatchCoreEvent(event)
            }
        )
    }

    /// 订阅应用级核心增量事件流；流取消时自动清理。
    public func coreEvents() -> AsyncStream<CoreEngineDeltaEvent> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<CoreEngineDeltaEvent>.makeStream()
        coreEventContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.coreEventContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 绑定底层 Rust Git 与 SSH 运行时，立即下发并持续同步托管 HTTPS 凭据作用域。
    package func bindCredentialRuntimes(gitRuntime: FfiGitRuntime?, sshRuntime: FfiSshRuntime?) {
        ffi.bindCredentialRuntimes(gitRuntime: gitRuntime, sshRuntime: sshRuntime)
    }

    /// 主机别名改名时跨书签树、持久化字典与安全凭据一并迁移到新别名。
    public func renameHostAlias(_ oldAlias: String, to newAlias: String) {
        ffi.renameHostAlias(oldAlias: oldAlias, newAlias: newAlias)
    }

    /// 获取或创建指定仓库的跨关窗撤销栈引擎句柄。
    public func undoHistory(for location: RepositoryLocation) -> HeadlessRepositoryUndoEngine {
        if let existing = undoHistories[location] {
            return existing
        }

        let created = HeadlessRepositoryUndoEngine(
            ffi: ffi.undoHistory(location: EngineFFI.toFFI(location))
        )
        undoHistories[location] = created
        return created
    }

    /// 打开或创建一个无头仓库引擎句柄，生命周期由调用方显式调用 ``RepositoryEngineHandle/close()`` 释放。
    public func openRepositoryHandle() -> RepositoryEngineHandle {
        let handle = RepositoryEngineHandle(engine: self, ffi: ffi.openRepositoryHandle())
        handles[handle.id] = handle
        return handle
    }

    /// 显式关闭整个无头引擎，依次释放所有打开的仓库句柄、写队列等待项、事件订阅与配置事件流。
    public func close() {
        if let ffiSubscriptionID {
            // swiftformat:disable:next acronyms
            ffi.unsubscribeEvents(subscriptionId: ffiSubscriptionID)
            self.ffiSubscriptionID = nil
        }

        let active = Array(handles.values)
        handles.removeAll()

        for handle in active {
            handle.close()
        }

        for undo in undoHistories.values {
            undo.close()
        }

        undoHistories.removeAll()

        ffi.close()
        writeQueue.close()
        bookmarks.close()
        userProfiles.close()
        settings.close()

        for continuation in coreEventContinuations.values {
            continuation.finish()
        }

        coreEventContinuations.removeAll()
    }
}

// MARK: - CoreEngine Event Dispatch

extension CoreEngine {
    /// 分发 Rust 事件总线发出的增量事件到各子引擎与订阅流。
    private func dispatchCoreEvent(_ event: CoreEngineDeltaEvent) {
        switch event {
        case .settingsChanged(let updated):
            settings.applySnapshot(updated)

        case .bookmarksUpdated:
            bookmarks.handleBusUpdate()

        case .worktreesUpdated(let location):
            worktrees.handleWorktreesUpdated(location)

        case .worktreeExpansionChanged:
            worktrees.handleExpansionChanged()

        case .userProfilesChanged:
            userProfiles.handleBusChanged()

        case .themesChanged:
            themes.handleBusChanged()

        case .toolbarButtonsChanged:
            toolbarButtons.handleBusChanged()

        case .hostingAccountsChanged:
            hostingAccounts.handleBusChanged()

        case .credentialScopesChanged(let scopes):
            credentials.handleScopesChanged(scopes)

        case .activitiesChanged:
            activities.handleBusChanged()
        }

        for continuation in coreEventContinuations.values {
            continuation.yield(event)
        }
    }

    /// 从活动句柄表中移除已关闭的句柄。
    fileprivate func detachHandle(_ id: UUID) {
        handles.removeValue(forKey: id)
    }
}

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

    /// 当前打开的仓库位置；关闭或尚未打开时为 `nil`。
    public private(set) var location: RepositoryLocation? = nil

    /// 仓库切换代次，用于丢弃迟到异步结果。
    public private(set) var generation: Int

    /// 最新工作区快照的递增修订号，表现层据此决定是否按需读取完整条目。
    public private(set) var workingCopyRevision: UInt64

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

    /// 异步事件流续体表。
    private var continuations: [UUID: AsyncStream<RepositoryEngineEvent>.Continuation] = [:]

    /// 句柄是否已显式关闭。
    private var isClosed = false

    /// 创建绑定到指定核心引擎的仓库句柄；事件订阅按需惰性注册。
    package init(engine: CoreEngine, ffi: FfiRepositoryEngineHandle) {
        self.engine = engine
        self.ffi = ffi
        id = UUID(uuidString: ffi.id()) ?? UUID()
        staging = WorkingCopyStagingEngine(ffi: ffi.staging())
        diffSelections = DiffSelectionStoreCore(ffi: ffi.diffSelections())
        location = ffi.location().map(EngineFFI.fromFFI)
        generation = Int(ffi.generation())
        workingCopyRevision = ffi.workingCopyRevision()
        connectionState = ffi.connectionState().map(EngineFFI.fromFFI)
    }

    deinit {
        let subID = ffiSubscriptionID.withLock { $0 }

        if subID != 0 {
            ffi.unsubscribeEvents(id: subID)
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
        workingCopyRevision = 0
        connectionState = nil

        engine.writeQueue.handleOutcome(outcome.writeOutcome)
        diffSelections.retireModels(outcome.retiredDiffModels)

        if repository.host == nil, let onLocalFileChange {
            watcherToken = engine.fileWatcher.watch(path: repository.path, onChange: onLocalFileChange)
        }
    }

    /// 记录一次工作区状态快照更新并发布增量修订事件（不拷贝整份状态列表）。
    public func recordWorkingCopySnapshot(entryCount: Int) {
        workingCopyRevision = ffi.recordWorkingCopySnapshot(entryCount: UInt64(max(0, entryCount)))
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
        workingCopyRevision = 0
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

        let subID = ffiSubscriptionID.withLock { id in
            let current = id
            id = 0
            return current
        }

        if subID != 0 {
            ffi.unsubscribeEvents(id: subID)
        }

        location = nil
        connectionState = nil
        workingCopyRevision = 0
        generation = Int(outcome.generation)

        engine.writeQueue.handleOutcome(outcome.writeOutcome)
        diffSelections.retireModels(outcome.retiredDiffModels)

        for continuation in continuations.values {
            continuation.finish()
        }

        continuations.removeAll()
        engine.detachHandle(id)
    }

    /// 广播增量事件到所有活跃订阅流。
    private func emit(_ event: RepositoryEngineEvent) {
        for continuation in continuations.values {
            continuation.yield(event)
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
