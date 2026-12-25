import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Lookup

extension RepositoryHistoryState {
    /// 读出提交在一段历史里的位置：是否排在询问的阈值以内，以及是否在这段历史里。
    static func lookupPosition(
        of id: String,
        roots: [String],
        query: HistoryQuery,
        runner: GitRunner
    ) async throws -> (isWithinThreshold: Bool, isReachable: Bool) {
        let history = RepositoryHistory(runner: runner)
        let position = try await history.position(
            of: id,
            roots: roots,
            query: query,
            limit: slowLookupThreshold
        )

        guard position == nil else {
            return (true, true)
        }

        // 不在前面这些提交里时，再看它是否在这段历史里
        return (false, try await history.contains(id, roots: roots))
    }

    /// 回到历史里的提交之前，先核对它在全部历史里的位置，核对与询问期间视图、列表与选择都不变。
    func confirmLookup(_ id: String, then proceed: @escaping () -> Void) {
        let defaultQuery = HistoryViewSettings(persistence: persistence).query(conditions: [])
        let action = core.confirmLookup(
            id,
            defaultQuery: defaultQuery,
            hasSearchConditions: !searchConditions.isEmpty
        )

        switch action {
        case .proceedImmediately:
            proceed()

        case .releaseAndProceed(let targetID):
            releaseLookup(targetID, proceed)

        case .pendingSnapshot:
            lookupCheckTask?.cancel()
            lookupCheckTask = nil
            pendingLookupCheck = (id, proceed)

        case .checkPosition(let ticket):
            lookupCheckTask?.cancel()
            lookupCheckTask = nil
            pendingLookupCheck = nil

            guard let runner else {
                proceed()
                return
            }

            lookupCheckTask = Task { [weak self] in
                await self?.performLookupCheck(
                    id: id,
                    ticket: ticket,
                    runner: runner,
                    then: proceed
                )
            }
        }
    }

    /// 经窗口询问是否回到排在询问的阈值之后的提交；同意时执行 `agree`，取消时不回调。
    func askSlowLookup(_ id: String, then agree: @escaping () -> Void) {
        onSlowLookup?(ConfirmationRequest(
            prompt: .slowHistoryLookup(
                shortID: String(id.prefix(8)),
                threshold: Self.slowLookupThreshold
            ),
            action: agree
        ))
    }

    /// 作废进行中的核对：取消读取，放弃等着引用的核对，之前的询问不再生效。
    func cancelLookupCheck() {
        lookupCheckTask?.cancel()
        lookupCheckTask = nil
        pendingLookupCheck = nil
        core.cancelLookupCheck()
    }

    /// 在列表内执行位置核对并根据排位结果继续查找或弹窗确认。
    func runPageLookupPositionTask(ticket: HeadlessHistoryLookupCheckTicket) {
        guard let runner else {
            return
        }

        let expectedGeneration = core.snapshot.generation
        isLoading = true

        pageTask = Task { [weak self] in
            await self?.performPageLookupPosition(
                ticket: ticket,
                runner: runner,
                expectedGeneration: expectedGeneration
            )
        }
    }

    /// 处理列表内部查找位置核对结果。
    private func handlePageLookupOutcome(_ outcome: HeadlessHistoryPageLookupOutcome) {
        switch outcome {
        case .stale:
            return

        case .notFound(let shortID):
            lookup = nil

            withEngineSync {
                lookupNotFoundShortID = shortID
            }

        case .loadNextPage(let nextTicket):
            runPageTask(ticket: nextTicket)

        case .askSlowLookup(let id, _, let expectedGeneration):
            lookup = nil

            askSlowLookup(id) { [weak self] in
                guard let self else {
                    return
                }

                let next = core.confirmSlowLookupInList(id, expectedGeneration: expectedGeneration)

                if case .idle = next {
                    return
                }

                lookup = id
                handleContinueLookup(next)
            }
        }
    }

    /// 放行回到这个提交：执行放行的步骤期间记下它，步骤里的 `locate` 见到它就不再核对与询问。
    private func releaseLookup(_ id: String, _ proceed: () -> Void) {
        core.setReleasedLookup(id)

        defer {
            core.setReleasedLookup(nil)
        }

        proceed()
    }

    /// 异步执行慢查找阈值核对并决定直接放行还是先弹窗确认。
    private func performLookupCheck(
        id: String,
        ticket: HeadlessHistoryLookupCheckTicket,
        runner: GitRunner,
        then proceed: @escaping () -> Void
    ) async {
        let core = core

        let prepared = try? await runner.withHistoryFFI { ffiRunner, token in
            try await core.prepareLookupPosition(
                runner: ffiRunner,
                ticket: ticket,
                cancelToken: token
            )
        }

        guard !Task.isCancelled else {
            core.failLookupCheck(ticket: ticket)
            return
        }

        let outcome = core.commitLookupCheck(
            ticket: ticket,
            prepared: prepared,
            cancelled: false
        )

        lookupCheckTask = nil

        switch outcome {
        case .stale:
            return

        case .proceedDirectly:
            proceed()

        case .releaseAndProceed(let targetID):
            releaseLookup(targetID, proceed)

        case .askSlowLookup(let request, _):
            askSlowLookup(id) { [weak self] in
                guard let self, core.isLookupCheckCurrent(request) else {
                    return
                }

                releaseLookup(id, proceed)
            }
        }
    }

    /// 异步执行列表内部位置核对并根据结果同步翻页状态。
    private func performPageLookupPosition(
        ticket: HeadlessHistoryLookupCheckTicket,
        runner: GitRunner,
        expectedGeneration: Int
    ) async {
        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.prepareLookupPosition(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard !Task.isCancelled else {
                _ = core.failPageLookupPosition(ticket: ticket, cancelled: true)
                return
            }

            let outcome = core.commitPageLookupPosition(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            isLoading = core.snapshot.isLoading
            pageTask = nil
            handlePageLookupOutcome(outcome)
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failPageLookupPosition(ticket: ticket, cancelled: cancelled)

            guard
                stillValid,
                !cancelled,
                core.snapshot.generation == expectedGeneration
            else { return }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
            lookup = nil
            isLoading = false
            pageTask = nil
        }
    }
}
