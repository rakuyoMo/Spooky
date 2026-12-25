import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - BranchesReviewFilter

/// 分支整理列表的筛选项，原始值存进偏好。
enum BranchesReviewFilter: Int, CaseIterable {
    /// 不筛选。
    case all = 0

    /// 陈旧的分支。
    case stale = 1

    /// 不陈旧的分支。
    case active = 2

    /// 上游已不存在的分支。
    case trackingError = 3

    /// 能干净并入基准的分支。
    case mergeable = 5

    /// 并入基准会冲突的分支。
    case mergeConflicts = 6

    /// 有打开着的 Pull Request 或 Merge Request 的分支。
    case withPullRequest = 7

    /// 没有打开着的 Pull Request 或 Merge Request 的分支。
    case withoutPullRequest = 8

    /// 筛选菜单里的分组，按菜单顺序；组与组之间是分隔线。
    static let menuGroups: [[Self]] = [
        [.all],
        [.active, .stale],
        [.mergeable, .mergeConflicts],
        [.withPullRequest, .withoutPullRequest],
        [.trackingError],
    ]

    /// 按请求状态筛选的两项：标题随选中远端的服务叫 Pull Request 或 Merge Request。
    var isPullRequestFilter: Bool {
        self == .withPullRequest || self == .withoutPullRequest
    }

    /// 转换为无头核心筛选项枚举。
    var headless: HeadlessBranchesReviewFilter {
        switch self {
        case .all: .all
        case .stale: .stale
        case .active: .active
        case .trackingError: .trackingError
        case .mergeable: .mergeable
        case .mergeConflicts: .mergeConflicts
        case .withPullRequest: .withPullRequest
        case .withoutPullRequest: .withoutPullRequest
        }
    }
}

// MARK: - BranchesReviewSort

/// 分支整理列表的排序属性，原始值存进偏好。
enum BranchesReviewSort: Int, CaseIterable {
    /// 按分支名。
    case name = 0

    /// 按最后更新时间。
    case date = 1

    /// 转换为无头核心排序属性枚举。
    var headless: HeadlessBranchesReviewSort {
        switch self {
        case .name: .name
        case .date: .date
        }
    }
}

// MARK: - BranchesReviewOrder

/// 列表的筛选项与排序，来自表头的两个菜单。
struct BranchesReviewOrder: Equatable {
    /// 筛选项。
    var filter = BranchesReviewFilter.all

    /// 排序属性。
    var sort = BranchesReviewSort.name

    /// 是否升序。
    var ascending = true
}

// MARK: - BranchesReviewItem

/// 列表的一行：一个本地或 `origin` 远端分支、它与基准的比较和整理状态。
struct BranchesReviewItem: Identifiable, Equatable {
    /// 分支引用。
    let reference: RepositoryReference

    /// 与基准的比较；还在计算时为 nil。
    let comparison: BranchComparison?

    /// 跟踪错误与最后更新时间所在的整理状态。
    let condition: BranchCondition?

    /// 分支在托管服务上最近的请求；没有或不知道时为 nil。
    var pullRequest: PullRequest? = nil

    /// 分支的完整引用名。
    var id: String { reference.id }
}

// MARK: - BranchesReviewState

/// 分支整理视图的状态：薄 `@Observable` 桥接至无头 ``HeadlessBranchesReviewStateEngine``。
@MainActor
@Observable
final class BranchesReviewState {
    /// 筛选项的偏好键。
    static let filterKey = "branchesReviewFilter"

    /// 排序属性的偏好键。
    static let sortKey = "branchesReviewSortAttribute"

    /// 升序的偏好键。
    static let ascendingKey = "branchesReviewSortAscending"

    /// 服务器仓库批量比较前的去抖时长（毫秒）。
    private static let remoteCompareDebounceMilliseconds: UInt64 = 300

    /// 底层无头分支整理状态机。
    @ObservationIgnored
    let core: HeadlessBranchesReviewStateEngine

