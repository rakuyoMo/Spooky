import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RevisionComparisonState

/// 两个版本比较的读取状态：薄 `@Observable` 桥接至无头 ``HeadlessRevisionComparisonEngine``。
@MainActor
@Observable
final class RevisionComparisonState {
    /// 比较的一侧：完整哈希与用户看到的名字。
    struct Side: Equatable {
        /// 提交的完整哈希。
        let id: String

        /// 引用名或短哈希。
        let title: String
    }

    /// 在途单文件补丁任务的调度令牌与放行意图，用于同路径去重与收尾身份校验。
    struct ActiveDiffTask: Equatable {
        /// 调度器分配的单调派发令牌。
        let token: UInt64

        /// 本次在途任务是否已放行大 Diff。
        let showLarge: Bool
    }

    /// 底层无头比较状态机。
    @ObservationIgnored
    let core: HeadlessRevisionComparisonEngine

    /// 自动展开阈值与运行配置的持久化端口，测试可注入内存实现或临时偏好域。
    @ObservationIgnored
    var persistence: any PersistencePort = UserDefaultsPersistence() {
        didSet { core.setPersistence(persistence) }
    }

    /// 正在从引擎同步镜像属性，抑制 `didSet` 循环写回。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 比较的基准。
    private(set) var base: Side? = nil

    /// 比较的目标。
    private(set) var target: Side? = nil

    /// 单次比较会话的唯一滚动身份，每次重新打开或关闭比较时刷新以驱动视图归零与重报优先级。
    private(set) var sessionIdentity = UUID()

    /// 显示改动；否则显示提交。
    var showsChangeset = false {
        didSet {
            if !isSyncingFromEngine {
                core.setShowsChangeset(showsChangeset)
            }
        }
    }

    /// 已加载的目标独有提交。
    private(set) var commits: [HistoryCommit] = []

    /// 最近一次未按条件过滤时加载的目标独有提交，搜索提交期间保持稳定。
    private(set) var unfilteredCommits: [HistoryCommit] = []

    /// 还有下一页提交。
    private(set) var hasMoreCommits = false

    /// 正在读取提交。
    private(set) var isLoadingCommits = false

    /// 从基准到目标改动的文件。
    private(set) var changes: [CommitFileChange] = []

    /// 正在读取改动。
    private(set) var isLoadingChanges = false

    /// 提交或改动的读取失败。
    private(set) var failure: CoreFailure? = nil

    /// 展开的文件。
    var expandedPaths = Set<String>() {
        didSet {
            if !isSyncingFromEngine {
                core.setExpandedPaths(expandedPaths)
            }

            let collapsed = oldValue.subtracting(expandedPaths)

            if !collapsed.isEmpty {
                diffScheduler.cancelPending(collapsed)
            }
        }
    }

    /// 变更文件行的选区，与展开状态分开；换一组版本或结束比较时清空。
    var fileSelection = ChangesetFileSelection()

