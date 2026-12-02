import Foundation
import SpookyDomain

// MARK: - RepositoryReferences

extension RepositoryReferences {
    /// 一次读取全部本地分支的置顶、归档、父分支与分支整理的标记；没有任何记录时返回空表。
    public func metadata() async throws -> [String: BranchMetadata] {
        let pattern = "^branch\\..*\\.(" + BranchMetadata.keys.joined(separator: "|") + ")$"

        // 没有匹配的键时 config 以 1 退出，是正常的空结果。
        let result = try await runner.execute(
            ["config", "-z", "--get-regexp", pattern],
            acceptedExitCodes: [0, 1]
        )

        return try BranchMetadata.parse(result.standardOutput)
    }

    /// 置顶或取消置顶若干本地分支，多条配置写入作为一次仓库操作。
    public func setPinned(_ pinned: Bool, branches: [String]) async throws {
        try await setFlag(BranchMetadata.pinnedKey, to: pinned, branches: branches)
    }

    /// 归档或取消归档若干本地分支，多条配置写入作为一次仓库操作。
    ///
    /// 取消归档同时清除待审阅标记；自动归档传入 `review` 为 true，给这批分支记上待审阅。
    public func setArchived(_ archived: Bool, branches: [String], review: Bool = false) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await service.setFlag(BranchMetadata.archivedKey, to: archived, branches: branches)

            if !archived || review {
                try await service.setFlag(BranchMetadata.archiveReviewKey, to: archived && review, branches: branches)
            }
        }
    }

    /// 设置或取消若干本地分支的 “自动归档时跳过”。
    public func setSkipsAutoArchive(_ skips: Bool, branches: [String]) async throws {
        try await setFlag(BranchMetadata.skipAutoArchiveKey, to: skips, branches: branches)
    }

    /// 清除若干自动归档分支的待审阅标记。
    public func markArchiveReviewed(branches: [String]) async throws {
        try await setFlag(BranchMetadata.archiveReviewKey, to: false, branches: branches)
    }

    /// 设置或移除父分支；父分支必须是完整引用名，传 nil 表示移除。
    public func setParent(_ parent: String?, of branch: String) async throws {
        let key = try BranchMetadata.configKey(BranchMetadata.parentKey, of: branch)

        guard let parent else {
            try await unset(key)
            return
        }

        guard parent.hasPrefix("refs/"), parent != branch else {
            throw RepositoryReadError.invalidQuery
        }

        _ = try await runner.run(["config", "--local", key, parent])
    }

    /// 布尔标记只写 true；取消时删除键，让配置里不留下 false 值。
    private func setFlag(_ variable: String, to value: Bool, branches: [String]) async throws {
        let keys = try branches.map { try BranchMetadata.configKey(variable, of: $0) }

        guard !keys.isEmpty else { throw RepositoryReadError.invalidQuery }

        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            for key in keys {
                if value {
                    _ = try await runner.run(["config", "--local", key, "true"])
                } else {
                    try await service.unset(key)
                }
            }
        }
    }

    /// 键本来就不存在时 Git 以 5 退出，结果与删除成功相同。
    private func unset(_ key: String) async throws {
        _ = try await runner.execute(["config", "--local", "--unset-all", key], acceptedExitCodes: [0, 5])
    }
}
