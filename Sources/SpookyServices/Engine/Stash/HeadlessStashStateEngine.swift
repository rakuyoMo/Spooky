import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessStashRefreshTicket

/// 储藏列表刷新票据。
public struct HeadlessStashRefreshTicket: Sendable {
    /// 底层 Rust 刷新票据。
    package let ffi: FfiStashRefreshTicket

    /// 发起时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 包装底层票据。
    package init(ffi: FfiStashRefreshTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessStashRefreshOutcome

/// 储藏列表刷新结果。
public struct HeadlessStashRefreshOutcome: Sendable, Equatable {
    /// 结果是否被当前代次采纳。
    public let applied: Bool

    /// 最新储藏条目列表。
    public let entries: [StashEntry]

    /// 迁移后的选中项列表。
    public let selectedIDs: [StashEntry.SelectionID]

    /// 选中项集合是否发生实质变化。
    public let selectionChanged: Bool
}

// MARK: - HeadlessPreparedStashRefresh

/// 在后台读取完成的储藏列表不透明句柄。
public struct HeadlessPreparedStashRefresh: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedStashRefresh

    /// 读取到的储藏条目列表（供表现层记录 Activity 变更）。
    public var entries: [StashEntry] {
        ffi.entries().map(StashEntry.init(ffi:))
    }

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedStashRefresh) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedStashChanges

/// 在后台读取完成的储藏详情变更集不透明句柄。
public struct HeadlessPreparedStashChanges: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedStashChanges

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedStashChanges) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedStashDiff

/// 在后台读取完成的储藏单文件补丁不透明句柄。
public struct HeadlessPreparedStashDiff: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedStashDiff

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedStashDiff) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessStashChangesTicket

/// 储藏详情变更文件读取票据。
public struct HeadlessStashChangesTicket: Sendable {
    /// 底层 Rust 变更文件票据。
    package let ffi: FfiStashChangesTicket

    /// 发起时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 目标储藏选择标识。
    public var selectionID: StashEntry.SelectionID {
        // swiftformat:disable:next acronyms
        let raw = ffi.selectionId()
        return StashEntry.SelectionID(index: Int(raw.index), id: raw.id)
    }

