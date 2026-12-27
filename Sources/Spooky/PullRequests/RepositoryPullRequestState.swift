import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - PullRequestRequest

/// 请求视图里由窗口呈现的对话框。
enum PullRequestRequest {
    /// 新建请求；可以预选源分支。
    case create(sourceBranch: String?)

    /// 修改标题、描述与目标分支。
    case edit(PullRequest)

    /// 在托管服务上合并。
    case merge(PullRequest)

    /// 确认后在托管服务上关闭。
    case close(PullRequest)

    /// 发表评论。
    case comment(PullRequest)

    /// 修改请求里的一条评论。
    case editComment(PullRequest, PullRequestComment)

    /// 回复请求里的一条评论。
    case replyToComment(PullRequest, PullRequestComment)

    /// 删除请求里的一条评论。
    case deleteComment(PullRequest, PullRequestComment)

    /// 只修改请求的描述。
    case editDescription(PullRequest)

    /// 只修改请求的标题。
    case editTitle(PullRequest)

    /// 新建一个标签并加到请求上。
    case createLabel(PullRequest)

    /// 检出成本地分支。
    case checkout(PullRequest)

    /// 把远端手动关联到账号与项目。
    case associate(remote: String, url: String)

    /// 在托管服务上新建仓库并发布到那里。
    case publish
}

// MARK: - RepositoryPullRequestState

/// 一个仓库窗口的请求视图：薄 `@Observable` 桥接至无头 ``HeadlessPullRequestStateEngine``。
///
/// 列表追页、详情讨论、GitHub 冲突并发探测、标签编辑锁及分支 / Issue / 成员 60 秒缓存均由 Rust 核心托管。
@MainActor
@Observable
final class RepositoryPullRequestState {
    /// 详情的四段。
    enum Page: Hashable {
        /// 描述与评论。
        case conversation

        /// 源分支里的提交。
        case commits

        /// 合并基准到源分支的改动。
        case changeset

        /// CI/CD 的整体状态与各项。
        case checks

        /// 转换为无头核心详情分页枚举。
        var headless: HeadlessPullRequestDetailPage {
            switch self {
            case .conversation: .conversation
            case .commits: .commits
            case .changeset: .changeset
            case .checks: .checks
            }
        }

        /// 从无头核心详情分页枚举构造。
        init(headless: HeadlessPullRequestDetailPage) {
            switch headless {
            case .conversation: self = .conversation
            case .commits: self = .commits
            case .changeset: self = .changeset
            case .checks: self = .checks
            }
        }
    }

    /// 底层无头 Pull Request 主干状态机。
    @ObservationIgnored
    let core: HeadlessPullRequestStateEngine

    /// 提交与改动两段共用的比较（共享 `core.comparison` 及其持久化端口）。
    let comparison: RevisionComparisonState

    /// 讨论列出的提交、Commits 段的参与者，以及讨论里的选择与折叠。
    let conversation: PullRequestConversationState

    /// 列表各行与所选请求的 CI/CD 状态。
    let checks: PullRequestChecksState

    /// 仓库的远端名与获取地址。
    private(set) var remotes: [RemoteConfiguration] = []

    /// 选中的远端名。
    private(set) var remote: String? = nil

    /// 选中远端对应的账号与项目；还没有读取时为 nil。
    private(set) var target: PullRequestTarget? = nil

    /// 这个仓库的远端已经读出过；关闭仓库时复原。
    private(set) var hasReadRemotes = false

    /// 列表的状态筛选：关闭与已合并的请求也列出，否则只列打开着的；只记在内存里。
    private(set) var includesClosed = false

    /// 已读到的请求，按状态筛选列出。
    private(set) var items: [PullRequest] = []

    /// 下一页的页码；没有更多时为 nil。
    private(set) var nextPage: Int? = nil

    /// 正在读取列表。
    private(set) var isLoading = false

    /// 第一次读取完成前不显示空状态。
    private(set) var isLoaded = false

    /// 读取远端或列表的失败。
    private(set) var failure: CoreFailure? = nil

    /// 读取列表失败时的原始错误，用来判断是否提供重新认证。
    private(set) var failureError: HostingError? = nil

