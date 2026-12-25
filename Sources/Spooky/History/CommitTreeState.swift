import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - CommitTreeState

/// 提交详情 Tree 页的状态：薄 `@Observable` 桥接至无头 ``HeadlessCommitTreeEngine``。
@MainActor
@Observable
final class CommitTreeState {
    /// 列表里可见的一行。
    typealias Row = HeadlessCommitTreeRow

    /// 正在显示的提交。
    private(set) var commit: String? = nil

    /// 按展开状态排成的可见行。
    private(set) var rows: [Row] = []

    /// 选中的条目路径。
    var selection = Set<String>() {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setSelection(selection)
        }
    }

    /// 读取失败保留可复制的诊断。
    private(set) var failure: CoreFailure? = nil

    /// 底层无头提交树状态机。
    @ObservationIgnored
    private let core = HeadlessCommitTreeEngine()

    /// 正在从引擎同步镜像字段，抑制 `didSet` 回写。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 目录是否展开。
    func isExpanded(_ entry: TreeEntry) -> Bool {
        core.isExpanded(entry.path)
    }

    /// 换成另一个提交时清空状态并读取根目录。
    func open(
        _ commit: HistoryCommit,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        guard let ticket = core.beginOpen(commitID: commit.id, treeID: commit.tree) else {
            return
        }

        syncStateFromEngine(resetFailure: true)
        await load(ticket: ticket, location: location, loadEntries: loadEntries)
    }

    /// 读取失败后重试：清空记录的提交再打开。
    func reopen(
        _ commit: HistoryCommit,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        guard let ticket = core.beginReopen(commitID: commit.id, treeID: commit.tree) else {
            return
        }

        syncStateFromEngine(resetFailure: true)
        await load(ticket: ticket, location: location, loadEntries: loadEntries)
    }

    /// 展开或收起目录；第一次展开时读取它的条目。
    func toggle(
        _ entry: TreeEntry,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        let ticket = core.beginToggle(entry)
        rows = core.rows

        guard let ticket else {
            return
        }

        await load(ticket: ticket, location: location, loadEntries: loadEntries)
    }

    /// 读取一层条目；提交或代次已切换时丢弃结果。
    private func load(
        ticket: HeadlessTreeLoadTicket,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        do {
            let entries = try await loadEntries(ticket.treeID, ticket.directory)

            guard !Task.isCancelled else {
                return
            }

            if core.applyEntries(ticket: ticket, entries: entries) {
                rows = core.rows
            }
        } catch {
            guard !Task.isCancelled, core.failEntries(ticket: ticket) else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: location)
        }
    }

    /// 从无头引擎刷新可见状态快照。
    private func syncStateFromEngine(resetFailure: Bool) {
        commit = core.commit
        rows = core.rows

        isSyncingFromEngine = true
        selection = core.selection
        isSyncingFromEngine = false

        if resetFailure {
            failure = nil
        }
    }
}
