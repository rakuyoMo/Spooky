import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryHistoryState

/// 一个仓库窗口的引用、历史与只读提交详情：薄 `@Observable` 桥接至无头 ``HeadlessHistoryStateEngine``。
@MainActor
@Observable
final class RepositoryHistoryState {
    /// 窗口副标题的提交数最多数到这里，数到时写 “or more”。
    static let countLimit = HeadlessHistoryStateEngine.countLimit

    /// 回到历史时，要找的提交排在这个数之后就先询问，同意后才续载到它。
    static let slowLookupThreshold = HeadlessHistoryStateEngine.slowLookupThreshold

    /// Compare Branches 开关的偏好键。
    static let comparesBranchesKey = "historyComparesBranches"

    /// 底层无头历史状态机引擎。
    @ObservationIgnored
    let core: HeadlessHistoryStateEngine

    /// 正在从引擎同步镜像属性，抑制 `didSet` 循环写回。
    @ObservationIgnored
    var isSyncingFromEngine = false

    /// 最新成功的引用快照，读取失败时仍保留。
    var snapshot: ReferenceSnapshot? = nil

    /// 与引用快照一起使用的 HEAD 状态。
    var branch: BranchStatus? = nil

    /// 提供引用快照与 HEAD 的历史状态；为 nil 时用自己读到的。Reflog 的详情不读引用，取窗口历史的快照。
    @ObservationIgnored
    weak var referenceSource: RepositoryHistoryState? = nil

    /// 分支相对上游的结构化计数。
    var divergence: [String: ReferenceDivergence] = [:]

    /// 设了父分支的本地分支相对父分支的计数，以完整引用名为键；读完引用后接着读，读取失败时为空。
    var parentDivergence: [String: ReferenceDivergence] = [:]

    /// 本地分支的最后更新时间、跟踪错误与是否为基准分支，以完整引用名为键；每次读完引用都会写入，随后通知窗口。
    var conditions: [String: BranchCondition] = [:] {
        didSet { onReferencesLoaded?() }
    }

    /// 侧边栏可同时选择多个分支，空集合表示全部历史。
    var selectedReferences = Set<String>() {
        didSet {
            guard !isSyncingFromEngine, selectedReferences != oldValue else {
                return
            }

            let outcome = core.selectReferences(selectedReferences)
            applySelectReferencesOutcome(outcome, reloads: true)
        }
    }

    /// 已加载的有界分页结果。
    var commits: [HistoryCommit] = []

    /// 表格的行：提交与日期分组的标题，随分页与分组方式重排。
    var rows: [HistoryRow] = []

    /// 当前列表使用的日期分组方式。
    var grouping = HistoryGrouping.ungrouped

    /// 当前列表使用的查询；视图设置或搜索条件改变读出的提交时重读。
    var query = HistoryQuery()

    /// 当前查询下的提交数，最多数到计数上限；读到之前为 nil。
    var commitCount: Int? = nil

    /// 搜索条件，按界面中的顺序；工具栏搜索框对应第一个文字条件。
    var searchConditions: [HistorySearchCondition] = []

    /// 工具栏搜索框的范围菜单所选的条件种类。
    var searchScope = HistorySearchCondition.Kind.message

    /// 当前变更文件搜索的范围；为 nil 时工具栏搜索历史提交。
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

    /// 回到历史时要在列表里选中的提交，找到或放弃后清空。
    var lookup: String? = nil

    /// 列表要滚动到的提交，表格滚动后清空。
    var scrollTarget: String? = nil {
        didSet {
            if !isSyncingFromEngine, scrollTarget == nil {
                core.clearScrollTarget()
            }
        }
    }

    /// 回到的提交在当前历史里找不到时的短哈希；没有查找失败时为 nil。
    var lookupNotFoundShortID: String? = nil {
        didSet {
            if !isSyncingFromEngine, lookupNotFoundShortID == nil {
                core.clearLookupNotFound()
            }
        }
    }

    /// 回到提交之前核对它在全部历史里的位置的读取。
    @ObservationIgnored
    var lookupCheckTask: Task<Void, Never>? = nil

    /// 刚打开的仓库还没读到引用时要核对的提交与放行后的步骤，读到引用后接着核对。
    @ObservationIgnored
    var pendingLookupCheck: (id: String, proceed: () -> Void)? = nil

    /// 等待用户同意慢查找后的回调表，以核对请求序号为键。
    @ObservationIgnored
    var pendingLookupCallbacks: [UInt64: () -> Void] = [:]