    /// 选中的请求。
    private(set) var selectedID: PullRequestID? = nil

    /// 选中请求的详情。
    private(set) var detail: PullRequest? = nil

    /// 选中请求的评论。
    private(set) var comments: [PullRequestComment] = []

    /// 选中请求的时间线事件记录。
    private(set) var events: [PullRequestEvent] = []

    /// 选中请求的代码评审线程。
    private(set) var reviewThreads: [PullRequestReviewThread] = []

    /// 各请求最新已知的合并冲突状态。
    private(set) var conflictStatuses: [PullRequestID: PullRequestConflictStatus] = [:]

    /// 正在读取详情。
    private(set) var isLoadingDetail = false

    /// 读取详情的失败。
    private(set) var detailFailure: CoreFailure? = nil

    /// 详情读到的次数；CI/CD 一段按它重新读取所选请求的状态。
    private(set) var detailRevision = 0

    /// 正在增删所选请求的标签：从写操作开始到重新读取开始。
    var isEditingLabels = false {
        didSet {
            guard !isSyncingFromEngine, isEditingLabels != oldValue else {
                return
            }

            if isEditingLabels {
                _ = core.beginLabelEdit()
            } else {
                core.endLabelEdit()
            }
        }
    }

    /// 源分支的提交还不在仓库里，提交与改动要先获取。
    private(set) var needsFetch = false

    /// 详情显示的一段。
    var page = Page.conversation {
        didSet {
            guard !isSyncingFromEngine, page != oldValue else {
                return
            }

            core.setPage(page.headless)
        }
    }

    /// 分支整理用的各分支对应的请求：源分支名到同一项目里最近的一个请求，任何状态都算；还没读到或远端对应不上账号时为 nil。
    private(set) var branchRequests: [String: PullRequest]? = nil

    /// 读取分支对应的请求的失败。
    private(set) var branchRequestsFailure: CoreFailure? = nil

    /// 对话框由窗口呈现。
    @ObservationIgnored
    var onRequest: ((PullRequestRequest) -> Void)? = nil

    /// 账号与令牌的来源；测试换成不写钥匙串的一份。
    @ObservationIgnored
    var accounts: HostingAccounts

    /// 记下各仓库服务与关联的持久化端口；测试可注入内存态实现。
    @ObservationIgnored
    var persistence: any PersistencePort {
        didSet { core.setPersistence(persistence) }
    }

    /// 与仓库会话共用的托管服务记录。
    @ObservationIgnored
    private let activities: RepositoryActivities

    /// 桥接至 Rust 引擎的活动记账接收端。
    @ObservationIgnored
    private let activitySink: RepositoryActivitiesPullRequestSink

    /// 从引擎回填 `@Observable` 镜像属性期间置位，抑制 `didSet` 反向写回。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 底层 Rust 状态变更订阅句柄（随对象释放自动注销）。
    @ObservationIgnored
    private var changeSubscription: HeadlessPullRequestSubscription? = nil

    /// 读出过远端的仓库（镜像 `core.snapshot.location`）。
    @ObservationIgnored
    private var location: RepositoryLocation? = nil

    /// 列表读取任务。
    @ObservationIgnored
    private var listTask: Task<Void, Never>? = nil

    /// 当前活跃的列表读取代次，用于拦截已取消或被新加载取代的旧任务触发 CI 与冲突探测。
    @ObservationIgnored
    private var activeListLoadGeneration: UInt64? = nil

    /// 详情读取任务。
    @ObservationIgnored
    private var detailTask: Task<Void, Never>? = nil

    /// 在途分页加载代次令牌，防止异步订阅回调在 `executeLoadMore` 进入引擎前覆盖 `isLoading`。
    @ObservationIgnored
    private var activeLoadMoreToken: UInt64? = nil

    /// 在途详情加载代次令牌，防止异步订阅回调在 `executeLoadDetail` 进入引擎前覆盖 `isLoadingDetail`。
    @ObservationIgnored
    private var activeDetailLoadToken: UInt64? = nil

    /// 分配在途加载令牌的单调计数器。
    @ObservationIgnored
    private var nextPendingLoadToken: UInt64 = 0

