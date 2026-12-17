import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryHistory

/// 历史读取由 Rust 核心在仓库所在机器执行；分页根固定为对象哈希，避免新提交导致翻页重复。
public struct RepositoryHistory: Sendable {
    /// 屏蔽用户配置中的签名、编码与根提交显示选项，保持协议稳定；文件历史沿用同一组选项。
    package static let logOptions = [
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
        guard offset >= 0, (1 ... 1000).contains(limit) else {
            throw RepositoryReadError.invalidQuery
        }

        let ffiQuery = query.toFfiQuery()
        let ffiOffset = UInt64(offset)
        let ffiLimit = UInt64(limit)

        let page = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyPage(
                runner: ffiRunner,
                roots: roots,
                query: ffiQuery,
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

    /// 根提交显式显示全部新增，合并提交按指定方式比较；变更集只由提交哈希与方式决定，按参数复用。
    public func changes(
        in commit: String,
        mergeMode: MergeDiffMode = .firstParent
    ) async throws -> [CommitFileChange] {
        let mode = mergeMode.ffiValue

        let changes = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyChanges(
                runner: ffiRunner,
                commit: commit,
                mergeMode: mode,
                cancelToken: token
            )
        }

        return changes.map(CommitFileChange.init(ffi:))
    }

    /// 按需加载指定提交的文件补丁，不沿历史搜索更早修改；补丁按提交哈希、方式与路径复用。
    public func diff(
        in commit: String,
        file: CommitFileChange,
        mergeMode: MergeDiffMode = .firstParent,
        options: DiffOptions = DiffOptions(),
        warningKilobytes: Int = DiffOptions.defaultWarningKilobytes,
        showLarge: Bool = false
    ) async throws -> CommitDiff {
        let ffiFile = file.ffiValue
        let ffiMode = mergeMode.ffiValue
        let ffiOptions = options.ffiValue
        let threshold = UInt64(max(0, warningKilobytes))

        let result = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyDiff(
                runner: ffiRunner,
                commit: commit,
                file: ffiFile,
                mergeMode: ffiMode,
                options: ffiOptions,
                warningKilobytes: threshold,
                showLarge: showLarge,
                cancelToken: token
            )
        }

        return CommitDiff(ffi: result)
    }
}
