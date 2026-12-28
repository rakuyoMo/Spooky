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

    /// 每次核心增量事件完成分发后的主线程观察回调（供应用引擎同步待保存状态）。
    package var onDidDispatchEvent: (@MainActor (CoreEngineDeltaEvent) -> Void)? = nil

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

        let coreFFI =
            if let fileStore = persistence as? FilePersistenceStore {
                FfiCoreEngine.newWithFilePersistence(
                    persistence: fileStore.ffi,
                    secrets: SecretStorePortBridge(secrets: secrets),
                    worktreeReader: WorktreeReaderBridge(reader: worktreeReader ?? { _, _ in [] }),
                    options: options,
                    copyNameFormatter: copyNameFormatter.map(CopyNameFormatterBridge.init),
                    worktreeOnFinish: worktreeOnFinish.map(WorktreeFinishListenerBridge.init),
                    hostingRuntime: hostingRuntime,
                    oauthRenewer: oauthRenewer.map(OAuthRenewerBridge.init),
                    clock: clock.map(EngineClockBridge.init)
                )
            } else {
                FfiCoreEngine(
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
            }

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

    /// 主机别名改名时跨书签树、持久化字典与安全凭据一并迁移到新别名，返回结构化迁移结果。
    @discardableResult
    public func renameHostAlias(_ oldAlias: String, to newAlias: String) -> HostAliasMigrationOutcome {
        EngineFFI.fromFFI(ffi.renameHostAlias(oldAlias: oldAlias, newAlias: newAlias))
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

        onDidDispatchEvent?(event)
    }

    /// 从活动句柄表中移除已关闭的句柄。
    package func detachHandle(_ id: UUID) {
        handles.removeValue(forKey: id)
    }
}