    /// 包装底层票据。
    package init(ffi: FfiStashChangesTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessStashChangesOutcome

/// 储藏详情变更文件读取结果。
public struct HeadlessStashChangesOutcome: Sendable, Equatable {
    /// 结果是否被当前代次与选区采纳。
    public let applied: Bool

    /// 储藏提交元信息。
    public let commit: HistoryCommit?

    /// 储藏变更文件列表。
    public let changes: [StashFileChange]

    /// 结算自动展开阈值后的已展开路径集合。
    public let expandedPaths: Set<String>

    /// 因满足自动展开阈值而需加载补丁的路径列表。
    public let autoExpandPaths: [String]
}

// MARK: - HeadlessStashDiffTicket

/// 储藏单文件补丁读取票据。
public struct HeadlessStashDiffTicket: Sendable {
    /// 底层 Rust 补丁票据。
    package let ffi: FfiStashDiffTicket

    /// 发起时的引擎代次。
    public var generation: UInt64 { ffi.generation() }

    /// 目标文件路径。
    public var path: String { ffi.path() }

    /// 包装底层票据。
    package init(ffi: FfiStashDiffTicket) {
        self.ffi = ffi
    }

    /// 主动触发取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessStashDiffOutcome

/// 储藏单文件补丁读取结果。
public struct HeadlessStashDiffOutcome: Sendable, Equatable {
    /// 结果是否被当前代次与选区采纳。
    public let applied: Bool

    /// 目标文件路径。
    public let path: String

    /// 读取到的补丁内容。
    public let diff: CommitDiff?

    /// 本次读取结束后是否从 `loadingPaths` 移除了该路径。
    public let loadingRemoved: Bool
}

// MARK: - HeadlessStashDiffFailOutcome

/// 储藏单文件补丁读取失败或取消的提交结果。
public struct HeadlessStashDiffFailOutcome: Sendable, Equatable {
    /// 是否从 `loadingPaths` 移除了该路径。
    public let loadingRemoved: Bool

    /// 是否应向界面报告错误。
    public let shouldReport: Bool
}

// MARK: - HeadlessStashStateSnapshot

/// 储藏状态只读快照。
public struct HeadlessStashStateSnapshot: Sendable, Equatable {
    /// 引擎总代次。
    public let generation: Int

    /// 单调递增的状态修订号。
    public let revision: UInt64

    /// 储藏条目数量。
    public let entryCount: Int

    /// 首次列表读取是否已完成。
    public let isLoaded: Bool

    /// 列表是否正在读取。
    public let isLoading: Bool

    /// 当前选中的储藏标识列表。
    public let selectedIDs: [StashEntry.SelectionID]

    /// 当前单选储藏提交元信息。
    public let commit: HistoryCommit?

    /// 当前单选储藏变更文件列表。
    public let changes: [StashFileChange]

    /// 是否正在读取变更文件。
    public let isLoadingChanges: Bool

    /// 当前已展开路径集合。
    public let expandedPaths: Set<String>

    /// 当前正在读取补丁的路径集合。
    public let loadingPaths: Set<String>

    /// 当前变更集是否全部展开。
    public let allItemsExpanded: Bool
}

// MARK: - HeadlessStashStateEngine

/// 储藏列表、多序号选择迁移与储藏详情无头状态机：薄桥接至 Rust ``FfiStashStateEngine``。
@MainActor
public final class HeadlessStashStateEngine {
    /// 底层 Rust 储藏状态机。
    package let ffi: FfiStashStateEngine

    /// 当前储藏条目列表。
    public var entries: [StashEntry] {
        ffi.entries().map(StashEntry.init(ffi:))
    }

    /// 当前单选储藏条目。
    public var selectedStash: StashEntry? {
        ffi.selectedStash().map(StashEntry.init(ffi:))
    }

    /// 当前选中的全部储藏条目。
    public var selectedStashes: [StashEntry] {
        ffi.selectedStashes().map(StashEntry.init(ffi:))
    }

    /// 当前变更集的所有文件是否均已展开。
    public var allItemsExpanded: Bool {
        ffi.allItemsExpanded()
    }

    /// 当前只读状态快照。
    public var snapshot: HeadlessStashStateSnapshot {
        Self.mapSnapshot(ffi.snapshot())
    }

    /// 创建独立的储藏无头状态机。
    public init(persistence: any PersistencePort = InMemoryPersistence()) {
        ffi = FfiStashStateEngine(persistence: PersistencePortBridge(persistence: persistence))
    }

    /// 使用既有 Rust 储藏状态机构造无头封装。
    package init(ffi: FfiStashStateEngine) {
        self.ffi = ffi
    }

    /// 列表重读后的选择迁移：按提交哈希做保序 LCS 对齐并映射序号；全被删除时回退原位置，原无选中时选首条。
    public nonisolated static func selectionAfterRefresh(
        selected: [StashEntry.SelectionID],
        previous: [StashEntry],
        current: [StashEntry]
    ) -> [StashEntry.SelectionID] {
        let ffiSelected = selected.map {
            // swiftformat:disable:next acronyms
            FfiStashSelectionId(index: UInt64(max(0, $0.index)), id: $0.id)
        }

        let mapped = (try? ffiStashSelectionAfterRefresh(
            selected: ffiSelected,
            previous: previous.map(\.ffiValue),
            current: current.map(\.ffiValue)
        )) ?? []

        return mapped.map { StashEntry.SelectionID(index: Int($0.index), id: $0.id) }
    }

    /// 更新持久化端口。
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

    /// 按说明过滤列表，大小写与变音符号不敏感；空白查询返回全部储藏。
    public func filtered(by text: String) -> [StashEntry] {
        ffi.filtered(text: text).map(StashEntry.init(ffi:))
    }

    /// 返回指定路径已缓存的补丁（若有）。
    public func cachedDiff(path: String) -> CommitDiff? {
        try? ffi.cachedDiff(path: path).map(CommitDiff.init(ffi:))
    }

    /// 返回指定路径对应的储藏变更记录，供构造只读补丁描述符。
    public func diffDescriptor(path: String) -> CommitFileDiffDescriptor? {
        guard let raw = ffi.diffDescriptor(path: path) else {
            return nil
        }

        return CommitFileDiffDescriptor(
            commit: raw.commit,
            file: CommitFileChange(ffi: raw.file)
        )
    }

    /// 更新当前选中的储藏标识列表；集合发生变化时返回 `true`。
    @discardableResult
    public func setSelectedIDs(_ ids: [StashEntry.SelectionID]) -> Bool {
        // swiftformat:disable acronyms
        let ffiIDs = ids.map { FfiStashSelectionId(index: UInt64(max(0, $0.index)), id: $0.id) }
        return ffi.setSelectedIds(ids: ffiIDs)
        // swiftformat:enable acronyms
    }

    /// 更新已展开文件路径集合。
    public func setExpandedPaths(_ paths: Set<String>) {
        ffi.setExpandedPaths(paths: Array(paths))
    }

    /// 全部展开或收起当前储藏变更集。
    public func expandAll(_ expanded: Bool) -> (expandedPaths: Set<String>, pathsToLoad: [String]) {
        let raw = ffi.expandAll(expanded: expanded)
        return (Set(raw.expandedPaths), raw.pathsToLoad)
    }

    /// Diff 显示选项变更后取消在途补丁读取并返回需重读的展开路径列表。
    public func reloadDiffs() -> [String] {
        ffi.reloadDiffs()
    }

    /// 写入前取消在途读取并递增代次。
    public func suspend() {
        ffi.suspend()
    }

    /// 关闭仓库时清空全部储藏状态。
    public func close() {
        ffi.close()
    }
}

// MARK: - Private Snapshot Mapping

extension HeadlessStashStateEngine {
    /// 转换 Rust 储藏状态只读快照。
    private static func mapSnapshot(
        _ raw: FfiStashStateSnapshot
    ) -> HeadlessStashStateSnapshot {
        // swiftformat:disable acronyms
        HeadlessStashStateSnapshot(
            generation: Int(raw.generation),
            revision: raw.revision,
            entryCount: Int(raw.entryCount),
            isLoaded: raw.isLoaded,
            isLoading: raw.isLoading,
            selectedIDs: raw.selectedIds.map {
                StashEntry.SelectionID(index: Int($0.index), id: $0.id)
            },
            commit: raw.commit.map(HistoryCommit.init(ffi:)),
            changes: raw.changes.map(StashFileChange.init(ffi:)),
            isLoadingChanges: raw.isLoadingChanges,
            expandedPaths: Set(raw.expandedPaths),
            loadingPaths: Set(raw.loadingPaths),
            allItemsExpanded: raw.allItemsExpanded
        )
        // swiftformat:enable acronyms
    }
}