    /// 单选时详情里的提交与改动，与底层 `core.comparison` 共享同一状态机。
    let comparison: RevisionComparisonState

    /// 用户显式选择的基准分支；为 nil 时按默认规则回退。
    private(set) var selectedBase: String? = nil

    /// 实际使用的基准分支（镜像 `core.resolvedBase`）。
    private(set) var base: RepositoryReference? = nil

    /// 列表的多选；不再是恰好一个分支时，工具栏搜索自动回到分支名范围。
    var selectedIDs = Set<String>() {
        didSet {
            guard !isSyncingFromEngine, selectedIDs != oldValue else {
                return
            }

            applySelectedIDsChange()
        }
    }

    /// 工具栏搜索的范围是否为分支名；为 false 时按详情比较的提交或变更集范围搜索。
    private(set) var searchesBranchNames = true

    /// 按分支名过滤列表的搜索文本，换到提交或变更集范围后仍然生效。
    private(set) var branchSearchText = ""

    /// 以分支的完整引用名为键的比较结果。
    private(set) var comparisons: [String: BranchComparison] = [:]

    /// 比较进行中。
    private(set) var isComparing = false

    /// 比较失败的原因；成功后清空。
    private(set) var failure: CoreFailure? = nil

    /// 最近一次归档的分支；侧边栏据此说明归档了几个分支并提供撤销，关闭说明后清空。
    var archivedBranches: [String]? = nil {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setArchivedBranches(archivedBranches)
            syncScalarMirrorsFromEngine()
        }
    }

    /// 打开批量归档对话框：参数是否为自动归档的确认，以及建议归档的分支；由窗口呈现 sheet。
    var onArchiveRequest: ((Bool, [RepositoryReference]) -> Void)? = nil

    /// 引擎状态修订号，供依赖 `core.listItems(...)` 的视图建立 `@Observable` 追踪。
    private(set) var stateRevision: UInt64 = 0

    /// 正在从引擎同步镜像属性，抑制 `didSet` 递归回写。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 最近一次写入引擎的引用快照，供紧凑下标查询零拷贝回拼列表展示行。
    @ObservationIgnored
    private var cachedSnapshot: ReferenceSnapshot? = nil

    /// 最近一次比较与详情读取使用的执行器。
    @ObservationIgnored
    private var runner: GitRunner? = nil

    /// 正在进行的批量比较任务。
    @ObservationIgnored
    private var compareTask: Task<Void, Never>? = nil

    /// 当前批量比较任务对应的票据代次。
    @ObservationIgnored
    private var activeCompareGeneration: UInt64? = nil

    /// 正在进行的单选详情分叉点读取任务。
    @ObservationIgnored
    private var detailTask: Task<Void, Never>? = nil

    /// 当前单选详情任务对应的票据代次。
    @ObservationIgnored
    private var activeDetailGeneration: UInt64? = nil

    /// 工具栏搜索框当前是否可用。
    var isSearchEnabled: Bool {
        _ = searchesBranchNames
        _ = selectedIDs
        _ = comparison.base
        _ = comparison.target
        return core.isSearchEnabled
    }

    /// 当前工具栏搜索框应展示的文本。
    var activeSearchText: String {
        _ = searchesBranchNames
        _ = branchSearchText
        _ = comparison.fileSearchKind
        _ = comparison.fileSearchText
        _ = comparison.searchConditions
        return core.activeSearchText
    }

    /// 当前工具栏生效的搜索范围。
    var activeSearchScope: HeadlessBranchesReviewSearchScope {
        _ = searchesBranchNames
        _ = comparison.fileSearchKind
        _ = comparison.searchScope
        _ = comparison.searchConditions
        return core.activeSearchScope
    }

    /// 正在运行的异步任务，退出仓库前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [compareTask, detailTask].compactMap { $0 }
    }

    /// 创建分支整理状态桥接；会话场景注入句柄共享的无头分支整理状态机。
    init(core: HeadlessBranchesReviewStateEngine = HeadlessBranchesReviewStateEngine()) {
        self.core = core
        comparison = RevisionComparisonState(core: core.comparison)
        syncScalarMirrorsFromEngine()
    }
}

