import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessMergePreview

/// 分支并入基准时的无头预览结果，对应 Rust ``FfiReferenceMergePreview``。
public enum HeadlessMergePreview: Sendable, Equatable {
    /// 分支已完全并入基准。
    case unchanged

    /// 可以快进或干净合并。
    case clean

    /// 存在冲突路径。
    case conflicts([String])

    /// 当前环境无法预览。
    case unavailable(String)

    /// 转换为 Rust FFI 预览枚举。
    package var ffiValue: FfiReferenceMergePreview {
        switch self {
        case .unchanged:
            .unchanged

        case .clean:
            .clean

        case .conflicts(let paths):
            .conflicts(paths: paths)

        case .unavailable(let message):
            .unavailable(message: message)
        }
    }

    /// 从 Rust FFI 预览枚举构造。
    package init(ffi preview: FfiReferenceMergePreview) {
        switch preview {
        case .unchanged:
            self = .unchanged

        case .clean:
            self = .clean

        case .conflicts(let paths):
            self = .conflicts(paths)

        case .unavailable(let message):
            self = .unavailable(message)
        }
    }
}

// MARK: - HeadlessBranchComparison

/// 分支相对基准的双向提交数与合并预览。
public struct HeadlessBranchComparison: Sendable, Equatable {
    /// 两侧各自独有的提交数。
    public let divergence: ReferenceDivergence

    /// 分支并入基准时的合并预览。
    public let merge: HeadlessMergePreview

    /// 转换为 Rust FFI 分支比较记录。
    package var ffiValue: FfiBranchComparison {
        FfiBranchComparison(
            divergence: EngineFFI.toFFI(divergence),
            merge: merge.ffiValue
        )
    }

    /// 创建分支比较结果。
    public init(divergence: ReferenceDivergence, merge: HeadlessMergePreview) {
        self.divergence = divergence
        self.merge = merge
    }

    /// 从 Rust FFI 分支比较记录构造。
    package init(ffi: FfiBranchComparison) {
        divergence = ReferenceDivergence(ahead: Int(ffi.divergence.ahead), behind: Int(ffi.divergence.behind))
        merge = HeadlessMergePreview(ffi: ffi.merge)
    }
}

// MARK: - HeadlessHistoryBaseComparison

/// 所选本地分支与基准或父分支的比较摘要。
public struct HeadlessHistoryBaseComparison: Sendable, Equatable {
    /// 所选的本地分支。
    public let branch: RepositoryReference

    /// 比较的基准分支。
    public let base: RepositoryReference

    /// 两者的分叉点提交哈希。
    public let forkPoint: String?

    /// 双向提交数与合并预览。
    public let comparison: HeadlessBranchComparison?

    /// 基准是否为所选分支在快照元数据中记录的父分支。
    public let isParent: Bool

    /// 分支没有自己的提交：顶端即为分叉点。
    public var hasNoNewCommits: Bool {
        forkPoint == branch.objectID
    }

    /// 并入时存在冲突的文件路径列表。
    public var conflicts: [String] {
        guard case .conflicts(let paths) = comparison?.merge else {
            return []
        }

        return paths
    }

    /// 基准存在新提交且可干净并入分支。
    public var integratesCleanly: Bool {
        guard let comparison, comparison.divergence.behind > 0 else {
            return false
        }

        switch comparison.merge {
        case .clean, .unchanged:
            return true

        case .conflicts, .unavailable:
            return false
        }
    }

    /// 从 Rust FFI 历史比较记录构造。
    package init(ffi: FfiHistoryBaseComparison) {
        branch = EngineFFI.fromFFI(ffi.branch)
        base = EngineFFI.fromFFI(ffi.base)
        forkPoint = ffi.forkPoint
        comparison = ffi.comparison.map(HeadlessBranchComparison.init(ffi:))
        isParent = ffi.isParent
    }
}

// MARK: - HeadlessHistoryReferenceRefreshTicket

/// 单次引用读取票据。
public struct HeadlessHistoryReferenceRefreshTicket: Sendable {
    /// 底层 Rust 引用读取票据。
    package let ffi: FfiHistoryReferenceRefreshTicket

    /// 发起读取时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 是否记入 Activity。
    public var records: Bool { ffi.records() }