    /// 静默读出远端的任务。
    @ObservationIgnored
    private var readRemotesTask: Task<Void, Never>? = nil

    /// 后台并发探测冲突状态的任务集合。
    @ObservationIgnored
    var conflictTasks: [Task<Void, Never>] = []

    /// 选中远端对应的账号；对应不上时为 nil。
    var account: HostingAccount? {
        guard case .resolved(let account, _) = target else { return nil }
        return account
    }

    /// 选中远端对应的项目路径。
    var project: String? {
        switch target {
        case .resolved(_, let project), .chooseAccount(_, let project): project
        default: nil
        }
    }

    /// 选中远端的获取地址。
    var remoteURL: String? {
        remotes.first { $0.name == remote }?.url
    }

    /// 选中远端对应账号的接口客户端；令牌不在钥匙串里时为 nil。
    var client: HostingClient? {
        account.flatMap { accounts.client(for: $0) }
    }

    /// 正在运行的异步任务，退出仓库前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [listTask, detailTask, readRemotesTask].compactMap { $0 }
            + conflictTasks
            + checks.activeTasks
            + conversation.activeTasks
    }

    /// 创建请求视图桥接；会话场景传入引擎句柄共享的 ``HeadlessPullRequestStateEngine``。
    init(
        core: HeadlessPullRequestStateEngine? = nil,
        activities: RepositoryActivities,
        accounts: HostingAccounts,
        persistence: any PersistencePort = UserDefaultsPersistence()
    ) {
        let resolvedCore = core ?? HeadlessPullRequestStateEngine(persistence: persistence)
        self.core = resolvedCore
        self.accounts = accounts
        self.activities = activities
        self.persistence = persistence
        activitySink = RepositoryActivitiesPullRequestSink(activities: activities)
        comparison = RevisionComparisonState(core: resolvedCore.comparison)
        conversation = PullRequestConversationState(core: resolvedCore.conversation)
        checks = PullRequestChecksState(core: resolvedCore.checks, activities: activities)

        changeSubscription = resolvedCore.subscribeChanges { [weak self] _ in
            self?.syncFromEngine()
        }

        syncFromEngine()
    }
}

// MARK: - Actions

extension RepositoryPullRequestState {
    /// 读出远端，沿用已选的远端，否则选 origin 或第一个，再读取它的请求。
    func load(runner: GitRunner) {
        listTask?.cancel()
        activeLoadMoreToken = nil

        let generation = core.beginLoading(location: runner.location)
        activeListLoadGeneration = generation
        syncFromEngine()

        listTask = Task { [weak self] in
            await self?.performLoad(runner: runner, generation: generation)
        }
    }

    /// 换一个远端并重新读取；上一个远端的列表不留到新远端下。
    func select(remote name: String, runner: GitRunner) {
        guard core.selectRemote(name) else {
            return
        }

        activeListLoadGeneration = nil
        cancelConflictTasks()
        comparison.close()
        checks.syncFromEngine()
        conversation.syncFromEngine()
        syncFromEngine()
        load(runner: runner)
    }

    /// 换一种状态筛选并重新读取；读到之前列表留着上一种筛选的请求。
    func select(includesClosed: Bool, runner: GitRunner) {
        guard core.setIncludesClosed(includesClosed) else {
            return
        }

        syncFromEngine()
        load(runner: runner)
    }

    /// 读取下一页请求。
    func loadMore() {
        guard !isLoading, nextPage != nil, let client, let project else {
            return
        }

        // 同步记录在途令牌并置位加载态，阻止 `Task` 调度前重入或被迟到的引擎通知复位
        nextPendingLoadToken &+= 1
        let token = nextPendingLoadToken
        activeLoadMoreToken = token
        isLoading = true

        listTask = Task { [weak self] in
            await self?.performLoadMore(project: project, client: client, token: token)
        }
    }

    /// 选中一个请求，读取详情、评论与比较。
    func select(_ id: PullRequestID?, runner: GitRunner) {
        guard core.selectItem(id) else {
            return
        }

        detailTask?.cancel()
        detailTask = nil
        activeDetailLoadToken = nil
        comparison.close()
        checks.syncFromEngine()
        conversation.syncFromEngine()
        syncFromEngine()

        guard let id else {
            return
        }

        reloadDetail(of: id, runner: runner)
    }

