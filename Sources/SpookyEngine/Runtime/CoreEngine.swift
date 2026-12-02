import Foundation
import SpookyDomain

// MARK: - CoreEngine

/// 无头核心应用引擎根容器：收编跨仓库共享的持久化端口、凭据存储、运行配置、书签树、写队列、撤销栈与平台端口，
/// 不依赖任何 UI 框架、Apple 专属框架或隐式全局态，测试可并行创建多个互不干扰的实例。
@MainActor
public final class CoreEngine {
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

    /// 工具栏自定义按钮无头存储引擎。
    public let toolbarButtons: CustomToolbarButtonEngine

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

    /// 创建独立的无头核心引擎实例。
    package init(
        persistence: any PersistencePort = InMemoryPersistence(),
        secrets: any SecretStorePort = InMemorySecretStore(),
        fileWatcher: any FileWatcherPort = NoopFileWatcher(),
        networkMonitor: any NetworkMonitorPort = StaticNetworkMonitor(),
        volumeObserver: any VolumeObserverPort = NoopVolumeObserver(),
        hostInteraction: any HostInteractionPort = NoopHostInteraction(),
        syntaxEngine: any SyntaxEnginePort = NoopSyntaxEngine(),
        diagnostics: any DiagnosticsPort = NoopDiagnostics()
    ) {
        self.persistence = persistence
        self.secrets = secrets
        settings = EngineSettingsStore(persistence: persistence)
        writeQueue = WriteQueueEngine(diagnostics: diagnostics)
        bookmarks = BookmarkEngine(persistence: persistence)
        toolbarButtons = CustomToolbarButtonEngine(persistence: persistence)
        self.fileWatcher = fileWatcher
        self.networkMonitor = networkMonitor
        self.volumeObserver = volumeObserver
        self.hostInteraction = hostInteraction
        syntax = SyntaxHighlightCoordinator(engine: syntaxEngine)
        self.diagnostics = diagnostics
    }

    /// 打开或创建一个无头仓库引擎句柄，生命周期由调用方显式调用 ``RepositoryEngineHandle/close()`` 释放。
    public func openRepositoryHandle() -> RepositoryEngineHandle {
        let handle = RepositoryEngineHandle(engine: self)
        handles[handle.id] = handle
        return handle
    }

    /// 显式关闭整个无头引擎，依次释放所有打开的仓库句柄、写队列等待项、书签与配置事件流。
    public func close() {
        let active = Array(handles.values)
        handles.removeAll()

        for handle in active {
            handle.close()
        }

        writeQueue.close()
        bookmarks.close()
        settings.close()
    }

    /// 从活动句柄表中移除已关闭的句柄。
    fileprivate func detachHandle(_ id: UUID) {
        handles.removeValue(forKey: id)
    }
}

// MARK: - RepositoryEngineHandle

/// 单个仓库会话的无头句柄：承载仓库身份代次、工作区乐观暂存、补丁行选区、文件监听令牌与增量事件流，
/// 关闭时由显式 `close()` 同步释放监听令牌、取消挂起队列项并终止事件流。
@MainActor
public final class RepositoryEngineHandle {
    /// 句柄唯一标识，同时用作写队列归属会话标识。
    public let id = UUID()

    /// 所属无头应用引擎。
    public let engine: CoreEngine

    /// 工作区乐观暂存状态机。
    public let staging = WorkingCopyStagingEngine()

    /// 补丁按块原文字节指纹复用的行选区存储。
    public let diffSelections = DiffSelectionStoreCore()

    /// 当前打开的仓库位置；关闭或尚未打开时为 nil。
    public private(set) var location: RepositoryLocation? = nil

    /// 仓库切换代次，用于丢弃迟到异步结果。
    public private(set) var generation = 0

    /// 最新工作区快照的递增修订号，表现层据此决定是否按需读取完整条目。
    public private(set) var workingCopyRevision: UInt64 = 0

    /// 最近一次记录的远端连接状态。
    public private(set) var connectionState: RemoteConnectionState? = nil

