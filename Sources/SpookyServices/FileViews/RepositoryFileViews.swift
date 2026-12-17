import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryFileViews

/// 文件历史、Blame 与原文的只读查询，经 Rust 核心在仓库所在机器执行 Git。
///
/// 路径按树中存储的 Unicode 形式传给 Git；只由对象哈希决定的结果按哈希复用。
public struct RepositoryFileViews: Sendable {
    /// 路径按字面匹配，并关闭 macOS 上把命令行参数转成 NFC 的处理：树中以 NFD 存储的路径只能按原样命中。
    package static var storedPathOptions: [String] { fileViewsStoredPathOptions() }

    /// 对象查询保留原始 Unicode 字节，路径中的魔法前缀由每个 pathspec 明确控制。
    package static var filePathOptions: [String] { fileViewsFilePathOptions() }

    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建只读查询服务，不立即访问仓库。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 文件历史里一个文件在某个提交中的改动；不跨重命名追踪，原路径为空。
    public static func change(of path: String) -> CommitFileChange {
        CommitFileChange(
            path: path,
            originalPath: nil,
            status: "M",
            additions: nil,
            deletions: nil
        )
    }

    /// 新旧路径互为祖先时，需要完整变更集定位其它分叉子树。
    public static func needsFileChangeScope(_ paths: [String]) -> Bool {
        fileViewsNeedsFileChangeScope(paths: paths)
    }

    /// 单文件补丁的字面包含与子项排除，保留祖先路径之间的重命名配对。
    ///
    /// - Parameters:
    ///   - paths: 要读取的真实新旧路径。
    ///   - changedPaths: 互为祖先时同一比较范围的全部新旧变更路径。
    public static func filePathspecs(_ paths: [String], changedPaths: [String] = []) -> [String] {
        fileViewsPathspecs(paths: paths, changedPaths: changedPaths)
    }

    /// 目录归属按 UTF-8 字节与路径组件边界判断。
    public static func contains(_ path: String, in directory: String) -> Bool {
        fileViewsDirectoryContains(path: path, directory: directory)
    }

    /// 读取修改过该文件的一页提交，从指定提交开始向前；不跨越重命名追踪。
    ///
    /// - Parameters:
    ///   - path: 树中存储的相对路径。
    ///   - revision: 起点提交的完整哈希，固定起点使翻页结果不随新提交变化。
    ///   - filter: 贡献者条件；版本范围由调用方解析成起点。
    ///   - offset: 跳过的提交数。
    ///   - limit: 本页最多的提交数。
    public func page(
        of path: String,
        from revision: String,
        filter: FileHistoryFilter = FileHistoryFilter(),
        offset: Int = 0,
        limit: Int = 100
    ) async throws -> HistoryPage {
        guard offset >= 0, (1 ... 1000).contains(limit) else {
            throw RepositoryReadError.invalidQuery
        }

        let ffiFilter = filter.ffiValue
        let ffiOffset = UInt64(offset)
        let ffiLimit = UInt64(limit)

        let page = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsPage(
                runner: ffiRunner,
                path: path,
                revision: revision,
                filter: ffiFilter,
                offset: ffiOffset,
                limit: ffiLimit,
                cancelToken: token
            )
        }

