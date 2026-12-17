import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Query

extension RepositoryHistory {
    /// 从 `rev-list` 每行一个哈希的输出里找出提交的下标；不在其中时为 nil，有一行不是哈希时报告格式错误。
    package static func position(of commit: String, in output: Data) throws -> Int? {
        do {
            return try historyParseRevListPosition(commit: commit, output: output).map(Int.init)
        } catch {
            throw RustErrorMapping.mapHistoryError(error)
        }
    }

    /// 按查询数出固定根集合里的提交，最多数到 `limit`；数到上限时调用方按 “或更多” 显示，条件编译不了时为 0。
    public func count(
        roots: [String],
        query: HistoryQuery = HistoryQuery(),
        limit: Int
    ) async throws -> Int {
        guard limit > 0 else {
            throw RepositoryReadError.invalidQuery
        }

        let ffiQuery = query.toFfiQuery()
        let ffiLimit = UInt64(limit)

        let total = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyCount(
                runner: ffiRunner,
                roots: roots,
                query: ffiQuery,
                limit: ffiLimit,
                cancelToken: token
            )
        }

        return Int(total)
    }

    /// 提交在固定根集合按查询排序、筛选后的历史里的下标（0 起），只看前 `limit` 个；不在其中或条件编译不了时为 nil。
    ///
    /// 顺序与 ``page(roots:query:offset:limit:)`` 相同，回到历史时据此判断要找的提交排在多后面；不支持哈希条件。
    public func position(
        of commit: String,
        roots: [String],
        query: HistoryQuery = HistoryQuery(),
        limit: Int
    ) async throws -> Int? {
        guard limit > 0 else {
            throw RepositoryReadError.invalidQuery
        }

        let ffiQuery = query.toFfiQuery()
        let ffiLimit = UInt64(limit)

        let index = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyPosition(
                runner: ffiRunner,
                commit: commit,
                roots: roots,
                query: ffiQuery,
                limit: ffiLimit,
                cancelToken: token
            )
        }

        return index.map(Int.init)
    }

    /// 提交是否能从固定根集合中的某一个沿父提交到达。
    public func contains(_ commit: String, roots: [String]) async throws -> Bool {
        try await runner.withHistoryFFI { ffiRunner, token in
            try await historyContains(
                runner: ffiRunner,
                commit: commit,
                roots: roots,
                cancelToken: token
            )
        }
    }

    /// 仓库生效的配置下 `git log` 匹配说明、作者与提交人的写法。
    package func patternType() async throws -> HistoryQuery.PatternType {
        let ffiType = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyPatternType(runner: ffiRunner, cancelToken: token)
        }

        return HistoryQuery.PatternType(ffi: ffiType)
    }

    /// 校验一组提交的签名；校验结果随密钥环与 allowed signers 变化，不按哈希复用。
    public func signatures(of commits: [String]) async throws -> [String: CommitSignature] {
        let entries = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyVerifyCommitSignatures(
                runner: ffiRunner,
                commits: commits,
                cancelToken: token
            )
        }

        return Dictionary(
            uniqueKeysWithValues: entries.map {
                // swiftformat:disable:next acronyms
                ($0.commitId, CommitSignature(ffi: $0.signature))
            }
        )
    }
}
