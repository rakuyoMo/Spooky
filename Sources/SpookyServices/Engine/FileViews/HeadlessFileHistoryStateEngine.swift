import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessFileHistoryFirstPageTicket

/// 文件历史首屏加载与刷新重读票据。
public struct HeadlessFileHistoryFirstPageTicket: Sendable {
    /// 底层 Rust 首屏读取票据。
    package let ffi: FfiFileHistoryFirstPageTicket

    /// 发起时的引擎代次。
    public var generation: Int { Int(ffi.generation()) }

    /// 请求路径。
    public var path: String { ffi.path() }

    /// 固定起点 `HEAD` 哈希。
    public var head: String { ffi.head() }

    /// 是否记入 Activity。
    public var records: Bool { ffi.records() }

    /// 是否为后台刷新重读。
    public var refreshing: Bool { ffi.refreshing() }

    /// 包装底层票据。
    package init(ffi: FfiFileHistoryFirstPageTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessFileHistoryReloadPrepareOutcome

/// 准备重载文件历史时间线的同步结算结果。
public struct HeadlessFileHistoryReloadPrepareOutcome: Sendable {
    /// 是否为后台刷新重读。
    public let refreshing: Bool

    /// 非刷新模式下是否同步清空了旧列表。
    public let cleared: Bool

    /// 路径为空导致无需读取。
    public let noTarget: Bool

    /// 仓库还没有 `HEAD` 提交。
    public let headMissing: Bool

    /// 空仓库结算时选中提交是否变化。
    public let selectedIDChanged: Bool

    /// 首屏读取票据。
    public let ticket: HeadlessFileHistoryFirstPageTicket?
}

// MARK: - HeadlessFileHistoryResolvedRootOutcome

/// 解析路径与筛选起点后的中间结果。
public struct HeadlessFileHistoryResolvedRootOutcome: Sendable, Equatable {
    /// 规范化后的树中路径。
    public let resolvedPath: String

    /// 在 `HEAD` 中查到的树条目（若有）。
    public let entry: TreeEntry?

    /// 有效起点哈希。
    public let root: String?

    /// 是否为按提交哈希筛选的单条查询模式。
    public let isHashLookup: Bool
}

// MARK: - HeadlessFileHistoryFirstPageOutcome

/// 文件历史首屏应用完成后的结果摘要。
public struct HeadlessFileHistoryFirstPageOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 规范化后的当前路径。
    public let path: String

    /// 是否为子模块条目。
    public let isSubmodule: Bool

    /// 提交列表是否相对既有内容发生实质变化。
    public let commitsModified: Bool

    /// 若列表发生实质变化，解码后的新提交列表。
    public let commits: [HistoryCommit]?

    /// 是否仍有下一页提交。
    public let hasMore: Bool

    /// 符合筛选条件的总提交数。
    public let totalCount: Int

    /// 选中提交是否发生变化。
    public let selectedIDChanged: Bool

    /// 结算后的选中提交完整哈希。
    public let selectedID: String?

    /// 是否需要在后台静默刷新当前选中提交的详情。
    public let detailRefreshing: Bool

    /// 是否应立即加载选中提交的详情。
    public let shouldLoadDetail: Bool

    /// 本次详情重读是否记入 Activity。
    public let detailRecords: Bool
}

// MARK: - HeadlessFileHistoryNextPageTicket

/// 文件历史下一页加载票据。
public struct HeadlessFileHistoryNextPageTicket: Sendable {
    /// 底层 Rust 下一页票据。
    package let ffi: FfiFileHistoryNextPageTicket

    /// 包装底层票据。
    package init(ffi: FfiFileHistoryNextPageTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessPreparedFileHistoryNextPage

/// 在后台读取完成的文件历史下一页不透明句柄。
public struct HeadlessPreparedFileHistoryNextPage: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedFileHistoryNextPage

    /// 本次读取到的提交条数。
    public var sliceCount: Int {
        Int(ffi.sliceCount())
    }

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedFileHistoryNextPage) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedFileHistoryDetail

/// 在后台读取完成的文件历史详情不透明句柄。
public struct HeadlessPreparedFileHistoryDetail: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedFileHistoryDetail

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedFileHistoryDetail) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedFileHistoryTarget

/// 在后台读取完成的时间线行对象能力不透明句柄。
public struct HeadlessPreparedFileHistoryTarget: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedFileHistoryTarget

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedFileHistoryTarget) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessFileHistoryNextPageOutcome

