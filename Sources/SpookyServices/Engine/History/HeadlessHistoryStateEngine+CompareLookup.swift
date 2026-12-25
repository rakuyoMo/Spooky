import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Base Comparison & Lookup

extension HeadlessHistoryStateEngine {
    /// 是否启用了 Compare Branches 偏好开关。
    public var comparesBranches: Bool {
        ffi.comparesBranches()
    }

    /// 当前单选且指向提交的本地分支。
    public var selectedLocalBranch: RepositoryReference? {
        ffi.selectedLocalBranch().map(EngineFFI.fromFFI)
    }

    /// 所选分支的默认基准分支。
    public func defaultBase(for branch: RepositoryReference) -> RepositoryReference? {
        ffi.defaultBase(branch: EngineFFI.toFFI(branch)).map(EngineFFI.fromFFI)
    }

    /// 选择 Compare to 基准分支并准备重新比较。
    public func selectComparisonBase(_ id: String) -> HeadlessHistoryComparisonTicket? {
        // swiftformat:disable:next acronyms
        ffi.selectComparisonBase(baseId: id)
            .map(HeadlessHistoryComparisonTicket.init(ffi:))
    }

    /// 根据当前选择与开关准备基准 / 父分支比较票据。
    public func prepareBaseComparison() -> HeadlessHistoryComparisonTicket? {
        ffi.prepareBaseComparison()
            .map(HeadlessHistoryComparisonTicket.init(ffi:))
    }

    /// 在后台线程读取分支基准 / 父分支比较，不持锁修改状态机。
    package func prepareComparisonRead(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryComparisonTicket,
        cancelToken: FfiCancelToken
    ) async -> HeadlessPreparedHistoryComparison {
        let raw = await ffi.prepareComparisonRead(
            runner: runner,
            ticket: ticket.ffi,
            cancelToken: cancelToken
        )

        return HeadlessPreparedHistoryComparison(ffi: raw)
    }

    /// 在主线程同步提交分支基准 / 父分支比较结果并更新 `parentCommit` 位标记。
    public func commitComparisonRead(
        ticket: HeadlessHistoryComparisonTicket,
        prepared: HeadlessPreparedHistoryComparison,
        cancelled: Bool
    ) -> (
        applied: Bool,
        baseComparison: HeadlessHistoryBaseComparison?,
        parentComparison: HeadlessHistoryBaseComparison?
    ) {
        let raw = ffi.commitComparisonRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return (
            raw.applied,
            raw.baseComparison.map(HeadlessHistoryBaseComparison.init(ffi:)),
            raw.parentComparison.map(HeadlessHistoryBaseComparison.init(ffi:))
        )
    }

    /// 在主线程清理分支比较取消令牌。
    public func failComparisonRead(ticket: HeadlessHistoryComparisonTicket) {
        ffi.failComparisonRead(ticket: ticket.ffi)
    }

    /// 异步执行基准 / 父分支比较并更新 `parentCommit` 位标记。
    package func executeLoadComparison(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryComparisonTicket,
        cancelToken: FfiCancelToken
    ) async -> (
        applied: Bool,
        baseComparison: HeadlessHistoryBaseComparison?,
        parentComparison: HeadlessHistoryBaseComparison?
    ) {
        let raw = await ffi.executeLoadComparison(
            runner: runner,
            ticket: ticket.ffi,
            cancelToken: cancelToken
        )

        return (
            raw.applied,
            raw.baseComparison.map(HeadlessHistoryBaseComparison.init(ffi:)),
            raw.parentComparison.map(HeadlessHistoryBaseComparison.init(ffi:))
        )
    }

    /// 回到历史提交前同步核对是否需要读取排位。
    public func confirmLookup(
        _ id: String,
        defaultQuery: HistoryQuery,
        hasSearchConditions: Bool
    ) -> HeadlessHistoryLookupCheckAction {
        let raw = ffi.confirmLookup(
            id: id,
            defaultQuery: defaultQuery.toFfiQuery(),
            hasSearchConditions: hasSearchConditions
        )

        switch raw {
        case .proceedImmediately:
            return .proceedImmediately

        case .releaseAndProceed(let resolvedID):
            return .releaseAndProceed(id: resolvedID)

        case .pendingSnapshot:
            return .pendingSnapshot

        case .checkPosition(let ticket):
            return .checkPosition(ticket: HeadlessHistoryLookupCheckTicket(ffi: ticket))
        }
    }

