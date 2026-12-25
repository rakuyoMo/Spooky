import Foundation
import Observation
import SpookyCoreBindings
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - FileHistoryState

/// 一个文件的提交时间线、筛选条件与所选提交的详情：薄 `@Observable` 桥接至无头 ``HeadlessFileHistoryStateEngine``。
@MainActor
@Observable
final class FileHistoryState {
    /// 底层无头文件历史状态机。
    @ObservationIgnored
    let core: HeadlessFileHistoryStateEngine

    /// 当前查看的文件，使用树中存储的形式；没有打开文件时为 nil。
    private(set) var path: String? = nil

    /// 文件在 HEAD 中是子模块时不显示历史。
    private(set) var isSubmodule = false

    /// 已加载的提交，按 Git 输出的顺序排列。
    private(set) var commits: [HistoryCommit] = []

    /// 符合条件的提交总数，读取完成前为 nil。
    private(set) var totalCount: Int? = nil

    /// 还有下一页时滚动到底自动读取。
    private(set) var hasMore = false

    /// 时间线是否正在读取。
    private(set) var isLoading = false

    /// 进行中的读取是 HEAD 移动引起的时间线重读；它在后台进行，不显示读取进度。
    private(set) var isRefreshingCommits = false

    /// 时间线读取失败的可复制诊断。
    var failure: CoreFailure? = nil

    /// 搜索框的匹配范围。
    var scope = FileHistoryFilter.Scope.message {
        didSet {
            guard !isSyncingFromEngine, scope != oldValue else {
                return
            }

            core.setScope(scope)
            reload()
        }
    }

    /// 时间线中选中的提交。
    var selectedID: String? = nil {
        didSet {
            guard !isSyncingFromEngine, selectedID != oldValue else {
                return
            }

            core.setSelectedID(selectedID)
            loadDetail()
        }
    }

    /// 详情显示补丁还是原文。
    var detailMode = FileHistoryDetailMode.diff {
        didSet {
            guard !isSyncingFromEngine, detailMode != oldValue else {
                return
            }

            core.setDetailMode(detailMode)
            loadDetail()
        }
    }

    /// 所选提交中这个文件的补丁。
    var diff: CommitDiff? = nil

    /// 所选版本的文件原文。
    var content: FileRevisionContent? = nil

    /// 详情是否正在读取。
    var isLoadingDetail = false

    /// 详情读取失败的可复制诊断，不覆盖时间线。
    var detailFailure: CoreFailure? = nil

    /// 读取分页大小与 Diff 选项的持久化端口，由会话注入。
    @ObservationIgnored
    var persistence: any PersistencePort = UserDefaultsPersistence() {
        didSet {
            core.setPersistence(persistence)
            directory.persistence = persistence
        }
    }

    /// 停顿后生效的搜索框内容。
    var searchText = ""

    /// 当前仓库的执行器。
    private(set) var runner: GitRunner? = nil

    /// 时间线固定的起点；HEAD 移动后才重读。
    private(set) var head: String? = nil

    /// 第一页与计数的读取任务。
    @ObservationIgnored
    private var pageTask: Task<Void, Never>? = nil

    /// 详情的读取任务。
    @ObservationIgnored
    var detailTask: Task<Void, Never>? = nil

    /// 搜索框输入的延迟任务。
    @ObservationIgnored
    var searchTask: Task<Void, Never>? = nil

    /// 时间线与详情的读取记进的 Activity 列表，由会话设成它自己的列表。
    @ObservationIgnored
    var activities = RepositoryActivities()

    /// 当前目录详情的逐文件结果，与单文件详情互斥。
    let directory: FileHistoryDirectoryState

    /// 当前目标路径下按提交哈希缓存的不可变对象能力。
    var targets: [String: FileHistoryTarget] = [:]

    /// 时间线可见行的类型读取任务。
    @ObservationIgnored
    var targetTasks: [String: Task<Void, Never>] = [:]

    /// 目录比较的准备任务，换目标或关闭时取消。
    @ObservationIgnored
    var comparisonTask: Task<Void, Never>? = nil

    /// 正在从无头引擎回写镜像字段，抑制 `didSet` 循环同步。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 当前选中的提交记录。
    var selectedCommit: HistoryCommit? {
        commits.first { $0.id == selectedID }
    }

    /// 读取时使用的条件：搜索框的范围与停顿后生效的内容。
    var filter: FileHistoryFilter {
        FileHistoryFilter(scope: scope, text: searchText)
    }