/// 文件历史下一页应用结果。
public struct HeadlessFileHistoryNextPageOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 新增提交在缓存中的起始下标。
    public let sliceOffset: Int

    /// 新增提交条数。
    public let sliceCount: Int

    /// 是否仍有下一页提交。
    public let hasMore: Bool

    /// 解码后的新增提交列表。
    public let commits: [HistoryCommit]
}

// MARK: - HeadlessFileHistoryDetailTicket

/// 文件历史详情读取票据。
public struct HeadlessFileHistoryDetailTicket: Sendable {
    /// 底层 Rust 详情票据。
    package let ffi: FfiFileHistoryDetailTicket

    /// 所选提交完整哈希。
    public var commitID: String {
        // swiftformat:disable:next acronyms
        ffi.commitId()
    }

    /// 本次读取的详情模式。
    public var mode: FileHistoryDetailMode { FileHistoryDetailMode(ffi: ffi.mode()) }

    /// 是否记入 Activity。
    public var records: Bool { ffi.records() }

    /// 是否为后台刷新重读。
    public var refreshing: Bool { ffi.refreshing() }

    /// 包装底层票据。
    package init(ffi: FfiFileHistoryDetailTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessFileHistoryDetailOutcome

/// 文件历史详情加载结果摘要。
public struct HeadlessFileHistoryDetailOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 所属提交完整哈希。
    public let commitID: String

    /// 所选提交的对象能力。
    public let target: FileHistoryTarget?

    /// 是否从 `Raw` 自动切回 `Diff`。
    public let switchedToDiff: Bool

    /// 单文件补丁是否变化。
    public let diffModified: Bool

    /// 更新后的单文件补丁。
    public let diff: CommitDiff?

    /// 文件原文是否变化。
    public let contentModified: Bool

    /// 更新后的文件原文。
    public let content: FileRevisionContent?

    /// 是否清除了先前的详情失败状态。
    public let failureCleared: Bool

    /// 目录详情是否打开了新的提交或新变更集。
    public let directoryOpened: Bool
}

// MARK: - HeadlessFileHistoryStateSnapshot

/// 文件历史无头状态机只读快照。
public struct HeadlessFileHistoryStateSnapshot: Sendable, Equatable {
    /// 引擎总代次。
    public let generation: Int

    /// 单调递增的状态修订号。
    public let revision: UInt64

    /// 当前打开的规范化路径。
    public let path: String?

    /// 时间线固定的 `HEAD` 提交哈希。
    public let head: String?

    /// 是否为子模块条目。
    public let isSubmodule: Bool

    /// 已加载的提交数量。
    public let loadedCommitCount: Int

    /// 符合条件的提交总数。
    public let totalCount: Int?

    /// 是否仍有下一页提交。
    public let hasMore: Bool

    /// 时间线是否正在读取。
    public let isLoading: Bool

    /// 进行中的读取是否为后台刷新。
    public let isRefreshingCommits: Bool

    /// 搜索匹配范围。
    public let scope: FileHistoryFilter.Scope

    /// 搜索关键词。
    public let searchText: String

    /// 当前选中的提交完整哈希。
    public let selectedID: String?

    /// 当前选中的提交记录。
    public let selectedCommit: HistoryCommit?

    /// 详情显示模式。
    public let detailMode: FileHistoryDetailMode

    /// 详情是否正在读取。
    public let isLoadingDetail: Bool

    /// 详情是否处于失败状态。
    public let hasDetailFailure: Bool

    /// 是否存在已加载的详情补丁。
    public let hasDiff: Bool

    /// 是否存在已加载的详情原文。
    public let hasContent: Bool

    /// 是否记入读取 Activity。
    public let recordsReads: Bool
}

// MARK: - HeadlessFileHistoryStateEngine

/// 单文件与目录文件历史主状态机：薄桥接至 Rust ``FfiFileHistoryStateEngine``。
@MainActor
public final class HeadlessFileHistoryStateEngine {
    /// 底层 Rust 文件历史状态机。
    package let ffi: FfiFileHistoryStateEngine

    /// 组合的目录文件历史无头状态机。
    public let directory: HeadlessFileHistoryDirectoryEngine

    /// 当前只读状态快照。
    public var snapshot: HeadlessFileHistoryStateSnapshot {
        Self.mapSnapshot(ffi.snapshot())
    }

    /// 全部已缓存的提交对象能力映射。
    public var targets: [String: FileHistoryTarget] {
        ffi.targets().mapValues(FileHistoryTarget.init(ffi:))
    }

