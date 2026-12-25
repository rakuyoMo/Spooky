import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessSubmoduleRefreshTicket

/// 子模块清单与概况刷新票据。
public struct HeadlessSubmoduleRefreshTicket: Sendable {
    /// 底层 Rust 刷新票据。
    package let ffi: FfiSubmoduleRefreshTicket

    /// 发起时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 包装底层票据。
    package init(ffi: FfiSubmoduleRefreshTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessPreparedSubmoduleRefresh

/// 在后台并发读取完成的子模块清单与概况不透明句柄。
public struct HeadlessPreparedSubmoduleRefresh: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedSubmoduleRefresh

    /// 读取到的子模块列表（供表现层记录 Activity 变更）。
    public var items: [Submodule] {
        ffi.items().map(Submodule.init(ffi:))
    }

    /// 读取到的已检出子模块概况映射（供表现层记录 Activity 变更）。
    public var summaries: [String: SubmoduleSummary] {
        ffi.summaries().mapValues(SubmoduleSummary.init(ffi:))
    }

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedSubmoduleRefresh) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessSubmoduleRefreshOutcome

/// 子模块清单与概况刷新结果。
public struct HeadlessSubmoduleRefreshOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 最新子模块列表。
    public let items: [Submodule]

    /// 已检出子模块工作区概况映射。
    public let summaries: [String: SubmoduleSummary]

    /// 已检出子模块可检出版本映射。
    public let revisions: [String: [SubmoduleRevision]]

    /// 父仓库工作区绝对路径。
    public let superproject: String?
}

// MARK: - HeadlessSubmoduleStateSnapshot

/// 子模块状态只读快照。
public struct HeadlessSubmoduleStateSnapshot: Sendable, Equatable {
    /// 第一次清单读取是否已完成。
    public let isLoaded: Bool

    /// 详情里选中的子模块路径。
    public let selectedPath: String?

    /// 父仓库工作区绝对路径。
    public let superproject: String?

    /// 当前子模块数量。
    public let itemCount: Int

    /// 引擎总代次。
    public let generation: Int

    /// 单调递增的状态修订号。
    public let revision: UInt64
}

// MARK: - HeadlessSubmoduleStateEngine

/// 子模块清单、工作区概况与父仓库位置无头状态机：薄桥接至 Rust ``FfiSubmoduleStateEngine``。
@MainActor
public final class HeadlessSubmoduleStateEngine {
    /// 底层 Rust 子模块状态机。
    package let ffi: FfiSubmoduleStateEngine

    /// 当前全部子模块列表。
    public var items: [Submodule] {
        ffi.items().map(Submodule.init(ffi:))
    }

    /// 已检出子模块工作区概况映射。
    public var summaries: [String: SubmoduleSummary] {
        ffi.summaries().mapValues(SubmoduleSummary.init(ffi:))
    }

    /// 已检出子模块可检出版本映射。
    public var revisions: [String: [SubmoduleRevision]] {
        ffi.revisions().mapValues { $0.map(SubmoduleRevision.init(ffi:)) }
    }

    /// 当前详情里选中的子模块。
    public var selected: Submodule? {
        ffi.selected().map(Submodule.init(ffi:))
    }

    /// 已初始化、写入前后用于比对指针的子模块列表。
    public var initialized: [Submodule] {
        ffi.initialized().map(Submodule.init(ffi:))
    }

    /// 当前只读状态快照。
    public var snapshot: HeadlessSubmoduleStateSnapshot {
        let raw = ffi.snapshot()

        return HeadlessSubmoduleStateSnapshot(
            isLoaded: raw.isLoaded,
            selectedPath: raw.selectedPath,
            superproject: raw.superproject,
            itemCount: Int(raw.itemCount),
            generation: Int(raw.generation),
            revision: raw.revision
        )
    }

    /// 创建独立的子模块无头状态机。
    public init() {
        ffi = FfiSubmoduleStateEngine()
    }

    /// 使用既有 Rust 子模块状态机构造无头封装。
    package init(ffi: FfiSubmoduleStateEngine) {
        self.ffi = ffi
    }

    /// 检查给定代次是否仍与当前代次一致。
    public func isGenerationCurrent(_ generation: UInt64) -> Bool {
        ffi.isGenerationCurrent(generation: generation)
    }

    /// 更新当前选中的子模块路径。
    @discardableResult
    public func setSelectedPath(_ path: String?) -> Bool {
        ffi.setSelectedPath(path: path)
    }

    /// 发起一次子模块清单与概况刷新（具备单飞守卫）。
    public func beginRefresh() -> HeadlessSubmoduleRefreshTicket? {
        ffi.beginRefresh().map(HeadlessSubmoduleRefreshTicket.init(ffi:))
    }

    /// 在后台线程并发读取子模块清单与概况，不持锁修改状态机。
    package func prepareRefreshRead(
        runner: FfiGitRunner,
        ticket: HeadlessSubmoduleRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedSubmoduleRefresh {
        do {
            let raw = try await ffi.prepareRefreshRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedSubmoduleRefresh(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交子模块清单与概况刷新结果。
    public func commitRefreshRead(
        ticket: HeadlessSubmoduleRefreshTicket,
        prepared: HeadlessPreparedSubmoduleRefresh,
        cancelled: Bool
    ) -> HeadlessSubmoduleRefreshOutcome {
        let raw = ffi.commitRefreshRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return HeadlessSubmoduleRefreshOutcome(
            applied: raw.applied,
            items: raw.items.map(Submodule.init(ffi:)),
            summaries: raw.summaries.mapValues(SubmoduleSummary.init(ffi:)),
            revisions: raw.revisions.mapValues { $0.map(SubmoduleRevision.init(ffi:)) },
            superproject: raw.superproject
        )
    }

    /// 在主线程同步处理子模块刷新失败或取消。
    public func failRefreshRead(ticket: HeadlessSubmoduleRefreshTicket, cancelled: Bool) -> Bool {
        ffi.failRefreshRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步并发读取子模块清单、父仓库与详情概况。
    package func executeRefresh(
        runner: FfiGitRunner,
        ticket: HeadlessSubmoduleRefreshTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessSubmoduleRefreshOutcome {
        let raw: FfiSubmoduleRefreshOutcome

        do {
            raw = try await ffi.executeRefresh(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        return HeadlessSubmoduleRefreshOutcome(
            applied: raw.applied,
            items: raw.items.map(Submodule.init(ffi:)),
            summaries: raw.summaries.mapValues(SubmoduleSummary.init(ffi:)),
            revisions: raw.revisions.mapValues { $0.map(SubmoduleRevision.init(ffi:)) },
            superproject: raw.superproject
        )
    }

    /// 写入前取消在途读取并递增代次。
    public func suspend() {
        ffi.suspend()
    }

    /// 关闭仓库时清除全部子模块状态。
    public func close() {
        ffi.close()
    }
}
