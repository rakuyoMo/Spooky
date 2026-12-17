import SpookyCoreBindings
import SpookyDomain

// MARK: - RevisionComparison

/// 两个版本的比较：目标里有、基准里没有的提交与它们的作者，以及从基准到目标的文件改动。
///
/// 两侧都是对象哈希；提交与改动只由哈希决定，按参数复用。
public struct RevisionComparison: Sendable {
    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 比较的基准提交。
    public let base: String

    /// 比较的目标提交。
    public let target: String

    /// 创建比较，不立即访问仓库。
    ///
    /// - Parameters:
    ///   - runner: 共享的本机或服务器执行器。
    ///   - base: 基准提交的完整哈希。
    ///   - target: 目标提交的完整哈希。
    public init(runner: GitRunner, base: String, target: String) {
        self.runner = runner
        self.base = base
        self.target = target
    }

    /// 一页目标独有的提交，按拓扑序从新到旧，支持按条件搜索。
    public func commits(
        offset: Int = 0,
        limit: Int = 100,
        query: HistoryQuery = HistoryQuery()
    ) async throws -> HistoryPage {
        guard offset >= 0, (1 ... 1000).contains(limit) else {
            throw RepositoryReadError.invalidQuery
        }

        let baseCommit = base
        let targetCommit = target
        let ffiQuery = query.toFfiQuery()
        let ffiOffset = UInt64(offset)
        let ffiLimit = UInt64(limit)

        let page = try await runner.withHistoryFFI { ffiRunner, token in
            try await comparisonCommits(
                runner: ffiRunner,
                base: baseCommit,
                target: targetCommit,
                offset: ffiOffset,
                limit: ffiLimit,
                query: ffiQuery,
                cancelToken: token
            )
        }

        return HistoryPage(
            commits: HistoryCommit.decode(from: page.rawBytes, records: page.records),
            hasMore: page.hasMore
        )
    }

    /// 目标独有提交中的原始作者与提交人，不经 `.mailmap` 合并，按从新到旧第一次出现的顺序排列，供搜索补全。
    public func searchContributors() async throws -> RepositoryContributors {
        let baseCommit = base
        let targetCommit = target

        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await comparisonSearchContributors(
                runner: ffiRunner,
                base: baseCommit,
                target: targetCommit,
                cancelToken: token
            )
        }

        return RepositoryContributors(ffi: result)
    }

    /// 目标独有的提交的作者，经仓库的 `.mailmap` 合并，按提交数从多到少排列。
    public func contributors() async throws -> [FileContributor] {
        let baseCommit = base
        let targetCommit = target

        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await comparisonContributors(
                runner: ffiRunner,
                base: baseCommit,
                target: targetCommit,
                cancelToken: token
            )
        }

        return result.map(FileContributor.init(ffi:))
    }

    /// 从基准到目标改动的文件。
    public func changes() async throws -> [CommitFileChange] {
        let baseCommit = base
        let targetCommit = target

        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await comparisonChanges(
                runner: ffiRunner,
                base: baseCommit,
                target: targetCommit,
                cancelToken: token
            )
        }

        return result.map(CommitFileChange.init(ffi:))
    }

    /// 单个文件从基准到目标的补丁，超过大 Diff 阈值时等待放行。
    public func diff(
        of file: CommitFileChange,
        options: DiffOptions = DiffOptions(),
        warningKilobytes: Int = DiffOptions.defaultWarningKilobytes,
        showLarge: Bool = false
    ) async throws -> CommitDiff {
        let baseCommit = base
        let targetCommit = target
        let ffiFile = file.ffiValue
        let ffiOptions = options.ffiValue
        let threshold = UInt64(max(0, warningKilobytes))

        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await comparisonDiff(
                runner: ffiRunner,
                base: baseCommit,
                target: targetCommit,
                file: ffiFile,
                options: ffiOptions,
                warningKilobytes: threshold,
                showLarge: showLarge,
                cancelToken: token
            )
        }

        return CommitDiff(ffi: result)
    }
}
