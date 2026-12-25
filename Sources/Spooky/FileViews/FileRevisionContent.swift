import Foundation
import SpookyCoreBindings
import SpookyDomain
import SpookyMacAdapters

// MARK: - FileRevisionContent + Git Loading

extension FileRevisionContent {
    /// 按 Unicode 等价找到版本中的条目后读取内容，并判断能否以文本显示。
    static func load(
        _ path: String,
        at revision: String,
        views: RepositoryFileViews
    ) async throws -> Self {
        let raw = try await views.runner.withHistoryFFI { ffiRunner, token in
            try await fileViewsLoadRevisionContent(
                runner: ffiRunner,
                path: path,
                revision: revision,
                cancelToken: token
            )
        }

        return Self(ffi: raw)
    }
}