// MARK: - Pure Branch Helpers

extension BranchesReviewState {
    /// 提取可供分支整理对照的本地分支。
    static func localBranches(in snapshot: ReferenceSnapshot?) -> [RepositoryReference] {
        HeadlessBranchesReviewStateEngine.localBranches(
            in: snapshot.map(HeadlessBranchesReviewSnapshotInput.init(snapshot:))
        )
    }

    /// 提取可供分支整理对照的 `origin` 远端分支，不含符号引用（如 `origin/HEAD`）。
    static func originRemoteBranches(in snapshot: ReferenceSnapshot?) -> [RepositoryReference] {
        HeadlessBranchesReviewStateEngine.originRemoteBranches(
            in: snapshot.map(HeadlessBranchesReviewSnapshotInput.init(snapshot:))
        )
    }

    /// 分支在远端上的名字：远端分支去掉远端前缀，本地分支若有上游则取上游去掉远端名的部分，否则用本地分支名。
    static func remoteBranchName(
        of reference: RepositoryReference,
        in snapshot: ReferenceSnapshot?
    ) -> String {
        HeadlessBranchesReviewStateEngine.remoteBranchName(
            for: reference,
            in: snapshot.map(HeadlessBranchesReviewSnapshotInput.init(snapshot:))
        )
    }
}

// MARK: - Snapshot, Selection & Listing

extension BranchesReviewState {
    /// 引用快照或基准变化后按两阶段协议重新比较；结果不变时不重算。
    ///
    /// - Parameters:
    ///   - snapshot: 最新的引用快照。
    ///   - head: 当前分支名。
    ///   - runner: 仓库的执行器。
    func update(snapshot: ReferenceSnapshot?, head: String?, runner: GitRunner?) {
        self.runner = runner
        cachedSnapshot = snapshot

        let input = snapshot.map(HeadlessBranchesReviewSnapshotInput.init(snapshot:))
        let plan = core.updateSnapshot(input, head: head, hasRunner: runner != nil)

        applyComparePlan(plan, runner: runner)
        syncScalarMirrorsFromEngine()
    }

    /// 列表的行变化后（进入、换基准、筛选或刷新），选中的行都不在列表里时改选第一行；还有选中的行在列表里时不动。
    ///
    /// - Parameter ids: 列表现在的行，按显示顺序。
    func selectFirstIfNeeded(in ids: [String]) {
        let previousSelection = selectedIDs
        let ticket = core.selectFirstIfNeeded(visibleIDs: ids, hasRunner: runner != nil)
        let nextSelection = Set(core.selectedIDs)

        if nextSelection != previousSelection {
            detailTask?.cancel()
            detailTask = nil
            activeDetailGeneration = nil
            comparison.close()
        }

        syncScalarMirrorsFromEngine()

        if let ticket, let runner {
            startDetailTask(ticket: ticket, runner: runner)
        }
    }

    /// 选择基准分支后立即清空旧比较、规划新比较并按新基准重算单选详情。
    func selectBase(_ id: String) {
        compareTask?.cancel()
        compareTask = nil
        activeCompareGeneration = nil

        detailTask?.cancel()
        detailTask = nil
        activeDetailGeneration = nil

        comparison.close()

        let outcome = core.selectBase(id: id, hasRunner: runner != nil)
        failure = nil
        comparisons = [:]

        applyComparePlan(outcome.comparePlan, runner: runner)
        syncScalarMirrorsFromEngine()

        if let detailTicket = outcome.detailTicket, let runner {
            startDetailTask(ticket: detailTicket, runner: runner)
        }
    }

    /// 写入前或关闭仓库时取消在途批量比较。
    func cancel() {
        compareTask?.cancel()
        compareTask = nil
        activeCompareGeneration = nil
        core.cancel()
        syncScalarMirrorsFromEngine()
    }

