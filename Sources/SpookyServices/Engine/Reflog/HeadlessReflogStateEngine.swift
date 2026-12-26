import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessReflogPageTicket

/// 引用日志分页读取票据。
public struct HeadlessReflogPageTicket: Sendable {
    /// 底层 Rust 分页票据。
    package let ffi: FfiReflogPageTicket

    /// 发起时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 目标引用名。
    public var reference: String { ffi.reference() }

    /// 生效的搜索关键词。
    public var query: String { ffi.query() }

    /// 跳过的记录数。
    public var offset: Int { Int(ffi.offset()) }

    /// 本页最多读取的记录数。
    public var limit: Int { Int(ffi.limit()) }

    /// 是否为从头重读。
    public var isReload: Bool { ffi.isReload() }

    /// 包装底层票据。
    package init(ffi: FfiReflogPageTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessPreparedReflogPage

/// 在后台读取完成的引用日志分页不透明句柄。
public struct HeadlessPreparedReflogPage: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedReflogPage

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedReflogPage) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessReflogPageOutcome

/// 引用日志分页读取结果。
public struct HeadlessReflogPageOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 是否为从头重读（`false` 表示续载下一页增量切片）。
    public let isReload: Bool

    /// 解码后的当前页记录（续载时仅含新追加的增量切片）。
    public let entries: [ReflogEntry]

    /// 是否仍有下一页。
    public let hasMore: Bool

    /// 重读后选中的记录 `id`。
    public let selectedID: Int?

    /// 重读后选中记录对应的提交。
    public let selectedCommit: HistoryCommit?

    /// `selectedID` 是否发生变化。
    public let selectedIDChanged: Bool

    /// 是否应刷新右栏 `detail`。
    public let shouldRefreshDetail: Bool
}

// MARK: - HeadlessReflogStateSnapshot

/// 引用日志状态只读快照。
public struct HeadlessReflogStateSnapshot: Sendable, Equatable {
    /// 当前绑定的仓库位置。
    public let location: RepositoryLocation?

    /// 当前所看的引用。
    public let reference: String

    /// 当前生效的搜索文字。
    public let query: String

    /// 已加载记录条数。
    public let entryCount: Int

    /// 是否仍有下一页。
    public let hasMore: Bool

    /// 是否正在读取一页。
    public let isLoading: Bool

    /// 第一页是否已读到。
    public let isLoaded: Bool

    /// 当前选中记录 `id`。
    public let selectedID: Int?

    /// 当前选中记录对应的提交。
    public let selectedCommit: HistoryCommit?

    /// 引擎总代次。
    public let generation: Int

    /// 单调递增的状态修订号。
    public let revision: UInt64
}

// MARK: - HeadlessReflogStateEngine

/// 引用日志紧凑 104 字节分页缓冲、搜索与右栏提交详情组合的无头状态机：薄桥接至 Rust ``FfiReflogStateEngine``。
@MainActor
public final class HeadlessReflogStateEngine {
    /// 每页读取的记录数（30）。
    public static let pageSize = Int(ffiReflogPageSize())

    /// 底层 Rust 引用日志状态机。
    package let ffi: FfiReflogStateEngine

    /// 右栏复用的提交详情无头状态机。
    public let detail: HeadlessHistoryStateEngine

    /// 当前只读状态快照。
    public var snapshot: HeadlessReflogStateSnapshot {
        Self.mapSnapshot(ffi.snapshot())
    }

    /// 创建独立的引用日志无头状态机。
    public init(persistence: any PersistencePort = InMemoryPersistence()) {
        let engine = FfiReflogStateEngine(persistence: PersistencePortBridge(persistence: persistence))
        ffi = engine
        detail = HeadlessHistoryStateEngine(ffi: engine.detail())
    }

    /// 使用既有 Rust 引用日志状态机构造无头封装。
    package init(ffi: FfiReflogStateEngine) {
        self.ffi = ffi
        detail = HeadlessHistoryStateEngine(ffi: ffi.detail())
    }

