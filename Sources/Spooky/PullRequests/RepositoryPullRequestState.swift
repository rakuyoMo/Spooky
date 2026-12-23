import Foundation
import Observation
import SpookyMacAdapters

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

/// 一个仓库窗口的请求视图：选中的远端、它对应的账号与项目、请求列表与所选请求的详情。
///
/// 托管服务的接口从本机调用；提交与改动在仓库所在的机器上比较。过期请求的结果不能倒灌。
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
    }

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

    /// 列表请求冲突状态的后台懒加载管理器。
    @ObservationIgnored
    let conflictLoading = ConflictLoading()

    /// 正在读取详情。
    private(set) var isLoadingDetail = false

    /// 读取详情的失败。
    private(set) var detailFailure: CoreFailure? = nil

    /// 详情读到的次数；CI/CD 一段按它重新读取所选请求的状态。
    private(set) var detailRevision = 0

    /// 正在增删所选请求的标签：从写操作开始到重新读取开始。
    var isEditingLabels = false

    /// 源分支的提交还不在仓库里，提交与改动要先获取。
    private(set) var needsFetch = false

    /// 详情显示的一段。
    var page = Page.conversation

    /// 分支整理用的各分支对应的请求：源分支名到同一项目里最近的一个请求，任何状态都算；还没读到或远端对应不上账号时为 nil。
    private(set) var branchRequests: [String: PullRequest]? = nil

    /// 读取分支对应的请求的失败。
    private(set) var branchRequestsFailure: CoreFailure? = nil

    /// 提交与改动两段共用的比较。
    let comparison = RevisionComparisonState()

    /// 讨论列出的提交、Commits 段的参与者，以及讨论里的选择与折叠。
    let conversation = PullRequestConversationState()

    /// 列表各行与所选请求的 CI/CD 状态。
    let checks: PullRequestChecksState

    /// 与仓库会话共用的托管服务记录。
    private let activities: RepositoryActivities

    /// 对话框由窗口呈现。
    @ObservationIgnored
    var onRequest: ((PullRequestRequest) -> Void)? = nil

    /// 账号与令牌的来源；测试换成不写钥匙串的一份。
    @ObservationIgnored
    var accounts: HostingAccounts

    /// 记下各仓库服务与关联的持久化端口；测试可注入内存态实现。
    @ObservationIgnored
    var persistence: any PersistencePort

    /// 列表读取任务。
    @ObservationIgnored
    private var listTask: Task<Void, Never>? = nil

    /// 详情读取任务。
    @ObservationIgnored
    private var detailTask: Task<Void, Never>? = nil

    /// 关闭仓库或重新读取时递增，丢弃迟到的结果。
    @ObservationIgnored
    private var generation = 0

    /// 上次为 `#` 补全读到的 Issue：项目、结果与读取的时刻。
    @ObservationIgnored
    private var issueCache: (project: String, issues: [HostingIssue], date: Date)? = nil

    /// 上次为 `@` 补全读取项目成员的任务：项目与开始的时刻。
    @ObservationIgnored
    private var memberCache: (project: String, date: Date, task: Task<[HostingUser]?, Never>)? = nil

    /// 上次读取分支对应的请求的时刻。
    @ObservationIgnored
    private var branchRequestsDate: Date? = nil

    /// 读出过远端的仓库：读取下一页时记进 Activity，认出的服务记在它名下；关闭仓库时清掉。
    @ObservationIgnored
    private var location: RepositoryLocation? = nil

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

    /// 列表、详情和检查日志都归属打开此仓库的引擎。
    init(
        activities: RepositoryActivities,
        accounts: HostingAccounts,
        persistence: any PersistencePort = UserDefaultsPersistence()
    ) {
        self.accounts = accounts
        self.activities = activities
        self.persistence = persistence
        checks = PullRequestChecksState(activities: activities)
    }

    /// 读出远端，沿用已选的远端，否则选 origin 或第一个，再读取它的请求。
    func load(runner: GitRunner) {
        generation += 1
        listTask?.cancel()

        let request = generation
        location = runner.location
        isLoading = true

        listTask = Task { [weak self] in
            do {
                let remotes = try await RepositoryRemotes(runner: runner).configurations()
                guard let self, generation == request else { return }

                select(remotes)
                await loadList(request: request)
            } catch {
                guard let self, generation == request, !Task.isCancelled else { return }
                report(error, location: runner.location)
            }
        }
    }

    /// 换一个远端并重新读取；上一个远端的列表不留到新远端下。
    func select(remote name: String, runner: GitRunner) {
        guard name != remote else { return }

        remote = name
        items = []
        nextPage = nil
        selectedID = nil
        checks.close()
        clearConflicts()
        clearDetail()
        load(runner: runner)
    }

    /// 换一种状态筛选并重新读取；读到之前列表留着上一种筛选的请求。
    func select(includesClosed: Bool, runner: GitRunner) {
        guard includesClosed != self.includesClosed else { return }

        self.includesClosed = includesClosed
        load(runner: runner)
    }

    /// 读取下一页请求。
    func loadMore() {
        guard !isLoading, let page = nextPage, let client, let project else {
            return
        }

        let request = generation
        isLoading = true

        let operation = OperationDescriptor.hosting(.pullRequest(.load, service: client.instance.service))
        let location = location
        let includesClosed = includesClosed

        listTask = Task { [weak self, activities] in
            do {
                let result = try await activities.recordHosting(
                    operation: operation,
                    repository: location
                ) {
                    try await client.pullRequests(in: project, page: page, includesClosed: includesClosed)
                }

                guard let self, generation == request else { return }

                let added = result.items.filter { item in !items.contains { $0.id == item.id } }

                items += added
                nextPage = result.nextPage
                checks.loadStates(of: added, restarts: false, client: client, repository: location)
                loadConflictStatuses(of: added, restarts: false, client: client)
            } catch {
                guard let self, generation == request, !Task.isCancelled else { return }
                report(error, location: nil)
            }

            self?.isLoading = false
        }
    }

    /// 选中一个请求，读取详情、评论与比较。
    func select(_ id: PullRequestID?, runner: GitRunner) {
        guard id != selectedID || detail == nil else { return }

        selectedID = id
        clearDetail()

        guard let id else { return }
        reloadDetail(of: id, runner: runner)
    }

    /// 重新读取所选请求的详情与评论；源分支提交在仓库里时比较提交与改动。
    func reloadDetail(runner: GitRunner) {
        guard let selectedID else { return }
        reloadDetail(of: selectedID, runner: runner)
    }

    /// 读取一个请求的 CI/CD 状态，在运行期间自动刷新，直到任务被取消；没有接口客户端时不读。
    func watchChecks(of request: PullRequest) async {
        guard let client else { return }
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
        guard let client else { return }
        checks.setExpanded(expanded, check, client: client, repository: location)
    }

    /// 提交信息 `#` 补全用的打开着的 Issue；远端对应不上账号时没有；一分钟内复用上次的结果。
    ///
    /// - Parameters:
    ///   - runner: 仓库的执行器，读取远端地址。
    ///   - upstreamRemote: HEAD 跟踪的远端。
    func openIssues(runner: GitRunner, upstreamRemote: String?) async -> [HostingIssue] {
        guard let (_, project, client) = await mainTarget(runner: runner, upstreamRemote: upstreamRemote) else {
            return []
        }

        if let cache = issueCache, cache.project == project, Date().timeIntervalSince(cache.date) < 60 {
            return cache.issues
        }

        let issues = try? await activities.recordHosting(
            operation: .hosting(.loadIssues),
            repository: runner.location
        ) {
            try await client.openIssues(in: project)
        }

        guard let issues else {
            return []
        }

        issueCache = (project, issues, Date())
        return issues
    }

    /// 关闭仓库时清空并取消全部读取。
    func close() {
        generation += 1
        issueCache = nil
        memberCache?.task.cancel()
        memberCache = nil
        branchRequests = nil
        branchRequestsFailure = nil
        branchRequestsDate = nil
        location = nil
        hasReadRemotes = false
        listTask?.cancel()
        listTask = nil
        remotes = []
        remote = nil
        target = nil
        items = []
        nextPage = nil
        isLoading = false
        isLoaded = false
        failure = nil
        failureError = nil
        selectedID = nil
        checks.close()
        clearConflicts()
        clearDetail()
    }
}

