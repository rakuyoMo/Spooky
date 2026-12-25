import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryReflog

/// HEAD 与本地分支的引用日志：分页读取、按说明搜索，以及把分支恢复到某条记录。
public struct RepositoryReflog: Sendable {
    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建引用日志服务。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 读取一页引用日志；搜索只匹配记录的说明，不区分大小写，按字面匹配。
    ///
    /// - Parameters:
    ///   - reference: `HEAD` 或本地分支的完整引用名。
    ///   - text: 搜索框里的文字，空白表示不过滤。
    ///   - offset: 跳过的记录数。
    ///   - limit: 本页最多的记录数。
    public func page(
        of reference: String,
        matching text: String = "",
        offset: Int = 0,
        limit: Int = 100
    ) async throws -> ReflogPage {
        guard offset >= 0, limit > 0 else {
            throw RepositoryReadError.invalidQuery
        }

        let ffiOffset = UInt64(offset)
        let ffiLimit = UInt64(limit)

        let page = try await runner.withHistoryFFI { ffiRunner, token in
            try await reflogPage(
                runner: ffiRunner,
                reference: reference,
                matching: text,
                offset: ffiOffset,
                limit: ffiLimit,
                cancelToken: token
            )
        }

        return ReflogPage(
            entries: ReflogEntry.decode(from: page.rawBytes, records: page.records),
            hasMore: page.hasMore
        )
    }

    /// 把本地分支移回某条记录的提交，不动索引与工作区；分支已不在 `expected` 上时 Git 拒绝更新。
    ///
    /// - Parameters:
    ///   - branch: 本地分支的完整引用名。
    ///   - commit: 记录里的提交。
    ///   - expected: 读取列表时分支所在的提交。
    public func restore(_ branch: String, to commit: String, expected: String) async throws {
        try await runner.withHistoryFFI { ffiRunner, token in
            try await reflogRestore(
                runner: ffiRunner,
                branch: branch,
                to: commit,
                expected: expected,
                cancelToken: token
            )
        }
    }
}