    /// 所选提交里这个文件的纯值补丁描述符，不含平台视图类型；没有选中提交时为空。
    var detailDescriptor: CommitFileDiffDescriptor? {
        core.detailDescriptor
    }

    /// 创建文件历史状态，仓库会话复用引擎句柄持有的文件历史状态机。
    init(core: HeadlessFileHistoryStateEngine = HeadlessFileHistoryStateEngine()) {
        self.core = core
        core.setPersistence(persistence)
        directory = FileHistoryDirectoryState(core: core.directory, persistence: persistence)
    }

    /// 打开一个文件的历史，从当前 HEAD 开始读取；条件与选择都重置。
    func open(_ path: String, head: String?, runner: GitRunner) {
        close()
        self.runner = runner
        let outcome = core.open(path, head: head)
        self.head = head
        self.path = path
        applyReloadPrepare(outcome)
    }

    /// 刷新后的 HEAD 与时间线的起点不同时重读，轮询不打断翻页或选择。
    ///
    /// - Parameter records: 重读的时间线与详情是否记进 Activity，与引起它的刷新相同。
    func update(head: String?, records: Bool = true) {
        guard let outcome = core.update(head: head, records: records) else {
            return
        }

        self.head = head
        isSubmodule = false
        applyReloadPrepare(outcome)
    }

    /// 按当前条件读取第一页与总数，仍在结果中的提交保持选中。
    ///
    /// - Parameters:
    ///   - records: 第一页、总数与随后重读的详情是否记进 Activity；自动刷新引起的重读不记。
    ///   - refreshing: HEAD 移动引起的重读：已显示的时间线与详情保留到新的读完，至少读回已加载的条数；读取在后台进行，不显示进度。
    func reload(records: Bool = true, refreshing: Bool = false) {
        let outcome = core.prepareReload(records: records, refreshing: refreshing)
        applyReloadPrepare(outcome)
    }

    /// 列表请求最后一行时续载下一页；按提交哈希筛选时只有一条。
    func loadNextPage() {
        guard let runner, let ticket = core.prepareNextPage() else {
            return
        }

        isLoading = true

        pageTask = Task { [weak self] in
            await self?.performNextPage(ticket: ticket, runner: runner)
        }
    }

    /// 关闭文件历史，清除全部结果与条件。
    func close() {
        cancelLocalTasks()
        searchTask?.cancel()
        searchTask = nil
        comparisonTask?.cancel()
        comparisonTask = nil

        core.close()
        directory.resetMirrorFromEngine()

        targets = [:]
        runner = nil
        path = nil
        head = nil
        isSubmodule = false
        commits = []
        totalCount = nil
        hasMore = false
        isLoading = false
        isRefreshingCommits = false
        failure = nil
        searchText = ""

        isSyncingFromEngine = true
        scope = .message
        selectedID = nil
        detailMode = .diff
        isSyncingFromEngine = false

        diff = nil
        content = nil
        isLoadingDetail = false
        detailFailure = nil
    }
}

// MARK: - Private

extension FileHistoryState {
    /// 根据无头引擎同步准备结果更新本地镜像并按需发起后台加载。
    private func applyReloadPrepare(_ outcome: HeadlessFileHistoryReloadPrepareOutcome) {
        if outcome.refreshing {
            pageTask?.cancel()
            pageTask = nil
        } else {
            cancelLocalTasks()
            directory.resetMirrorFromEngine()
            commits = []
            totalCount = nil
            hasMore = false
            diff = nil
            content = nil
            isLoadingDetail = false
            detailFailure = nil
        }

        failure = nil
        isLoading = false
        isRefreshingCommits = false

        guard let runner, !outcome.noTarget else {
            return
        }

        if outcome.headMissing {
            commits = []
            totalCount = 0

            if outcome.selectedIDChanged {
                selectedID = nil
            }

            return
        }

        guard let ticket = outcome.ticket else {
            return
        }

        isLoading = true
        isRefreshingCommits = outcome.refreshing

        pageTask = Task { [weak self] in
            await self?.performFirstPage(ticket: ticket, runner: runner)
        }
    }