// MARK: - Branch Requests

extension RepositoryPullRequestState {
    /// 读取分支整理用的各分支对应的请求：最近的三页，同一项目里每个源分支取最近的一个；一分钟内不重复读取。
    ///
    /// - Parameters:
    ///   - runner: 仓库的执行器，读取远端地址。
    ///   - upstreamRemote: HEAD 跟踪的远端。
    func loadBranchRequests(runner: GitRunner, upstreamRemote: String?) async {
        if let date = branchRequestsDate, Date().timeIntervalSince(date) < 60 {
            return
        }

        branchRequestsDate = Date()

        guard let (_, project, client) = await mainTarget(runner: runner, upstreamRemote: upstreamRemote) else {
            branchRequests = nil
            branchRequestsFailure = nil
            return
        }

        do {
            // 三页合成 Activity 里的一条记录
            branchRequests = try await activities.recordHosting(
                operation: .hosting(.pullRequest(.load, service: client.instance.service)),
                repository: runner.location
            ) {
                var requests: [String: PullRequest] = [:]
                var page: Int? = 1

                while let current = page, current <= 3 {
                    let result = try await client.pullRequests(
                        in: project,
                        page: current,
                        includesClosed: true
                    )

                    // 列表从新到旧，同一分支只留最近的一个
                    for request in result.items
                        where request.source.project == project && requests[request.source.branch] == nil
                    {
                        requests[request.source.branch] = request
                    }

                    page = result.nextPage
                }

                return requests
            }

            branchRequestsFailure = nil
        } catch {
            branchRequests = nil
            branchRequestsFailure = CoreFailure(error: error, opening: false, location: runner.location)
            markRejectedToken(error)
        }
    }
}

