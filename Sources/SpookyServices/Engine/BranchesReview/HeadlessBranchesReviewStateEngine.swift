import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessBranchesReviewStateEngine

/// 分支整理无头状态机：薄桥接至 Rust ``FfiBranchesReviewStateEngine``。
@MainActor
public final class HeadlessBranchesReviewStateEngine {
    /// 底层 Rust 分支整理状态机。
    package let ffi: FfiBranchesReviewStateEngine

    /// 组合持有的单选详情双版本比较无头状态机。
    public let comparison: HeadlessRevisionComparisonEngine

    /// 用户显式选择的基准分支完整引用名。
    public var selectedBase: String? {
        ffi.selectedBase()
    }

    /// 按规则解析出的当前基准分支。
    public var resolvedBase: RepositoryReference? {
        ffi.resolvedBase().map(EngineFFI.fromFFI)
    }

    /// 当前选中的分支 ID 列表。
    public var selectedIDs: [String] {
        // swiftformat:disable:next acronyms
        ffi.selectedIds()
    }

    /// 已缓存的各分支比较结果映射。
    public var comparisons: [String: HeadlessBranchComparison] {
        ffi.comparisons().mapValues(HeadlessBranchComparison.init(ffi:))
    }

    /// 是否正在执行批量比较。
    public var isComparing: Bool {
        ffi.isComparing()
    }

    /// 最近一次批量比较失败说明。
    public var failure: String? {
        ffi.failure()
    }

    /// 工具栏当前是否处于分支名搜索范围。
    public var searchesBranchNames: Bool {
        ffi.searchesBranchNames()
    }

    /// 当前保留的分支名搜索文本。
    public var branchSearchText: String {
        ffi.branchSearchText()
    }

    /// 当前工具栏生效的搜索范围。
    public var activeSearchScope: HeadlessBranchesReviewSearchScope {
        HeadlessBranchesReviewSearchScope(ffi: ffi.activeSearchScope())
    }

    /// 当前工具栏搜索框应展示的文本。
    public var activeSearchText: String {
        ffi.activeSearchText()
    }

    /// 工具栏搜索框当前是否可用。
    public var isSearchEnabled: Bool {
        ffi.isSearchEnabled()
    }

    /// 最近一次归档的分支 ID 列表。
    public var archivedBranches: [String]? {
        ffi.archivedBranches()
    }

    /// 状态机完整标量与摘要只读快照。
    public var snapshot: HeadlessBranchesReviewStateSnapshot {
        HeadlessBranchesReviewStateSnapshot(ffi: ffi.snapshot())
    }

    /// 创建独立的分支整理无头状态机。
    public init(persistence: any PersistencePort = InMemoryPersistence()) {
        let engine = FfiBranchesReviewStateEngine(
            persistence: PersistencePortBridge(persistence: persistence)
        )

        ffi = engine
        comparison = HeadlessRevisionComparisonEngine(ffi: engine.comparison())
    }

    /// 使用既有 Rust 分支整理状态机构造无头封装。
    package init(ffi: FfiBranchesReviewStateEngine) {
        self.ffi = ffi
        comparison = HeadlessRevisionComparisonEngine(ffi: ffi.comparison())
    }
}

// MARK: - Pure Branch Helpers

extension HeadlessBranchesReviewStateEngine {
    /// 返回快照中未归档的本地分支列表。
    public nonisolated static func localBranches(
        in snapshot: HeadlessBranchesReviewSnapshotInput?
    ) -> [RepositoryReference] {
        ffiBranchesReviewLocalBranches(snapshot: snapshot?.ffiValue).map(EngineFFI.fromFFI)
    }

    /// 返回快照中默认远端（origin）的远端跟踪分支列表。
    public nonisolated static func originRemoteBranches(
        in snapshot: HeadlessBranchesReviewSnapshotInput?
    ) -> [RepositoryReference] {
        ffiBranchesReviewOriginRemoteBranches(snapshot: snapshot?.ffiValue).map(EngineFFI.fromFFI)
    }

    /// 返回远端分支在列表与托管服务中对应的分支名。
    public nonisolated static func remoteBranchName(
        for reference: RepositoryReference,
        in snapshot: HeadlessBranchesReviewSnapshotInput?
    ) -> String {
        ffiBranchesReviewRemoteBranchName(
            reference: EngineFFI.toFFI(reference),
            snapshot: snapshot?.ffiValue
        )
    }

