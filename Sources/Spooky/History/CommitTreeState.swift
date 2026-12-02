import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters

// MARK: - CommitTreeState

/// 提交详情 Tree 页的状态：提交的整棵树逐层展开，每层只在展开时读取。
@MainActor
@Observable
final class CommitTreeState {
    /// 列表里可见的一行。
    struct Row: Identifiable {
        /// 树中的条目。
        let entry: TreeEntry

        /// 目录层级，根目录下为 0。
        let depth: Int

        /// 仓库内的路径作为行身份。
        var id: String { entry.path }
    }

    /// 正在显示的提交。
    private(set) var commit: String? = nil

    /// 已读取的各层条目，键是目录路径，根目录为空字符串。
    private(set) var children: [String: [TreeEntry]] = [:]

    /// 展开的目录。
    private(set) var expanded = Set<String>()

    /// 选中的条目路径。
    var selection = Set<String>()

    /// 读取失败保留可复制的诊断。
    private(set) var failure: CoreFailure? = nil

    /// 按展开状态排成的可见行。
    var rows: [Row] {
        var rows: [Row] = []
        append(children[""] ?? [], depth: 0, to: &rows)
        return rows
    }

    /// 目录是否展开。
    func isExpanded(_ entry: TreeEntry) -> Bool {
        expanded.contains(entry.path)
    }

    /// 换成另一个提交时清空状态并读取根目录。
    func open(
        _ commit: HistoryCommit,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        guard self.commit != commit.id else {
            return
        }

        self.commit = commit.id
        children = [:]
        expanded = []
        selection = []
        failure = nil
        await load(tree: commit.tree, directory: "", location: location, loadEntries: loadEntries)
    }

    /// 读取失败后重试：清空记录的提交再打开。
    func reopen(
        _ commit: HistoryCommit,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        self.commit = nil
        await open(commit, location: location, loadEntries: loadEntries)
    }

    /// 展开或收起目录；第一次展开时读取它的条目。
    func toggle(
        _ entry: TreeEntry,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        guard entry.isDirectory else {
            return
        }

        if expanded.contains(entry.path) {
            expanded.remove(entry.path)
            return
        }

        expanded.insert(entry.path)

        if children[entry.path] == nil {
            await load(tree: entry.objectID, directory: entry.path, location: location, loadEntries: loadEntries)
        }
    }

    /// 读取一层条目；提交已切换时丢弃结果。
    private func load(
        tree: String,
        directory: String,
        location: RepositoryLocation?,
        loadEntries: (String, String) async throws -> [TreeEntry]
    ) async {
        let commit = commit

        do {
            let entries = try await loadEntries(tree, directory)

            guard self.commit == commit, !Task.isCancelled else {
                return
            }

            children[directory] = entries
        } catch {
            guard self.commit == commit, !Task.isCancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: location)
        }
    }

    /// 递归追加展开目录下的行。
    private func append(_ entries: [TreeEntry], depth: Int, to rows: inout [Row]) {
        for entry in entries {
            rows.append(Row(entry: entry, depth: depth))

            if entry.isDirectory, expanded.contains(entry.path) {
                append(children[entry.path] ?? [], depth: depth + 1, to: &rows)
            }
        }
    }
}
