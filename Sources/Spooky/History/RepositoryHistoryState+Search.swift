import Foundation
import SpookyMacAdapters

// MARK: - HistoryFileSearchKind

/// 当前提交变更文件搜索的范围。
enum HistoryFileSearchKind: Equatable {
    /// 完整末段文件名，含扩展名。
    case fileName

    /// 文件的父目录路径。
    case path

    /// 检查新旧路径是否满足当前搜索范围。
    func matches(path: String, originalPath: String?, query: String) -> Bool {
        let paths = [path, originalPath].compactMap { $0 }

        switch self {
        case .fileName:
            return paths.contains { path in
                let name = path.split(separator: "/", omittingEmptySubsequences: false).last.map(String.init) ?? path
                return name.localizedCaseInsensitiveContains(query)
            }

        case .path:
            return paths.contains { path in
                guard let separator = path.lastIndex(of: "/") else {
                    return false
                }

                let parent = String(path[...separator])
                return parent.localizedCaseInsensitiveContains(query)
            }
        }
    }
}

// MARK: - RepositoryHistoryState + CommitSearchHost

extension RepositoryHistoryState: CommitSearchHost {
    /// 搜索条件变化到重读之间的等待，输入期间只重读一次。
    static let searchDelay = Duration.milliseconds(300)

    /// 结束提交搜索并立即重读完整历史；历史条件面板关闭搜索时使用。
    func clearSearch() {
        guard !searchConditions.isEmpty else {
            return
        }

        searchConditions = []
        searchTask?.cancel()
        searchTask = nil
        reloadCommits()
    }

    /// 视图设置改变后：读出的提交变了就重读，只换了分组方式就重排已加载的行。
    func applyViewSettings() {
        let settings = HistoryViewSettings(persistence: persistence)

        guard settings.query(conditions: searchConditions).hasSameResults(as: query) else {
            reloadCommits()
            return
        }

        if settings.grouping != grouping {
            grouping = settings.grouping
            updateComparisonRows()
        }
    }

    /// 表格某一行对应的提交；标题行与越界时为 nil。
    func commit(atRow row: Int) -> HistoryCommit? {
        rows.indices.contains(row) ? rows[row].commit : nil
    }

    /// 提交在表格中的行号；不在已加载的分页里时为 nil。
    func row(of id: String) -> Int? {
        rows.firstIndex { $0.commit?.id == id }
    }

    /// 按条件类型与查询文本读取历史搜索框的补全候选。
    func searchSuggestions(
        for kind: HistorySearchCondition.Kind,
        matching query: String
    ) async -> [ContributorSuggestion] {
        guard let runner, let head = branch?.oid else {
            return []
        }

        return await suggestions.suggestions(
            for: kind,
            matching: query,
            runner: runner,
            head: head
        )
    }

}

// MARK: - Private

extension RepositoryHistoryState {
    /// 等输入停顿后重读；读出的提交与当前列表相同时不重读。
    func scheduleSearch() {
        searchTask?.cancel()

        searchTask = Task { [weak self] in
            try? await Task.sleep(for: Self.searchDelay)

            guard let self, !Task.isCancelled else { return }

            searchTask = nil

            let settings = HistoryViewSettings(persistence: persistence)

            guard !settings.query(conditions: searchConditions).hasSameResults(as: query) else {
                return
            }

            reloadCommits()
        }
    }
}