    /// 基于外部传入的引用快照筛选建议归档的本地分支列表（不改动状态机内部快照）。
    public nonisolated static func archiveCandidates(
        in snapshot: HeadlessBranchesReviewSnapshotInput?,
        automatic: Bool,
        conditions: [BranchCondition],
        staleMonths: Int,
        pullRequests: [String: PullRequest]? = nil,
        now: Date = Date()
    ) -> [RepositoryReference] {
        ffiBranchesReviewArchiveCandidates(
            snapshot: snapshot?.ffiValue,
            automatic: automatic,
            conditions: conditions.map(EngineFFI.toFFI),
            staleMonths: Int64(staleMonths),
            pullRequests: pullRequests?.mapValues(\.ffi),
            nowUnixSecs: now.timeIntervalSince1970
        )
        .map(EngineFFI.fromFFI)
    }

    /// 替换右侧详情比较使用的持久化端口。
    public func setPersistence(_ persistence: any PersistencePort) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffi.setFilePersistence(persistence: fileStore.ffi)
        } else {
            ffi.setPersistence(persistence: PersistencePortBridge(persistence: persistence))
        }
    }
}

// MARK: - Snapshot, Selection & Compare

extension HeadlessBranchesReviewStateEngine {
    /// 更新引用快照与当前分支名，返回批量比较规划。
    public func updateSnapshot(
        _ snapshot: HeadlessBranchesReviewSnapshotInput?,
        head: String?,
        hasRunner: Bool
    ) -> HeadlessBranchesReviewComparePlan {
        HeadlessBranchesReviewComparePlan(
            ffi: ffi.updateSnapshot(
                snapshot: snapshot?.ffiValue,
                head: head,
                hasRunner: hasRunner
            )
        )
    }

    /// 切换基准分支并同步返回批量比较规划与单选详情刷新票据。
    public func selectBase(
        id: String,
        hasRunner: Bool
    ) -> HeadlessBranchesReviewSelectBaseOutcome {
        HeadlessBranchesReviewSelectBaseOutcome(
            ffi: ffi.selectBase(id: id, hasRunner: hasRunner)
        )
    }

    /// 更新列表选区并在需要时返回单选详情分叉点票据。
    public func setSelectedIDs(
        _ ids: [String],
        hasRunner: Bool
    ) -> HeadlessBranchesReviewDetailTicket? {
        // swiftformat:disable:next acronyms
        ffi.setSelectedIds(ids: ids, hasRunner: hasRunner)
            .map(HeadlessBranchesReviewDetailTicket.init(ffi:))
    }

    /// 当当前选区为空或不在可见列表时自动选中首项。
    public func selectFirstIfNeeded(
        visibleIDs: [String],
        hasRunner: Bool
    ) -> HeadlessBranchesReviewDetailTicket? {
        // swiftformat:disable:next acronyms
        ffi.selectFirstIfNeeded(visibleIds: visibleIDs, hasRunner: hasRunner)
            .map(HeadlessBranchesReviewDetailTicket.init(ffi:))
    }

    /// 在后台异步执行批量比较（不持锁），支持协作取消与可配置去抖毫秒数。
    public func prepareCompare(
        runner: GitRunner,
        ticket: HeadlessBranchesReviewCompareTicket,
        debounceMilliseconds: UInt64 = 0
    ) async throws -> HeadlessPreparedBranchesReviewCompare {
        try await runner.remote?.requireBundledWrapper()
        let ffiEngine = ffi
        let ffiRunner = runner.ffi
        let ffiTicket = ticket.ffi

        do {
            let raw = try await withRustCancellation { token in
                try await ffiEngine.prepareCompare(
                    runner: ffiRunner,
                    ticket: ffiTicket,
                    cancelToken: token,
                    debounceMs: debounceMilliseconds
                )
            }

            return HeadlessPreparedBranchesReviewCompare(ffi: raw)
        } catch {
            throw RustErrorMapping.mapReferenceError(error)
        }
    }

    /// 在主线程同步提交后台准备完成的批量比较结果。
    @discardableResult
    public func commitCompare(
        ticket: HeadlessBranchesReviewCompareTicket,
        prepared: HeadlessPreparedBranchesReviewCompare
    ) -> Bool {
        ffi.commitCompare(ticket: ticket.ffi, prepared: prepared.ffi)
    }

    /// 在主线程同步提交自定义映射形式的批量比较结果。
    @discardableResult
    public func commitCompareMap(
        ticket: HeadlessBranchesReviewCompareTicket,
        comparisons: [String: HeadlessBranchComparison]
    ) -> Bool {
        ffi.commitCompareMap(
            ticket: ticket.ffi,
            comparisons: comparisons.mapValues(\.ffiValue)
        )
    }

