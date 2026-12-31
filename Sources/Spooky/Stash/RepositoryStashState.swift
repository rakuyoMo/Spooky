import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryStashState

/// 一个仓库窗口的储藏列表、选择与只读储藏详情：薄 `@Observable` 桥接至无头 ``HeadlessStashStateEngine``。
@MainActor
@Observable
final class RepositoryStashState {
    /// 在途单文件补丁任务的调度令牌与放行意图，用于同路径去重与收尾身份校验。
    struct ActiveDiffTask: Equatable {
        /// 调度器分配的单调派发令牌。
        let token: UInt64

        /// 本次在途任务是否已放行大 Diff。
        let showLarge: Bool
    }

    /// 底层无头储藏状态机。
    @ObservationIgnored
    let core: HeadlessStashStateEngine

    /// 自动展开阈值与运行配置的持久化端口，测试可注入内存实现或临时偏好域。
    @ObservationIgnored
    var persistence: any PersistencePort = UserDefaultsPersistence() {
        didSet { core.setPersistence(persistence) }
    }

    /// 正在从引擎同步镜像属性，抑制 `didSet` 循环写回。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 最近一次读取的储藏，最新的在前。
    private(set) var entries: [StashEntry] = []

    /// 第一次读取完成前不显示空状态。
    private(set) var isLoaded = false

    /// 列表是否正在读取。
    private(set) var isLoading = false

    /// 最近一次读取列表的失败，显示在列表中。
    private(set) var failure: CoreFailure? = nil

    /// 列表中选中的储藏标识；选择变化后重新读取详情。
    var selectedIDs = Set<StashEntry.SelectionID>() {
        didSet {
            guard !isSyncingFromEngine, selectedIDs != oldValue else { return }

            core.setSelectedIDs(Array(selectedIDs))
            loadChanges()
        }
    }

    /// 所选储藏提交的作者、提交人、父提交与树，与变更文件一起读取。
    private(set) var commit: HistoryCommit? = nil

    /// 所选储藏的变更文件，已跟踪文件在前、未跟踪文件在后。
    private(set) var changes: [StashFileChange] = []

    /// 变更文件是否正在读取。
    private(set) var isLoadingChanges = false

    /// 读取变更文件的失败。
    private(set) var changesFailure: CoreFailure? = nil

    /// 已展开的文件路径。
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

    /// 变更文件行的选区，与展开状态分开；换选储藏或重读变更文件时清空。
    var fileSelection = ChangesetFileSelection()

    /// 仅当前变更集的每个文件都展开时成立，忽略残留的其它身份。
    var allItemsExpanded: Bool {
        _ = changes
        _ = expandedPaths
        return core.allItemsExpanded
    }

    /// 已读取的文件补丁，按路径保存。
    var diffs: [String: CommitDiff] = [:]

    /// 读取补丁的失败，按路径保存。
    var diffFailures: [String: CoreFailure] = [:]

    /// 正在读取补丁的路径，避免重复请求。
    var loadingPaths = Set<String>()

    /// 当前仓库的执行器。
    private(set) var runner: GitRunner? = nil

    /// 列表读取任务。
    private var listTask: Task<Void, Never>? = nil

    /// 变更文件读取任务。
    private var changeTask: Task<Void, Never>? = nil

    /// 各文件的补丁读取任务。
    var diffTasks: [String: Task<Void, Never>] = [:]

    /// 各文件在途任务的调度令牌与放行意图，防止重复放行或已取消旧任务误删新任务。
    @ObservationIgnored
    var activeDiffTasks: [String: ActiveDiffTask] = [:]

    /// 储藏变更集单文件补丁的视口优先有界并发调度器（内聚大 Diff 放行载荷与合并策略）。
    @ObservationIgnored
    let diffScheduler = ChangesetDiffScheduler<Bool>(merge: { $0 || $1 })

    /// 列表的读取记进的 Activity 列表，由会话设成它自己的列表。
    @ObservationIgnored
    var activities = RepositoryActivities()

    /// 只有一个储藏被选中时的详情对象。
    var selectedStash: StashEntry? {
        guard selectedIDs.count == 1, let id = selectedIDs.first else {
            return nil
        }

        return entries.first { $0.selectionID == id }
    }

    /// 选中的全部储藏，按列表顺序。
    var selectedStashes: [StashEntry] {
        entries.filter { selectedIDs.contains($0.selectionID) }
    }