    /// 当前选中提交的单文件补丁。
    public var diff: CommitDiff? {
        try? ffi.diff().map(CommitDiff.init(ffi:))
    }

    /// 当前选中提交的文件原文。
    public var content: FileRevisionContent? {
        ffi.content().map(FileRevisionContent.init(ffi:))
    }

    /// 当前选中提交的单文件纯值补丁描述符。
    public var detailDescriptor: CommitFileDiffDescriptor? {
        guard let raw = ffi.detailDescriptor() else {
            return nil
        }

        // swiftformat:disable:next acronyms
        return CommitFileDiffDescriptor(commit: raw.commitId, file: CommitFileChange(ffi: raw.file))
    }

    /// 创建独立的文件历史无头状态机。
    public init(persistence: any PersistencePort = InMemoryPersistence()) {
        let engine = FfiFileHistoryStateEngine(persistence: PersistencePortBridge(persistence: persistence))
        ffi = engine
        directory = HeadlessFileHistoryDirectoryEngine(ffi: engine.directory())
    }

    /// 使用既有 Rust 文件历史状态机构造无头封装。
    package init(ffi: FfiFileHistoryStateEngine) {
        self.ffi = ffi
        directory = HeadlessFileHistoryDirectoryEngine(ffi: ffi.directory())
    }

