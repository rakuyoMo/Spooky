import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessPullRequestStateEngine

/// 仓库级 Pull Request / Merge Request 主干状态机：薄桥接至 Rust ``FfiPullRequestStateEngine``。
@MainActor
public final class HeadlessPullRequestStateEngine {
    /// 底层 Rust 请求主干状态机。
    package let ffi: FfiPullRequestStateEngine

    /// 聚合的 CI/CD 检查无头状态机。
    public let checks: HeadlessPullRequestChecksEngine

    /// 聚合的讨论与参与者无头状态机。
    public let conversation: HeadlessPullRequestConversationEngine

    /// 聚合的双版本比较无头状态机。
    public let comparison: HeadlessRevisionComparisonEngine

    /// 当前完整只读状态快照。
    public var snapshot: HeadlessPullRequestStateSnapshot {
        HeadlessPullRequestStateSnapshot(ffi: ffi.snapshot())
    }

    /// 当前是否允许增删标签。
    public var canEditLabelsNow: Bool {
        ffi.canEditLabelsNow()
    }

    /// 创建独立的 Pull Request 主干状态机。
    public init(persistence: any PersistencePort = InMemoryPersistence()) {
        let engine = FfiPullRequestStateEngine(
            persistence: PersistencePortBridge(persistence: persistence)
        )

        ffi = engine
        checks = HeadlessPullRequestChecksEngine(ffi: engine.checks())
        conversation = HeadlessPullRequestConversationEngine(ffi: engine.conversation())
        comparison = HeadlessRevisionComparisonEngine(ffi: engine.comparison())
    }

    /// 使用既有 Rust 请求主干状态机构造无头封装。
    package init(ffi: FfiPullRequestStateEngine) {
        self.ffi = ffi
        checks = HeadlessPullRequestChecksEngine(ffi: ffi.checks())
        conversation = HeadlessPullRequestConversationEngine(ffi: ffi.conversation())
        comparison = HeadlessRevisionComparisonEngine(ffi: ffi.comparison())
    }

    /// 将 ``FailureKind`` 映射为 Rust FFI 失败大类。
    private static func ffiFailureKind(_ kind: FailureKind) -> FfiCoreFailureKind {
        switch kind {
        case .connection: .connection
        case .git: .git
        case .output: .output
        case .cancelled: .cancelled
        case .version: .version
        case .repository: .repository
        case .environment: .environment
        }
    }

    /// 设置当前关联仓库位置。
    public func setLocation(_ location: RepositoryLocation?) {
        ffi.setLocation(location: location.map(EngineFFI.toFFI))
    }

    /// 设置远端配置列表并自动选择远端。
    public func setRemotes(_ remotes: [RemoteConfiguration]) {
        ffi.setRemotes(remotes: remotes.map(EngineFFI.toFFI))
    }

    /// 切换选中的远端并清空旧远端数据。
    @discardableResult
    public func selectRemote(_ name: String) -> Bool {
        ffi.selectRemote(name: name)
    }

    /// 切换是否包含已关闭与已合并请求筛选，返回是否发生变化。
    @discardableResult
    public func setIncludesClosed(_ includesClosed: Bool) -> Bool {
        ffi.setIncludesClosed(includesClosed: includesClosed)
    }

    /// 设置详情四段当前页。
    public func setPage(_ page: HeadlessPullRequestDetailPage) {
        ffi.setPage(page: page.ffiValue)
    }

    /// 选中或取消选中一个请求。
    @discardableResult
    public func selectItem(_ id: PullRequestID?) -> Bool {
        ffi.selectItem(id: id?.ffi)
    }

    /// 尝试获取标签编辑锁。
    @discardableResult
    public func beginLabelEdit() -> Bool {
        ffi.beginLabelEdit()
    }

    /// 释放标签编辑锁。
    public func endLabelEdit() {
        ffi.endLabelEdit()
    }

    /// 清空当前选中请求详情并复位标签编辑锁。
    public func clearDetail() {
        ffi.clearDetail()
    }

    /// 取消并清空冲突状态缓存。
    public func clearConflicts() {
        ffi.clearConflicts()
    }