    /// 正在运行的读取任务，退出前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [listTask, changeTask].compactMap { $0 } + Array(diffTasks.values)
    }

    /// 创建储藏状态桥接；会话场景注入句柄共享的无头储藏状态机。
    init(core: HeadlessStashStateEngine = HeadlessStashStateEngine()) {
        self.core = core
        core.setPersistence(persistence)

        diffScheduler.onLaunch = { [weak self] path, showLarge, token in
            self?.startScheduledDiff(path: path, showLarge: showLarge, token: token) ?? false
        }
    }

    /// 列表重读后的选择：按哈希差分对齐前后仍保留的记录以迁移序号；所选项都被删掉时选原位置上的那一项；原来没有选中时选第一个。
    ///
    /// - Parameters:
    ///   - selected: 重读前的选择。
    ///   - previous: 重读前的列表。
    ///   - current: 重读后的列表。
    static func selection(
        after selected: Set<StashEntry.SelectionID>,
        previous: [StashEntry],
        current: [StashEntry]
    ) -> Set<StashEntry.SelectionID> {
        Set(
            HeadlessStashStateEngine.selectionAfterRefresh(
                selected: Array(selected),
                previous: previous,
                current: current
            )
        )
    }

    /// 重新读取储藏列表；选择按 ``selection(after:previous:current:)`` 更新。
    ///
    /// - Parameter records: 是否记进 Activity；自动刷新引起的重读不记。
    func refresh(runner: GitRunner, records: Bool = true) {
        guard let ticket = core.beginRefresh() else { return }

        self.runner = runner
        isLoading = true

        listTask = Task { [weak self] in
            await self?.performRefresh(runner: runner, ticket: ticket, records: records)
        }
    }

    /// 按说明过滤列表，大小写与变音符号不敏感；搜索为空时返回全部储藏。
    func filtered(by text: String) -> [StashEntry] {
        _ = entries
        return core.filtered(by: text)
    }

    /// 写入前取消读取，避免旧列表或补丁在写入后覆盖新快照。
    func suspend() {
        diffScheduler.reset(preservingPriority: true)
        core.suspend()
        listTask?.cancel()
        listTask = nil
        changeTask?.cancel()
        changeTask = nil

        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
        activeDiffTasks = [:]
        loadingPaths = []
        isLoading = false
        isLoadingChanges = false
    }

    /// 关闭仓库时清除全部快照和选区。
    func close() {
        suspend()
        diffScheduler.reset()
        core.close()
        runner = nil
        entries = []
        isLoaded = false
        failure = nil
        withEngineSync {
            selectedIDs = []
            expandedPaths = []
        }
        commit = nil
        changes = []
        changesFailure = nil
        diffs = [:]
        diffFailures = [:]
        fileSelection = ChangesetFileSelection()
    }
}

// MARK: - Stash Details

extension RepositoryStashState {
    /// 单选变化后丢弃上一储藏的补丁，重新读取储藏提交的元信息与变更文件。
    func loadChanges() {
        diffScheduler.reset()
        changeTask?.cancel()
        changeTask = nil

        for task in diffTasks.values {
            task.cancel()
        }

        diffTasks = [:]
        activeDiffTasks = [:]
        commit = nil
        changes = []
        changesFailure = nil
        diffs = [:]
        diffFailures = [:]
        loadingPaths = []
        withEngineSync { expandedPaths = [] }
        fileSelection = ChangesetFileSelection()
        isLoadingChanges = false

        guard let runner, let ticket = core.beginLoadChanges() else { return }

        isLoadingChanges = true

        changeTask = Task { [weak self] in
            await self?.performLoadChanges(runner: runner, ticket: ticket)
        }
    }

    /// 在抑制 `didSet` 回写的上下文中同步引擎状态。
    func withEngineSync(_ action: () -> Void) {
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }
        action()
    }

    /// 异步执行储藏列表刷新并同步状态与活动记录。
    private func performRefresh(
        runner: GitRunner,
        ticket: HeadlessStashRefreshTicket,
        records: Bool
    ) async {
        let core = core
        let activities = activities
        let location = runner.location

        do {
            let prepared = try await activities.recordRead(
                [.read(.stashes)],
                in: location,
                records: records,
                results: { prepared in
                    let items = ActivityInventory.stashes(prepared.entries)
                    let counts = await activities.changes(of: .stashes, items: items, in: location)

                    return [.readChanges(counts)]
                }
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.prepareRefreshRead(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            guard !Task.isCancelled else {
                _ = core.failRefreshRead(ticket: ticket, cancelled: true)
                return
            }

            let outcome = core.commitRefreshRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else { return }

            entries = outcome.entries
            failure = nil
            withEngineSync { selectedIDs = Set(outcome.selectedIDs) }

            if outcome.selectionChanged { loadChanges() }
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failRefreshRead(ticket: ticket, cancelled: cancelled)

            guard stillValid, core.isGenerationCurrent(ticket.generation), !cancelled else { return }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
        }

        guard core.isGenerationCurrent(ticket.generation) else { return }

        isLoaded = true
        isLoading = false
        listTask = nil
    }

    /// 异步执行单选储藏的元信息与变更文件读取。
    private func performLoadChanges(
        runner: GitRunner,
        ticket: HeadlessStashChangesTicket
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
                _ = core.failChangesRead(ticket: ticket, cancelled: true)
                return
            }

            let outcome = core.commitChangesRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else { return }

            commit = outcome.commit
            changes = outcome.changes

            if !outcome.autoExpandPaths.isEmpty {
                withEngineSync { expandedPaths = outcome.expandedPaths }
                enqueueDiffBatch(outcome.autoExpandPaths)
            }
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failChangesRead(ticket: ticket, cancelled: cancelled)

            guard
                stillValid,
                core.isGenerationCurrent(ticket.generation),
                selectedStash?.selectionID == ticket.selectionID,
                !cancelled
            else { return }

            changesFailure = CoreFailure(error: error, opening: false, location: runner.location)
        }

        guard
            core.isGenerationCurrent(ticket.generation),
            selectedStash?.selectionID == ticket.selectionID,
            !Task.isCancelled
        else { return }

        isLoadingChanges = false
        changeTask = nil
    }
}

// MARK: - StashEntry

extension StashEntry {
    /// 列表与菜单显示的说明：用户写下的说明，没有时用 Git 生成的标题。
    var title: String { message ?? subject }
}
