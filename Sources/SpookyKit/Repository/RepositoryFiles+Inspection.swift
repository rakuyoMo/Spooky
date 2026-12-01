import Foundation
import SpookyDomain

extension RepositoryFiles: RepositoryFilePort {
    /// 远端在服务器上检查原路径；本机按操作要求处理链接与执行位。
    package func inspect(_ paths: [String], checking: PathInspection) async throws -> [Bool] {
        if let remote = runner.remote {
            return try await remote.inspect(paths)
        }

        let files = FileManager.default

        return paths.map { path in
            switch checking {
            case .exists: files.fileExists(atPath: path)
            case .directoryEntry: (try? files.attributesOfItem(atPath: path)) != nil
            case .hook: files.isExecutableFile(atPath: path)
            }
        }
    }

    /// 本机路径解析链接，服务器路径按 POSIX 的点成分规范化。
    package func normalized(_ path: String) -> String {
        if runner.location.host != nil {
            return RemotePosixPath(path).standardized.value
        }

        return URL(filePath: path).resolvingSymlinksInPath().path
    }
}