    /// 重新读取所选请求的详情与评论；源分支提交在仓库里时比较提交与改动。
    func reloadDetail(runner: GitRunner) {
        guard let selectedID else {
            return
        }

        reloadDetail(of: selectedID, runner: runner)
    }

    /// 读取一个请求的 CI/CD 状态，在运行期间自动刷新，直到任务被取消；没有接口客户端时不读。
    func watchChecks(of request: PullRequest) async {
        guard let client else {
            return
        }

        await checks.watch(request, client: client, repository: location)
    }

    /// 选中远端的项目里能用的全部标签，添加标签时列出；远端对应不上账号时没有。
    func loadLabels() async throws -> [PullRequestLabel] {
        guard let client, let project else {
            return []
        }

        return try await activities.recordHosting(
            operation: .hosting(.loadLabels),
            repository: location
        ) {
            try await client.labels(in: project)
        }
    }

    /// 展开或收起所选请求的一项 CI/CD 步骤或日志；没有接口客户端时不动。
    func setCheckExpanded(_ expanded: Bool, _ check: PullRequestCheck) {
        guard let client else {
            return
        }

        checks.setExpanded(expanded, check, client: client, repository: location)
    }

    /// 尝试获取标签编辑锁，防止连续重入。
    func beginLabelEdit() -> Bool {
        let acquired = core.beginLabelEdit()
        syncFromEngine()
        return acquired
    }

    /// 释放标签编辑锁。
    func endLabelEdit() {
        core.endLabelEdit()
        syncFromEngine()
    }

    /// 关闭仓库时清空并取消全部读取。
    func close() {
        activeListLoadGeneration = nil
        listTask?.cancel()
        listTask = nil
        activeLoadMoreToken = nil
        detailTask?.cancel()
        detailTask = nil
        activeDetailLoadToken = nil
        readRemotesTask?.cancel()
        readRemotesTask = nil
        cancelConflictTasks()

        core.close()
        comparison.close()
        checks.close()
        conversation.close()
        syncFromEngine()
    }
}

// MARK: - Queries & Caching

extension RepositoryPullRequestState {
    /// 只读出远端、选出远端并找出它对应的账号与项目，不读列表；请求视图还没读过时，新建请求的可用性与对话框用它。
    func readRemotes(runner: GitRunner) {
        readRemotesTask?.cancel()

        let accountsSnapshot = accounts.items

        readRemotesTask = Task { [weak self] in
            guard let self else {
                return
            }

            await core.executeReadRemotes(
                runner: runner,
                location: runner.location,
                accounts: accountsSnapshot
            )

            syncFromEngine()
        }
    }

    /// 按选中远端的地址、已登录的账号与手动关联，重新找出对应的账号与项目；远端读出过时，记下它对应的服务。
    func resolveTarget() {
        _ = core.resolveTarget(accounts: accounts.items)
        syncFromEngine()
    }

    /// 仓库的选中远端对应的服务，对应不上时为 nil；远端读出之前，取上次打开这个仓库时认出的。
    func service(in repository: RepositoryLocation?) -> HostingService? {
        core.resolvedService(repository: repository)
    }

    /// 提交信息 `#` 补全用的打开着的 Issue；远端对应不上账号时没有；一分钟内由 Rust 核心复用缓存。
    func openIssues(runner: GitRunner, upstreamRemote: String?) async -> [HostingIssue] {
        guard let (_, project, client) = await mainTarget(runner: runner, upstreamRemote: upstreamRemote) else {
            return []
        }

        let issues = await core.executeLoadOpenIssues(
            project: project,
            client: client,
            repository: runner.location,
            activitySink: activitySink
        )

        activitySink.drain()
        return issues
    }

