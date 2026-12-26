import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessHistoryStateEngine

/// 仓库历史列表与只读提交详情无头状态机：薄桥接至 Rust ``FfiHistoryStateEngine``。
@MainActor
public final class HeadlessHistoryStateEngine {
    /// 窗口副标题提交数统计上限（50,000）。
    public static let countLimit = Int(ffiHistoryCountLimit())

    /// 回到历史定位提交时触发慢查找确认的阈值（10,000）。
    public static let slowLookupThreshold = Int(ffiHistorySlowLookupThreshold())

    /// 底层 Rust 历史状态机引擎。
    package let ffi: FfiHistoryStateEngine

    /// 当前已缓存的提交总条数。
    public var loadedCommitCount: Int {
        Int(ffi.loadedCommitCount())
    }

    /// 最新成功的引用快照（若有）。
    public var referenceSnapshot: ReferenceSnapshot? {
        guard let raw = ffi.referenceSnapshot() else {
            return nil
        }

        return try? ReferenceSnapshot(ffi: raw)
    }

    /// 当前分支状态（若有）。
    public var branchStatus: BranchStatus? {
        ffi.branchStatus().map(BranchStatus.init(ffi:))
    }

    /// 各本地分支相对上游的双向提交数。
    public var divergence: [String: ReferenceDivergence] {
        ffi.divergence().mapValues {
            ReferenceDivergence(ahead: Int($0.ahead), behind: Int($0.behind))
        }
    }

    /// 各本地分支相对父分支的双向提交数。
    public var parentDivergence: [String: ReferenceDivergence] {
        ffi.parentDivergence().mapValues {
            ReferenceDivergence(ahead: Int($0.ahead), behind: Int($0.behind))
        }
    }

    /// 本地分支整理状态映射。
    public var conditions: [String: BranchCondition] {
        var result: [String: BranchCondition] = [:]

        for item in ffi.conditions() {
            result[item.reference] = BranchCondition(
                reference: item.reference,
                lastUpdated: item.lastUpdated.map(Date.init(timeIntervalSince1970:)),
                missingUpstream: item.missingUpstream,
                isBase: item.isBase
            )
        }

        return result
    }

    /// 当前所选分支与基准分支的比较结果。
    public var baseComparison: HeadlessHistoryBaseComparison? {
        ffi.baseComparison().map(HeadlessHistoryBaseComparison.init(ffi:))
    }

    /// 当前所选分支与父分支的比较结果。
    public var parentComparison: HeadlessHistoryBaseComparison? {
        ffi.parentComparison().map(HeadlessHistoryBaseComparison.init(ffi:))
    }

    /// 当前只读标量与轻量集合快照。
    public var snapshot: HeadlessHistoryStateSnapshot {
        Self.mapSnapshot(ffi.snapshot())
    }

    /// 创建独立的历史无头状态机。
    public init(persistence: any PersistencePort = InMemoryPersistence()) {
        ffi = FfiHistoryStateEngine(persistence: PersistencePortBridge(persistence: persistence))
    }

    /// 使用既有的 Rust 历史无头引擎构造封装。
    package init(ffi: FfiHistoryStateEngine) {
        self.ffi = ffi
    }

    /// 更新持久化端口。
    public func setPersistence(_ persistence: any PersistencePort) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffi.setFilePersistence(persistence: fileStore.ffi)
        } else {
            ffi.setPersistence(persistence: PersistencePortBridge(persistence: persistence))
        }
    }

    /// 写入操作开始前挂起所有在途读取并作废合并队列。
    public func suspend() {
        ffi.suspend()
    }

    /// 关闭或切换仓库时清空全部历史快照、选区、记忆与在途读取。
    public func close() {
        ffi.close()
    }

    /// 按需切片读取已缓存提交（80 字节描述符表零拷贝解码）。
    public func commitsSlice(offset: Int, limit: Int) -> HistoryPage {
        let page = ffi.commitsSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )

        return HistoryPage(
            commits: HistoryCommit.decode(from: page.rawBytes, records: page.records),
            hasMore: page.hasMore
        )
    }

    /// 按需切片读取并单遍解码提交图行数组；搜索态返回空数组。
    public func graphRowsSlice(offset: Int, limit: Int, count: Int) -> [CommitGraphRow] {
        let packed = ffi.graphRowsSlicePacked(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )

        return CommitGraphRow.decodePacked(packed, count: count)
    }

    /// 按需切片读取每条提交的位标记数组（bit 0 = unpushed, bit 1 = unpulled, bit 2 = parentCommit）。
    public func commitFlagsSlice(offset: Int, limit: Int) -> Data {
        ffi.commitFlagsSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )
    }

    /// 读取全部已加载提交的位标记字节数组。
    public func commitFlags() -> Data {
        ffi.commitFlags()
    }
}