    /// 关闭仓库时取消全部任务并清空全部状态。
    func close() {
        compareTask?.cancel()
        compareTask = nil
        activeCompareGeneration = nil

        detailTask?.cancel()
        detailTask = nil
        activeDetailGeneration = nil

        runner = nil
        cachedSnapshot = nil
        failure = nil
        comparisons = [:]

        core.close()
        comparison.close()
        syncScalarMirrorsFromEngine()
    }

    /// 一次跨 FFI 批量完成筛选、子序列搜索与自然 / 时间排序，构造列表展示行。
    ///
    /// - Parameters:
    ///   - conditions: 分支的整理状态。
    ///   - order: 筛选项与排序。
    ///   - staleMonths: 陈旧阈值的月数。
    ///   - pullRequests: 源分支名到最近的请求；不知道时为 nil。
    ///   - now: 判断陈旧的时刻。
    func items(
        conditions: [String: BranchCondition],
        order: BranchesReviewOrder,
        staleMonths: Int,
        pullRequests: [String: PullRequest]? = nil,
        now: Date = Date()
    ) -> [BranchesReviewItem] {
        _ = stateRevision
        _ = base
        _ = comparisons
        _ = branchSearchText

        guard let snapshot = cachedSnapshot else {
            return []
        }

        let references = snapshot.references
        let indexed = core.listItemIndices(
            conditions: conditions,
            filter: order.filter.headless,
            sort: order.sort.headless,
            ascending: order.ascending,
            staleMonths: staleMonths,
            pullRequests: pullRequests,
            now: now
        )

        var result: [BranchesReviewItem] = []
        result.reserveCapacity(indexed.count)

        for entry in indexed where references.indices.contains(entry.refIndex) {
            let reference = references[entry.refIndex]
            let pullRequest: PullRequest? =
                if let pullRequests {
                    pullRequests[entry.remoteBranchName ?? reference.name]
                } else {
                    nil
                }

            result.append(
                BranchesReviewItem(
                    reference: reference,
                    comparison: comparisons[reference.id],
                    condition: conditions[reference.id],
                    pullRequest: pullRequest
                )
            )
        }

        return result
    }

    /// 基于当前引擎内部快照筛选建议归档的本地分支列表。
    func archiveCandidates(
        automatic: Bool,
        conditions: [String: BranchCondition],
        staleMonths: Int,
        pullRequests: [String: PullRequest]? = nil,
        now: Date = Date()
    ) -> [RepositoryReference] {
        core.archiveCandidates(
            automatic: automatic,
            conditions: Array(conditions.values),
            staleMonths: staleMonths,
            pullRequests: pullRequests,
            now: now
        )
    }

    /// 基于调用方提供的最新引用快照筛选建议归档的本地分支列表（不改动状态机内部快照）。
    func archiveCandidates(
        in snapshot: ReferenceSnapshot?,
        automatic: Bool,
        conditions: [String: BranchCondition],
        staleMonths: Int,
        pullRequests: [String: PullRequest]? = nil,
        now: Date = Date()
    ) -> [RepositoryReference] {
        HeadlessBranchesReviewStateEngine.archiveCandidates(
            in: snapshot.map(HeadlessBranchesReviewSnapshotInput.init(snapshot:)),
            automatic: automatic,
            conditions: Array(conditions.values),
            staleMonths: staleMonths,
            pullRequests: pullRequests,
            now: now
        )
    }
}

// MARK: - Search Coordination

extension BranchesReviewState {
    /// 切换工具栏搜索范围，并同步刷新 `comparison` 的 `@Observable` 镜像状态。
    @discardableResult
    func selectSearchScope(
        _ scope: HeadlessBranchesReviewSearchScope
    ) -> HeadlessBranchesReviewSearchOutcome {
        let outcome = core.selectSearchScope(scope)
        syncScalarMirrorsFromEngine()

        guard outcome.accepted else {
            return outcome
        }

        switch outcome.scope {
        case .branchName:
            break

        case .commit(let kind):
            comparison.syncFileSearchFromEngine()
            comparison.setSearchScope(kind)

            if comparison.primarySearchText != outcome.activeText {
                comparison.setSearchText(outcome.activeText)
            }

        case .changeset:
            comparison.syncSearchAndDisplayFromEngine()
        }

        return outcome
    }