    /// 读取分支整理用的各分支对应的请求：最近的三页，同一项目里每个源分支取最近的一个；一分钟内由 Rust 核心复用缓存。
    func loadBranchRequests(runner: GitRunner, upstreamRemote: String?) async {
        guard let (resolvedAccount, project, client) = await mainTarget(runner: runner, upstreamRemote: upstreamRemote)
        else {
            core.clearBranchRequests()
            syncFromEngine()
            return
        }

        await core.executeLoadBranchRequests(
            project: project,
            client: client,
            repository: runner.location,
            activitySink: activitySink
        )

        syncFromEngine()

        if let error = core.snapshot.branchRequestsFailure?.hostingError {
            markRejectedToken(error, for: resolvedAccount)
        }
    }

    /// 评论里 `@` 补全用的项目成员；一分钟内单飞缓存与失败不缓存均由 Rust 核心托管。
    func members(of project: String) async -> [HostingUser] {
        guard let client else {
            return []
        }

        let loaded = await core.executeLoadMembers(
            project: project,
            client: client,
            activitySink: activitySink
        )

        activitySink.drain()
        return loaded
    }
}

// MARK: - Sync & Private Execution

extension RepositoryPullRequestState {
    /// 从底层无头引擎同步全部 `@Observable` 镜像属性并冲刷 Activity 队列。
    func syncFromEngine() {
        activitySink.drain()

        let snapshot = core.snapshot

        withEngineSync {
            location = snapshot.location
            remotes = snapshot.remotes
            remote = snapshot.selectedRemote
            target = snapshot.target
            hasReadRemotes = snapshot.hasReadRemotes
            includesClosed = snapshot.includesClosed
            items = snapshot.items
            nextPage = snapshot.nextPage
            isLoading = snapshot.isLoading || activeLoadMoreToken != nil
            isLoaded = snapshot.isLoaded
            failure = snapshot.failure?.coreFailure
            failureError = snapshot.failureError
            selectedID = snapshot.selectedID
            detail = snapshot.detail
            comments = snapshot.comments
            events = snapshot.events
            reviewThreads = snapshot.reviewThreads
            conflictStatuses = snapshot.conflictStatuses
            isLoadingDetail = snapshot.isLoadingDetail || activeDetailLoadToken != nil
            detailFailure = snapshot.detailFailure?.coreFailure
            detailRevision = Int(snapshot.detailRevision)
            isEditingLabels = snapshot.isEditingLabels
            needsFetch = snapshot.needsFetch
            page = Page(headless: snapshot.page)
            branchRequests = snapshot.branchRequests
            branchRequestsFailure = snapshot.branchRequestsFailure?.coreFailure
        }
    }

