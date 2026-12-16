import Foundation
import SpookyDomain

// MARK: - RepositoryHistory

/// 历史读取在仓库所在机器完成；分页的根固定为对象哈希，避免新提交导致翻页重复。
public struct RepositoryHistory: Sendable {
    /// 屏蔽用户配置中的签名、编码与根提交显示选项，保持协议稳定；文件历史沿用同一组选项。
    static let logOptions = [
        "-c", "log.showSignature=false", "-c", "i18n.logOutputEncoding=UTF-8",
        "-c", "log.date=default", "-c", "log.showRoot=true",
    ]

    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建只读历史服务。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 读取固定根集合按查询筛选、排序后的一页；空集合表示仓库没有可显示的提交。
    public func page(
        roots: [String],
        query: HistoryQuery = HistoryQuery(),
        offset: Int = 0,
        limit: Int = 100
    ) async throws -> HistoryPage {
        guard offset >= 0, (1 ... 1000).contains(limit), roots.allSatisfy(GitObjectID.isValid) else {
            throw RepositoryReadError.invalidQuery
        }
        guard !roots.isEmpty else { return HistoryPage(commits: [], hasMore: false) }

        // 条件编译不了时没有结果，不执行 Git
        guard let query = try await resolved(query) else {
            return HistoryPage(commits: [], hasMore: false)
        }

        // 按哈希搜索最多命中几个提交，不经分页
        if !query.hashPrefixes.isEmpty {
            let commits = try await commits(matchingHashesIn: query, roots: roots)
            return HistoryPage(commits: Array(commits.dropFirst(offset).prefix(limit)), hasMore: false)
        }

        let rootArguments: [String]
        let input: Data?

        if
            roots.count == 1,
            let root = roots.first,
            root.utf8.count == 40 || root.utf8.count == 64
        {
            // 完整对象标识已通过十六进制校验，可直接作为修订参数传入。
            rootArguments = [root]
            input = nil
        } else {
            rootArguments = ["--stdin"]
            input = Self.rootsInput(roots)
        }

        // 多根或非完整标识经 stdin 传递，固定根与固定条件的分页结果可按哈希复用。
        let output = try await runner.immutableRun(
            RepositoryFileViews.storedPathOptions + Self.logOptions + [
                "log", "--no-color", "--no-decorate", "--no-patch", "-z", HistoryCommit.format,
            ]
                + query.orderArguments
                + query.filterArguments
                + ["--max-count=\(limit + 1)", "--skip=\(offset)"]
                + rootArguments
                + ["--"]
                + query.paths,
            input: input
        )
        let commits = try HistoryCommit.parse(output)
        return HistoryPage(commits: Array(commits.prefix(limit)), hasMore: commits.count > limit)
    }

    /// 根提交显式显示全部新增，合并提交按指定方式比较；变更集只由提交哈希与方式决定，按参数复用。
    public func changes(
        in commit: String,
        mergeMode: MergeDiffMode = .firstParent
    ) async throws -> [CommitFileChange] {
        guard GitObjectID.isValid(commit) else { throw RepositoryReadError.invalidQuery }

        let output = try await runner.immutableRun(
            Self.logOptions
                + ["show", "--format=", "--root"]
                + mergeMode.arguments
                + [
                    "--no-color", "--no-ext-diff", "--no-textconv", "--raw", "--numstat", "--no-abbrev",
                    "-z", "-M", commit, "--",
                ]
        )

        return try CommitFileChange.parse(output, combined: mergeMode == .mergedFilePaths)
    }

    /// 按需加载指定提交的文件补丁，不沿历史搜索更早修改；补丁按提交哈希、方式与路径复用。
    public func diff(
        in commit: String,
        file: CommitFileChange,
        mergeMode: MergeDiffMode = .firstParent,
        options: DiffOptions = DiffOptions(),
        warningKilobytes: Int = WorkingCopyOperations.defaultWarningKilobytes,
        showLarge: Bool = false
    ) async throws -> CommitDiff {
        guard GitObjectID.isValid(commit) else { throw RepositoryReadError.invalidQuery }
        let paths = [file.path] + (file.originalPath.map { [$0] } ?? [])
        let scope = RepositoryFileViews.needsFileChangeScope(paths)
            ? try await changes(in: commit, mergeMode: mergeMode)
            : []
        let changedPaths = scope.flatMap { [$0.path] + ($0.originalPath.map { [$0] } ?? []) }
        let pathspecs = RepositoryFileViews.filePathspecs(paths, changedPaths: changedPaths)
        let patch = try await runner.immutableRun(
            RepositoryFileViews.filePathOptions + Self.logOptions
                + ["show", "--format=", "--root"]
                + mergeMode.arguments
                + [
                    "--no-color", "--word-diff=none", "--no-ext-diff", "--no-textconv", "--full-index",
                    "-M", "--src-prefix=a/", "--dst-prefix=b/",
                ]
                + options.arguments + [commit, "--"] + pathspecs
        )

        return try CommitDiff(
            patch: patch,
            options: options,
            warningKilobytes: warningKilobytes,
            showLarge: showLarge
        )
    }

}