    /// 更新当前生效搜索范围的输入文本，并同步详情标签页与提交防抖查询。
    @discardableResult
    func updateSearchText(_ text: String) -> HeadlessBranchesReviewSearchOutcome {
        let outcome = core.updateSearchText(text)
        syncScalarMirrorsFromEngine()

        switch outcome.scope {
        case .branchName:
            break

        case .changeset:
            comparison.syncSearchAndDisplayFromEngine()

        case .commit:
            comparison.syncSearchAndDisplayFromEngine()
            comparison.setSearchText(text)
        }

        return outcome
    }

    /// 按目标标签页在空搜索状态下同步默认搜索范围，并刷新 `comparison` 镜像。
    func syncDefaultScopeForTab(showsChangeset: Bool) {
        core.syncDefaultScopeForTab(showsChangeset: showsChangeset)
        syncScalarMirrorsFromEngine()
        comparison.syncSearchAndDisplayFromEngine()
    }

    /// 工具栏搜索回到默认：分支名范围、文本为空，并清空右侧详情比较的全部搜索条件。
    func clearSearch() {
        core.clearSearch()
        syncScalarMirrorsFromEngine()
        comparison.clearAllSearch()
    }
}

// MARK: - Private

extension BranchesReviewState {
    /// 批量将无头比较映射转换为应用领域值字典。
    private static func convertComparisons(
        _ source: [String: HeadlessBranchComparison]
    ) -> [String: BranchComparison] {
        source.mapValues(branchComparison(from:))
    }

    /// 将无头单条分支比较模型转换为应用领域值。
    private static func branchComparison(from item: HeadlessBranchComparison) -> BranchComparison {
        let merge: MergePreview =
            switch item.merge {
            case .unchanged: .unchanged
            case .clean: .clean
            case .conflicts(let paths): .conflicts(paths)
            case .unavailable(let message): .unavailable(message)
            }

        return BranchComparison(divergence: item.divergence, merge: merge)
    }