    /// 异步执行首屏路径解析、分页与计数读取并写入差异字段。
    private func performFirstPage(
        ticket: HeadlessFileHistoryFirstPageTicket,
        runner: GitRunner
    ) async {
        let core = core

        do {
            let resolved = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.executeResolveRoot(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            let (pageData, totalCount) = try await fetchFirstPageAndCount(
                resolved: resolved,
                ticket: ticket,
                runner: runner
            )

            let outcome = core.applyFirstPage(
                ticket: ticket,
                resolvedPath: resolved.resolvedPath,
                submodule: resolved.entry?.isSubmodule,
                page: pageData,
                totalCount: totalCount
            )

            guard outcome.applied, !Task.isCancelled else {
                return
            }

            applyFirstPageOutcome(outcome)
        } catch {
            let wasCurrent = core.finishReloadFailed(ticket: ticket)

            guard wasCurrent, !Task.isCancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
            isLoading = false
            isRefreshingCommits = false
        }
    }

    /// 并发读取首屏提交与总数；按提交哈希筛选时仅读单条且不记总数 Activity。
    private func fetchFirstPageAndCount(
        resolved: HeadlessFileHistoryResolvedRootOutcome,
        ticket: HeadlessFileHistoryFirstPageTicket,
        runner: GitRunner
    ) async throws -> (page: FfiHistoryPage, totalCount: Int) {
        guard let root = resolved.root else {
            return (FfiHistoryPage(rawBytes: Data(), records: Data(), hasMore: false), 0)
        }

        let core = core

        if resolved.isHashLookup {
            let page = try await activities.recordRead(
                [.read(.commits)],
                in: runner.location,
                records: ticket.records,
                results: { [.readCommits($0.records.count / HistoryCommit.recordStride)] }
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.executeFirstPageRaw(
                        runner: ffiRunner,
                        ticket: ticket,
                        resolvedPath: resolved.resolvedPath,
                        root: root,
                        isHashLookup: true,
                        cancelToken: token
                    )
                }
            }

            return (page, page.records.count / HistoryCommit.recordStride)
        }

        async let page = activities.recordRead(
            [.read(.commits)],
            in: runner.location,
            records: ticket.records,
            results: { [.readCommits($0.records.count / HistoryCommit.recordStride)] }
        ) {
            try await runner.withHistoryFFI { ffiRunner, token in
                try await core.executeFirstPageRaw(
                    runner: ffiRunner,
                    ticket: ticket,
                    resolvedPath: resolved.resolvedPath,
                    root: root,
                    isHashLookup: false,
                    cancelToken: token
                )
            }
        }

        async let count = activities.recordRead(
            [.read(.commitCount)],
            in: runner.location,
            records: ticket.records
        ) {
            try await runner.withHistoryFFI { ffiRunner, token in
                try await core.executeCount(
                    runner: ffiRunner,
                    ticket: ticket,
                    resolvedPath: resolved.resolvedPath,
                    root: root,
                    cancelToken: token
                )
            }
        }

        return try await (page, count)
    }

    /// 同步首屏应用结果至 `@Observable` 属性：提交列表与选区未变时不改写。
    private func applyFirstPageOutcome(_ outcome: HeadlessFileHistoryFirstPageOutcome) {
        let samePath = path?.utf8.elementsEqual(outcome.path.utf8) ?? false

        if !samePath {
            targets = [:]

            for task in targetTasks.values {
                task.cancel()
            }

            targetTasks = [:]
        }

        path = outcome.path
        isSubmodule = outcome.isSubmodule

        if outcome.commitsModified, let newCommits = outcome.commits {
            commits = newCommits
        }

        hasMore = outcome.hasMore
        totalCount = outcome.totalCount
        isLoading = false
        isRefreshingCommits = false

        if outcome.selectedIDChanged {
            selectedID = outcome.selectedID
        } else {
            loadDetail(records: outcome.detailRecords, refreshing: outcome.detailRefreshing)
        }
    }

    /// 取消时间线、详情与行对象能力读取的本地任务。
    private func cancelLocalTasks() {
        pageTask?.cancel()
        pageTask = nil
        detailTask?.cancel()
        detailTask = nil

        for task in targetTasks.values {
            task.cancel()
        }

        targetTasks = [:]
    }

    /// 异步执行下一页提交读取并在主线程提交结果。
    private func performNextPage(ticket: HeadlessFileHistoryNextPageTicket, runner: GitRunner) async {
        let activities = activities
        let core = core

        do {
            let prepared = try await activities.recordRead(
                [.read(.commits)],
                in: runner.location,
                records: true,
                results: { [.readCommits($0.sliceCount)] }
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.prepareNextPageRead(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            guard !Task.isCancelled else {
                _ = core.failNextPageRead(ticket: ticket)
                return
            }

            let outcome = core.commitNextPageRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            commits += outcome.commits
            hasMore = outcome.hasMore
            isLoading = false
        } catch {
            let stillCurrent = core.failNextPageRead(ticket: ticket)

            guard stillCurrent, !Task.isCancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
            isLoading = false
        }
    }
}