// MARK: - Members

extension RepositoryPullRequestState {
    /// 评论里 `@` 补全用的项目成员；远端对应不上账号或读取失败时没有。
    ///
    /// 一分钟内复用上次的读取，还没读完时等同一次读取；失败的不留。
    ///
    /// - Parameter project: 项目路径。
    func members(of project: String) async -> [HostingUser] {
        if let cache = memberCache, cache.project == project, Date().timeIntervalSince(cache.date) < 60 {
            return await cache.task.value ?? []
        }

        guard let client else {
            return []
        }

        let date = Date()

        let task = Task { [location, activities] in
            try? await activities.recordHosting(
                operation: .hosting(.loadMembers),
                repository: location
            ) {
                try await client.members(of: project)
            }
        }

        memberCache = (project, date, task)

        let members = await task.value

        // 读取期间仓库可能已关闭或开始了新的读取，只清掉这一次的记录
        if members == nil, memberCache?.date == date {
            memberCache = nil
        }

        return members ?? []
    }
}

// MARK: - Loading

extension RepositoryPullRequestState {
    /// 从第一页读起：所选的请求还没读到时接着读下一页，直到读到它、读回原有的个数或没有下一页。
    ///
    /// - Parameters:
    ///   - selected: 所选的请求；没有时只读第一页。
    ///   - count: 读取前列表里的个数。
    ///   - load: 按页码读一页。
    /// - Returns: 读到的请求与下一页的页码。
    private static func pages(
        reaching selected: PullRequestID?,
        within count: Int,
        load: (Int) async throws -> (items: [PullRequest], nextPage: Int?)
    ) async throws -> (items: [PullRequest], nextPage: Int?) {
        var items: [PullRequest] = []
        var page: Int? = 1

        while let current = page {
            let result = try await load(current)

            // 两次读取之间有了新的请求时，这一页的开头会重复上一页末尾的几个
            items += result.items.filter { item in !items.contains { $0.id == item.id } }
            page = result.nextPage

            guard let selected, items.count < count, !items.contains(where: { $0.id == selected }) else {
                break
            }
        }

        return (items, page)
    }