    /// 在抑制 `didSet` 反向写回的上下文中更新镜像属性。
    private func withEngineSync(_ action: () -> Void) {
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }
        action()
    }

    /// 异步读出远端并按解析结果加载列表或直接收尾。
    private func performLoad(runner: GitRunner, generation: UInt64) async {
        do {
            let loadedRemotes = try await RepositoryRemotes(runner: runner).configurations()

            guard
                !Task.isCancelled,
                core.applyRemotesIfCurrent(
                    generation: generation,
                    remotes: loadedRemotes,
                    accounts: accounts.items
                )
            else {
                return
            }

            syncFromEngine()

            guard let client, let project else {
                core.finishWithoutClient(generation: generation)
                syncFromEngine()
                return
            }

            let loadedItems = try await core.executeLoadList(
                project: project,
                client: client,
                activitySink: activitySink
            )

            guard !Task.isCancelled, activeListLoadGeneration == generation else {
                syncFromEngine()
                return
            }

            syncFromEngine()

            if detail == nil, comparison.isActive {
                comparison.close()
                conversation.syncFromEngine()
                checks.syncFromEngine()
            }

            checks.loadStates(of: loadedItems, restarts: true, client: client, repository: location)
            loadConflictStatuses(of: loadedItems, restarts: true, client: client)
        } catch {
            guard !Task.isCancelled, !(error is CancellationError) else {
                syncFromEngine()
                return
            }

            if let hostingError = error as? HostingError {
                markRejectedToken(hostingError, for: account)
                syncFromEngine()
                return
            }

            let coreFailure = CoreFailure(error: error, opening: false, location: runner.location)

            core.recordLoadFailure(
                generation: generation,
                kind: coreFailure.kind,
                diagnostic: coreFailure.diagnostic,
                location: runner.location
            )

            syncFromEngine()
            failure = coreFailure
        }
    }

    /// 异步加载下一页请求并启动新增项的 CI 状态与冲突探测。
    private func performLoadMore(project: String, client: HostingClient, token: UInt64) async {
        do {
            let added = try await core.executeLoadMore(
                project: project,
                client: client,
                activitySink: activitySink
            )

            clearLoadMoreToken(token)
            syncFromEngine()

            guard !added.isEmpty else {
                return
            }

            checks.loadStates(of: added, restarts: false, client: client, repository: location)
            loadConflictStatuses(of: added, restarts: false, client: client)
        } catch {
            clearLoadMoreToken(token)

            guard !Task.isCancelled, !(error is CancellationError) else {
                syncFromEngine()
                return
            }

            markRejectedToken(error, for: account)
            syncFromEngine()
        }
    }

    /// 并行加载所选请求的详情与讨论区，完成后按 Rust 计算结果同步打开或关闭比较视图。
    private func reloadDetail(of id: PullRequestID, runner: GitRunner) {
        guard let client else {
            return
        }

        detailTask?.cancel()
        nextPendingLoadToken &+= 1
        let token = nextPendingLoadToken
        activeDetailLoadToken = token
        isLoadingDetail = true

        detailTask = Task { [weak self] in
            guard let self else {
                return
            }

            do {
                try await core.executeLoadDetail(
                    id: id,
                    client: client,
                    runner: runner,
                    activitySink: activitySink
                )

                clearDetailLoadToken(token)
                syncFromEngine()
                conversation.syncFromEngine()

                guard selectedID == id else {
                    return
                }

                syncComparisonAfterDetailLoad(runner: runner)
            } catch {
                clearDetailLoadToken(token)

                guard !Task.isCancelled, !(error is CancellationError) else {
                    syncFromEngine()
                    return
                }

                markRejectedToken(error, for: account)
                syncFromEngine()
            }
        }
    }

    /// 清除匹配代次的分页加载在途标记。
    private func clearLoadMoreToken(_ token: UInt64) {
        if activeLoadMoreToken == token {
            activeLoadMoreToken = nil
        }
    }

    /// 清除匹配代次的详情加载在途标记。
    private func clearDetailLoadToken(_ token: UInt64) {
        if activeDetailLoadToken == token {
            activeDetailLoadToken = nil
        }
    }

    /// 详情加载结束后按 Rust `comparison` 快照打开或关闭 Swift 比较视图。
    private func syncComparisonAfterDetailLoad(runner: GitRunner) {
        if needsFetch {
            comparison.close()
            return
        }

        let snapshot = core.comparison.snapshot

        guard let base = snapshot.base, let target = snapshot.target else {
            comparison.close()
            return
        }

        comparison.open(
            base: RevisionComparisonState.Side(id: base.id, title: base.title),
            target: RevisionComparisonState.Side(id: target.id, title: target.title),
            runner: runner
        )
    }

    /// 补全与分支整理用的远端对应的账号、项目与客户端：远端按选中的、HEAD 跟踪的、origin、第一个的顺序取。
    private func mainTarget(
        runner: GitRunner,
        upstreamRemote: String?
    ) async -> (HostingAccount, String, HostingClient)? {
        guard let remotes = try? await RepositoryRemotes(runner: runner).configurations() else {
            return nil
        }

        let names = [remote, upstreamRemote, "origin", remotes.first?.name].compactMap { $0 }
        let url = names.lazy.compactMap { name in remotes.first { $0.name == name }?.url }.first
        let associations = PullRequestAssociations.load(from: persistence)

        let resolved = url.map {
            PullRequestTarget.resolve(remoteURL: $0, accounts: accounts.items, associations: associations)
        }

        guard case .resolved(let account, let project) = resolved, let client = accounts.client(for: account) else {
            return nil
        }

        return (account, project, client)
    }

    /// 托管服务拒绝令牌时标记对应账号需要重新认证。
    private func markRejectedToken(_ error: any Error, for targetAccount: HostingAccount?) {
        guard case HostingError.unauthorized = error, let targetAccount else {
            return
        }

        accounts.markNeedsReauthentication(targetAccount)
    }
}
