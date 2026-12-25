import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Paging & Detail Execution

extension HeadlessFileHistoryStateEngine {
    /// 同步申请下一页加载票据。
    public func prepareNextPage() -> HeadlessFileHistoryNextPageTicket? {
        ffi.prepareNextPage().map(HeadlessFileHistoryNextPageTicket.init(ffi:))
    }

    /// 在后台线程读取文件历史下一页，不持锁修改状态机。
    package func prepareNextPageRead(
        runner: FfiGitRunner,
        ticket: HeadlessFileHistoryNextPageTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedFileHistoryNextPage {
        do {
            let raw = try await ffi.prepareNextPageRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedFileHistoryNextPage(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交文件历史下一页并追加到提交存储。
    public func commitNextPageRead(
        ticket: HeadlessFileHistoryNextPageTicket,
        prepared: HeadlessPreparedFileHistoryNextPage,
        cancelled: Bool
    ) -> HeadlessFileHistoryNextPageOutcome {
        let outcome = ffi.commitNextPageRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        let decoded = outcome.page.map {
            HistoryCommit.decode(from: $0.rawBytes, records: $0.records)
        } ?? []

        return HeadlessFileHistoryNextPageOutcome(
            applied: outcome.applied,
            sliceOffset: Int(outcome.sliceOffset),
            sliceCount: Int(outcome.sliceCount),
            hasMore: outcome.hasMore,
            commits: decoded
        )
    }

    /// 在主线程同步处理文件历史下一页失败或取消。
    public func failNextPageRead(ticket: HeadlessFileHistoryNextPageTicket) -> Bool {
        ffi.failNextPageRead(ticket: ticket.ffi)
    }

    /// 异步执行下一页加载并追加到提交存储。
    package func executeNextPage(
        runner: FfiGitRunner,
        ticket: HeadlessFileHistoryNextPageTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessFileHistoryNextPageOutcome {
        do {
            let outcome = try await ffi.executeNextPage(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            let decoded = outcome.page.map {
                HistoryCommit.decode(from: $0.rawBytes, records: $0.records)
            } ?? []

            return HeadlessFileHistoryNextPageOutcome(
                applied: outcome.applied,
                sliceOffset: Int(outcome.sliceOffset),
                sliceCount: Int(outcome.sliceCount),
                hasMore: outcome.hasMore,
                commits: decoded
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 同步准备加载当前选中提交详情。
    public func prepareLoadDetail(
        showLarge: Bool = false,
        records: Bool = true,
        refreshing: Bool = false
    ) -> (cleared: Bool, ticket: HeadlessFileHistoryDetailTicket?) {
        let outcome = ffi.prepareLoadDetail(
            showLarge: showLarge,
            records: records,
            refreshing: refreshing
        )

        return (outcome.cleared, outcome.ticket.map(HeadlessFileHistoryDetailTicket.init(ffi:)))
    }

    /// 在后台线程读取所选提交详情，不持锁修改状态机。
    package func prepareDetailRead(
        runner: FfiGitRunner,
        ticket: HeadlessFileHistoryDetailTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedFileHistoryDetail {
        do {
            let raw = try await ffi.prepareDetailRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedFileHistoryDetail(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交所选提交详情读取结果。
    public func commitDetailRead(
        ticket: HeadlessFileHistoryDetailTicket,
        prepared: HeadlessPreparedFileHistoryDetail,
        cancelled: Bool
    ) throws -> HeadlessFileHistoryDetailOutcome {
        do {
            let outcome = try ffi.commitDetailRead(
                ticket: ticket.ffi,
                prepared: prepared.ffi,
                cancelled: cancelled
            )

            // swiftformat:disable:next acronyms
            let commitID = outcome.commitId

            return HeadlessFileHistoryDetailOutcome(
                applied: outcome.applied,
                commitID: commitID,
                target: outcome.target.map(FileHistoryTarget.init(ffi:)),
                switchedToDiff: outcome.switchedToDiff,
                diffModified: outcome.diffModified,
                diff: outcome.diff.map(CommitDiff.init(ffi:)),
                contentModified: outcome.contentModified,
                content: outcome.content.map(FileRevisionContent.init(ffi:)),
                failureCleared: outcome.failureCleared,
                directoryOpened: outcome.directoryOpened
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步处理所选提交详情失败或取消。
    public func failDetailRead(ticket: HeadlessFileHistoryDetailTicket, cancelled: Bool) -> Bool {
        ffi.failDetailRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行所选提交详情读取。
    package func executeLoadDetail(
        runner: FfiGitRunner,
        ticket: HeadlessFileHistoryDetailTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessFileHistoryDetailOutcome {
        do {
            let outcome = try await ffi.executeLoadDetail(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            // swiftformat:disable:next acronyms
            let commitID = outcome.commitId

            return HeadlessFileHistoryDetailOutcome(
                applied: outcome.applied,
                commitID: commitID,
                target: outcome.target.map(FileHistoryTarget.init(ffi:)),
                switchedToDiff: outcome.switchedToDiff,
                diffModified: outcome.diffModified,
                diff: outcome.diff.map(CommitDiff.init(ffi:)),
                contentModified: outcome.contentModified,
                content: outcome.content.map(FileRevisionContent.init(ffi:)),
                failureCleared: outcome.failureCleared,
                directoryOpened: outcome.directoryOpened
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 为时间线可见行申请对象能力准备票据。
    package func prepareTarget(commitID: String) -> FfiFileHistoryTargetTicket? {
        // swiftformat:disable:next acronyms
        ffi.prepareTarget(commitId: commitID)
    }

    /// 在后台线程读取时间线行对象能力，不持锁修改状态机。
    package func prepareTargetRead(
        runner: FfiGitRunner,
        ticket: FfiFileHistoryTargetTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedFileHistoryTarget {
        do {
            let raw = try await ffi.prepareTargetRead(
                runner: runner,
                ticket: ticket,
                cancelToken: cancelToken
            )

            return HeadlessPreparedFileHistoryTarget(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交时间线行对象能力。
    package func commitTargetRead(
        ticket: FfiFileHistoryTargetTicket,
        prepared: HeadlessPreparedFileHistoryTarget,
        cancelled: Bool
    ) -> FileHistoryTarget? {
        ffi.commitTargetRead(ticket: ticket, prepared: prepared.ffi, cancelled: cancelled)
            .map(FileHistoryTarget.init(ffi:))
    }

    /// 在主线程清理时间线行对象能力取消令牌。
    package func failTargetRead(ticket: FfiFileHistoryTargetTicket) -> Bool {
        ffi.failTargetRead(ticket: ticket)
    }

    /// 异步执行时间线行对象能力读取。
    package func executePrepareTarget(
        runner: FfiGitRunner,
        ticket: FfiFileHistoryTargetTicket,
        cancelToken: FfiCancelToken
    ) async throws -> FileHistoryTarget? {
        do {
            let target = try await ffi.executePrepareTarget(
                runner: runner,
                ticket: ticket,
                cancelToken: cancelToken
            )

            return target.map(FileHistoryTarget.init(ffi:))
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }
}
