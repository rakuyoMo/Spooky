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

    /// 按条件种类与查询文本给出比较范围内的补全建议：作者与提交人取范围提交，文件取当前变更集路径（含重命名原路径）。
    func searchSuggestions(
        for kind: HistorySearchCondition.Kind,
        matching query: String
    ) async -> [ContributorSuggestion] {
        let trimmed = query.trimmingCharacters(in: .whitespaces)

        guard !trimmed.isEmpty else {
            return []
        }

        switch kind {
        case .author:
            let people = await contributors()
            return ContributorSuggestion.matches(trimmed, in: people.authors)

        case .committer:
            let people = await contributors()
            return ContributorSuggestion.matches(trimmed, in: people.committers)

        case .file:
            var seen = Set<String>()
            var paths: [String] = []

            for file in changes {
                if seen.insert(file.path).inserted {
                    paths.append(file.path)
                }

                if let original = file.originalPath, seen.insert(original).inserted {
                    paths.append(original)
                }
            }

            return HistorySearchSuggestions.fileMatches(trimmed, in: paths).map {
                ContributorSuggestion(text: $0, name: $0, email: nil, showsAvatar: false)
            }

        case .message, .hash, .date, .sinceDate, .untilDate:
            return []
        }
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

    /// 比较范围内的原始作者与提交人，缓存同一次读取；失败时不留缓存，下次输入时重试。
    private func contributors() async -> RepositoryContributors {
        guard let comparison else {
            return RepositoryContributors()
        }

        let task: Task<RepositoryContributors, Error>

        if let existing = contributorsTask {
            task = existing
        } else {
            // 不由用户直接发起的读取，不弹出凭据或口令的询问
            let targetComparison = RevisionComparison(
                runner: comparison.runner.allowingInteraction(false),
                base: comparison.base,
                target: comparison.target
            )

            let created = Task {
                try await targetComparison.searchContributors()
            }

            contributorsTask = created
            task = created
        }

        do {
            return try await task.value
        } catch {
            if contributorsTask == task {
                contributorsTask = nil
            }

            return RepositoryContributors()
        }
    }
}