    /// 替换底层持久化端口（同时同步至内部双版本比较状态机）。
    public func setPersistence(_ persistence: any PersistencePort) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffi.setFilePersistence(persistence: fileStore.ffi)
        } else {
            ffi.setPersistence(persistence: PersistencePortBridge(persistence: persistence))
        }
    }

    /// 注册状态变更监听，返回释放时自动注销的订阅句柄。
    public func subscribeChanges(
        _ handler: @escaping @MainActor @Sendable (UInt64) -> Void
    ) -> HeadlessPullRequestSubscription {
        let ffiEngine = ffi
        let id = ffiEngine.subscribeChanges(listener: PullRequestChangeListenerBridge(handler: handler))
        return HeadlessPullRequestSubscription { ffiEngine.unsubscribeChanges(id: id) }
    }

    /// 直接写入单条请求的合并冲突状态。
    public func setConflictStatus(_ status: PullRequestConflictStatus, for id: PullRequestID) {
        ffi.setConflictStatus(id: id.ffi, status: status.ffi)
    }

    /// 标记一轮列表加载开始并返回本轮代次。
    public func beginLoading(location: RepositoryLocation?) -> UInt64 {
        ffi.beginLoading(location: location.map(EngineFFI.toFFI))
    }

    /// 若列表加载代次仍匹配，写入读出的远端并解析目标，返回代次是否有效。
    public func applyRemotesIfCurrent(
        generation: UInt64,
        remotes: [RemoteConfiguration],
        accounts: [HostingAccount]
    ) -> Bool {
        ffi.applyRemotesIfCurrent(
            generation: generation,
            remotes: remotes.map(EngineFFI.toFFI),
            accounts: accounts.map(EngineFFI.toFFI)
        )
    }

    /// 无可用客户端或项目时结束本轮加载并置为已加载。
    public func finishWithoutClient(generation: UInt64) {
        ffi.finishWithoutClient(generation: generation)
    }

    /// 记录列表前置步骤失败（如读远端出错）并结束本轮加载。
    public func recordLoadFailure(
        generation: UInt64,
        kind: FailureKind,
        diagnostic: String?,
        location: RepositoryLocation?
    ) {
        ffi.recordLoadFailure(
            generation: generation,
            kind: Self.ffiFailureKind(kind),
            diagnostic: diagnostic,
            location: location.map(EngineFFI.toFFI)
        )
    }

    /// 清空分支整理请求并记下 60 秒节流时刻。
    public func clearBranchRequests() {
        ffi.clearBranchRequests()
    }

    /// 关闭仓库时取消并清空全部请求、冲突、CI 与讨论状态。
    public func close() {
        ffi.close()
    }
}

// MARK: - Target Resolution & Reload Rules

extension HeadlessPullRequestStateEngine {
    /// 判断托管账号集合变化本身是否要求重新加载已加载的请求列表。
    public nonisolated static func accountsChangeRequiresReload(
        from previous: [HostingAccount],
        to current: [HostingAccount]
    ) -> Bool {
        ffiPrAccountsChangeRequiresReload(
            previous: previous.map(EngineFFI.toFFI),
            current: current.map(EngineFFI.toFFI)
        )
    }

    /// 解析当前选中远端对应的 ``PullRequestTarget`` 并在已读远端时持久化服务类型。
    public func resolveTarget(accounts: [HostingAccount]) -> PullRequestTarget? {
        ffi.resolveTarget(accounts: accounts.map(EngineFFI.toFFI))
            .map(EngineFFI.fromFFI)
    }

    /// 返回选中远端对应的托管服务类型（远端未读出前回退持久化缓存）。
    public func resolvedService(repository: RepositoryLocation?) -> HostingService? {
        ffi.resolvedService(repository: repository.map(EngineFFI.toFFI))
            .map(HostingService.init(ffi:))
    }

    /// 选中远端对应 GitLab 时返回 `true`。
    public func usesMergeRequests(repository: RepositoryLocation?) -> Bool {
        ffi.usesMergeRequests(repository: repository.map(EngineFFI.toFFI))
    }

    /// 查询单条请求的有效合并冲突状态。
    public func effectiveConflictStatus(for request: PullRequest) -> PullRequestConflictStatus {
        PullRequestConflictStatus(
            ffi: ffi.effectiveConflictStatus(request: request.ffi)
        )
    }

    /// 判定远端摘要变更后应采取的动作。
    public func remotesChangeAction(
        previous: [String: String]?,
        current: [String: String]?
    ) -> HeadlessPullRequestRemotesChangeAction {
        HeadlessPullRequestRemotesChangeAction(
            ffi: ffi.remotesChangeAction(previous: previous, current: current)
        )
    }

    /// 进入请求视图时是否需要加载列表。
    public func shouldReloadOnEnter() -> Bool {
        ffi.shouldReloadOnEnter()
    }

    /// 恢复窗口视图时是否需要重载列表。
    public func shouldReloadOnRestore(isPRView: Bool) -> Bool {
        // swiftformat:disable:next acronyms
        ffi.shouldReloadOnRestore(isPrView: isPRView)
    }

    /// 手动刷新时是否需要重载列表。
    public func shouldReloadOnManualRefresh(isPRView: Bool) -> Bool {
        // swiftformat:disable:next acronyms
        ffi.shouldReloadOnManualRefresh(isPrView: isPRView)
    }

    /// 结合 `isLoaded` 判断账号变化是否需要重载列表。
    public func shouldReloadOnAccountsChange(
        previous: [HostingAccount],
        current: [HostingAccount]
    ) -> Bool {
        ffi.shouldReloadOnAccountsChange(
            previous: previous.map(EngineFFI.toFFI),
            current: current.map(EngineFFI.toFFI)
        )
    }
}

// MARK: - Async Operations

