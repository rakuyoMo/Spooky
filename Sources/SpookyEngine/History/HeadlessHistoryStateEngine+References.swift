import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - References, Scope Memory & Paging

extension HeadlessHistoryStateEngine {
    /// 全部历史起点：指向提交的引用与 `HEAD` 所指提交去重后排序。
    public var allHistoryRoots: [String] {
        ffi.allHistoryRoots()
    }

    /// 发起一次引用刷新；已有读取在途时合并请求并返回 `nil`。
    public func beginReferenceRefresh(
        branchStatus: BranchStatus,
        reload: Bool,
        records: Bool
    ) -> HeadlessHistoryReferenceRefreshTicket? {
        ffi.beginReferenceRefresh(
            branchStatus: EngineFFI.toFFI(branchStatus),
            reload: reload,
            records: records
        )
        .map(HeadlessHistoryReferenceRefreshTicket.init(ffi:))
    }

    /// 在后台线程读取引用快照与上游双向计数，不持锁修改状态机。
    package func prepareReferenceRefresh(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryReferenceRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedHistoryReferenceRefresh {
        do {
            let raw = try await ffi.prepareReferenceRefresh(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedHistoryReferenceRefresh(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapReferenceReadError(error)
        }
    }

    /// 在主线程同步提交引用快照与上游双向计数读取结果。
    public func commitReferenceRefresh(
        ticket: HeadlessHistoryReferenceRefreshTicket,
        prepared: HeadlessPreparedHistoryReferenceRefresh,
        cancelled: Bool
    ) throws -> HeadlessHistoryReferenceReadResult {
        let raw = ffi.commitReferenceRefresh(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        let snapshot = try ReferenceSnapshot(ffi: raw.snapshot)

        let divergence = raw.divergence.mapValues {
            ReferenceDivergence(ahead: Int($0.ahead), behind: Int($0.behind))
        }

        return HeadlessHistoryReferenceReadResult(
            outcome: Self.mapApplyReferences(raw.outcome),
            snapshot: snapshot,
            divergence: divergence
        )
    }

    /// 在主线程清理失败或取消的引用刷新令牌。
    public func failReferenceRefresh(ticket: HeadlessHistoryReferenceRefreshTicket) {
        ffi.failReferenceRefresh(ticket: ticket.ffi)
    }

    /// 异步执行引用快照与上游双向计数读取并写入状态机。
    package func executeReferenceRefresh(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryReferenceRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessHistoryReferenceReadResult {
        do {
            let raw = try await ffi.executeReferenceRefresh(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            let snapshot = try ReferenceSnapshot(ffi: raw.snapshot)

            let divergence = raw.divergence.mapValues {
                ReferenceDivergence(ahead: Int($0.ahead), behind: Int($0.behind))
            }

            return HeadlessHistoryReferenceReadResult(
                outcome: Self.mapApplyReferences(raw.outcome),
                snapshot: snapshot,
                divergence: divergence
            )
        } catch {
            throw HistoryErrorMapping.mapReferenceReadError(error)
        }
    }

    /// 将外部读到的引用快照与上游计数应用到历史状态机。
    public func applyReferences(
        generation: UInt64,
        snapshot: ReferenceSnapshot,
        divergence: [String: ReferenceDivergence],
        branchStatus: BranchStatus,
        records: Bool
    ) -> HeadlessHistoryApplyReferencesOutcome {
        let ffiRefs = snapshot.references.map(EngineFFI.toFFI)
        let ffiMeta = snapshot.metadata.mapValues(EngineFFI.toFFI)

        let ffiDivergence = divergence.mapValues {
            FfiReferenceDivergence(ahead: Int64($0.ahead), behind: Int64($0.behind))
        }

        let raw = ffi.applyReferences(
            generation: generation,
            references: ffiRefs,
            remotes: snapshot.remotes.map(\.name),
            metadata: ffiMeta,
            remoteSettingsDigests: snapshot.remoteSettingsDigests,
            divergence: ffiDivergence,
            branchStatus: EngineFFI.toFFI(branchStatus),
            records: records
        )

        return Self.mapApplyReferences(raw)
    }

    /// 在后台线程读取各本地分支相对父分支的双向计数，不持锁修改状态机。
    package func prepareParentDivergences(
        runner: FfiGitRunner,
        generation: UInt64,
        cancelToken: FfiCancelToken
    ) async -> HeadlessPreparedHistoryParentDivergences {
        let raw = await ffi.prepareParentDivergences(
            runner: runner,
            generation: generation,
            cancelToken: cancelToken
        )

        return HeadlessPreparedHistoryParentDivergences(ffi: raw)
    }

    /// 在主线程同步提交各本地分支相对父分支的双向计数。
    public func commitParentDivergences(
        generation: UInt64,
        prepared: HeadlessPreparedHistoryParentDivergences,
        cancelled: Bool
    ) -> [String: ReferenceDivergence]? {
        let raw = ffi.commitParentDivergences(
            generation: generation,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return raw?.mapValues {
            ReferenceDivergence(ahead: Int($0.ahead), behind: Int($0.behind))
        }
    }

    /// 异步读取各本地分支相对父分支的双向计数。
    package func loadParentDivergences(
        runner: FfiGitRunner,
        generation: UInt64,
        cancelToken: FfiCancelToken
    ) async -> [String: ReferenceDivergence]? {
        let raw = await ffi.loadParentDivergences(
            runner: runner,
            generation: generation,
            cancelToken: cancelToken
        )

        return raw?.mapValues {
            ReferenceDivergence(ahead: Int($0.ahead), behind: Int($0.behind))
        }
    }

    /// 结束本次引用读取并在同一代次下原子取出待补刷票据。
    public func finishReferenceRefresh(
        generation: UInt64
    ) -> HeadlessHistoryReferenceRefreshTicket? {
        ffi.finishReferenceRefresh(generation: generation)
            .map(HeadlessHistoryReferenceRefreshTicket.init(ffi:))
    }

    /// 过滤仍在当前快照内的引用集合。
    public func existingReferences(_ references: Set<String>) -> Set<String> {
        Set(ffi.existingReferences(references: Array(references)))
    }

    /// 切换选中引用范围并维护范围记忆。
    public func selectReferences(_ references: Set<String>) -> HeadlessHistorySelectReferencesOutcome {
        Self.mapSelectReferences(ffi.selectReferences(references: Array(references)))
    }

    /// 从侧边栏之外的入口选中引用并递增揭示请求计数。
    public func revealReferences(
        _ references: Set<String>
    ) -> (revealRequests: Int, outcome: HeadlessHistorySelectReferencesOutcome) {
        let raw = ffi.revealReferences(references: Array(references))
        return (Int(raw.revealRequests), Self.mapSelectReferences(raw.selectOutcome))
    }

    /// 切回仓库时恢复分支与提交选区，清空 `pendingScroll` 并登记首个快照校验。
    public func restore(
        references: Set<String>,
        commits: Set<String>
    ) -> HeadlessHistorySelectReferencesOutcome {
        Self.mapSelectReferences(
            ffi.restore(references: Array(references), commits: Array(commits))
        )
    }

    /// 记录指定引用范围的列表滚动位置。
    public func rememberScroll(_ offset: Double, for scope: Set<String>) {
        ffi.rememberScroll(offset: offset, scope: Array(scope))
    }

    /// 滚回完成后清空待恢复滚动偏移。
    public func clearPendingScroll() {
        ffi.clearPendingScroll()
    }

    /// 取消当前正在进行的分页或位置核对读取。
    public func cancelPage() {
        ffi.cancelPage()
    }

    /// 同步准备重载历史列表，返回首屏分页、计数及比较票据。
    public func prepareReloadCommits(
        query: HistoryQuery,
        refreshing: Bool,
        records: Bool
    ) -> HeadlessHistoryReloadPrepareOutcome {
        let raw = ffi.prepareReloadCommits(
            query: query.toFfiQuery(),
            refreshing: refreshing,
            records: records
        )

        // swiftformat:disable acronyms
        return HeadlessHistoryReloadPrepareOutcome(
            clearedCommits: raw.clearedCommits,
            emptyRoots: raw.emptyRoots,
            selectionChanged: raw.selectionChanged,
            selectedIDs: Set(raw.selectedIds),
            commitCount: raw.commitCount.map(Int.init),
            pageTicket: raw.pageTicket.map(HeadlessHistoryPageTicket.init(ffi:)),
            countTicket: raw.countTicket.map(HeadlessHistoryCountTicket.init(ffi:)),
            comparisonTicket: raw.comparisonTicket.map(HeadlessHistoryComparisonTicket.init(ffi:)),
            continueLookupAction: Self.mapContinueLookup(raw.continueLookupAction)
        )
        // swiftformat:enable acronyms
    }

    /// 同步申请下一页提交加载票据。
    public func prepareNextPage(
        pageSize: Int? = nil,
        replacing: Bool = false,
        keeping: Int = 0,
        records: Bool = true
    ) -> HeadlessHistoryPageTicket? {
        ffi.prepareNextPage(
            pageSize: pageSize.map { UInt64(max(1, $0)) },
            replacing: replacing,
            keeping: UInt64(max(0, keeping)),
            records: records
        )
        .map(HeadlessHistoryPageTicket.init(ffi:))
    }

    /// 在后台线程读取历史提交分页原始页，不持锁修改状态机。
    package func prepareLoadPage(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryPageTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedHistoryPage {
        do {
            let raw = try await ffi.prepareLoadPage(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedHistoryPage(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交历史提交分页读取结果。
    public func commitLoadPage(
        ticket: HeadlessHistoryPageTicket,
        prepared: HeadlessPreparedHistoryPage,
        cancelled: Bool
    ) -> HeadlessHistoryPageOutcome {
        let raw = ffi.commitLoadPage(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        // swiftformat:disable acronyms
        return HeadlessHistoryPageOutcome(
            applied: raw.applied,
            replacing: raw.replacing,
            sliceOffset: Int(raw.sliceOffset),
            sliceCount: Int(raw.sliceCount),
            totalCount: Int(raw.totalCount),
            hasMore: raw.hasMore,
            selectionChanged: raw.selectionChanged,
            selectedIDs: Set(raw.selectedIds),
            shouldReloadChanges: raw.shouldReloadChanges,
            continueLookupAction: Self.mapContinueLookup(raw.continueLookupAction)
        )
        // swiftformat:enable acronyms
    }

    /// 在主线程同步处理历史分页失败或取消。
    public func failLoadPage(ticket: HeadlessHistoryPageTicket, cancelled: Bool) -> Bool {
        ffi.failLoadPage(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行分页读取并写入紧凑缓冲、提交图与位标记。
    package func executeLoadPage(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryPageTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessHistoryPageOutcome {
        do {
            let raw = try await ffi.executeLoadPage(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            // swiftformat:disable acronyms
            return HeadlessHistoryPageOutcome(
                applied: raw.applied,
                replacing: raw.replacing,
                sliceOffset: Int(raw.sliceOffset),
                sliceCount: Int(raw.sliceCount),
                totalCount: Int(raw.totalCount),
                hasMore: raw.hasMore,
                selectionChanged: raw.selectionChanged,
                selectedIDs: Set(raw.selectedIds),
                shouldReloadChanges: raw.shouldReloadChanges,
                continueLookupAction: Self.mapContinueLookup(raw.continueLookupAction)
            )
            // swiftformat:enable acronyms
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在后台线程统计当前查询下的提交总数，不持锁修改状态机。
    package func prepareLoadCount(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryCountTicket,
        cancelToken: FfiCancelToken
    ) async -> HeadlessPreparedHistoryCount {
        let raw = await ffi.prepareLoadCount(
            runner: runner,
            ticket: ticket.ffi,
            cancelToken: cancelToken
        )

        return HeadlessPreparedHistoryCount(ffi: raw)
    }

    /// 在主线程同步提交总数统计结果。
    public func commitLoadCount(
        ticket: HeadlessHistoryCountTicket,
        prepared: HeadlessPreparedHistoryCount,
        cancelled: Bool
    ) -> (applied: Bool, count: Int?) {
        let raw = ffi.commitLoadCount(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return (raw.applied, raw.count.map(Int.init))
    }

    /// 在主线程清理提交总数统计取消令牌。
    public func failLoadCount(ticket: HeadlessHistoryCountTicket) {
        ffi.failLoadCount(ticket: ticket.ffi)
    }

    /// 异步统计当前查询下的提交总数（上限 50,000）。
    package func executeLoadCount(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryCountTicket,
        cancelToken: FfiCancelToken
    ) async -> (applied: Bool, count: Int?) {
        let raw = await ffi.executeLoadCount(
            runner: runner,
            ticket: ticket.ffi,
            cancelToken: cancelToken
        )

        return (raw.applied, raw.count.map(Int.init))
    }
}

// MARK: - Private

extension HeadlessHistoryStateEngine {
    /// 转换引用应用结果。
    private static func mapApplyReferences(
        _ raw: FfiHistoryApplyReferencesOutcome
    ) -> HeadlessHistoryApplyReferencesOutcome {
        var conditions: [String: BranchCondition] = [:]

        for item in raw.conditions {
            conditions[item.reference] = BranchCondition(
                reference: item.reference,
                lastUpdated: item.lastUpdated.map(Date.init(timeIntervalSince1970:)),
                missingUpstream: item.missingUpstream,
                isBase: item.isBase
            )
        }

        // swiftformat:disable acronyms
        return HeadlessHistoryApplyReferencesOutcome(
            applied: raw.applied,
            changed: raw.changed,
            shouldReloadCommits: raw.shouldReloadCommits,
            reloadRecords: raw.reloadRecords,
            restoreFailed: raw.restoreFailed,
            selectedReferencesChanged: raw.selectedReferencesChanged,
            selectedReferences: Set(raw.selectedReferences),
            pendingLookupID: raw.pendingLookupId,
            conditions: conditions
        )
        // swiftformat:enable acronyms
    }
}