    /// 在主线程同步结算批量比较失败或取消。
    @discardableResult
    public func failCompare(
        ticket: HeadlessBranchesReviewCompareTicket,
        failure: String?,
        cancelled: Bool
    ) -> Bool {
        ffi.failCompare(ticket: ticket.ffi, failure: failure, cancelled: cancelled)
    }

    /// 在后台异步读取单选分支与基准的分叉点（无共同历史时回退至基准顶端）。
    public func prepareDetail(
        runner: GitRunner,
        ticket: HeadlessBranchesReviewDetailTicket
    ) async throws -> String {
        try await runner.remote?.requireBundledWrapper()
        let ffiEngine = ffi
        let ffiRunner = runner.ffi
        let ffiTicket = ticket.ffi

        do {
            return try await withRustCancellation { token in
                try await ffiEngine.prepareDetail(
                    runner: ffiRunner,
                    ticket: ffiTicket,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapReferenceError(error)
        }
    }

    /// 在主线程同步提交分叉点结果并打开详情比较。
    public func commitDetail(
        ticket: HeadlessBranchesReviewDetailTicket,
        forkPoint: String?
    ) -> HeadlessBranchesReviewOpenComparison? {
        ffi.commitDetail(ticket: ticket.ffi, forkPoint: forkPoint)
            .map(HeadlessBranchesReviewOpenComparison.init(ffi:))
    }

    /// 在主线程同步清理失败或取消的分叉点请求。
    @discardableResult
    public func failDetail(ticket: HeadlessBranchesReviewDetailTicket) -> Bool {
        ffi.failDetail(ticket: ticket.ffi)
    }
}

// MARK: - Filtering, Archiving & Search

extension HeadlessBranchesReviewStateEngine {
    /// 按筛选、分支名搜索与排序规则构造列表及本地 / 远端分组计数。
    public func listItems(
        conditions: [BranchCondition],
        filter: HeadlessBranchesReviewFilter,
        sort: HeadlessBranchesReviewSort,
        ascending: Bool,
        staleMonths: Int,
        pullRequests: [String: PullRequest]? = nil,
        now: Date = Date()
    ) -> HeadlessBranchesReviewList {
        let raw = ffi.listItems(
            conditions: conditions.map(EngineFFI.toFFI),
            filter: filter.ffiValue,
            sort: sort.ffiValue,
            ascending: ascending,
            staleMonths: Int64(staleMonths),
            pullRequests: pullRequests?.mapValues(\.ffi),
            nowUnixSecs: now.timeIntervalSince1970
        )

        return HeadlessBranchesReviewList(ffi: raw)
    }

    /// 筛选建议归档的本地分支列表。
    public func archiveCandidates(
        automatic: Bool,
        conditions: [BranchCondition],
        staleMonths: Int,
        pullRequests: [String: PullRequest]? = nil,
        now: Date = Date()
    ) -> [RepositoryReference] {
        ffi.archiveCandidates(
            automatic: automatic,
            conditions: conditions.map(EngineFFI.toFFI),
            staleMonths: Int64(staleMonths),
            pullRequests: pullRequests?.mapValues(\.ffi),
            nowUnixSecs: now.timeIntervalSince1970
        )
        .map(EngineFFI.fromFFI)
    }

    /// 设置或清空最近一次归档的分支 ID 列表。
    public func setArchivedBranches(_ ids: [String]?) {
        ffi.setArchivedBranches(ids: ids)
    }

    /// 切换工具栏搜索范围。
    public func selectSearchScope(
        _ scope: HeadlessBranchesReviewSearchScope
    ) -> HeadlessBranchesReviewSearchOutcome {
        HeadlessBranchesReviewSearchOutcome(
            ffi: ffi.selectSearchScope(scope: scope.ffiValue)
        )
    }

    /// 更新当前生效搜索范围的输入文本。
    public func updateSearchText(_ text: String) -> HeadlessBranchesReviewSearchOutcome {
        HeadlessBranchesReviewSearchOutcome(ffi: ffi.updateSearchText(text: text))
    }

    /// 按目标标签页在空搜索状态下同步默认搜索范围。
    public func syncDefaultScopeForTab(showsChangeset: Bool) {
        ffi.syncDefaultScopeForTab(showsChangeset: showsChangeset)
    }

    /// 清空全部搜索状态并复位至分支名搜索范围。
    public func clearSearch() {
        ffi.clearSearch()
    }

    /// 取消当前在途批量比较。
    public func cancel() {
        ffi.cancel()
    }

    /// 关闭仓库时取消全部任务并清空全部状态。
    public func close() {
        ffi.close()
    }
}
