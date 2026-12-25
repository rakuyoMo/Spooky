import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Execution & Two-Phase Commit

extension HeadlessRevisionComparisonEngine {
    /// 同步申请比较提交分页加载票据。
    public func prepareLoadCommits(query: HistoryQuery?) -> HeadlessComparisonCommitsTicket? {
        ffi.prepareLoadCommits(query: query?.toFfiQuery())
            .map(HeadlessComparisonCommitsTicket.init(ffi:))
    }

    /// 在后台线程读取比较提交分页，不持锁修改状态机。
    package func prepareCommitsRead(
        runner: FfiGitRunner,
        ticket: HeadlessComparisonCommitsTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedComparisonCommits {
        do {
            let raw = try await ffi.prepareCommitsRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedComparisonCommits(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交比较提交分页读取结果。
    public func commitCommitsRead(
        ticket: HeadlessComparisonCommitsTicket,
        prepared: HeadlessPreparedComparisonCommits,
        cancelled: Bool
    ) -> HeadlessComparisonCommitsPageOutcome {
        Self.mapCommitsOutcome(
            ffi.commitCommitsRead(
                ticket: ticket.ffi,
                prepared: prepared.ffi,
                cancelled: cancelled
            )
        )
    }

    /// 在主线程同步处理比较提交分页失败或取消。
    public func failCommitsRead(ticket: HeadlessComparisonCommitsTicket) -> Bool {
        ffi.failCommitsRead(ticket: ticket.ffi)
    }

    /// 按既定票据异步加载比较提交分页。
    package func executeLoadCommits(
        runner: FfiGitRunner,
        ticket: HeadlessComparisonCommitsTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessComparisonCommitsPageOutcome {
        do {
            let outcome = try await ffi.executeLoadCommits(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return Self.mapCommitsOutcome(outcome)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 便捷入口：加载下一页比较提交。
    package func loadCommits(
        runner: FfiGitRunner,
        query: HistoryQuery?,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> HeadlessComparisonCommitsPageOutcome {
        do {
            let outcome = try await ffi.loadCommits(
                runner: runner,
                query: query?.toFfiQuery(),
                cancelToken: cancelToken
            )

            return Self.mapCommitsOutcome(outcome)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 同步申请比较变更集读取票据。
    public func prepareLoadChanges() -> HeadlessComparisonChangesTicket? {
        ffi.prepareLoadChanges()
            .map(HeadlessComparisonChangesTicket.init(ffi:))
    }

    /// 在后台线程读取比较变更集，不持锁修改状态机。
    package func prepareChangesRead(
        runner: FfiGitRunner,
        ticket: HeadlessComparisonChangesTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedComparisonChanges {
        do {
            let raw = try await ffi.prepareChangesRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedComparisonChanges(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交比较变更集读取结果并结算自动展开。
    public func commitChangesRead(
        ticket: HeadlessComparisonChangesTicket,
        prepared: HeadlessPreparedComparisonChanges,
        cancelled: Bool
    ) -> HeadlessComparisonChangesOutcome {
        Self.mapChangesOutcome(
            ffi.commitChangesRead(
                ticket: ticket.ffi,
                prepared: prepared.ffi,
                cancelled: cancelled
            )
        )
    }

    /// 在主线程同步处理比较变更集失败或取消。
    public func failChangesRead(ticket: HeadlessComparisonChangesTicket) -> Bool {
        ffi.failChangesRead(ticket: ticket.ffi)
    }

    /// 按既定票据异步加载比较变更集并结算自动展开。
    package func executeLoadChanges(
        runner: FfiGitRunner,
        ticket: HeadlessComparisonChangesTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessComparisonChangesOutcome {
        do {
            let outcome = try await ffi.executeLoadChanges(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return Self.mapChangesOutcome(outcome)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 便捷入口：读取比较变更集。
    package func loadChanges(
        runner: FfiGitRunner,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> HeadlessComparisonChangesOutcome {
        do {
            let outcome = try await ffi.loadChanges(runner: runner, cancelToken: cancelToken)
            return Self.mapChangesOutcome(outcome)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 同步申请单文件比较补丁加载票据。
    public func prepareLoadDiff(path: String, showLarge: Bool) -> HeadlessComparisonDiffTicket? {
        ffi.prepareLoadDiff(path: path, showLarge: showLarge)
            .map(HeadlessComparisonDiffTicket.init(ffi:))
    }

    /// 在后台线程读取单文件比较补丁，不持锁修改状态机。
    package func prepareDiffRead(
        runner: FfiGitRunner,
        ticket: HeadlessComparisonDiffTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedComparisonDiff {
        do {
            let raw = try await ffi.prepareDiffRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedComparisonDiff(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交单文件比较补丁。
    public func commitDiffRead(
        ticket: HeadlessComparisonDiffTicket,
        prepared: HeadlessPreparedComparisonDiff,
        cancelled: Bool
    ) throws -> CommitDiff? {
        do {
            let raw = try ffi.commitDiffRead(
                ticket: ticket.ffi,
                prepared: prepared.ffi,
                cancelled: cancelled
            )

            return raw.map(CommitDiff.init(ffi:))
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步处理单文件比较补丁失败或取消。
    public func failDiffRead(ticket: HeadlessComparisonDiffTicket) -> Bool {
        ffi.failDiffRead(ticket: ticket.ffi)
    }

    /// 按需读取单个文件的比较补丁。
    package func loadDiff(
        runner: FfiGitRunner,
        path: String,
        showLarge: Bool,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> CommitDiff? {
        do {
            let raw = try await ffi.loadDiff(
                runner: runner,
                path: path,
                showLarge: showLarge,
                cancelToken: cancelToken
            )

            return raw.map(CommitDiff.init(ffi:))
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }
}