extension HeadlessPullRequestStateEngine {
    /// 仅静默读出远端并解析目标（列表未加载时使用）。
    public func executeReadRemotes(
        runner: GitRunner,
        location: RepositoryLocation,
        accounts: [HostingAccount]
    ) async {
        do {
            try await runner.remote?.requireBundledWrapper()
        } catch {
            return
        }

        let ffiEngine = ffi
        let ffiRunner = runner.ffi
        let ffiLocation = EngineFFI.toFFI(location)
        let ffiAccounts = accounts.map(EngineFFI.toFFI)

        try? await withRustCancellation { token in
            await ffiEngine.executeReadRemotes(
                runner: ffiRunner,
                location: ffiLocation,
                accounts: ffiAccounts,
                cancelToken: token
            )
        }
    }

    /// 加载请求列表并按需追页，整次追页记 1 条 Activity。
    public func executeLoadList(
        project: String,
        client: HostingClient,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async throws -> [PullRequest] {
        let ffiEngine = ffi
        let ffiClient = client.ffi
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        do {
            let items = try await withRustCancellation { token in
                try await ffiEngine.executeLoadList(
                    project: project,
                    client: ffiClient,
                    activitySink: ffiSink,
                    cancelToken: token
                )
            }

            return items.map(PullRequest.init(ffi:))
        } catch {
            throw RustErrorMapping.mapHostingError(error, opaqueErrors: client.opaqueErrors)
        }
    }

    /// 翻页加载更多请求并返回本次新增条目。
    public func executeLoadMore(
        project: String,
        client: HostingClient,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async throws -> [PullRequest] {
        let ffiEngine = ffi
        let ffiClient = client.ffi
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        do {
            let items = try await withRustCancellation { token in
                try await ffiEngine.executeLoadMore(
                    project: project,
                    client: ffiClient,
                    activitySink: ffiSink,
                    cancelToken: token
                )
            }

            return items.map(PullRequest.init(ffi:))
        } catch {
            throw RustErrorMapping.mapHostingError(error, opaqueErrors: client.opaqueErrors)
        }
    }

    /// 并行加载所选请求的详情与完整讨论区（合并记 1 条 Activity），并按需打开比较。
    public func executeLoadDetail(
        id: PullRequestID,
        client: HostingClient,
        runner: GitRunner? = nil,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async throws {
        if let runner {
            try await runner.remote?.requireBundledWrapper()
        }

        let ffiEngine = ffi
        let ffiID = id.ffi
        let ffiClient = client.ffi
        let ffiRunner = runner?.ffi
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        do {
            try await withRustCancellation { token in
                try await ffiEngine.executeLoadDetail(
                    id: ffiID,
                    client: ffiClient,
                    runner: ffiRunner,
                    activitySink: ffiSink,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapHostingError(error, opaqueErrors: client.opaqueErrors)
        }
    }

    /// 刷新列表打开中请求的冲突状态（已知直接回写，未知按并发上限 4 + 60 秒缓存静默探测）。
    public func executeRefreshConflicts(
        requests: [PullRequest],
        restarts: Bool,
        client: HostingClient
    ) async {
        let ffiEngine = ffi
        let ffiRequests = requests.map(\.ffi)
        let ffiClient = client.ffi

        try? await withRustCancellation { token in
            await ffiEngine.executeRefreshConflicts(
                requests: ffiRequests,
                restarts: restarts,
                client: ffiClient,
                cancelToken: token
            )
        }
    }

    /// 加载分支整理用的最近 3 页请求（60 秒缓存）。
    public func executeLoadBranchRequests(
        project: String,
        client: HostingClient,
        repository: RepositoryLocation? = nil,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async {
        let ffiEngine = ffi
        let ffiClient = client.ffi
        let ffiRepo = repository.map(EngineFFI.toFFI)
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        try? await withRustCancellation { token in
            await ffiEngine.executeLoadBranchRequests(
                project: project,
                client: ffiClient,
                repository: ffiRepo,
                activitySink: ffiSink,
                cancelToken: token
            )
        }
    }

    /// 加载 `@` 提及补全项目成员（60 秒缓存 + 单飞 + 失败不缓存）。
    public func executeLoadMembers(
        project: String,
        client: HostingClient,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async -> [HostingUser] {
        let ffiEngine = ffi
        let ffiClient = client.ffi
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        let members = try? await withRustCancellation { token in
            await ffiEngine.executeLoadMembers(
                project: project,
                client: ffiClient,
                activitySink: ffiSink,
                cancelToken: token
            )
        }

        return members?.map(HostingUser.init(ffi:)) ?? []
    }

    /// 加载 `#` 补全打开中 Issue（60 秒缓存）。
    public func executeLoadOpenIssues(
        project: String,
        client: HostingClient,
        repository: RepositoryLocation? = nil,
        activitySink: (any PullRequestActivitySink)? = nil
    ) async -> [HostingIssue] {
        let ffiEngine = ffi
        let ffiClient = client.ffi
        let ffiRepo = repository.map(EngineFFI.toFFI)
        let ffiSink = activitySink.map(PullRequestActivitySinkBridge.init(sink:))

        let issues = try? await withRustCancellation { token in
            await ffiEngine.executeLoadOpenIssues(
                project: project,
                client: ffiClient,
                repository: ffiRepo,
                activitySink: ffiSink,
                cancelToken: token
            )
        }

        return issues?.map(HostingIssue.init(ffi:)) ?? []
    }
}
