import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessWorktreeRefreshTicket

/// 工作树清单刷新票据。
public struct HeadlessWorktreeRefreshTicket: Sendable {
    /// 底层 Rust 刷新票据。
    package let ffi: FfiWorktreeRefreshTicket

    /// 发起时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 包装底层票据。
    package init(ffi: FfiWorktreeRefreshTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessPreparedWorktreeRefresh

/// 在后台读取完成的工作树清单不透明句柄。
public struct HeadlessPreparedWorktreeRefresh: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedWorktreeRefresh

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedWorktreeRefresh) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessWorktreeRefreshOutcome

/// 工作树清单刷新结果。
public struct HeadlessWorktreeRefreshOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 最新全部工作树列表。
    public let items: [Worktree]
}

// MARK: - HeadlessWorktreeStateSnapshot

/// 工作树状态只读快照。
public struct HeadlessWorktreeStateSnapshot: Sendable, Equatable {
    /// 第一次清单读取是否已完成。
    public let isLoaded: Bool

    /// 详情中选中的工作树路径。
    public let selectedPath: String?

    /// 当前全部工作树条数。
    public let itemCount: Int

    /// 引擎总代次。
    public let generation: Int

    /// 单调递增的状态修订号。
    public let revision: UInt64
}

// MARK: - HeadlessWorktreeStateEngine

/// 工作树清单过滤、分支映射与单飞刷新无头状态机：薄桥接至 Rust ``FfiWorktreeStateEngine``。
@MainActor
public final class HeadlessWorktreeStateEngine {
    /// 底层 Rust 工作树状态机。
    package let ffi: FfiWorktreeStateEngine

    /// 当前全部工作树列表。
    public var items: [Worktree] {
        ffi.items().map(EngineFFI.fromFFI)
    }

    /// 除本窗口仓库之外的非裸工作树（按名称自然升序）。
    public var others: [Worktree] {
        ffi.others().map(EngineFFI.fromFFI)
    }

    /// 当前详情里选中的工作树。
    public var selected: Worktree? {
        ffi.selected().map(EngineFFI.fromFFI)
    }

    /// 在别的工作树里检出的分支：完整引用名对应那个工作树。
    public var branchWorktrees: [String: Worktree] {
        ffi.branchWorktrees().mapValues(EngineFFI.fromFFI)
    }

    /// 当前只读状态快照。
    public var snapshot: HeadlessWorktreeStateSnapshot {
        let raw = ffi.snapshot()

        return HeadlessWorktreeStateSnapshot(
            isLoaded: raw.isLoaded,
            selectedPath: raw.selectedPath,
            itemCount: Int(raw.itemCount),
            generation: Int(raw.generation),
            revision: raw.revision
        )
    }

    /// 创建独立的工作树无头状态机。
    public init() {
        ffi = FfiWorktreeStateEngine()
    }

    /// 使用既有 Rust 工作树状态机构造无头封装。
    package init(ffi: FfiWorktreeStateEngine) {
        self.ffi = ffi
    }

    /// 过滤当前仓库之外的非裸工作树并按末段目录名自然升序排列（单一事实源）。
    public nonisolated static func others(of items: [Worktree]) -> [Worktree] {
        ffiWorktreesOthersOf(items: items.map(EngineFFI.toFFI)).map(EngineFFI.fromFFI)
    }

    /// 检查给定代次是否仍与当前代次一致。
    public func isGenerationCurrent(_ generation: UInt64) -> Bool {
        ffi.isGenerationCurrent(generation: generation)
    }

    /// 更新当前选中的工作树路径。
    @discardableResult
    public func setSelectedPath(_ path: String?) -> Bool {
        ffi.setSelectedPath(path: path)
    }

    /// 发起一次工作树清单刷新（具备单飞守卫）。
    public func beginRefresh() -> HeadlessWorktreeRefreshTicket? {
        ffi.beginRefresh().map(HeadlessWorktreeRefreshTicket.init(ffi:))
    }

    /// 在后台线程读取工作树清单，不持锁修改状态机。
    package func prepareRefreshRead(
        runner: FfiGitRunner,
        ticket: HeadlessWorktreeRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedWorktreeRefresh {
        do {
            let raw = try await ffi.prepareRefreshRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedWorktreeRefresh(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapReferenceReadError(error)
        }
    }

    /// 在主线程同步提交工作树清单刷新结果。
    public func commitRefreshRead(
        ticket: HeadlessWorktreeRefreshTicket,
        prepared: HeadlessPreparedWorktreeRefresh,
        cancelled: Bool
    ) -> HeadlessWorktreeRefreshOutcome {
        let raw = ffi.commitRefreshRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return HeadlessWorktreeRefreshOutcome(
            applied: raw.applied,
            items: raw.items.map(EngineFFI.fromFFI)
        )
    }

    /// 在主线程同步处理工作树刷新失败或取消。
    public func failRefreshRead(ticket: HeadlessWorktreeRefreshTicket, cancelled: Bool) -> Bool {
        ffi.failRefreshRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行工作树清单读取。
    package func executeRefresh(
        runner: FfiGitRunner,
        ticket: HeadlessWorktreeRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessWorktreeRefreshOutcome {
        let raw: FfiWorktreeRefreshOutcome

        do {
            raw = try await ffi.executeRefresh(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapReferenceReadError(error)
        }

        return HeadlessWorktreeRefreshOutcome(
            applied: raw.applied,
            items: raw.items.map(EngineFFI.fromFFI)
        )
    }

    /// 写入前取消在途读取并递增代次。
    public func suspend() {
        ffi.suspend()
    }

    /// 关闭仓库时清除全部工作树状态。
    public func close() {
        ffi.close()
    }
}