    /// 视图设置与运行配置的持久化端口，测试可注入内存实现或临时偏好域。
    @ObservationIgnored
    var persistence: any PersistencePort = UserDefaultsPersistence() {
        didSet {
            core.setPersistence(persistence)
        }
    }

    /// 引用、历史分页与提交数的读取记进的 Activity 列表，由会话设成它自己的列表。
    @ObservationIgnored
    var activities = RepositoryActivities()

    /// 作者与文件补全的数据，同一 HEAD 只读取一次。
    var suggestions: HistorySearchSuggestions

    /// 计数任务，查询变化时取消。
    @ObservationIgnored
    var countTask: Task<Void, Never>? = nil

    /// 搜索条件变化后的延迟重读，输入期间合并为一次。
    @ObservationIgnored
    var searchTask: Task<Void, Never>? = nil

    /// 每个提交独立的图模型，与分页保持相同次序。
    var graphRows: [String: CommitGraphRow] = [:]

    /// 当前本地分支独有的已加载提交。
    var unpushed = Set<String>()

    /// 当前上游独有的已加载提交。
    var unpulled = Set<String>()

    /// 还有下一页时滚动到底自动读取。
    var hasMore = false

    /// 列表加载状态。
    var isLoading = false

    /// 进行中的读取是刷新引起的列表重读；它在后台进行，列表下方不显示读取进度。
    var isRefreshingCommits = false

    /// 首屏加载行的显示阶段。
    var loadingRowPhase = HistoryLoadingRowPhase.hidden

    /// 首屏加载行的计时任务。
    @ObservationIgnored
    var loadingRowTask: Task<Void, Never>? = nil