    /// 只读出远端、选出远端并找出它对应的账号与项目，不读列表；请求视图还没读过时，新建请求的可用性与对话框用它。
    ///
    /// 读完时请求视图已开始读取或换了仓库，就不写入。
    func readRemotes(runner: GitRunner) {
        let request = generation

        Task { [weak self] in
            let remotes = try? await RepositoryRemotes(runner: runner).configurations()
            guard let self, let remotes, generation == request, !isLoading, !isLoaded else { return }

            location = runner.location
            select(remotes)
            resolveTarget()
        }
    }

    /// 按选中远端的地址、已登录的账号与手动关联，重新找出对应的账号与项目；远端读出过时，记下它对应的服务。
    func resolveTarget() {
        let associations = PullRequestAssociations.load(from: persistence)

        target = remoteURL.map {
            PullRequestTarget.resolve(remoteURL: $0, accounts: accounts.items, associations: associations)
        }

        if hasReadRemotes, let location {
            PullRequestServices.store(target?.service, for: location, persistence: persistence)
        }
    }

    /// 仓库的选中远端对应的服务，对应不上时为 nil；远端读出之前，取上次打开这个仓库时认出的，界面的叫法从一开始就是对的。
    ///
    /// - Parameter repository: 会话打开着的仓库。
    func service(in repository: RepositoryLocation?) -> HostingService? {
        guard !hasReadRemotes else {
            return target?.service
        }

        return repository.flatMap { PullRequestServices.stored(for: $0, persistence: persistence) }
    }

    /// 记下读到的远端，沿用已选的远端，否则选 origin 或第一个。
    private func select(_ remotes: [RemoteConfiguration]) {
        self.remotes = remotes
        hasReadRemotes = true

        let names = remotes.map(\.name)
        remote = remote.flatMap { names.contains($0) ? $0 : nil } ?? (names.contains("origin") ? "origin" : names.first)
    }

    /// 选中远端对应账号与项目后读第一页；所选的请求排在后面时，接着读到它所在的那一页。
    private func loadList(request: Int) async {
        resolveTarget()

        guard let client, let project else {
            items = []
            nextPage = nil
            failure = nil
            failureError = nil
            finishLoading(request)
            return
        }

        let selected = selectedID
        let count = items.count
        let includesClosed = includesClosed

        do {
            // 读到的几页合成 Activity 里的一条记录
            let result = try await activities.recordHosting(
                operation: .hosting(.pullRequest(.load, service: client.instance.service)),
                repository: location
            ) {
                try await Self.pages(reaching: selected, within: count) {
                    try await client.pullRequests(in: project, page: $0, includesClosed: includesClosed)
                }
            }

            guard generation == request else { return }

            items = result.items
            nextPage = result.nextPage
            failure = nil
            failureError = nil
            checks.loadStates(of: result.items, restarts: true, client: client, repository: location)
            loadConflictStatuses(of: result.items, restarts: true, client: client)

            // 选中的请求已不在列表里时清掉详情
            if let selectedID, !items.contains(where: { $0.id == selectedID }) {
                self.selectedID = nil
                clearDetail()
            }
        } catch {
            guard generation == request, !Task.isCancelled else { return }
            report(error, location: nil)
        }

        finishLoading(request)
    }

    /// 读取详情、评论与比较基准。
    private func reloadDetail(of id: PullRequestID, runner: GitRunner) {
        guard let client else { return }

        detailTask?.cancel()
        isLoadingDetail = true

        let request = generation
        let operation = OperationDescriptor.hosting(.pullRequest(.loadDetail, service: client.instance.service))

        detailTask = Task { [weak self, activities] in
            do {
                // 详情与完整讨论合成 Activity 里的一条记录
                let loaded = try await activities.recordHosting(
                    operation: operation,
                    repository: runner.location
                ) {
                    async let detail = client.pullRequest(id)
                    async let discussion = client.discussion(of: id)
                    return try await (detail, discussion)
                }

                guard let self, generation == request, selectedID == id else { return }

                let (loadedDetail, discussion) = loaded

                detail = loadedDetail
                comments = discussion.comments
                events = discussion.events
                reviewThreads = discussion.reviewThreads
                detailFailure = nil
                detailRevision += 1

                if loadedDetail.conflictStatus != .unknown {
                    conflictStatuses[id] = loadedDetail.conflictStatus
                }

                replaceItemIfPresent(loadedDetail)

                try await openComparison(loadedDetail, runner: runner)
            } catch {
                guard let self, generation == request, selectedID == id, !Task.isCancelled else { return }
                detailFailure = CoreFailure(error: error, opening: false, location: nil)
                markRejectedToken(error)
            }

            guard let self, generation == request else { return }
            isLoadingDetail = false
        }
    }