    /// 包装 Rust FFI 票据。
    package init(ffi: FfiHistoryReferenceRefreshTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryPageTicket

/// 分页加载票据。
public struct HeadlessHistoryPageTicket: Sendable {
    /// 底层 Rust 分页票据。
    package let ffi: FfiHistoryPageTicket

    /// 所属引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 分页子代次。
    public var pageGeneration: UInt64 { ffi.pageGeneration() }

    /// 是否替换第 0 页。
    public var replacing: Bool { ffi.replacing() }

    /// 刷新时保留的已加载条数。
    public var keeping: Int { Int(ffi.keeping()) }

    /// 是否记入 Activity。
    public var records: Bool { ffi.records() }

    /// 包装 Rust FFI 分页票据。
    package init(ffi: FfiHistoryPageTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryCountTicket

/// 提交总数统计票据。
public struct HeadlessHistoryCountTicket: Sendable {
    /// 底层 Rust 计数票据。
    package let ffi: FfiHistoryCountTicket

    /// 所属引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 分页子代次。
    public var pageGeneration: UInt64 { ffi.pageGeneration() }

    /// 是否记入 Activity。
    public var records: Bool { ffi.records() }

    /// 包装 Rust FFI 计数票据。
    package init(ffi: FfiHistoryCountTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryComparisonTicket

/// 基准 / 父分支比较票据。
public struct HeadlessHistoryComparisonTicket: Sendable {
    /// 底层 Rust 比较票据。
    package let ffi: FfiHistoryComparisonTicket

    /// 包装 Rust FFI 比较票据。
    package init(ffi: FfiHistoryComparisonTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryChangesTicket

/// 提交变更集加载票据。
public struct HeadlessHistoryChangesTicket: Sendable {
    /// 底层 Rust 变更集票据。
    package let ffi: FfiHistoryChangesTicket

    // swiftformat:disable acronyms
    /// 目标提交完整哈希。
    public var commitID: String { ffi.commitId() }
    // swiftformat:enable acronyms

    /// 所属引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 变更集子代次。
    public var changeGeneration: UInt64 { ffi.changeGeneration() }

    /// 是否为后台刷新重读。
    public var refreshing: Bool { ffi.refreshing() }

    /// 包装 Rust FFI 变更集票据。
    package init(ffi: FfiHistoryChangesTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryDiffTicket

/// 单文件提交补丁加载票据。
public struct HeadlessHistoryDiffTicket: Sendable {
    /// 底层 Rust 补丁票据。
    package let ffi: FfiHistoryDiffTicket

    // swiftformat:disable acronyms
    /// 目标提交完整哈希。
    public var commitID: String { ffi.commitId() }
    // swiftformat:enable acronyms

    /// 所属引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 变更集子代次。
    public var changeGeneration: UInt64 { ffi.changeGeneration() }

    /// 补丁子代次。
    public var diffGeneration: UInt64 { ffi.diffGeneration() }

    /// 目标文件路径。
    public var path: String { ffi.path() }

    /// 是否为后台刷新重读。
    public var refreshing: Bool { ffi.refreshing() }

    /// 包装 Rust FFI 补丁票据。
    package init(ffi: FfiHistoryDiffTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryLookupCheckTicket

/// 位置核对票据。
public struct HeadlessHistoryLookupCheckTicket: Sendable {
    /// 底层 Rust 核对票据。
    package let ffi: FfiHistoryLookupCheckTicket

    /// 请求序号。
    public var request: UInt64 { ffi.request() }

    /// 目标提交完整哈希。
    public var id: String { ffi.id() }

    /// 包装 Rust FFI 核对票据。
    package init(ffi: FfiHistoryLookupCheckTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryApplyReferencesOutcome

/// 将引用快照应用到历史状态机后的变动摘要。
public struct HeadlessHistoryApplyReferencesOutcome: Sendable, Equatable {
    /// 是否被当前代次采纳。
    public let applied: Bool

    /// 引用快照或 `HEAD` 对象哈希是否实质变化。
    public let changed: Bool

    /// 是否应以后台刷新模式重读提交列表。
    public let shouldReloadCommits: Bool

    /// 触发重载时是否记入 Activity。
    public let reloadRecords: Bool

    /// 恢复的引用在首个快照里已不存在。
    public let restoreFailed: Bool

    /// 选中引用集合是否变化。
    public let selectedReferencesChanged: Bool

    /// 当前生效的选中引用集合。
    public let selectedReferences: Set<String>

    /// 等待首个快照到达后再核对的提交哈希。
    public let pendingLookupID: String?

    /// 各本地分支整理状态映射。
    public let conditions: [String: BranchCondition]
}

// MARK: - HeadlessHistoryReferenceReadResult

/// 完整引用读取返回的结果。
public struct HeadlessHistoryReferenceReadResult: Sendable {
    /// 状态应用结果。
    public let outcome: HeadlessHistoryApplyReferencesOutcome

    /// 最新引用快照。
    public let snapshot: ReferenceSnapshot

    /// 各本地分支相对上游的双向计数。
    public let divergence: [String: ReferenceDivergence]
}

// MARK: - HeadlessHistorySelectReferencesOutcome

/// 切换选中引用范围后的状态变更摘要。
public struct HeadlessHistorySelectReferencesOutcome: Sendable, Equatable {
    /// 选中引用是否变化。
    public let changed: Bool

    /// 更新后的选中引用集合。
    public let selectedReferences: Set<String>

    /// 提交选区是否因作用域切换发生变化。
    public let selectedIDsChanged: Bool

    /// 切换后生效的提交选区集合。
    public let selectedIDs: Set<String>

    /// 新范围上次记住的待恢复滚动偏移。
    public let pendingScroll: Double?
}

// MARK: - HeadlessHistoryContinueLookupAction

/// 推进查找流程的后续动作。
public enum HeadlessHistoryContinueLookupAction: Sendable {
    /// 无需进一步查找动作。
    case idle

    /// 已在已加载分页中找到提交。
    case found(id: String, commit: HistoryCommit?, shouldLoadChanges: Bool)

    /// 到达历史末尾仍未找到该提交。
    case notFound(shortID: String)

    /// 已确认续载，按 1000 条扩大加载下一页。
    case loadNextPage(ticket: HeadlessHistoryPageTicket)

    /// 尚未确认位置，需在当前列表范围内核对排位。
    case checkPosition(ticket: HeadlessHistoryLookupCheckTicket)
}

// MARK: - HeadlessHistoryReloadPrepareOutcome

/// 准备重载历史列表的同步结算结果。
public struct HeadlessHistoryReloadPrepareOutcome: Sendable {
    /// 是否立即清空了已有提交列表。
    public let clearedCommits: Bool

    /// 当前范围是否没有任何可达提交根。
    public let emptyRoots: Bool

    /// 提交选区是否在空根结算时被清空。
    public let selectionChanged: Bool

    /// 结算后的提交选区集合。
    public let selectedIDs: Set<String>

    /// 空根情况下更新的提交总数。
    public let commitCount: Int?

    /// 首屏分页票据。
    public let pageTicket: HeadlessHistoryPageTicket?

    /// 提交总数计数票据。
    public let countTicket: HeadlessHistoryCountTicket?

    /// 基准 / 父分支比较票据。
    public let comparisonTicket: HeadlessHistoryComparisonTicket?

    /// 空根结算后的查找后续动作。
    public let continueLookupAction: HeadlessHistoryContinueLookupAction
}

// MARK: - HeadlessHistoryPageOutcome

/// 单次历史提交分页读取结果。
public struct HeadlessHistoryPageOutcome: Sendable {
    /// 是否被当前代数采纳。
    public let applied: Bool

    /// 是否整体替换既有第 0 页。
    public let replacing: Bool

    /// 新增提交起始下标。
    public let sliceOffset: Int

    /// 本次新增或读取到的提交条数。
    public let sliceCount: Int

    /// 缓冲总提交条数。
    public let totalCount: Int

    /// 是否仍有下一页。
    public let hasMore: Bool

    /// 替换时提交选区是否变化。
    public let selectionChanged: Bool

    /// 替换后生效的提交选区。
    public let selectedIDs: Set<String>

    /// 替换后选区未变且仍单选有效提交，需在后台静默重读变更集。
    public let shouldReloadChanges: Bool

    /// 分页结束后的查找后续动作。
    public let continueLookupAction: HeadlessHistoryContinueLookupAction
}

// MARK: - HeadlessHistoryRefreshDiffTarget

/// 后台刷新变更集后需重读的单文件补丁目标。
public struct HeadlessHistoryRefreshDiffTarget: Sendable, Equatable {
    /// 文件路径。
    public let path: String

    /// 已放行大 Diff 时保持放行。
    public let showLarge: Bool
}

// MARK: - HeadlessHistoryChangesOutcome

/// 提交变更集加载与合并结果。
public struct HeadlessHistoryChangesOutcome: Sendable, Equatable {
    /// 是否被当前代数采纳。
    public let applied: Bool

    /// 是否为后台刷新重读。
    public let refreshing: Bool

    /// 变更集内容是否相对既有列表发生变化。
    public let changesModified: Bool

    /// 最新完整变更文件列表。
    public let changes: [CommitFileChange]

    /// 已展开路径集合是否发生变化。
    public let expandedPathsModified: Bool

    /// 结算后的已展开路径集合。
    public let expandedPaths: Set<String>

    /// 整页详情选中路径是否发生变化。
    public let selectedPathChanged: Bool

    /// 结算后的整页详情选中路径。
    public let selectedPath: String?

    /// 是否裁剪掉了多余的已读补丁。
    public let diffsPruned: Bool

    /// 是否裁剪掉了多余的补丁失败记录。
    public let diffFailuresPruned: Bool

    /// 首次加载满足自动展开阈值时需要加载补丁的路径列表。
    public let autoExpandPaths: [String]

    /// 后台刷新重读时需要静默复查的单文件补丁目标列表。
    public let refreshDiffTargets: [HeadlessHistoryRefreshDiffTarget]
}

// MARK: - HeadlessHistoryDiffOutcome

/// 单文件提交补丁读取结果。
public struct HeadlessHistoryDiffOutcome: Sendable, Equatable {
    /// 是否被当前代数采纳。
    public let applied: Bool

    /// 是否为后台刷新静默重读。
    public let refreshing: Bool

    /// 补丁内容是否与现有缓存不同。
    public let diffModified: Bool

    /// 最新补丁数据（`diffModified` 为真时提供）。
    public let diff: CommitDiff?

    /// 是否清除了该路径先前的失败状态。
    public let failureCleared: Bool

    /// 是否从 `loadingPaths` 移除了该路径。
    public let loadingRemoved: Bool
}

// MARK: - HeadlessHistoryLookupCheckAction

/// 调用 `confirmLookup` 后的同步决策动作。
public enum HeadlessHistoryLookupCheckAction: Sendable {
    /// 当前正处于放行步骤中，立即执行。
    case proceedImmediately

    /// 已在无过滤全部历史里，放行并执行。
    case releaseAndProceed(id: String)

    /// 尚未读到引用快照，已登记等待快照到达。
    case pendingSnapshot

    /// 需异步核对位置。
    case checkPosition(ticket: HeadlessHistoryLookupCheckTicket)
}

// MARK: - HeadlessHistoryLookupPositionOutcome

/// 异步核对提交位置结果。
public enum HeadlessHistoryLookupPositionOutcome: Sendable, Equatable {
    /// 已过期。
    case stale

    /// 不在历史里或读取失败，直接切到列表。
    case proceedDirectly

    /// 排在阈值内，放行并执行。
    case releaseAndProceed(id: String)

    /// 排在阈值之后，需弹窗询问用户。
    case askSlowLookup(request: UInt64, shortID: String)
}

// MARK: - HeadlessHistoryPageLookupOutcome

/// 列表内部定位核对位置结果。
public enum HeadlessHistoryPageLookupOutcome: Sendable {
    /// 已过期或取消。
    case stale

    /// 不在历史里。
    case notFound(shortID: String)

    /// 排在阈值内，已发放 1000 条续载票据。
    case loadNextPage(ticket: HeadlessHistoryPageTicket)

    /// 排在阈值之后，需询问用户是否继续加载。
    case askSlowLookup(id: String, shortID: String, generation: UInt64)
}

// MARK: - HeadlessHistoryLocateOutcome

/// 执行 `locate` / `revealCommit` 后的调度摘要。
public struct HeadlessHistoryLocateOutcome: Sendable {
    /// 从筛选引用切回全部历史时的切换结果。
    public let referencesOutcome: HeadlessHistorySelectReferencesOutcome?

    /// 是否需要重载历史提交。
    public let shouldReloadCommits: Bool

    /// 提交选区是否发生变化。
    public let selectedIDsChanged: Bool

    /// 是否需触发变更集读取。
    public let shouldLoadChanges: Bool

    /// 紧随其后的查找动作。
    public let continueLookupAction: HeadlessHistoryContinueLookupAction
}

// MARK: - HeadlessHistoryStateSnapshot

/// 历史无头状态机只读标量与轻量集合快照。
public struct HeadlessHistoryStateSnapshot: Sendable, Equatable {
    /// 引擎总代次。
    public let generation: Int

    /// 分页代次。
    public let pageGeneration: Int

    /// 单调递增修订号。
    public let revision: UInt64

    /// 已加载提交总条数。
    public let commitCountLoaded: Int

    /// 提交总数统计。
    public let totalCommitCount: Int?

    /// 是否仍有下一页。
    public let hasMore: Bool

    /// 是否正在加载分页或核对查找。
    public let isLoading: Bool

    /// 进行中的分页是否为后台刷新重载。
    public let isRefreshingCommits: Bool

    /// 是否正在读取变更集。
    public let isLoadingChanges: Bool

    /// 变更集已读出的提交哈希。
    public let loadedChangesID: String?

    /// 当前选中的引用集合。
    public let selectedReferences: Set<String>

    /// 当前选中的提交哈希集合。
    public let selectedIDs: Set<String>

    /// 整页详情选中的文件路径。
    public let selectedPath: String?

    /// 已展开的文件路径集合。
    public let expandedPaths: Set<String>

    /// 正在加载补丁的文件路径集合。
    public let loadingPaths: Set<String>

    /// 正在查找定位的提交哈希。
    public let lookup: String?

    /// 列表待滚动到的提交哈希。
    public let scrollTarget: String?

    /// 未找到的提交短哈希。
    public let lookupNotFoundShortID: String?

    /// 切换范围后待恢复的滚动偏移。
    public let pendingScroll: Double?

    /// 从侧边栏之外揭示选中引用的累计次数。
    public let revealRequests: Int

    /// 是否显示文件树分段。
    public let showsTree: Bool

    /// 是否处于整页提交详情。
    public let showsCommitPage: Bool

    /// 变更集内存过滤范围。
    public let fileSearchKind: HeadlessHistoryFileSearchKind?

    /// 变更集内存过滤文本。
    public let fileSearchText: String

    /// 手动选择的 Compare to 基准分支。
    public let comparisonBase: String?

    /// 整页详情回到的提交。
    public let revealedCommit: HistoryCommit?

    /// 当前单选的有效提交。
    public let selectedCommit: HistoryCommit?

    /// 当前已激活的查询规格。
    public let activeQuery: HistoryQuery
}

// MARK: - HeadlessPreparedHistoryReferenceRefresh

/// 在后台读取完成的引用刷新不透明句柄。
public struct HeadlessPreparedHistoryReferenceRefresh: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryReferenceRefresh

    /// 本次读取到的引用快照（供表现层记录 Activity 变更）。
    public var snapshot: ReferenceSnapshot? {
        try? ReferenceSnapshot(ffi: ffi.snapshot())
    }

    /// 本次读取到的上游双向计数映射。
    public var divergence: [String: ReferenceDivergence] {
        ffi.divergence().mapValues {
            ReferenceDivergence(ahead: Int($0.ahead), behind: Int($0.behind))
        }
    }

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryReferenceRefresh) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedHistoryParentDivergences

/// 在后台读取完成的父分支双向计数不透明句柄。
public struct HeadlessPreparedHistoryParentDivergences: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryParentDivergences

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryParentDivergences) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedHistoryPage

/// 在后台读取完成的历史分页不透明句柄。
public struct HeadlessPreparedHistoryPage: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryPage

    /// 本次读取到的提交条数。
    public var sliceCount: Int {
        Int(ffi.sliceCount())
    }

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryPage) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedHistoryCount

/// 在后台统计完成的提交总数不透明句柄。
public struct HeadlessPreparedHistoryCount: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryCount

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryCount) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedHistoryChanges

/// 在后台读取完成的提交变更集不透明句柄。
public struct HeadlessPreparedHistoryChanges: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryChanges

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryChanges) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedHistoryDiff

/// 在后台读取完成的单文件补丁不透明句柄。
public struct HeadlessPreparedHistoryDiff: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryDiff

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryDiff) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessHistoryDiffFailOutcome

/// 单文件补丁失败处理结果。
public struct HeadlessHistoryDiffFailOutcome: Sendable, Equatable {
    /// 失败是否仍归属当前代次与选区。
    public let applied: Bool

    /// 是否应向界面报告错误。
    public let shouldReport: Bool

    /// 是否从 `loadingPaths` 移除了该路径。
    public let loadingRemoved: Bool
}

// MARK: - HeadlessPreparedHistoryComparison

/// 在后台读取完成的分支比较不透明句柄。
public struct HeadlessPreparedHistoryComparison: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryComparison

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryComparison) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedHistoryLookupPosition

/// 在后台查询完成的提交排位与可达性不透明句柄。
public struct HeadlessPreparedHistoryLookupPosition: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedHistoryLookupPosition

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedHistoryLookupPosition) {
        self.ffi = ffi
    }
}
