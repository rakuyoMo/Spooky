import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessCommitTreeRow

/// 提交文件树列表里可见的一行。
public struct HeadlessCommitTreeRow: Sendable, Equatable, Identifiable {
    /// 树中的条目。
    public let entry: TreeEntry

    /// 目录层级，根目录下为 `0`。
    public let depth: Int

    /// 仓库内相对路径作为行身份。
    public var id: String { entry.path }

    /// 创建文件树可见行。
    public init(entry: TreeEntry, depth: Int) {
        self.entry = entry
        self.depth = depth
    }
}

// MARK: - HeadlessTreeLoadTicket

/// 单层树条目读取的代次与目标票据。
public struct HeadlessTreeLoadTicket: Sendable, Equatable {
    /// 所属提交完整哈希。
    public let commitID: String

    /// 目标树对象哈希。
    public let treeID: String

    /// 目录相对路径，根目录为空字符串。
    public let directory: String

    /// 底层 Rust 票据。
    package let ffi: FfiTreeLoadTicket

    /// 从 Rust FFI 票据构造无头票据。
    package init(ffi: FfiTreeLoadTicket) {
        // swiftformat:disable acronyms
        commitID = ffi.commitId
        treeID = ffi.treeId
        directory = ffi.directory
        self.ffi = ffi
        // swiftformat:enable acronyms
    }
}

// MARK: - HeadlessCommitTreeEngine

/// 提交详情文件树无头状态机：薄桥接至 Rust ``FfiCommitTreeEngine``。
@MainActor
public final class HeadlessCommitTreeEngine {
    /// 底层 Rust 文件树状态机。
    package let ffi: FfiCommitTreeEngine

    /// 当前正在显示的提交哈希。
    public var commit: String? {
        ffi.commit()
    }

    /// 按展开状态拍平后的可见行列表。
    public var rows: [HeadlessCommitTreeRow] {
        ffi.rows().map {
            HeadlessCommitTreeRow(
                entry: TreeEntry(ffi: $0.entry),
                depth: Int($0.depth)
            )
        }
    }

    /// 当前选中的条目路径集合。
    public var selection: Set<String> {
        Set(ffi.selection())
    }

    /// 创建提交文件树无头状态机。
    public init() {
        ffi = FfiCommitTreeEngine()
    }

    /// 判断目录路径是否处于展开状态。
    public func isExpanded(_ path: String) -> Bool {
        ffi.isExpanded(path: path)
    }

    /// 更新当前选中的条目路径集合。
    public func setSelection(_ selection: Set<String>) {
        ffi.setSelection(selection: Array(selection))
    }

    // swiftformat:disable acronyms

    /// 准备切换到指定提交；同一提交幂等返回 `nil`。
    public func beginOpen(commitID: String, treeID: String) -> HeadlessTreeLoadTicket? {
        ffi.beginOpen(commitId: commitID, treeId: treeID)
            .map(HeadlessTreeLoadTicket.init(ffi:))
    }

    /// 读取失败后重试：先清除提交记录再发放根目录票据。
    public func beginReopen(commitID: String, treeID: String) -> HeadlessTreeLoadTicket? {
        ffi.beginReopen(commitId: commitID, treeId: treeID)
            .map(HeadlessTreeLoadTicket.init(ffi:))
    }

    /// 切换目录展开或收起状态；首次展开需读取时返回票据。
    public func beginToggle(_ entry: TreeEntry) -> HeadlessTreeLoadTicket? {
        ffi.beginToggle(entry: entry.ffiValue)
            .map(HeadlessTreeLoadTicket.init(ffi:))
    }

    /// 校验代次后写回自定义读取得到的子条目。
    public func applyEntries(ticket: HeadlessTreeLoadTicket, entries: [TreeEntry]) -> Bool {
        ffi.applyEntries(ticket: ticket.ffi, entries: entries.map(\.ffiValue))
    }

    /// 判断失败读取是否仍归属当前活跃提交与代次。
    public func failEntries(ticket: HeadlessTreeLoadTicket) -> Bool {
        ffi.failEntries(ticket: ticket.ffi)
    }

    /// 直接经 `GitRunner` 打开提交并加载根目录。
    package func open(
        runner: FfiGitRunner,
        commitID: String,
        treeID: String,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> Bool {
        do {
            return try await ffi.open(
                runner: runner,
                commitId: commitID,
                treeId: treeID,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 直接经 `GitRunner` 重试打开提交并加载根目录。
    package func reopen(
        runner: FfiGitRunner,
        commitID: String,
        treeID: String,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> Bool {
        do {
            return try await ffi.reopen(
                runner: runner,
                commitId: commitID,
                treeId: treeID,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    // swiftformat:enable acronyms

    /// 直接经 `GitRunner` 切换目录展开并在首次展开时加载子条目。
    package func toggle(
        runner: FfiGitRunner,
        entry: TreeEntry,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async throws -> Bool {
        do {
            return try await ffi.toggle(
                runner: runner,
                entry: entry.ffiValue,
                cancelToken: cancelToken
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 重置整棵树状态并取消在途请求。
    public func reset() {
        ffi.reset()
    }
}
