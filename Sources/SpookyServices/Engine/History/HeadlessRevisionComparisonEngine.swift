import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessRevisionComparisonEngine

/// 双版本比较无头状态机：薄桥接至 Rust ``FfiRevisionComparisonEngine``。
@MainActor
public final class HeadlessRevisionComparisonEngine {
    /// 底层 Rust 比较引擎。
    package let ffi: FfiRevisionComparisonEngine

    /// 基准侧。
    public var base: HeadlessComparisonSide? {
        ffi.base().map(HeadlessComparisonSide.init(ffi:))
    }

    /// 目标侧。
    public var target: HeadlessComparisonSide? {
        ffi.target().map(HeadlessComparisonSide.init(ffi:))
    }

    /// 当前是否正在比较两个版本。
    public var isActive: Bool {
        ffi.isActive()
    }

    /// 是否显示变更集分段。
    public var showsChangeset: Bool {
        ffi.showsChangeset()
    }

    /// 当前已展开的文件路径集合。
    public var expandedPaths: Set<String> {
        Set(ffi.expandedPaths())
    }

    /// 当前选中的提交哈希集合。
    public var selectedCommitIDs: Set<String> {
        // swiftformat:disable:next acronyms
        Set(ffi.selectedCommitIds())
    }

    /// 变更集当前是否正按非空文本过滤。
    public var hasActiveFileSearch: Bool {
        ffi.hasActiveFileSearch()
    }

    /// 过滤后的可见改动文件列表。
    public var filteredChanges: [CommitFileChange] {
        ffi.filteredChanges().map(CommitFileChange.init(ffi:))
    }

    /// 可见变更集文件是否均已展开。
    public var allItemsExpanded: Bool {
        ffi.allItemsExpanded()
    }

    /// 工具栏主提交搜索范围。
    public var searchScope: HistorySearchCondition.Kind {
        HistorySearchCondition.Kind(ffi: ffi.searchScope())
    }

    /// 工具栏主提交搜索文本。
    public var searchText: String {
        ffi.searchText()
    }

    /// 当前只读标量快照。
    public var snapshot: HeadlessRevisionComparisonSnapshot {
        Self.mapSnapshot(ffi.snapshot())
    }

    /// 创建独立的双版本比较状态机。
    public init(persistence: any PersistencePort = InMemoryPersistence()) {
        ffi = FfiRevisionComparisonEngine(persistence: PersistencePortBridge(persistence: persistence))
    }