    /// 提交列表的选区；换一组版本或结束比较时清空。
    var selectedCommitIDs = Set<String>() {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setSelectedCommitIDs(selectedCommitIDs)
        }
    }

    /// 提交搜索条件，按界面中的顺序；工具栏搜索框对应第一个文字条件。
    var searchConditions: [HistorySearchCondition] = [] {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            syncCommitSearchToEngine()
        }
    }

    /// 工具栏搜索框的范围菜单所选的提交搜索种类。
    var searchScope = HistorySearchCondition.Kind.message {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            syncCommitSearchToEngine()
        }
    }

    /// 当前提交列表使用的查询。
    var query = HistoryQuery() {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setActiveQuery(query)
        }
    }

    /// 当前变更文件搜索的范围；为 nil 时工具栏搜索提交。
    var fileSearchKind: HistoryFileSearchKind? = nil {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setFileSearch(kind: fileSearchKind?.headless, text: fileSearchText)
        }
    }

    /// 当前变更文件搜索文本。
    var fileSearchText = "" {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setFileSearch(kind: fileSearchKind?.headless, text: fileSearchText)
        }
    }

    /// 仅当前可见变更集的每个文件都展开时成立，忽略被筛选隐藏的其它身份。
    var allItemsExpanded: Bool {
        _ = changes
        _ = expandedPaths
        _ = fileSearchKind
        _ = fileSearchText
        return core.allItemsExpanded
    }

    /// 已读取的文件补丁。
    var diffs: [String: CommitDiff] = [:]

    /// 单个文件的读取失败。
    var diffFailures: [String: CoreFailure] = [:]

    /// 当前仓库的执行器。
    @ObservationIgnored
    private(set) var runner: GitRunner? = nil

    /// 全部改动清单的读取任务，关闭比较时取消。
    @ObservationIgnored
    var changeTask: Task<Void, Never>? = nil

    /// 各文件补丁的读取任务，按路径隔离并在关闭或重读时取消。
    @ObservationIgnored
    var diffTasks: [String: Task<Void, Never>] = [:]

    /// 各文件在途补丁任务的调度令牌与放行意图，防止重复放行或已取消旧任务误删新任务。
    @ObservationIgnored
    var activeDiffTasks: [String: ActiveDiffTask] = [:]

    /// 变更集单文件补丁的视口优先有界并发调度器（内聚大 Diff 放行载荷与合并策略）。
    @ObservationIgnored
    let diffScheduler = ChangesetDiffScheduler<Bool>(merge: { $0 || $1 })

    /// 提交搜索条件变化后的延迟重读，输入期间合并为一次。
    @ObservationIgnored
    var searchTask: Task<Void, Never>? = nil

    /// 提交分页的读取任务，仅在重载提交或关闭比较时取消。
    @ObservationIgnored
    var commitTasks: [Task<Void, Never>] = []

    /// 正在比较两个版本。
    var isActive: Bool { base != nil && target != nil }

    /// 正在运行的全部读取任务，供测试与退出等待收敛。
    var activeTasks: [Task<Void, Never>] {
        [changeTask, searchTask].compactMap { $0 } + commitTasks + Array(diffTasks.values)
    }

    /// 创建独立比较状态桥接，默认读取标准用户偏好。
    convenience init() {
        let defaultPersistence = UserDefaultsPersistence()
        self.init(core: HeadlessRevisionComparisonEngine(persistence: defaultPersistence))
    }

    /// 使用句柄共享的无头比较状态机构造桥接，不覆盖底层已绑定的持久化端口。
    init(core: HeadlessRevisionComparisonEngine) {
        self.core = core
        syncSearchAndDisplayFromEngine()

        diffScheduler.onLaunch = { [weak self] path, showLarge, token in
            self?.startScheduledDiff(path: path, showLarge: showLarge, token: token) ?? false
        }
    }

    /// 比较两个已解析的提交，读取第一页提交与全部改动。
    func open(base: Side, target: Side, runner: GitRunner) {
        close()
        self.base = base
        self.target = target
        self.runner = runner
        core.open(
            base: HeadlessComparisonSide(id: base.id, title: base.title),
            target: HeadlessComparisonSide(id: target.id, title: target.title)
        )
        loadCommits()
        loadChanges()
    }

    /// 结束比较并取消全部读取，重置全部搜索状态与未过滤提交缓存。
    func close() {
        diffScheduler.reset()
        sessionIdentity = UUID()
        changeTask?.cancel()
        changeTask = nil

        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
        activeDiffTasks = [:]

        for task in commitTasks {
            task.cancel()
        }

        commitTasks = []
        searchTask?.cancel()
        searchTask = nil
        core.close()

        base = nil
        target = nil
        runner = nil
        commits = []
        unfilteredCommits = []
        hasMoreCommits = false
        isLoadingCommits = false
        changes = []
        isLoadingChanges = false
        failure = nil
        fileSelection = ChangesetFileSelection()
        diffs = [:]
        diffFailures = [:]

        withEngineSync {
            searchConditions = []
            searchScope = .message
            expandedPaths = []
            selectedCommitIDs = []
            query = HistoryQuery()
            fileSearchKind = nil
            fileSearchText = ""
        }
    }

    /// 列表滚到底时读取下一页提交。
    func loadCommits() {
        guard let runner, let ticket = core.prepareLoadCommits(query: query) else {
            return
        }

        isLoadingCommits = true

        let task = Task { @MainActor [weak self] in
            if let self {
                await performLoadCommits(runner: runner, ticket: ticket)
            }
        }

        commitTasks.append(task)
    }
}

// MARK: - Actions

extension RevisionComparisonState {
    /// 一个文件的纯值补丁描述符，不含平台视图类型。
    func diffDescriptor(path: String) -> CommitFileDiffDescriptor? {
        guard
            let base, let target,
            let file = changes.first(where: { $0.path == path })
        else { return nil }

        return CommitFileDiffDescriptor(commit: target.id, file: file, base: base.id)
    }