    /// 在抑制 `didSet` 递归回写的上下文中同步引擎镜像属性。
    private func withEngineSync(_ action: () -> Void) {
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }
        action()
    }

    /// 从底层引擎一次性拉取标量只读快照并刷新全部 `@Observable` 镜像字段。
    private func syncScalarMirrorsFromEngine() {
        let snapshot = core.snapshot

        withEngineSync {
            stateRevision = snapshot.revision
            selectedBase = snapshot.selectedBase
            base = snapshot.resolvedBase
            selectedIDs = Set(snapshot.selectedIDs)
            isComparing = snapshot.isComparing
            searchesBranchNames = snapshot.searchesBranchNames
            branchSearchText = snapshot.branchSearchText
            archivedBranches = snapshot.archivedBranches
        }
    }

    /// 处理列表选区变化：先关闭上一个分支的详情比较，再委托引擎决定是否启动分叉点读取。
    private func applySelectedIDsChange() {
        detailTask?.cancel()
        detailTask = nil
        activeDetailGeneration = nil
        comparison.close()

        let ticket = core.setSelectedIDs(Array(selectedIDs), hasRunner: runner != nil)
        syncScalarMirrorsFromEngine()

        if let ticket, let runner {
            startDetailTask(ticket: ticket, runner: runner)
        }
    }

    /// 按批量比较规划执行跳过、清空或启动后台比较任务。
    private func applyComparePlan(
        _ plan: HeadlessBranchesReviewComparePlan,
        runner: GitRunner?
    ) {
        switch plan {
        case .unchanged:
            break

        case .cleared:
            compareTask?.cancel()
            compareTask = nil
            activeCompareGeneration = nil
            comparisons = [:]

        case .run(let ticket):
            compareTask?.cancel()
            compareTask = nil

            guard let runner else {
                activeCompareGeneration = nil
                return
            }

            startCompareTask(ticket: ticket, runner: runner)
        }
    }

    /// 在后台按两阶段协议执行批量比较（服务器 300ms 去抖、本机 0ms）。
    private func startCompareTask(
        ticket: HeadlessBranchesReviewCompareTicket,
        runner: GitRunner
    ) {
        let debounce = runner.location.host != nil ? Self.remoteCompareDebounceMilliseconds : 0
        activeCompareGeneration = ticket.generation

        compareTask = Task { [weak self] in
            await self?.performCompare(ticket: ticket, runner: runner, debounce: debounce)
        }
    }

    /// 异步执行单轮批量比较，校验代次后写回比较缓存或失败原因。
    private func performCompare(
        ticket: HeadlessBranchesReviewCompareTicket,
        runner: GitRunner,
        debounce: UInt64
    ) async {
        defer {
            if activeCompareGeneration == ticket.generation {
                compareTask = nil
                activeCompareGeneration = nil
            }
        }

        do {
            let prepared = try await core.prepareCompare(
                runner: runner,
                ticket: ticket,
                debounceMilliseconds: debounce
            )

            guard !Task.isCancelled else {
                _ = core.failCompare(ticket: ticket, failure: nil, cancelled: true)
                syncScalarMirrorsFromEngine()
                return
            }

            if core.commitCompare(ticket: ticket, prepared: prepared) {
                failure = nil
                comparisons = Self.convertComparisons(core.comparisons)
                syncScalarMirrorsFromEngine()
            }
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let coreFailure = cancelled
                ? nil
                : CoreFailure(error: error, opening: false, location: runner.location)

            let applied = core.failCompare(
                ticket: ticket,
                failure: cancelled ? nil : error.localizedDescription,
                cancelled: cancelled
            )

            if applied {
                failure = coreFailure
            }

            syncScalarMirrorsFromEngine()
        }
    }

    /// 在后台按两阶段协议读取单选分支与基准的分叉点并打开右侧详情比较。
    private func startDetailTask(
        ticket: HeadlessBranchesReviewDetailTicket,
        runner: GitRunner
    ) {
        activeDetailGeneration = ticket.generation

        detailTask = Task { [weak self] in
            await self?.performDetail(ticket: ticket, runner: runner)
        }
    }

    /// 异步执行单选分叉点读取并在代次有效时打开右侧双版本比较。
    private func performDetail(
        ticket: HeadlessBranchesReviewDetailTicket,
        runner: GitRunner
    ) async {
        defer {
            if activeDetailGeneration == ticket.generation {
                detailTask = nil
                activeDetailGeneration = nil
            }
        }

        do {
            let forkPoint = try await core.prepareDetail(runner: runner, ticket: ticket)

            guard !Task.isCancelled else {
                _ = core.failDetail(ticket: ticket)
                return
            }

            if let openParams = core.commitDetail(ticket: ticket, forkPoint: forkPoint) {
                openComparison(openParams, runner: runner)
            }
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            if cancelled {
                _ = core.failDetail(ticket: ticket)
                return
            }

            // 分叉点读取失败时回退为与基准顶端直接比较，与既有容错行为保持一致
            if let openParams = core.commitDetail(ticket: ticket, forkPoint: nil) {
                openComparison(openParams, runner: runner)
            }
        }
    }

    /// 使用引擎结算的基准与目标参数打开右侧双版本比较视图。
    private func openComparison(
        _ params: HeadlessBranchesReviewOpenComparison,
        runner: GitRunner
    ) {
        comparison.open(
            base: RevisionComparisonState.Side(id: params.baseOID, title: params.baseTitle),
            target: RevisionComparisonState.Side(id: params.targetOID, title: params.targetTitle),
            runner: runner
        )
    }
}