    /// 更新持久化端口。
    public func setPersistence(_ persistence: any PersistencePort) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffi.setFilePersistence(persistence: fileStore.ffi)
        } else {
            ffi.setPersistence(persistence: PersistencePortBridge(persistence: persistence))
        }
    }

    /// 按需切片读取已缓存提交。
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

    /// 查询指定提交已缓存的对象能力。
    public func target(for commitID: String) -> FileHistoryTarget? {
        // swiftformat:disable:next acronyms
        ffi.target(commitId: commitID).map(FileHistoryTarget.init(ffi:))
    }

    /// 打开文件或目录历史并签发首屏加载票据。
    public func open(_ path: String, head: String?) -> HeadlessFileHistoryReloadPrepareOutcome {
        Self.mapReloadPrepare(ffi.open(path: path, head: head))
    }

    /// `HEAD` 变化时触发后台刷新重读。
    public func update(head: String?, records: Bool = true) -> HeadlessFileHistoryReloadPrepareOutcome? {
        ffi.updateHead(head: head, records: records).map(Self.mapReloadPrepare)
    }

    /// 更新搜索范围，返回是否发生实际变化。
    @discardableResult
    public func setScope(_ scope: FileHistoryFilter.Scope) -> Bool {
        ffi.setScope(scope: scope.ffiValue)
    }

    /// 更新生效搜索关键词，返回是否发生实际变化。
    @discardableResult
    public func setSearchText(_ text: String) -> Bool {
        ffi.setSearchText(text: text)
    }

    /// 更新选中提交完整哈希，返回是否发生实际变化。
    @discardableResult
    public func setSelectedID(_ id: String?) -> Bool {
        // swiftformat:disable:next acronyms
        ffi.setSelectedId(id: id)
    }

    /// 更新详情显示模式，返回是否发生实际变化。
    @discardableResult
    public func setDetailMode(_ mode: FileHistoryDetailMode) -> Bool {
        ffi.setDetailMode(mode: mode.ffiValue)
    }

    /// 同步准备重载时间线第一页与提交总数。
    public func prepareReload(records: Bool = true, refreshing: Bool = false) -> HeadlessFileHistoryReloadPrepareOutcome {
        Self.mapReloadPrepare(ffi.prepareReload(records: records, refreshing: refreshing))
    }

    /// 异步解析树中真实存储路径与筛选起点哈希。
    package func executeResolveRoot(
        runner: FfiGitRunner,
        ticket: HeadlessFileHistoryFirstPageTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessFileHistoryResolvedRootOutcome {
        do {
            let outcome = try await ffi.executeResolveRoot(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessFileHistoryResolvedRootOutcome(
                resolvedPath: outcome.resolvedPath,
                entry: outcome.entry.map(TreeEntry.init(ffi:)),
                root: outcome.root,
                isHashLookup: outcome.isHashLookup
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 异步读取首屏分页原始数据。
    package func executeFirstPageRaw(
        runner: FfiGitRunner,
        ticket: HeadlessFileHistoryFirstPageTicket,
        resolvedPath: String,
        root: String,
        isHashLookup: Bool,
        cancelToken: FfiCancelToken
    ) async throws -> FfiHistoryPage {
        do {
            return try await ffi.executeFirstPage(
                runner: runner,
                ticket: ticket.ffi,
                resolvedPath: resolvedPath,
                root: root,
                isHashLookup: isHashLookup,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 异步统计符合条件的提交总数。
    package func executeCount(
        runner: FfiGitRunner,
        ticket: HeadlessFileHistoryFirstPageTicket,
        resolvedPath: String,
        root: String,
        cancelToken: FfiCancelToken
    ) async throws -> Int {
        do {
            let total = try await ffi.executeCount(
                runner: runner,
                ticket: ticket.ffi,
                resolvedPath: resolvedPath,
                root: root,
                cancelToken: cancelToken
            )

            return Int(total)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 校验代次后应用首屏与总数结果。
    package func applyFirstPage(
        ticket: HeadlessFileHistoryFirstPageTicket,
        resolvedPath: String,
        submodule: Bool?,
        page: FfiHistoryPage,
        totalCount: Int
    ) -> HeadlessFileHistoryFirstPageOutcome {
        let outcome = ffi.applyFirstPage(
            ticket: ticket.ffi,
            resolvedPath: resolvedPath,
            submodule: submodule,
            page: page,
            totalCount: UInt64(max(0, totalCount))
        )

        let decodedCommits = outcome.page.map {
            HistoryCommit.decode(from: $0.rawBytes, records: $0.records)
        }

        // swiftformat:disable acronyms
        return HeadlessFileHistoryFirstPageOutcome(
            applied: outcome.applied,
            path: outcome.path,
            isSubmodule: outcome.isSubmodule,
            commitsModified: outcome.commitsModified,
            commits: decodedCommits,
            hasMore: outcome.hasMore,
            totalCount: Int(outcome.totalCount),
            selectedIDChanged: outcome.selectedIdChanged,
            selectedID: outcome.selectedId,
            detailRefreshing: outcome.detailRefreshing,
            shouldLoadDetail: outcome.shouldLoadDetail,
            detailRecords: outcome.detailRecords
        )
        // swiftformat:enable acronyms
    }

    /// 在首屏加载失败时清除加载中标记。
    @discardableResult
    public func finishReloadFailed(ticket: HeadlessFileHistoryFirstPageTicket) -> Bool {
        ffi.finishReloadFailed(ticket: ticket.ffi)
    }

    /// 关闭文件历史并清空全部状态。
    public func close() {
        ffi.close()
    }
}

// MARK: - Private

extension HeadlessFileHistoryStateEngine {
    /// 转换 Rust 首屏准备结果。
    private static func mapReloadPrepare(
        _ raw: FfiFileHistoryReloadPrepareOutcome
    ) -> HeadlessFileHistoryReloadPrepareOutcome {
        // swiftformat:disable:next acronyms
        let selectedIDChanged = raw.selectedIdChanged

        return HeadlessFileHistoryReloadPrepareOutcome(
            refreshing: raw.refreshing,
            cleared: raw.cleared,
            noTarget: raw.noTarget,
            headMissing: raw.headMissing,
            selectedIDChanged: selectedIDChanged,
            ticket: raw.ticket.map(HeadlessFileHistoryFirstPageTicket.init(ffi:))
        )
    }

    /// 转换 Rust 文件历史状态快照。
    private static func mapSnapshot(
        _ raw: FfiFileHistoryStateSnapshot
    ) -> HeadlessFileHistoryStateSnapshot {
        // swiftformat:disable acronyms
        HeadlessFileHistoryStateSnapshot(
            generation: Int(raw.generation),
            revision: raw.revision,
            path: raw.path,
            head: raw.head,
            isSubmodule: raw.isSubmodule,
            loadedCommitCount: Int(raw.loadedCommitCount),
            totalCount: raw.totalCount.map(Int.init),
            hasMore: raw.hasMore,
            isLoading: raw.isLoading,
            isRefreshingCommits: raw.isRefreshingCommits,
            scope: FileHistoryFilter.Scope(ffi: raw.scope),
            searchText: raw.searchText,
            selectedID: raw.selectedId,
            selectedCommit: raw.selectedCommit.map(HistoryCommit.init(ffi:)),
            detailMode: FileHistoryDetailMode(ffi: raw.detailMode),
            isLoadingDetail: raw.isLoadingDetail,
            hasDetailFailure: raw.hasDetailFailure,
            hasDiff: raw.hasDiff,
            hasContent: raw.hasContent,
            recordsReads: raw.recordsReads
        )
        // swiftformat:enable acronyms
    }
}