        return HistoryPage(
            commits: HistoryCommit.decode(from: page.rawBytes, records: page.records),
            hasMore: page.hasMore
        )
    }

    /// 符合条件的提交总数，用于时间线头部的计数。
    public func count(
        of path: String,
        from revision: String,
        filter: FileHistoryFilter = FileHistoryFilter()
    ) async throws -> Int {
        let ffiFilter = filter.ffiValue

        let total = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsCount(
                runner: ffiRunner,
                path: path,
                revision: revision,
                filter: ffiFilter,
                cancelToken: token
            )
        }

        return Int(total)
    }

    /// 指定版本中该路径的条目；版本中没有这个文件时为 nil。
    public func entry(at path: String, in revision: String) async throws -> TreeEntry? {
        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsEntry(
                runner: ffiRunner,
                path: path,
                revision: revision,
                cancelToken: token
            )
        }

        return result.map(TreeEntry.init(ffi:))
    }

    /// 指定版本中的全部文件与子模块，供文件选择器使用。
    public func files(in revision: String) async throws -> [TreeEntry] {
        let entries = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsFiles(
                runner: ffiRunner,
                revision: revision,
                cancelToken: token
            )
        }

        return entries.map(TreeEntry.init(ffi:))
    }

    /// 一棵树的一层条目，供历史文件树逐层展开；树对象只由哈希决定，按哈希复用。
    ///
    /// - Parameters:
    ///   - tree: 树对象的哈希，根目录是提交的树哈希。
    ///   - directory: 这棵树在仓库里的路径，拼在条目名前面；根目录为空。
    public func entries(ofTree tree: String, in directory: String = "") async throws -> [TreeEntry] {
        let entries = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsEntries(
                runner: ffiRunner,
                tree: tree,
                directory: directory,
                cancelToken: token
            )
        }

        return entries.map(TreeEntry.init(ffi:))
    }

    /// 按 Unicode 等价查找版本中的条目：工作区与树中同一文件名可能分别是 NFC 与 NFD。
    public func storedEntry(for path: String, in revision: String) async throws -> TreeEntry? {
        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsStoredEntry(
                runner: ffiRunner,
                path: path,
                revision: revision,
                cancelToken: token
            )
        }

        return result.map(TreeEntry.init(ffi:))
    }

    /// 文件条目的原始内容；子模块与目录没有文件内容。
    public func contents(of entry: TreeEntry) async throws -> Data {
        let ffiEntry = entry.ffiValue

        return try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsContents(
                runner: ffiRunner,
                entry: ffiEntry,
                cancelToken: token
            )
        }
    }

    /// 指定版本中逐行追溯到引入它的提交。
    public func blame(_ path: String, at revision: String) async throws -> FileBlame {
        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsBlame(
                runner: ffiRunner,
                path: path,
                revision: revision,
                cancelToken: token
            )
        }

        return FileBlame(ffi: result)
    }

    /// 指定提交之前修改过该文件的作者，按提交数从多到少排列。
    ///
    /// - Parameters:
    ///   - path: 树中存储的路径。
    ///   - revision: 起点提交的完整哈希。
    public func contributors(of path: String, at revision: String) async throws -> [FileContributor] {
        let contributors = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsContributorsOfPath(
                runner: ffiRunner,
                path: path,
                revision: revision,
                cancelToken: token
            )
        }

        return contributors.map(FileContributor.init(ffi:))
    }

    /// 指定提交之前整个仓库的作者与提交人，各按第一次出现的顺序从新到旧排列，供搜索框补全。
    ///
    /// - Parameter revision: 起点提交的完整哈希。
    public func contributors(at revision: String) async throws -> RepositoryContributors {
        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsContributorsAt(
                runner: ffiRunner,
                revision: revision,
                cancelToken: token
            )
        }

        return RepositoryContributors(ffi: result)
    }

    /// 该文件在指定提交中的补丁，与第一父提交比较。
    ///
    /// - Parameters:
    ///   - path: 树中存储的路径。
    ///   - commit: 提交哈希。
    ///   - options: 上下文行数、显示整个文件与忽略空白。
    ///   - warningKilobytes: 大 Diff 警告阈值，超过时不解析。
    ///   - showLarge: 是否放行超过阈值的补丁。
    public func diff(
        of path: String,
        in commit: String,
        options: DiffOptions = DiffOptions(),
        warningKilobytes: Int = DiffOptions.defaultWarningKilobytes,
        showLarge: Bool = false
    ) async throws -> CommitDiff {
        let ffiOptions = options.ffiValue
        let threshold = UInt64(max(0, warningKilobytes))

        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsDiff(
                runner: ffiRunner,
                path: path,
                commit: commit,
                options: ffiOptions,
                warningKilobytes: threshold,
                showLarge: showLarge,
                cancelToken: token
            )
        }

        return CommitDiff(ffi: result)
    }
}