    /// 在后台线程查询提交排位与可达性，不持锁修改状态机。
    package func prepareLookupPosition(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryLookupCheckTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedHistoryLookupPosition {
        do {
            let raw = try await ffi.prepareLookupPosition(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedHistoryLookupPosition(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交 `confirmLookup` 位置核对结果。
    public func commitLookupCheck(
        ticket: HeadlessHistoryLookupCheckTicket,
        prepared: HeadlessPreparedHistoryLookupPosition?,
        cancelled: Bool
    ) -> HeadlessHistoryLookupPositionOutcome {
        let raw = ffi.commitLookupCheck(
            ticket: ticket.ffi,
            prepared: prepared?.ffi,
            cancelled: cancelled
        )

        switch raw {
        case .stale:
            return .stale

        case .proceedDirectly:
            return .proceedDirectly

        case .releaseAndProceed(let id):
            return .releaseAndProceed(id: id)

        case .askSlowLookup(let request, let shortID):
            return .askSlowLookup(request: request, shortID: shortID)
        }
    }

    /// 在主线程清理位置核对取消令牌。
    public func failLookupCheck(ticket: HeadlessHistoryLookupCheckTicket) {
        ffi.failLookupCheck(ticket: ticket.ffi)
    }

    /// 异步执行 `confirmLookup` 发放的位置核对票据。
    package func executeLookupCheck(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryLookupCheckTicket,
        cancelToken: FfiCancelToken
    ) async -> HeadlessHistoryLookupPositionOutcome {
        let raw = await ffi.executeLookupCheck(
            runner: runner,
            ticket: ticket.ffi,
            cancelToken: cancelToken
        )

        switch raw {
        case .stale:
            return .stale

        case .proceedDirectly:
            return .proceedDirectly

        case .releaseAndProceed(let id):
            return .releaseAndProceed(id: id)

        case .askSlowLookup(let request, let shortID):
            return .askSlowLookup(request: request, shortID: shortID)
        }
    }

    /// 检查给定位置核对请求序号是否仍为最新。
    public func isLookupCheckCurrent(_ request: UInt64) -> Bool {
        ffi.isLookupCheckCurrent(request: request)
    }

    /// 在主线程同步提交列表内部查找位置核对结果。
    public func commitPageLookupPosition(
        ticket: HeadlessHistoryLookupCheckTicket,
        prepared: HeadlessPreparedHistoryLookupPosition,
        cancelled: Bool
    ) -> HeadlessHistoryPageLookupOutcome {
        let raw = ffi.commitPageLookupPosition(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        switch raw {
        case .stale:
            return .stale

        case .notFound(let shortID):
            return .notFound(shortID: shortID)

        case .loadNextPage(let pageTicket):
            return .loadNextPage(ticket: HeadlessHistoryPageTicket(ffi: pageTicket))

        case .askSlowLookup(let id, let shortID, let generation):
            return .askSlowLookup(id: id, shortID: shortID, generation: generation)
        }
    }

    /// 在主线程同步处理列表内部查找位置核对失败或取消。
    public func failPageLookupPosition(
        ticket: HeadlessHistoryLookupCheckTicket,
        cancelled: Bool
    ) -> Bool {
        ffi.failPageLookupPosition(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行列表内部查找位置核对。
    package func executePageLookupPosition(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryLookupCheckTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessHistoryPageLookupOutcome {
        do {
            let raw = try await ffi.executePageLookupPosition(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            switch raw {
            case .stale:
                return .stale

            case .notFound(let shortID):
                return .notFound(shortID: shortID)

            case .loadNextPage(let pageTicket):
                return .loadNextPage(ticket: HeadlessHistoryPageTicket(ffi: pageTicket))

            case .askSlowLookup(let id, let shortID, let generation):
                return .askSlowLookup(id: id, shortID: shortID, generation: generation)
            }
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 用户在列表慢查找弹窗同意后恢复查找并续载 1000 条。
    public func confirmSlowLookupInList(
        _ id: String,
        expectedGeneration: UInt64
    ) -> HeadlessHistoryContinueLookupAction {
        Self.mapContinueLookup(
            ffi.confirmSlowLookupInList(id: id, expectedGeneration: expectedGeneration)
        )
    }

    /// 标记或清除正在放行的提交哈希。
    public func setReleasedLookup(_ id: String?) {
        ffi.setReleasedLookup(id: id)
    }

    /// 作废进行中的位置核对。
    public func cancelLookupCheck() {
        ffi.cancelLookupCheck()
    }

    /// 推进查找流程并返回下一步动作。
    public func continueLookup() -> HeadlessHistoryContinueLookupAction {
        Self.mapContinueLookup(ffi.continueLookup())
    }

    /// 在历史中定位指定提交。
    public func locate(
        _ id: String,
        hasSearchConditions: Bool
    ) -> HeadlessHistoryLocateOutcome {
        Self.mapLocateOutcome(
            ffi.locate(id: id, hasSearchConditions: hasSearchConditions)
        )
    }

    /// 从文件视图回到指定提交并打开整页详情。
    public func revealCommit(
        _ commit: HistoryCommit,
        hasSearchConditions: Bool
    ) -> HeadlessHistoryLocateOutcome {
        Self.mapLocateOutcome(
            ffi.revealCommit(commit: commit.ffiValue, hasSearchConditions: hasSearchConditions)
        )
    }

    /// 清空未找到提交短哈希提示。
    public func clearLookupNotFound() {
        ffi.clearLookupNotFound()
    }

    /// 列表滚动到目标提交后清空 `scrollTarget`。
    public func clearScrollTarget() {
        ffi.clearScrollTarget()
    }
}

// MARK: - Private

extension HeadlessHistoryStateEngine {
    /// 转换 `locate` / `revealCommit` 结果。
    private static func mapLocateOutcome(
        _ raw: FfiHistoryLocateOutcome
    ) -> HeadlessHistoryLocateOutcome {
        HeadlessHistoryLocateOutcome(
            referencesOutcome: raw.referencesOutcome.map(Self.mapSelectReferences),
            shouldReloadCommits: raw.shouldReloadCommits,

            // swiftformat:disable:next acronyms
            selectedIDsChanged: raw.selectedIdsChanged,
            shouldLoadChanges: raw.shouldLoadChanges,
            continueLookupAction: Self.mapContinueLookup(raw.continueLookupAction)
        )
    }
}
