import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessBranchesReviewFilter

/// 分支整理列表表头筛选项，对应 Rust ``FfiBranchesReviewFilter``。
public enum HeadlessBranchesReviewFilter: Sendable, Equatable, Hashable, CaseIterable {
    /// 不筛选。
    case all

    /// 非陈旧（活跃）分支。
    case active

    /// 陈旧分支。
    case stale

    /// 可干净合并或快进至基准的分支。
    case mergeable

    /// 并入基准存在冲突的分支。
    case mergeConflicts

    /// 存在打开状态 PR / MR 的分支。
    case withPullRequest

    /// 不存在打开状态 PR / MR 的分支。
    case withoutPullRequest

    /// 上游已消失的本地分支。
    case trackingError

    /// 转换为 Rust FFI 筛选枚举。
    package var ffiValue: FfiBranchesReviewFilter {
        switch self {
        case .all: .all
        case .active: .active
        case .stale: .stale
        case .mergeable: .mergeable
        case .mergeConflicts: .mergeConflicts
        case .withPullRequest: .withPullRequest
        case .withoutPullRequest: .withoutPullRequest
        case .trackingError: .trackingError
        }
    }
}

// MARK: - HeadlessBranchesReviewSort

/// 分支整理列表排序字段，对应 Rust ``FfiBranchesReviewSort``。
public enum HeadlessBranchesReviewSort: Sendable, Equatable, Hashable, CaseIterable {
    /// 按分支名自然序排列。
    case name

    /// 按最后更新时间排列。
    case date

    /// 转换为 Rust FFI 排序枚举。
    package var ffiValue: FfiBranchesReviewSort {
        switch self {
        case .name: .name
        case .date: .date
        }
    }
}

// MARK: - HeadlessBranchesReviewDetailTab

/// 分支整理单选详情标签页，对应 Rust ``FfiBranchesReviewDetailTab``。
public enum HeadlessBranchesReviewDetailTab: Sendable, Equatable, Hashable {
    /// 提交列表页。
    case commits

    /// 变更集页。
    case changeset

    /// 从 Rust FFI 标签页枚举构造。
    package init(ffi: FfiBranchesReviewDetailTab) {
        switch ffi {
        case .commits: self = .commits
        case .changeset: self = .changeset
        }
    }
}

// MARK: - HeadlessBranchesReviewSearchScope

/// 分支整理工具栏搜索范围，对应 Rust ``FfiBranchesReviewSearchScope``。
public enum HeadlessBranchesReviewSearchScope: Sendable, Equatable, Hashable {
    /// 按分支名子序列过滤左侧列表。
    case branchName

    /// 按提交条件过滤右侧详情提交列表。
    case commit(HistorySearchCondition.Kind)

    /// 按文件名或路径过滤右侧详情变更集。
    case changeset(HeadlessHistoryFileSearchKind)

    /// 转换为 Rust FFI 搜索范围枚举。
    package var ffiValue: FfiBranchesReviewSearchScope {
        switch self {
        case .branchName:
            .branchName

        case .commit(let kind):
            .commit(kind: kind.ffiSearchKind)

        case .changeset(let kind):
            .changeset(kind: kind.ffiValue)
        }
    }

    /// 从 Rust FFI 搜索范围枚举构造。
    package init(ffi: FfiBranchesReviewSearchScope) {
        switch ffi {
        case .branchName:
            self = .branchName

        case .commit(let kind):
            self = .commit(HistorySearchCondition.Kind(ffi: kind))

        case .changeset(let kind):
            self = .changeset(HeadlessHistoryFileSearchKind(ffi: kind))
        }
    }
}

// MARK: - HeadlessBranchesReviewSnapshotInput

/// 分支整理状态机消费的引用快照精简输入。
public struct HeadlessBranchesReviewSnapshotInput: Sendable, Equatable {
    /// 仓库全部引用。
    public let references: [RepositoryReference]

    /// 已配置的远端名称列表。
    public let remotes: [String]

    /// 各本地分支的元数据映射。
    public let metadata: [String: BranchMetadata]

    /// 转换为 Rust FFI 快照输入记录。
    package var ffiValue: FfiBranchesReviewSnapshotInput {
        FfiBranchesReviewSnapshotInput(
            references: references.map(EngineFFI.toFFI),
            remotes: remotes,
            metadata: metadata.mapValues(EngineFFI.toFFI)
        )
    }

    /// 创建精简快照输入。
    public init(
        references: [RepositoryReference],
        remotes: [String],
        metadata: [String: BranchMetadata]
    ) {
        self.references = references
        self.remotes = remotes
        self.metadata = metadata
    }

    /// 从领域层 ``ReferenceSnapshot`` 构造快照输入。
    public init(snapshot: ReferenceSnapshot) {
        references = snapshot.references
        remotes = snapshot.remotes.map(\.name)
        metadata = snapshot.metadata
    }
}

