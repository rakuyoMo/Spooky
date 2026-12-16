import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryFilePort

extension RepositoryFiles: RepositoryFilePort {
    /// 远端在服务器上检查原路径；本机按操作要求处理链接与执行位。
    package func inspect(_ paths: [String], checking: PathInspection) async throws -> [Bool] {
        guard !paths.isEmpty else {
            return []
        }

        let mode: FfiPathInspection =
            switch checking {
            case .exists:
                .exists

            case .directoryEntry:
                .directoryEntry

            case .hook:
                .hook
            }

        return try await performFileTask { token in
            try await repositoryFilesInspect(
                runner: runner.ffi,
                paths: paths,
                checking: mode,
                cancelToken: token
            )
        }
    }

    /// 本机路径解析链接，服务器路径按 POSIX 的点成分规范化。
    package func normalized(_ path: String) -> String {
        repositoryFilesNormalized(runner: runner.ffi, path: path)
    }
}
