import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessComparisonSide

/// 版本比较的一侧：提交完整哈希与展示名称。
public struct HeadlessComparisonSide: Sendable, Equatable {
    /// 提交完整哈希。
    public let id: String

    /// 引用名或短哈希。
    public let title: String

    /// 转换为 Rust FFI 比较侧记录。
    package var ffiValue: FfiComparisonSide {
        FfiComparisonSide(id: id, title: title)
    }

    /// 创建比较侧。
    public init(id: String, title: String) {
        self.id = id
        self.title = title
    }

    /// 从 Rust FFI 比较侧记录构造。
    package init(ffi: FfiComparisonSide) {
        id = ffi.id
        title = ffi.title
    }
}

// MARK: - HeadlessComparisonCommitsTicket

/// 双版本比较提交分页的不透明票据。
public struct HeadlessComparisonCommitsTicket: Sendable {
    /// 底层 Rust 分页票据。
    package let ffi: FfiComparisonCommitsTicket

    /// 包装 Rust FFI 分页票据。
    package init(ffi: FfiComparisonCommitsTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessComparisonChangesTicket

/// 双版本比较变更集读取的不透明票据。
public struct HeadlessComparisonChangesTicket: Sendable {
    /// 底层 Rust 变更集票据。
    package let ffi: FfiComparisonChangesTicket

    /// 包装 Rust FFI 变更集票据。
    package init(ffi: FfiComparisonChangesTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessComparisonDiffTicket

/// 双版本比较单文件补丁加载的不透明票据。
public struct HeadlessComparisonDiffTicket: Sendable {
    /// 底层 Rust 补丁票据。
    package let ffi: FfiComparisonDiffTicket

    /// 包装 Rust FFI 补丁票据。
    package init(ffi: FfiComparisonDiffTicket) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedComparisonCommits

/// 在后台读取完成的比较提交分页不透明句柄。
public struct HeadlessPreparedComparisonCommits: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedComparisonCommits

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedComparisonCommits) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedComparisonChanges

/// 在后台读取完成的比较变更集不透明句柄。
public struct HeadlessPreparedComparisonChanges: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedComparisonChanges

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedComparisonChanges) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessPreparedComparisonDiff

/// 在后台读取完成的比较单文件补丁不透明句柄。
public struct HeadlessPreparedComparisonDiff: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedComparisonDiff

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedComparisonDiff) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessComparisonCommitsPageOutcome

/// 比较提交分页读取结果。
public struct HeadlessComparisonCommitsPageOutcome: Sendable, Equatable {
    /// 结果是否已被当前代数采纳。
    public let applied: Bool

    /// 本次新增或覆盖的提交列表。
    public let commits: [HistoryCommit]

    /// 是否仍有下一页提交。
    public let hasMoreCommits: Bool

    /// 是否处于未过滤模式并同步更新了 `unfilteredCommits`。
    public let updatesUnfiltered: Bool

    /// 是否覆盖已有第 0 页。
    public let replacesExisting: Bool
}

// MARK: - HeadlessComparisonChangesOutcome

/// 比较变更集读取结果。
public struct HeadlessComparisonChangesOutcome: Sendable, Equatable {
    /// 结果是否已被当前代数采纳。
    public let applied: Bool

    /// 全部改动文件列表。
    public let changes: [CommitFileChange]

    /// 结算自动展开阈值后的已展开路径集合。
    public let expandedPaths: Set<String>

    /// 需要按需触发加载补丁的路径列表。
    public let autoExpandPaths: [String]
}

// MARK: - HeadlessRevisionComparisonSnapshot

/// 双版本比较只读标量快照。
public struct HeadlessRevisionComparisonSnapshot: Sendable, Equatable {
    /// 基准侧。
    public let base: HeadlessComparisonSide?

    /// 目标侧。
    public let target: HeadlessComparisonSide?

    /// 是否正在比较两侧版本。
    public let isActive: Bool

    /// 是否显示变更集分段。
    public let showsChangeset: Bool

    /// 已加载提交条数。
    public let commitCount: Int

    /// 未过滤提交缓存条数。
    public let unfilteredCommitCount: Int

    /// 是否仍有下一页提交。
    public let hasMoreCommits: Bool

    /// 是否正在读取提交分页。
    public let isLoadingCommits: Bool

    /// 是否正在读取变更集。
    public let isLoadingChanges: Bool

    /// 全部改动文件条数。
    public let changeCount: Int

    /// 变更集过滤范围。
    public let fileSearchKind: HeadlessHistoryFileSearchKind?

    /// 变更集过滤文本。
    public let fileSearchText: String

    /// 是否有生效的变更集过滤文本。
    public let hasActiveFileSearch: Bool

    /// 可见变更集文件是否均已展开。
    public let allItemsExpanded: Bool
}
