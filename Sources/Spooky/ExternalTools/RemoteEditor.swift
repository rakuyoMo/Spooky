import Foundation
import SpookyDomain

// MARK: - RemoteEditor + LocalFileSystem

extension RemoteEditor {
    /// 使用当前用户的本机主目录检查远程扩展并生成远程打开地址。
    static func url(
        host: String,
        path: String,
        bundleIdentifier: String?,
        home: URL = FileManager.default.homeDirectoryForCurrentUser
    ) -> URL? {
        url(
            host: host,
            path: path,
            bundleIdentifier: bundleIdentifier,
            home: home,
            listDirectory: { (try? FileManager.default.contentsOfDirectory(atPath: $0.path)) ?? [] }
        )
    }
}
