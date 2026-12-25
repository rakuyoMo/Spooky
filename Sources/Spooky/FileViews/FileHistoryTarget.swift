import Foundation
import SpookyCoreBindings
import SpookyDomain
import SpookyMacAdapters

// MARK: - FileHistoryTarget + Git Loading

extension FileHistoryTarget {
    /// 解析两侧对象，不把查询失败当成对象缺失。
    static func load(
        path: String,
        originalPath: String? = nil,
        commit: HistoryCommit,
        runner: GitRunner
    ) async throws -> Self {
        let firstParent = commit.parents.first

        let raw = try await runner.withHistoryFFI { ffiRunner, token in
            // swiftformat:disable acronyms
            try await fileViewsLoadTarget(
                runner: ffiRunner,
                path: path,
                originalPath: originalPath,
                commitId: commit.id,
                firstParentId: firstParent,
                cancelToken: token
            )
            // swiftformat:enable acronyms
        }

        return Self(ffi: raw)
    }

    /// 完整变更集先保留重命名配对，再按目标目录的组件边界筛选。
    static func changes(
        path: String,
        commit: HistoryCommit,
        runner: GitRunner
    ) async throws -> [CommitFileChange] {
        let raw = try await runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsDirectoryChanges(
                runner: ffiRunner,
                dirPath: path,

                // swiftformat:disable:next acronyms
                commitId: commit.id,
                cancelToken: token
            )
        }

        return raw.map(CommitFileChange.init(ffi:))
    }
}