    /// 当前工作区文件监听令牌。
    private var watcherToken: (any FileWatcherToken)? = nil

    /// 引擎设置订阅令牌。
    private var settingsToken: UUID? = nil

    /// 增量事件流续体表。
    private var continuations: [UUID: AsyncStream<RepositoryEngineEvent>.Continuation] = [:]

    /// 创建绑定到指定核心引擎的仓库句柄。
    init(engine: CoreEngine) {
        self.engine = engine

        staging.onChange = { [weak self] event in
            if case .changed(let phase, let overrides) = event {
                self?.emit(.stagingChanged(phase: phase, overrides: overrides))
            }
        }

        diffSelections.onEvent = { [weak self] event in
            switch event {
            case .scopeChanged(let scope, let revision):
                self?.emit(.diffSelectionChanged(scope: scope, revision: revision, hunk: nil, publishedCount: 0))

            case .hunkSelectionPublished(let address, let selected):
                guard let self else { return }
                emit(.diffSelectionChanged(
                    scope: diffSelections.scope,
                    revision: diffSelections.revision,
                    hunk: address,
                    publishedCount: selected.count
                ))
            }
        }

        settingsToken = engine.settings.subscribe { [weak self] settings in
            self?.emit(.settingsChanged(settings))
        }
    }

    /// 订阅该仓库句柄发出的增量事件流；流取消时自动回收订阅。
    public func events() -> AsyncStream<RepositoryEngineEvent> {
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

    /// 打开指定仓库，切换前先清理上一仓库的排队写操作与监听资源。
    ///
    /// - Parameters:
    ///   - repository: 目标仓库位置。
    ///   - onLocalFileChange: 本机仓库文件变更时的防抖回调。
    public func open(
        _ repository: RepositoryLocation,
        onLocalFileChange: (@MainActor @Sendable () -> Void)? = nil
    ) {
        resetRepositoryState()
        location = repository
        generation += 1

        if repository.host == nil, let onLocalFileChange {
            watcherToken = engine.fileWatcher.watch(path: repository.path, onChange: onLocalFileChange)
        }

        emit(.opened(location: repository, generation: generation))
    }

    /// 记录一次工作区状态快照更新并发布增量修订事件（不拷贝整份状态列表）。
    public func recordWorkingCopySnapshot(entryCount: Int) {
        workingCopyRevision &+= 1
        staging.dropOverridesIfNotWaiting()
        emit(.workingCopyUpdated(revision: workingCopyRevision, entryCount: entryCount))
    }

    /// 更新远端连接状态并广播增量事件。
    public func updateConnectionState(_ state: RemoteConnectionState?) {
        guard connectionState != state else { return }
        connectionState = state
        emit(.connectionStateChanged(state))
    }

    /// 分离当前仓库并释放文件监听与内存状态，同时保留句柄及外层事件流以便切换到下一仓库。
    public func detachRepository() {
        resetRepositoryState()
        generation += 1
        emit(.closed(generation: generation))
    }

    /// 显式关闭仓库句柄：释放文件监听、取消该句柄排队的写操作、退役选区模型并结束事件流。
    public func close() {
        resetRepositoryState()
        generation += 1

        if let settingsToken {
            engine.settings.unsubscribe(settingsToken)
            self.settingsToken = nil
        }

        staging.close()
        diffSelections.close()
        emit(.closed(generation: generation))

        for continuation in continuations.values {
            continuation.finish()
        }

        continuations.removeAll()
        engine.detachHandle(id)
    }

    /// 清理当前仓库的监听令牌、写队列等待项与内存状态，保留外层事件流订阅。
    private func resetRepositoryState() {
        if let location {
            engine.writeQueue.closed(ownerID: id, in: location)
        }

        watcherToken?.stop()
        watcherToken = nil
        staging.withdraw()
        diffSelections.setScope(nil, side: .unstaged)
        connectionState = nil
        location = nil
    }

    /// 广播增量事件到所有活跃订阅流。
    private func emit(_ event: RepositoryEngineEvent) {
        for continuation in continuations.values {
            continuation.yield(event)
        }
    }
}
