import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - RevisionComparisonState + CommitSearchHost

extension RevisionComparisonState: CommitSearchHost {
    /// 搜索条件变化到重读之间的等待，输入期间只重读一次。
    static let searchDelay = Duration.milliseconds(300)

    /// 当前是否有生效的提交过滤条件。
    var hasActiveCommitSearch: Bool {
        searchConditions.contains(where: \.isActive)
    }

    /// 结束提交搜索并立即重读完整比较提交；过滤面板关闭搜索时使用。
    func clearSearch() {
        guard !searchConditions.isEmpty else {
            return
        }

        searchConditions = []
        searchTask?.cancel()
        searchTask = nil
        reloadCommits()
    }

    /// 清空全部提交与变更集搜索状态；先前有生效的提交过滤时重读完整提交列表。
    func clearAllSearch() {
        searchTask?.cancel()
        searchTask = nil
        searchConditions = []
        searchScope = .message
        clearFileSearch()

        if query.isSearching {
            reloadCommits()
        } else {
            query = HistoryQuery()
        }
    }

    /// 取消进行中的提交分页并按当前搜索条件重新读取第一页；不影响已读取的变更集、补丁与文件搜索。
    func reloadCommits() {
        resetCommitsForReload()
        query = HistoryQuery(conditions: searchConditions)
        loadCommits()
    }

    /// 按条件种类与查询文本给出比较范围内的补全建议：由 Rust 核心统一管理单次作用域缓存与路径匹配。
    func searchSuggestions(
        for kind: HistorySearchCondition.Kind,
        matching query: String
    ) async -> [ContributorSuggestion] {
        guard let runner, isActive else {
            return []
        }

        if kind == .author || kind == .committer {
            do {
                try await runner.remote?.requireBundledWrapper()
            } catch {
                return []
            }
        }

        let ffiRunner = runner.ffi

        let items = await (try? withRustCancellation { token in
            await self.core.searchSuggestions(
                runner: ffiRunner,
                kind: kind,
                query: query,
                cancelToken: token
            )
        }) ?? []

        return items.map { ContributorSuggestion.fromHeadless($0) }
    }
}

// MARK: - Private

extension RevisionComparisonState {
    /// 等输入停顿后重读；读出的提交与当前查询相同时不重读。
    func scheduleSearch() {
        searchTask?.cancel()

        searchTask = Task { [weak self] in
            try? await Task.sleep(for: Self.searchDelay)

            guard let self, !Task.isCancelled else {
                return
            }

            searchTask = nil

            guard !HistoryQuery(conditions: searchConditions).hasSameResults(as: query) else {
                return
            }

            reloadCommits()
        }
    }
}