    /// 取消进行中的提交分页并清空提交列表状态，供搜索重载前复位。
    func resetCommitsForReload() {
        for task in commitTasks {
            task.cancel()
        }

        commitTasks = []
        core.resetCommitsForReload()
        commits = []
        hasMoreCommits = false
        isLoadingCommits = false
        failure = nil
    }

    /// 从底层引擎同步分段切换与变更集搜索镜像字段，确保 `@Observable` 视图及时响应。
    func syncSearchAndDisplayFromEngine() {
        let snapshot = core.snapshot
        let nextFileKind = snapshot.fileSearchKind.map(HistoryFileSearchKind.init(headless:))

        withEngineSync {
            if showsChangeset != snapshot.showsChangeset {
                showsChangeset = snapshot.showsChangeset
            }

            if fileSearchKind != nextFileKind {
                fileSearchKind = nextFileKind
            }

            if fileSearchText != snapshot.fileSearchText {
                fileSearchText = snapshot.fileSearchText
            }
        }
    }

    /// 从底层引擎仅同步变更集文件搜索范围与文本镜像字段。
    func syncFileSearchFromEngine() {
        let snapshot = core.snapshot
        let nextFileKind = snapshot.fileSearchKind.map(HistoryFileSearchKind.init(headless:))

        withEngineSync {
            if fileSearchKind != nextFileKind {
                fileSearchKind = nextFileKind
            }

            if fileSearchText != snapshot.fileSearchText {
                fileSearchText = snapshot.fileSearchText
            }
        }
    }
}

// MARK: - Private

extension RevisionComparisonState {
    /// 将提交搜索主范围、主文本与条件存在性同步至底层引擎。
    private func syncCommitSearchToEngine() {
        core.setSearchScope(primarySearchKind)
        core.setSearchText(primarySearchText)
        core.setHasCommitSearchConditions(!searchConditions.isEmpty)
    }

    /// 在抑制 `didSet` 回写的上下文中同步引擎状态。
    func withEngineSync(_ action: () -> Void) {
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }
        action()
    }

    /// 异步执行比较提交分页读取并同步状态。
    private func performLoadCommits(
        runner: GitRunner,
        ticket: HeadlessComparisonCommitsTicket
    ) async {
        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.prepareCommitsRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard !Task.isCancelled else {
                _ = core.failCommitsRead(ticket: ticket)
                return
            }

            let outcome = core.commitCommitsRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            if outcome.replacesExisting {
                commits = outcome.commits
            } else {
                commits += outcome.commits
            }

            hasMoreCommits = outcome.hasMoreCommits

            if outcome.updatesUnfiltered {
                unfilteredCommits = commits
            }

            isLoadingCommits = false
        } catch {
            let shouldReport = core.failCommitsRead(ticket: ticket)

            if shouldReport {
                let cancelled = Task.isCancelled
                    || error is CancellationError
                    || ((error as? GitError)?.isCancelled ?? false)

                if !cancelled {
                    failure = CoreFailure(
                        error: error,
                        opening: false,
                        location: runner.location
                    )
                }

                isLoadingCommits = false
            }
        }
    }

    /// 读取全部改动；文件数不超过自动展开阈值时全部展开。
    private func loadChanges() {
        guard let runner, let ticket = core.prepareLoadChanges() else {
            return
        }

        changeTask?.cancel()
        isLoadingChanges = true

        changeTask = Task { [weak self] in
            await self?.performLoadChanges(runner: runner, ticket: ticket)
        }
    }

    /// 异步执行全部改动文件读取并同步自动展开状态。
    private func performLoadChanges(
        runner: GitRunner,
        ticket: HeadlessComparisonChangesTicket
    ) async {
        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.prepareChangesRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard !Task.isCancelled else {
                _ = core.failChangesRead(ticket: ticket)
                return
            }

            let outcome = core.commitChangesRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            changes = outcome.changes
            isLoadingChanges = false
            changeTask = nil

            if !outcome.autoExpandPaths.isEmpty {
                withEngineSync {
                    expandedPaths = outcome.expandedPaths
                }

                enqueueDiffBatch(outcome.autoExpandPaths)
            }
        } catch {
            let shouldReport = core.failChangesRead(ticket: ticket)

            if shouldReport {
                let cancelled = Task.isCancelled
                    || error is CancellationError
                    || ((error as? GitError)?.isCancelled ?? false)

                if !cancelled {
                    failure = CoreFailure(
                        error: error,
                        opening: false,
                        location: runner.location
                    )
                }

                isLoadingChanges = false
                changeTask = nil
            }
        }
    }
}