    /// 使用既有 Rust 比较引擎构造无头封装。
    package init(ffi: FfiRevisionComparisonEngine) {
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

    /// 设置是否显示变更集分段。
    public func setShowsChangeset(_ shows: Bool) {
        ffi.setShowsChangeset(shows: shows)
    }

    /// 更新已展开文件路径集合。
    public func setExpandedPaths(_ paths: Set<String>) {
        ffi.setExpandedPaths(paths: Array(paths))
    }

    /// 更新提交列表选区。
    public func setSelectedCommitIDs(_ ids: Set<String>) {
        // swiftformat:disable:next acronyms
        ffi.setSelectedCommitIds(ids: Array(ids))
    }

    /// 更新变更集内存搜索范围与文本。
    public func setFileSearch(kind: HeadlessHistoryFileSearchKind?, text: String) {
        ffi.setFileSearch(kind: kind?.ffiValue, text: text)
    }

    /// 更新工具栏主提交搜索范围。
    public func setSearchScope(_ kind: HistorySearchCondition.Kind) {
        ffi.setSearchScope(kind: kind.ffiSearchKind)
    }

    /// 更新工具栏主提交搜索文本。
    public func setSearchText(_ text: String) {
        ffi.setSearchText(text: text)
    }

    /// 同步外部提交过滤面板是否存在条件。
    public func setHasCommitSearchConditions(_ has: Bool) {
        ffi.setHasCommitSearchConditions(has: has)
    }

    /// 清空全部提交与变更集搜索状态。
    public func clearAllSearch() {
        ffi.clearAllSearch()
    }

    /// 展开或收起当前可见变更集；展开时返回需要加载补丁的路径列表。
    public func expandAll(_ expanded: Bool) -> [String] {
        ffi.expandAll(expanded: expanded)
    }

    /// 打开新的双版本比较。
    public func open(base: HeadlessComparisonSide, target: HeadlessComparisonSide) {
        ffi.open(base: base.ffiValue, target: target.ffiValue)
    }

    /// 结束当前比较并清空搜索状态与未过滤缓存。
    public func close() {
        ffi.close()
    }

    /// 仅重置提交分页状态，保留 `unfilteredCommits`、变更集、补丁与文件搜索状态。
    public func resetCommitsForReload() {
        ffi.resetCommitsForReload()
    }

    /// 更新激活的提交查询条件。
    public func setActiveQuery(_ query: HistoryQuery) {
        ffi.setActiveQuery(query: query.toFfiQuery())
    }

    /// 递增 `diffGeneration`、取消在途单文件 Diff 任务、清空缓存并返回已展开路径。
    public func reloadDiffs() -> [String] {
        ffi.reloadDiffs()
    }

    /// 给出当前比较范围内的补全建议。
    package func searchSuggestions(
        runner: FfiGitRunner,
        kind: HistorySearchCondition.Kind,
        query: String,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async -> [HeadlessContributorSuggestion] {
        await ffi.searchSuggestions(
            runner: runner,
            kind: kind.ffiSearchKind,
            query: query,
            cancelToken: cancelToken
        )
        .map(HeadlessContributorSuggestion.init(ffi:))
    }

    /// 按需切片读取已加载提交。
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

    /// 按需切片读取未过滤提交缓存。
    public func unfilteredCommitsSlice(offset: Int, limit: Int) -> HistoryPage {
        let page = ffi.unfilteredCommitsSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )

        return HistoryPage(
            commits: HistoryCommit.decode(from: page.rawBytes, records: page.records),
            hasMore: page.hasMore
        )
    }
}

// MARK: - Private

extension HeadlessRevisionComparisonEngine {
    /// 解码提交分页读取结果。
    package static func mapCommitsOutcome(
        _ outcome: FfiComparisonCommitsPageOutcome
    ) -> HeadlessComparisonCommitsPageOutcome {
        let commits = HistoryCommit.decode(
            from: outcome.page.rawBytes,
            records: outcome.page.records
        )

        return HeadlessComparisonCommitsPageOutcome(
            applied: outcome.applied,
            commits: commits,
            hasMoreCommits: outcome.hasMoreCommits,
            updatesUnfiltered: outcome.updatesUnfiltered,
            replacesExisting: outcome.replacesExisting
        )
    }

    /// 解码变更集读取结果。
    package static func mapChangesOutcome(
        _ outcome: FfiComparisonChangesOutcome
    ) -> HeadlessComparisonChangesOutcome {
        HeadlessComparisonChangesOutcome(
            applied: outcome.applied,
            changes: outcome.changes.map(CommitFileChange.init(ffi:)),
            expandedPaths: Set(outcome.expandedPaths),
            autoExpandPaths: outcome.autoExpandPaths
        )
    }

    /// 转换只读标量快照。
    private static func mapSnapshot(
        _ raw: FfiRevisionComparisonSnapshot
    ) -> HeadlessRevisionComparisonSnapshot {
        HeadlessRevisionComparisonSnapshot(
            base: raw.base.map(HeadlessComparisonSide.init(ffi:)),
            target: raw.target.map(HeadlessComparisonSide.init(ffi:)),
            isActive: raw.isActive,
            showsChangeset: raw.showsChangeset,
            commitCount: Int(raw.commitCount),
            unfilteredCommitCount: Int(raw.unfilteredCommitCount),
            hasMoreCommits: raw.hasMoreCommits,
            isLoadingCommits: raw.isLoadingCommits,
            isLoadingChanges: raw.isLoadingChanges,
            changeCount: Int(raw.changeCount),
            fileSearchKind: raw.fileSearchKind.map(HeadlessHistoryFileSearchKind.init(ffi:)),
            fileSearchText: raw.fileSearchText,
            hasActiveFileSearch: raw.hasActiveFileSearch,
            allItemsExpanded: raw.allItemsExpanded
        )
    }
}