// MARK: - Private Snapshot Mapping

extension HeadlessHistoryStateEngine {
    /// 转换 Rust 历史状态快照。
    private static func mapSnapshot(
        _ raw: FfiHistoryStateSnapshot
    ) -> HeadlessHistoryStateSnapshot {
        let order: HistoryQuery.Order =
            switch raw.activeQuery.order {
            case .default:
                .default

            case .topological:
                .topological

            case .date:
                .date
            }

        var query = HistoryQuery(order: order, firstParentOnly: raw.activeQuery.firstParentOnly)
        query.patternType = HistoryQuery.PatternType(ffi: raw.activeQuery.patternType)

        // swiftformat:disable acronyms
        return HeadlessHistoryStateSnapshot(
            generation: Int(raw.generation),
            pageGeneration: Int(raw.pageGeneration),
            revision: raw.revision,
            commitCountLoaded: Int(raw.commitCountLoaded),
            totalCommitCount: raw.totalCommitCount.map(Int.init),
            hasMore: raw.hasMore,
            isLoading: raw.isLoading,
            isRefreshingCommits: raw.isRefreshingCommits,
            isLoadingChanges: raw.isLoadingChanges,
            loadedChangesID: raw.loadedChangesId,
            selectedReferences: Set(raw.selectedReferences),
            selectedIDs: Set(raw.selectedIds),
            selectedPath: raw.selectedPath,
            expandedPaths: Set(raw.expandedPaths),
            loadingPaths: Set(raw.loadingPaths),
            lookup: raw.lookup,
            scrollTarget: raw.scrollTarget,
            lookupNotFoundShortID: raw.lookupNotFoundShortId,
            pendingScroll: raw.pendingScroll,
            revealRequests: Int(raw.revealRequests),
            showsTree: raw.showsTree,
            showsCommitPage: raw.showsCommitPage,
            fileSearchKind: raw.fileSearchKind.map(HeadlessHistoryFileSearchKind.init(ffi:)),
            fileSearchText: raw.fileSearchText,
            comparisonBase: raw.comparisonBase,
            revealedCommit: raw.revealedCommit.map(HistoryCommit.init(ffi:)),
            selectedCommit: raw.selectedCommit.map(HistoryCommit.init(ffi:)),
            activeQuery: query
        )
        // swiftformat:enable acronyms
    }

    /// 转换 Rust 推进查找后续动作。
    package static func mapContinueLookup(
        _ action: FfiHistoryContinueLookupAction
    ) -> HeadlessHistoryContinueLookupAction {
        switch action {
        case .none:
            .idle

        case .found(let id, let commit, let shouldLoadChanges):
            .found(
                id: id,
                commit: commit.map(HistoryCommit.init(ffi:)),
                shouldLoadChanges: shouldLoadChanges
            )

        case .notFound(let shortID):
            .notFound(shortID: shortID)

        case .loadNextPage(let ticket):
            .loadNextPage(ticket: HeadlessHistoryPageTicket(ffi: ticket))

        case .checkPosition(let ticket):
            .checkPosition(ticket: HeadlessHistoryLookupCheckTicket(ffi: ticket))
        }
    }

    /// 转换 Rust 选中引用切换结果。
    package static func mapSelectReferences(
        _ outcome: FfiHistorySelectReferencesOutcome
    ) -> HeadlessHistorySelectReferencesOutcome {
        // swiftformat:disable acronyms
        HeadlessHistorySelectReferencesOutcome(
            changed: outcome.changed,
            selectedReferences: Set(outcome.selectedReferences),
            selectedIDsChanged: outcome.selectedIdsChanged,
            selectedIDs: Set(outcome.selectedIds),
            pendingScroll: outcome.pendingScroll
        )
        // swiftformat:enable acronyms
    }
}