// MARK: - HeadlessBranchesReviewCompareTicket

/// 分支整理批量比较票据。
public struct HeadlessBranchesReviewCompareTicket: Sendable {
    /// 底层 Rust 批量比较票据。
    package let ffi: FfiBranchesReviewCompareTicket

    /// 基准分支完整引用名。
    public var baseID: String {
        // swiftformat:disable:next acronyms
        ffi.baseId()
    }

    /// 基准分支提交对象完整哈希。
    public var baseOID: String {
        // swiftformat:disable:next acronyms
        ffi.baseOid()
    }

    /// 本次比较代次。
    public var generation: UInt64 {
        ffi.generation()
    }

    /// 待比较的候选分支条数。
    public var tipCount: Int {
        Int(ffi.tipCount())
    }

    /// 包装底层票据。
    package init(ffi: FfiBranchesReviewCompareTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessBranchesReviewDetailTicket

/// 单选详情分叉点读取票据。
public struct HeadlessBranchesReviewDetailTicket: Sendable {
    /// 底层 Rust 详情分叉点票据。
    package let ffi: FfiBranchesReviewDetailTicket

    /// 基准分支完整引用名。
    public var baseID: String {
        // swiftformat:disable:next acronyms
        ffi.baseId()
    }

    /// 选中分支完整引用名。
    public var branchID: String {
        // swiftformat:disable:next acronyms
        ffi.branchId()
    }

    /// 详情读取代次。
    public var generation: UInt64 {
        ffi.generation()
    }

    /// 包装底层票据。
    package init(ffi: FfiBranchesReviewDetailTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedBranchesReviewCompare

/// 在后台读取完成的批量比较不透明句柄。
public struct HeadlessPreparedBranchesReviewCompare: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedBranchesReviewCompare

    /// 包装底层句柄。
    package init(ffi: FfiPreparedBranchesReviewCompare) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessBranchesReviewComparePlan

/// 快照或基准更新后的批量比较规划结果。
public enum HeadlessBranchesReviewComparePlan: Sendable {
    /// 基准与候选分支均未变化，跳过重算。
    case unchanged

    /// 缺少执行器或有效提交基准，已清空比较缓存。
    case cleared

    /// 需要按票据在后台执行新一轮批量比较。
    case run(HeadlessBranchesReviewCompareTicket)

    /// 从 Rust FFI 规划结果构造。
    package init(ffi: FfiBranchesReviewComparePlan) {
        switch ffi {
        case .unchanged:
            self = .unchanged

        case .cleared:
            self = .cleared

        case .run(let ticket):
            self = .run(HeadlessBranchesReviewCompareTicket(ffi: ticket))
        }
    }
}

// MARK: - HeadlessBranchesReviewSelectBaseOutcome

/// 切换基准分支后的同步结算结果。
public struct HeadlessBranchesReviewSelectBaseOutcome: Sendable {
    /// 批量比较规划结果。
    public let comparePlan: HeadlessBranchesReviewComparePlan

    /// 单选详情分叉点刷新票据（若有）。
    public let detailTicket: HeadlessBranchesReviewDetailTicket?

    /// 从 Rust FFI 结果构造。
    package init(ffi: FfiBranchesReviewSelectBaseOutcome) {
        comparePlan = HeadlessBranchesReviewComparePlan(ffi: ffi.comparePlan)
        detailTicket = ffi.detailTicket.map(HeadlessBranchesReviewDetailTicket.init(ffi:))
    }
}

// MARK: - HeadlessBranchesReviewSearchOutcome

/// 切换搜索范围或更新搜索文本后的联动结果。
public struct HeadlessBranchesReviewSearchOutcome: Sendable, Equatable {
    /// 请求是否被当前选择状态采纳。
    public let accepted: Bool

    /// 生效后的搜索范围。
    public let scope: HeadlessBranchesReviewSearchScope

    /// 工具栏搜索框当前应展示的文本。
    public let activeText: String

    /// 联动切换到的详情标签页（无需切换时为 `nil`）。
    public let switchedTab: HeadlessBranchesReviewDetailTab?

    /// 从 Rust FFI 搜索结果构造。
    package init(ffi: FfiBranchesReviewSearchOutcome) {
        accepted = ffi.accepted
        scope = HeadlessBranchesReviewSearchScope(ffi: ffi.scope)
        activeText = ffi.activeText
        switchedTab = ffi.switchedTab.map(HeadlessBranchesReviewDetailTab.init(ffi:))
    }
}

// MARK: - HeadlessBranchesReviewOpenComparison

/// 分叉点提交成功后需要打开详情双版本比较的参数。
public struct HeadlessBranchesReviewOpenComparison: Sendable, Equatable {
    /// 基准侧提交哈希（分叉点或回退基准顶端）。
    public let baseOID: String

    /// 基准侧标题。
    public let baseTitle: String

    /// 目标侧提交哈希（所选分支顶端）。
    public let targetOID: String

    /// 目标侧标题。
    public let targetTitle: String

    /// 从 Rust FFI 比较参数构造。
    package init(ffi: FfiBranchesReviewOpenComparison) {
        // swiftformat:disable acronyms
        baseOID = ffi.baseOid
        baseTitle = ffi.baseTitle
        targetOID = ffi.targetOid
        targetTitle = ffi.targetTitle
        // swiftformat:enable acronyms
    }
}

// MARK: - HeadlessBranchesReviewListItem

/// 分支整理列表中的单条展示项。
public struct HeadlessBranchesReviewListItem: Sendable, Equatable {
    /// 分支引用。
    public let reference: RepositoryReference

    /// 是否为本地分支。
    public let isLocal: Bool

    /// 远端分支展示名（本地分支与短名一致）。
    public let remoteBranchName: String

    /// 与基准分支的比较结果。
    public let comparison: HeadlessBranchComparison?

    /// 本地分支的整理状态。
    public let condition: BranchCondition?

    /// 关联的打开中或最近 Pull Request。
    public let pullRequest: PullRequest?

    /// 从 Rust FFI 列表项构造。
    package init(ffi: FfiBranchesReviewListItem) {
        reference = EngineFFI.fromFFI(ffi.reference)
        isLocal = ffi.isLocal
        remoteBranchName = ffi.remoteBranchName
        comparison = ffi.comparison.map(HeadlessBranchComparison.init(ffi:))
        condition = ffi.condition.map(EngineFFI.fromFFI)
        pullRequest = ffi.pullRequest.map(PullRequest.init(ffi:))
    }
}

// MARK: - HeadlessBranchesReviewList

/// 按筛选、搜索与排序构造后的完整列表与分组统计。
public struct HeadlessBranchesReviewList: Sendable, Equatable {
    /// 排序后的可见列表项。
    public let items: [HeadlessBranchesReviewListItem]

    /// 可见本地分支条数。
    public let localCount: Int

    /// 可见远端分支条数。
    public let remoteCount: Int

    /// 按界面分组展示顺序排列的完整引用 ID 列表。
    public let displayOrderedIDs: [String]

    /// 从 Rust FFI 列表构造。
    package init(ffi: FfiBranchesReviewList) {
        items = ffi.items.map(HeadlessBranchesReviewListItem.init(ffi:))
        localCount = Int(ffi.localCount)
        remoteCount = Int(ffi.remoteCount)

        // swiftformat:disable:next acronyms
        displayOrderedIDs = ffi.displayOrderedIds
    }
}

// MARK: - HeadlessBranchesReviewStateSnapshot

/// 分支整理状态机完整标量与摘要只读快照。
public struct HeadlessBranchesReviewStateSnapshot: Sendable, Equatable {
    /// 单调递增修订号。
    public let revision: UInt64

    /// 用户显式选择的基准分支完整引用名。
    public let selectedBase: String?

    /// 按规则解析出的当前基准分支。
    public let resolvedBase: RepositoryReference?

    /// 当前选中的分支 ID 列表。
    public let selectedIDs: [String]

    /// 是否正在执行批量比较。
    public let isComparing: Bool

    /// 最近一次批量比较失败说明。
    public let failure: String?

    /// 工具栏当前是否处于分支名搜索范围。
    public let searchesBranchNames: Bool

    /// 保留的分支名搜索文本。
    public let branchSearchText: String

    /// 当前工具栏生效的搜索范围。
    public let activeSearchScope: HeadlessBranchesReviewSearchScope

    /// 工具栏搜索框应展示的文本。
    public let activeSearchText: String

    /// 工具栏搜索框当前是否可用。
    public let isSearchEnabled: Bool

    /// 最近一次归档的分支 ID 列表。
    public let archivedBranches: [String]?

    /// 已缓存的比较结果条数。
    public let comparisonCount: Int

    /// 从 Rust FFI 快照构造。
    package init(ffi: FfiBranchesReviewStateSnapshot) {
        revision = ffi.revision
        selectedBase = ffi.selectedBase
        resolvedBase = ffi.resolvedBase.map(EngineFFI.fromFFI)

        // swiftformat:disable:next acronyms
        selectedIDs = ffi.selectedIds
        isComparing = ffi.isComparing
        failure = ffi.failure
        searchesBranchNames = ffi.searchesBranchNames
        branchSearchText = ffi.branchSearchText
        activeSearchScope = HeadlessBranchesReviewSearchScope(ffi: ffi.activeSearchScope)
        activeSearchText = ffi.activeSearchText
        isSearchEnabled = ffi.isSearchEnabled
        archivedBranches = ffi.archivedBranches
        comparisonCount = Int(ffi.comparisonCount)
    }
}
