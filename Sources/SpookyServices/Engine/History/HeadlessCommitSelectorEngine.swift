import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessCommitSelectorTicket

/// 版本选择器分页读取的不透明票据。
public struct HeadlessCommitSelectorTicket: Sendable {
    /// 底层 Rust 分页票据。
    package let ffi: FfiCommitSelectorTicket

    /// 包装 Rust FFI 分页票据。
    package init(ffi: FfiCommitSelectorTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedCommitSelectorPage

/// 在后台读取完成的版本选择器分页不透明句柄。
public struct HeadlessPreparedCommitSelectorPage: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedCommitSelectorPage

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedCommitSelectorPage) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessCommitSelectorPageOutcome

/// 版本选择器单次分页加载结果。
public struct HeadlessCommitSelectorPageOutcome: Sendable, Equatable {
    /// 结果是否已被当前代数采纳；为 `false` 表示已过期或被取消。
    public let applied: Bool

    /// 本次新增或覆盖的提交列表。
    public let commits: [HistoryCommit]

    /// 是否覆盖已有第 0 页。
    public let replacesExisting: Bool

    /// 更新后的高亮提交哈希。
    public let highlightedID: String?

    /// 是否仍有下一页提交。
    public let hasMore: Bool
}

// MARK: - HeadlessCommitSelectorSnapshot

/// 版本选择器只读标量快照。
public struct HeadlessCommitSelectorSnapshot: Sendable, Equatable {
    /// 已加载提交总数。
    public let commitCount: Int

    /// 是否仍有下一页提交。
    public let hasMore: Bool

    /// 是否正在读取分页。
    public let isLoading: Bool

    /// 当前高亮提交哈希。
    public let highlightedID: String?
}

// MARK: - HeadlessCommitSelectorEngine

/// 整页提交详情版本选择器的无头状态机：薄桥接至 Rust ``FfiCommitSelectorEngine``。
@MainActor
public final class HeadlessCommitSelectorEngine {
    /// 第一页与每次续载的条数。
    public static let pageSize = 50

    /// 底层 Rust 版本选择器状态机。
    package let ffi: FfiCommitSelectorEngine

    /// 当前只读标量快照。
    public var snapshot: HeadlessCommitSelectorSnapshot {
        let raw = ffi.snapshot()

        // swiftformat:disable:next acronyms
        return HeadlessCommitSelectorSnapshot(
            commitCount: Int(raw.commitCount),
            hasMore: raw.hasMore,
            isLoading: raw.isLoading,

            // swiftformat:disable:next acronyms
            highlightedID: raw.highlightedId
        )
    }

    /// 创建版本选择器无头状态机。
    public init() {
        ffi = FfiCommitSelectorEngine()
    }

    /// 打开版本选择器并绑定起点 `HEAD`。
    public func open(head: String?) {
        ffi.open(head: head)
    }

    /// 更新修剪后的搜索文本；实际变化时返回 `true`。
    public func setSearchText(_ text: String) -> Bool {
        ffi.setSearchText(text: text)
    }

    /// 设置当前高亮提交哈希。
    public func setHighlightedID(_ id: String?) {
        // swiftformat:disable:next acronyms
        ffi.setHighlightedId(id: id)
    }

    /// 在已加载列表中夹紧移动高亮并返回更新后的提交哈希。
    public func moveHighlight(by offset: Int) -> String? {
        ffi.moveHighlight(offset: Int32(clamping: offset))
    }

    /// 同步取消在途分页并清空已加载提交。
    public func prepareReload() {
        ffi.prepareReload()
    }

    /// 同步申请第 0 页加载票据。
    public func beginFirstPage() -> HeadlessCommitSelectorTicket {
        HeadlessCommitSelectorTicket(ffi: ffi.beginFirstPage())
    }

    /// 同步申请下一页加载票据。
    public func beginNextPage() -> HeadlessCommitSelectorTicket? {
        ffi.beginNextPage().map(HeadlessCommitSelectorTicket.init(ffi:))
    }

    /// 在后台线程读取版本选择器分页，不持锁修改状态机。
    package func preparePageRead(
        runner: FfiGitRunner,
        ticket: HeadlessCommitSelectorTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedCommitSelectorPage {
        do {
            let raw = try await ffi.preparePageRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedCommitSelectorPage(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交版本选择器分页加载结果。
    public func commitPageRead(
        ticket: HeadlessCommitSelectorTicket,
        prepared: HeadlessPreparedCommitSelectorPage,
        cancelled: Bool
    ) -> HeadlessCommitSelectorPageOutcome {
        Self.mapOutcome(
            ffi.commitPageRead(ticket: ticket.ffi, prepared: prepared.ffi, cancelled: cancelled)
        )
    }

    /// 在主线程同步处理版本选择器分页失败或取消。
    public func failPageRead(ticket: HeadlessCommitSelectorTicket) -> Bool {
        ffi.failPageRead(ticket: ticket.ffi)
    }

    /// 按既定票据执行分页加载。
    package func executePage(
        runner: FfiGitRunner,
        ticket: HeadlessCommitSelectorTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessCommitSelectorPageOutcome {
        do {
            let outcome = try await ffi.executePage(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return Self.mapOutcome(outcome)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 从第 0 页重新加载提交列表。
    package func reload(
        runner: FfiGitRunner,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> HeadlessCommitSelectorPageOutcome {
        do {
            let outcome = try await ffi.reload(runner: runner, cancelToken: cancelToken)
            return Self.mapOutcome(outcome)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 续载下一页提交列表。
    package func loadNextPage(
        runner: FfiGitRunner,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> HeadlessCommitSelectorPageOutcome {
        do {
            let outcome = try await ffi.loadNextPage(runner: runner, cancelToken: cancelToken)
            return Self.mapOutcome(outcome)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 按偏移与数量切片读取已缓存提交。
    public func commitsSlice(offset: Int, limit: Int) -> HistoryPage {
        let page = ffi.commitsSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )

        return HistoryPage(
            commits: HistoryCommit.decode(from: page.rawBytes, records: page.records),
            hasMore: page.hasMore
        )
    }

    /// 关闭选择器并清空所有状态。
    public func close() {
        ffi.close()
    }
}

// MARK: - Private

extension HeadlessCommitSelectorEngine {
    /// 将 Rust FFI 分页结果解码为无头结果模型。
    private static func mapOutcome(
        _ outcome: FfiCommitSelectorPageOutcome
    ) -> HeadlessCommitSelectorPageOutcome {
        let commits = HistoryCommit.decode(
            from: outcome.page.rawBytes,
            records: outcome.page.records
        )

        return HeadlessCommitSelectorPageOutcome(
            applied: outcome.applied,
            commits: commits,
            replacesExisting: outcome.replacesExisting,

            // swiftformat:disable:next acronyms
            highlightedID: outcome.highlightedId,
            hasMore: outcome.hasMore
        )
    }
}