    /// 源分支提交在仓库里时比较合并基准与源分支、读出讨论列出的提交与参与者，否则标出需要获取。
    private func openComparison(_ request: PullRequest, runner: GitRunner) async throws {
        let pulls = RepositoryPullRequests(runner: runner)

        guard
            try await pulls.hasCommit(request.source.sha),
            let base = try await pulls.comparisonBase(for: request, remote: remote)
        else {
            needsFetch = true
            comparison.close()
            conversation.close()
            return
        }

        needsFetch = false
        comparison.open(
            base: RevisionComparisonState.Side(id: base, title: request.target.branch),
            target: RevisionComparisonState.Side(id: request.source.sha, title: request.source.branch),
            runner: runner
        )

        // 讨论与参与者条在同一个比较范围里读出全部提交与参与者
        conversation.load(base: base, target: request.source.sha, runner: runner)
    }

    /// 清掉详情、比较、讨论列出的提交与参与者，以及所选请求的 CI/CD 状态。
    private func clearDetail() {
        detailTask?.cancel()
        detailTask = nil
        detail = nil
        comments = []
        events = []
        reviewThreads = []
        isLoadingDetail = false
        isEditingLabels = false
        detailFailure = nil
        needsFetch = false
        comparison.close()
        conversation.close()
        checks.clearSelected()
    }

    /// 列表读取结束。
    private func finishLoading(_ request: Int) {
        guard generation == request else { return }

        isLoading = false
        isLoaded = true
    }

    /// 记下失败；令牌被拒绝时标记账号需要重新认证。
    private func report(_ error: any Error, location: RepositoryLocation?) {
        failure = CoreFailure(error: error, opening: false, location: location)
        failureError = error as? HostingError
        isLoading = false
        isLoaded = true
        markRejectedToken(error)
    }

    /// 补全与分支整理用的远端对应的账号、项目与客户端：远端按选中的、HEAD 跟踪的、origin、第一个的顺序取。
    private func mainTarget(runner: GitRunner, upstreamRemote: String?) async -> (HostingAccount, String, HostingClient)? {
        guard let remotes = try? await RepositoryRemotes(runner: runner).configurations() else {
            return nil
        }

        let names = [remote, upstreamRemote, "origin", remotes.first?.name].compactMap { $0 }
        let url = names.lazy.compactMap { name in remotes.first { $0.name == name }?.url }.first
        let associations = PullRequestAssociations.load(from: persistence)
        let target = url.map {
            PullRequestTarget.resolve(remoteURL: $0, accounts: accounts.items, associations: associations)
        }

        guard case .resolved(let account, let project) = target, let client = accounts.client(for: account) else {
            return nil
        }

        return (account, project, client)
    }

    /// 托管服务拒绝令牌时标记账号。
    private func markRejectedToken(_ error: any Error) {
        guard case HostingError.unauthorized = error, let account else { return }
        accounts.markNeedsReauthentication(account)
    }

    /// 供冲突状态扩展写入单个请求的冲突状态。
    func storeConflictStatus(_ status: PullRequestConflictStatus, for id: PullRequestID) {
        conflictStatuses[id] = status
    }

    /// 供冲突状态扩展清空缓存的冲突状态表。
    func resetConflictStatuses() {
        conflictStatuses = [:]
    }

    /// 若列表中已存在对应请求，则使用最新读取的详情同步刷新该项。
    func replaceItemIfPresent(_ updated: PullRequest) {
        guard let index = items.firstIndex(where: { $0.id == updated.id }) else {
            return
        }

        items[index] = updated
    }
}
