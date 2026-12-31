import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Execution & Two-Phase Commit

extension HeadlessStashStateEngine {
    /// 发起一次储藏列表刷新（具备单飞守卫）。
    public func beginRefresh() -> HeadlessStashRefreshTicket? {
        ffi.beginRefresh().map(HeadlessStashRefreshTicket.init(ffi:))
    }

    /// 在后台线程读取储藏列表，不持锁修改状态机。
    package func prepareRefreshRead(
        runner: FfiGitRunner,
        ticket: HeadlessStashRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedStashRefresh {
        do {
            let raw = try await ffi.prepareRefreshRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedStashRefresh(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交储藏列表读取结果。
    public func commitRefreshRead(
        ticket: HeadlessStashRefreshTicket,
        prepared: HeadlessPreparedStashRefresh,
        cancelled: Bool
    ) -> HeadlessStashRefreshOutcome {
        let raw = ffi.commitRefreshRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        // swiftformat:disable acronyms
        return HeadlessStashRefreshOutcome(
            applied: raw.applied,
            entries: raw.entries.map(StashEntry.init(ffi:)),
            selectedIDs: raw.selectedIds.map {
                StashEntry.SelectionID(index: Int($0.index), id: $0.id)
            },
            selectionChanged: raw.selectionChanged
        )
        // swiftformat:enable acronyms
    }

    /// 在主线程同步处理储藏列表刷新失败或取消。
    public func failRefreshRead(ticket: HeadlessStashRefreshTicket, cancelled: Bool) -> Bool {
        ffi.failRefreshRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行储藏列表读取。
    package func executeRefresh(
        runner: FfiGitRunner,
        ticket: HeadlessStashRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessStashRefreshOutcome {
        let raw: FfiStashRefreshOutcome

        do {
            raw = try await ffi.executeRefresh(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        // swiftformat:disable acronyms
        return HeadlessStashRefreshOutcome(
            applied: raw.applied,
            entries: raw.entries.map(StashEntry.init(ffi:)),
            selectedIDs: raw.selectedIds.map {
                StashEntry.SelectionID(index: Int($0.index), id: $0.id)
            },
            selectionChanged: raw.selectionChanged
        )
        // swiftformat:enable acronyms
    }

    /// 为当前单选储藏准备详情加载票据。
    public func beginLoadChanges() -> HeadlessStashChangesTicket? {
        ffi.beginLoadChanges().map(HeadlessStashChangesTicket.init(ffi:))
    }

    /// 在后台线程读取储藏变更集，不持锁修改状态机。
    package func prepareChangesRead(
        runner: FfiGitRunner,
        ticket: HeadlessStashChangesTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedStashChanges {
        do {
            let raw = try await ffi.prepareChangesRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedStashChanges(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交储藏变更集读取结果。
    public func commitChangesRead(
        ticket: HeadlessStashChangesTicket,
        prepared: HeadlessPreparedStashChanges,
        cancelled: Bool
    ) -> HeadlessStashChangesOutcome {
        let raw = ffi.commitChangesRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return HeadlessStashChangesOutcome(
            applied: raw.applied,
            commit: raw.commit.map(HistoryCommit.init(ffi:)),
            changes: raw.changes.map(StashFileChange.init(ffi:)),
            expandedPaths: Set(raw.expandedPaths),
            autoExpandPaths: raw.autoExpandPaths
        )
    }

    /// 在主线程同步处理储藏变更集失败或取消。
    public func failChangesRead(ticket: HeadlessStashChangesTicket, cancelled: Bool) -> Bool {
        ffi.failChangesRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步并发读取储藏提交元信息与变更文件清单。
    package func executeLoadChanges(
        runner: FfiGitRunner,
        ticket: HeadlessStashChangesTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessStashChangesOutcome {
        let raw: FfiStashChangesOutcome

        do {
            raw = try await ffi.executeLoadChanges(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        return HeadlessStashChangesOutcome(
            applied: raw.applied,
            commit: raw.commit.map(HistoryCommit.init(ffi:)),
            changes: raw.changes.map(StashFileChange.init(ffi:)),
            expandedPaths: Set(raw.expandedPaths),
            autoExpandPaths: raw.autoExpandPaths
        )
    }

    /// 申请单文件补丁加载票据。
    public func beginLoadDiff(path: String, showLarge: Bool = false) -> HeadlessStashDiffTicket? {
        ffi.beginLoadDiff(path: path, showLarge: showLarge)
            .map(HeadlessStashDiffTicket.init(ffi:))
    }

    /// 在后台线程读取储藏单文件补丁，不持锁修改状态机。
    package func prepareDiffRead(
        runner: FfiGitRunner,
        ticket: HeadlessStashDiffTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedStashDiff {
        do {
            let raw = try await ffi.prepareDiffRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedStashDiff(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交储藏单文件补丁。
    public func commitDiffRead(
        ticket: HeadlessStashDiffTicket,
        prepared: HeadlessPreparedStashDiff,
        cancelled: Bool
    ) throws -> HeadlessStashDiffOutcome {
        do {
            let raw = try ffi.commitDiffRead(
                ticket: ticket.ffi,
                prepared: prepared.ffi,
                cancelled: cancelled
            )

            return HeadlessStashDiffOutcome(
                applied: raw.applied,
                path: raw.path,
                diff: raw.diff.map(CommitDiff.init(ffi:)),
                loadingRemoved: raw.loadingRemoved
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步处理储藏单文件补丁失败或取消。
    public func failDiffRead(
        ticket: HeadlessStashDiffTicket,
        cancelled: Bool = false
    ) -> HeadlessStashDiffFailOutcome {
        let raw = ffi.failDiffRead(ticket: ticket.ffi, cancelled: cancelled)

        return HeadlessStashDiffFailOutcome(
            loadingRemoved: raw.loadingRemoved,
            shouldReport: raw.shouldReport
        )
    }

    /// 异步执行单文件补丁读取。
    package func executeLoadDiff(
        runner: FfiGitRunner,
        ticket: HeadlessStashDiffTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessStashDiffOutcome {
        let raw: FfiStashDiffOutcome

        do {
            raw = try await ffi.executeLoadDiff(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        return HeadlessStashDiffOutcome(
            applied: raw.applied,
            path: raw.path,
            diff: raw.diff.map(CommitDiff.init(ffi:)),
            loadingRemoved: raw.loadingRemoved
        )
    }
}
