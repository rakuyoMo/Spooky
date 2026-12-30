import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessNestedRepositoryRefreshTicket

/// 嵌套仓库清单刷新票据。
public struct HeadlessNestedRepositoryRefreshTicket: Sendable {
    /// 底层 Rust 刷新票据。
    package let ffi: FfiNestedRepositoryRefreshTicket

    /// 发起时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 包装底层票据。
    package init(ffi: FfiNestedRepositoryRefreshTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessPreparedNestedRepositoryRefresh

/// 在后台读取完成的嵌套仓库清单不透明句柄。
public struct HeadlessPreparedNestedRepositoryRefresh: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedNestedRepositoryRefresh

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedNestedRepositoryRefresh) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessNestedRepositoryRefreshOutcome

/// 嵌套仓库清单刷新结果。
public struct HeadlessNestedRepositoryRefreshOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 按相对路径自然升序排列的最新嵌套仓库列表。
    public let items: [NestedRepository]
}

// MARK: - HeadlessNestedRepositoryStateSnapshot

/// 嵌套仓库状态只读快照。
public struct HeadlessNestedRepositoryStateSnapshot: Sendable, Equatable {
    /// 第一次清单读取是否已完成。
    public let isLoaded: Bool

    /// 详情中选中的嵌套仓库相对路径。
    public let selectedPath: String?

    /// 当前全部嵌套仓库条数。
    public let itemCount: Int

    /// 引擎总代次。
    public let generation: Int

    /// 单调递增的状态修订号。
    public let revision: UInt64
}

// MARK: - HeadlessNestedRepositoryStateEngine

/// 嵌套仓库清单、详情选区与单飞刷新无头状态机：薄桥接至 Rust ``FfiNestedRepositoryStateEngine``。
@MainActor
public final class HeadlessNestedRepositoryStateEngine {
    /// 底层 Rust 嵌套仓库状态机。
    package let ffi: FfiNestedRepositoryStateEngine

    /// 当前全部嵌套仓库列表（按相对路径自然升序）。
    public var items: [NestedRepository] {
        ffi.items().map(EngineFFI.fromFFI)
    }

    /// 当前详情里选中的嵌套仓库；不存在时为 nil。
    public var selected: NestedRepository? {
        ffi.selected().map(EngineFFI.fromFFI)
    }

    /// 当前只读状态快照。
    public var snapshot: HeadlessNestedRepositoryStateSnapshot {
        let raw = ffi.snapshot()

        return HeadlessNestedRepositoryStateSnapshot(
            isLoaded: raw.isLoaded,
            selectedPath: raw.selectedPath,
            itemCount: Int(raw.itemCount),
            generation: Int(raw.generation),
            revision: raw.revision
        )
    }

    /// 创建独立的嵌套仓库无头状态机。
    public init() {
        ffi = FfiNestedRepositoryStateEngine()
    }

    /// 使用既有 Rust 嵌套仓库状态机构造无头封装。
    package init(ffi: FfiNestedRepositoryStateEngine) {
        self.ffi = ffi
    }

    /// 检查给定代次是否仍与当前代次一致。
    public func isGenerationCurrent(_ generation: UInt64) -> Bool {
        ffi.isGenerationCurrent(generation: generation)
    }

    /// 更新当前选中的嵌套仓库相对路径。
    @discardableResult
    public func setSelectedPath(_ path: String?) -> Bool {
        ffi.setSelectedPath(path: path)
    }

    /// 发起一次嵌套仓库清单刷新（具备单飞守卫）。
    public func beginRefresh() -> HeadlessNestedRepositoryRefreshTicket? {
        ffi.beginRefresh().map(HeadlessNestedRepositoryRefreshTicket.init(ffi:))
    }

    /// 在后台线程读取嵌套仓库清单，不持锁修改状态机。
    package func prepareRefreshRead(
        runner: FfiGitRunner,
        ticket: HeadlessNestedRepositoryRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedNestedRepositoryRefresh {
        do {
            let raw = try await ffi.prepareRefreshRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedNestedRepositoryRefresh(ffi: raw)
        } catch {
            // 统一将底层 FfiHistoryError 转换为领域层错误，避免 FFI 错误类型外泄。
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交嵌套仓库清单刷新结果。
    public func commitRefreshRead(
        ticket: HeadlessNestedRepositoryRefreshTicket,
        prepared: HeadlessPreparedNestedRepositoryRefresh,
        cancelled: Bool
    ) -> HeadlessNestedRepositoryRefreshOutcome {
        let raw = ffi.commitRefreshRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return HeadlessNestedRepositoryRefreshOutcome(
            applied: raw.applied,
            items: raw.items.map(EngineFFI.fromFFI)
        )
    }

    /// 在主线程同步处理嵌套仓库刷新失败或取消。
    public func failRefreshRead(ticket: HeadlessNestedRepositoryRefreshTicket, cancelled: Bool) -> Bool {
        ffi.failRefreshRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行嵌套仓库清单读取。
    package func executeRefresh(
        runner: FfiGitRunner,
        ticket: HeadlessNestedRepositoryRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessNestedRepositoryRefreshOutcome {
        let raw: FfiNestedRepositoryRefreshOutcome

        do {
            raw = try await ffi.executeRefresh(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )
        } catch {
            // 统一将底层 FfiHistoryError 转换为领域层错误，避免 FFI 错误类型外泄。
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        return HeadlessNestedRepositoryRefreshOutcome(
            applied: raw.applied,
            items: raw.items.map(EngineFFI.fromFFI)
        )
    }

    /// 写入前取消在途读取并递增代次。
    public func suspend() {
        ffi.suspend()
    }

    /// 关闭仓库时清除全部嵌套仓库状态。
    public func close() {
        ffi.close()
    }
}