    /// 更新右栏详情子引擎的持久化端口。
    public func setPersistence(_ persistence: any PersistencePort) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffi.setFilePersistence(persistence: fileStore.ffi)
        } else {
            ffi.setPersistence(persistence: PersistencePortBridge(persistence: persistence))
        }
    }

    /// 检查给定代次是否仍与当前代次一致。
    public func isGenerationCurrent(_ generation: UInt64) -> Bool {
        ffi.isGenerationCurrent(generation: generation)
    }

    /// 按需分页切片读取紧凑 104 字节引用日志缓冲。
    public func entriesSlice(offset: Int, limit: Int) -> ReflogPage {
        let page = ffi.entriesSlice(
            offset: UInt64(max(0, offset)),
            limit: UInt64(max(0, limit))
        )

        return ReflogPage(
            entries: ReflogEntry.decode(from: page.rawBytes, records: page.records),
            hasMore: page.hasMore
        )
    }

    /// 更新当前选中的记录 `id`，返回 `(是否变化, 对应的提交)`。
    public func setSelectedID(_ id: Int?) -> (changed: Bool, commit: HistoryCommit?) {
        // swiftformat:disable:next acronyms
        let raw = ffi.setSelectedId(id: id.map { UInt64(max(0, $0)) })
        return (raw.changed, raw.commit.map(HistoryCommit.init(ffi:)))
    }

    /// 打开或重载仓库的 Reflog。
    public func openOrReload(location: RepositoryLocation) -> HeadlessReflogPageTicket {
        HeadlessReflogPageTicket(
            ffi: ffi.openOrReload(location: EngineFFI.toFFI(location))
        )
    }

    /// 切换所看引用并准备从头读取第一页。
    public func showReference(_ reference: String) -> HeadlessReflogPageTicket? {
        ffi.showReference(reference: reference).map(HeadlessReflogPageTicket.init(ffi:))
    }

    /// 更新搜索文字并准备从头读取第一页。
    public func search(_ text: String) -> HeadlessReflogPageTicket? {
        ffi.search(text: text).map(HeadlessReflogPageTicket.init(ffi:))
    }

    /// 按当前条件准备重读。
    public func reload() -> HeadlessReflogPageTicket {
        HeadlessReflogPageTicket(ffi: ffi.reload())
    }

    /// 准备续载下一页（30 条）。
    public func loadNextPage() -> HeadlessReflogPageTicket? {
        ffi.loadNextPage().map(HeadlessReflogPageTicket.init(ffi:))
    }

    /// 在后台线程读取引用日志分页，不持锁修改状态机。
    package func preparePageRead(
        runner: FfiGitRunner,
        ticket: HeadlessReflogPageTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedReflogPage {
        do {
            let raw = try await ffi.preparePageRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedReflogPage(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交引用日志分页读取结果。
    public func commitPageRead(
        ticket: HeadlessReflogPageTicket,
        prepared: HeadlessPreparedReflogPage,
        cancelled: Bool
    ) -> HeadlessReflogPageOutcome {
        let raw = ffi.commitPageRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        // swiftformat:disable acronyms
        return HeadlessReflogPageOutcome(
            applied: raw.applied,
            isReload: raw.isReload,
            entries: ReflogEntry.decode(from: raw.page.rawBytes, records: raw.page.records),
            hasMore: raw.hasMore,
            selectedID: raw.selectedId.map(Int.init),
            selectedCommit: raw.selectedCommit.map(HistoryCommit.init(ffi:)),
            selectedIDChanged: raw.selectedIdChanged,
            shouldRefreshDetail: raw.shouldRefreshDetail
        )
        // swiftformat:enable acronyms
    }

    /// 在主线程同步处理引用日志分页失败或取消。
    public func failPageRead(ticket: HeadlessReflogPageTicket, cancelled: Bool) -> Bool {
        ffi.failPageRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行引用日志分页读取并在 104 字节紧凑缓冲切片上解码新增或重读结果。
    package func executePage(
        runner: FfiGitRunner,
        ticket: HeadlessReflogPageTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessReflogPageOutcome {
        let raw: FfiReflogPageOutcome

        do {
            raw = try await ffi.executePage(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        // swiftformat:disable acronyms
        return HeadlessReflogPageOutcome(
            applied: raw.applied,
            isReload: raw.isReload,
            entries: ReflogEntry.decode(from: raw.page.rawBytes, records: raw.page.records),
            hasMore: raw.hasMore,
            selectedID: raw.selectedId.map(Int.init),
            selectedCommit: raw.selectedCommit.map(HistoryCommit.init(ffi:)),
            selectedIDChanged: raw.selectedIdChanged,
            shouldRefreshDetail: raw.shouldRefreshDetail
        )
        // swiftformat:enable acronyms
    }

    /// 写入前取消在途读取并挂起右栏详情。
    public func suspend() {
        ffi.suspend()
    }

    /// 关闭仓库时清空引用日志状态与右栏详情。
    public func close() {
        ffi.close()
    }
}

// MARK: - Private Snapshot Mapping

extension HeadlessReflogStateEngine {
    /// 转换 Rust 引用日志状态只读快照。
    private static func mapSnapshot(
        _ raw: FfiReflogStateSnapshot
    ) -> HeadlessReflogStateSnapshot {
        // swiftformat:disable acronyms
        HeadlessReflogStateSnapshot(
            location: raw.location.map(EngineFFI.fromFFI),
            reference: raw.reference,
            query: raw.query,
            entryCount: Int(raw.entryCount),
            hasMore: raw.hasMore,
            isLoading: raw.isLoading,
            isLoaded: raw.isLoaded,
            selectedID: raw.selectedId.map(Int.init),
            selectedCommit: raw.selectedCommit.map(HistoryCommit.init(ffi:)),
            generation: Int(raw.generation),
            revision: raw.revision
        )
        // swiftformat:enable acronyms
    }
}