    /// 首屏加载行计时用的等待；测试换成由测试放行的等待。
    @ObservationIgnored
    var loadingRowSleep: @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }

    /// 换范围后新范围读完时列表要滚到的位置，滚过后清空。
    @ObservationIgnored
    var pendingScroll: Double? = nil {
        didSet {
            if !isSyncingFromEngine, pendingScroll == nil {
                core.clearPendingScroll()
            }
        }
    }

    /// 已选提交的完整哈希集合，按列表顺序复制。
    var selectedIDs = Set<String>() {
        didSet {
            guard !isSyncingFromEngine, selectedIDs != oldValue else {
                return
            }

            core.setSelectedIDs(selectedIDs)
            loadChanges()
        }
    }

    /// 提交详情的文件树分段；切换提交时保持，与菜单路由共用。
    var showsTree = false {
        didSet {
            if !isSyncingFromEngine {
                core.setShowsTree(showsTree)
            }
        }
    }

    /// 双击进入左文件列表、右补丁的整页提交详情；打开时选中第一个文件。
    var showsCommitPage = false {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            let selected = core.setShowsCommitPage(showsCommitPage)

            if showsCommitPage, !oldValue, let selected {
                withEngineSync {
                    selectedPath = selected
                }

                loadDiff(selected)
            }
        }
    }

    /// 整页详情回到的提交：不在已加载分页里时，整页详情仍按它显示。
    var revealedCommit: HistoryCommit? = nil

    /// 当前提交变更的文件列表。
    var changes: [CommitFileChange] = [] {
        didSet {
            if !isSyncingFromEngine {
                core.setChanges(changes)
            }
        }
    }

    /// 变更集读取状态。
    var isLoadingChanges = false

    /// 变更集已经读出的提交；刷新时同一提交只在后台重读，不清空已显示的内容。
    var loadedChangesID: String? = nil

    /// 变更集失败不能显示成没有变更。
    var changesFailure: CoreFailure? = nil

    /// 展开的文件共享一个滚动区域。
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

    /// 变更文件行的选区；换提交时清空，展开与 Expand All 不改它。
    var fileSelection = ChangesetFileSelection()

    /// 单文件已加载的补丁，切换提交时失效。
    var diffs: [String: CommitDiff] = [:]

    /// 单文件失败独立显示，不覆盖其它文件的补丁。
    var diffFailures: [String: CoreFailure] = [:]

    /// 当前正在读取补丁的文件。
    var loadingPaths = Set<String>()

    /// 历史读取失败的可复制诊断。
    var failure: CoreFailure? = nil

    /// 窗口错误入口用于引用刷新失败。
    @ObservationIgnored
    var onFailure: ((Error) -> Void)? = nil

    /// 恢复的引用在新快照中已不存在时通知会话回退视图。
    @ObservationIgnored
    var onRestoreFailure: (() -> Void)? = nil

    /// 回到的提交排在询问的阈值之后时交给窗口询问。
    @ObservationIgnored
    var onSlowLookup: ((ConfirmationRequest) -> Void)? = nil

    /// 当前窗口的执行器，测试可以注入隔离环境。
    @ObservationIgnored
    var runner: GitRunner? = nil

    /// 引用读取任务，轮询期间合并重复请求。
    @ObservationIgnored
    var referenceTask: Task<Void, Never>? = nil

    /// 分页与回到历史时核对提交位置的读取。
    @ObservationIgnored
    var pageTask: Task<Void, Never>? = nil

    /// 选中提交变化时取消旧变更集。
    @ObservationIgnored
    var changeTask: Task<Void, Never>? = nil

    /// 各文件独立取消，不重复加载同一路径。
    @ObservationIgnored
    var diffTasks: [String: Task<Void, Never>] = [:]

    /// 各文件在途任务对应的调度令牌与读取意图，避免重复放行或已取消旧任务误删新任务。
    @ObservationIgnored
    var activeDiffTasks: [String: ActiveDiffTask] = [:]

    /// 变更集单文件补丁的视口优先有界并发调度器（内聚待排请求载荷与合并策略）。
    @ObservationIgnored
    let diffScheduler = ChangesetDiffScheduler<PendingDiffRequest>(
        merge: { existing, incoming in
            PendingDiffRequest(
                showLarge: existing.showLarge || incoming.showLarge,
                refreshing: existing.refreshing && incoming.refreshing
            )
        }
    )

    /// 引用快照与分支状态读完后调用，窗口据此检查自动归档。
    @ObservationIgnored
    var onReferencesLoaded: (() -> Void)? = nil

    /// 引用快照替换或清空时调用，会话据此向无头仓库引擎同步可用性摘要。
    @ObservationIgnored
    var onSnapshotChanged: ((ReferenceSnapshot?) -> Void)? = nil

    /// 打开 Compare Branches 时所选分支与基准分支的比较。
    var baseComparison: HistoryBaseComparison? = nil

    /// 所选分支与父分支的比较。
    var parentComparison: HistoryBaseComparison? = nil

    /// 用户在 Compare to 里选的基准分支；换了所选分支后清空。
    var comparisonBase: String? = nil

    /// 分叉点及其之下属于基准分支的提交，置灰显示。
    var parentCommits = Set<String>()

    /// 读取分叉点与比较的任务。
    @ObservationIgnored
    var comparisonTask: Task<Void, Never>? = nil

    /// 侧边栏之外的入口选中引用的次数。
    var revealRequests = 0

    /// 整页详情选中的文件。
    var selectedPath: String? = nil {
        didSet {
            guard !isSyncingFromEngine, selectedPath != oldValue else {
                return
            }

            core.setSelectedPath(selectedPath)

            if let selectedPath {
                loadDiff(selectedPath)
            }
        }
    }

    /// 单个引用入口与多选状态共用同一选择，HEAD 表示分离或未出生分支。
    var selectedReference: String? {
        get { selectedReferences.count == 1 ? selectedReferences.first : nil }
        set { selectedReferences = newValue.map { [$0] } ?? [] }
    }

    /// 当前单选提交，多选时详情显示空状态；回到的提交不在已加载的分页里时使用它的记录。
    var selectedCommit: HistoryCommit? {
        guard selectedIDs.count == 1 else {
            return nil
        }

        return commits.first { selectedIDs.contains($0.id) }
            ?? revealedCommit.flatMap { selectedIDs.contains($0.id) ? $0 : nil }
    }

    /// 只展示真实分支，远端 HEAD 用于默认分支标记。
    var branches: [RepositoryReference] {
        snapshot?.references.filter { $0.isLocal || ($0.isRemote && $0.symbolicTarget == nil) } ?? []
    }

    /// 正在运行的读取任务，退出前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [
            referenceTask,
            pageTask,
            lookupCheckTask,
            changeTask,
            countTask,
            searchTask,
            comparisonTask,
        ]
        .compactMap { $0 } + Array(diffTasks.values)
    }

    /// 创建历史状态桥接；会话场景注入句柄共享的无头历史状态机。
    init(
        core: HeadlessHistoryStateEngine = HeadlessHistoryStateEngine(),
        suggestions: HistorySearchSuggestions = HistorySearchSuggestions()
    ) {
        self.core = core
        self.suggestions = suggestions
        core.setPersistence(persistence)

        diffScheduler.onLaunch = { [weak self] path, request, token in
            self?.startScheduledDiff(path: path, request: request, token: token) ?? false
        }
    }

    /// 在抑制 `didSet` 回写的上下文中同步引擎状态。
    func withEngineSync(_ action: () -> Void) {
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }
        action()
    }
}
