import Foundation
import SpookyDomain

// MARK: SSHConfigFile + Files

extension SSHConfigFile {
    /// 当前用户的 SSH 配置文件 `~/.ssh/config`。
    public static var userFile: URL {
        FileManager.default.homeDirectoryForCurrentUser.appending(path: ".ssh/config")
    }

    /// 读出配置文件；文件不存在时是空的配置，不是 UTF-8 文本时抛出。
    ///
    /// - Parameter url: 配置文件的位置。
    public init(contentsOf url: URL) throws {
        do {
            self.init(text: try String(contentsOf: url, encoding: .utf8))
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            self.init()
        }
    }

    /// 把全文写回配置文件：先写进同目录的临时文件再替换，中途出错时原文件不变。
    ///
    /// 位置是符号链接时替换它最终指向的文件；已有文件的权限位照旧。
    /// 新文件只有本人可读写，所在的目录不存在时一并建出、只有本人可进：SSH 不接受别人可写的配置。
    ///
    /// - Parameter url: 配置文件的位置。
    public func write(to url: URL) throws {
        let manager = FileManager.default
        let target = url.resolvingSymlinksInPath()
        let permissions = try? manager.attributesOfItem(atPath: target.path)[.posixPermissions]

        try manager.createDirectory(
            at: target.deletingLastPathComponent(),
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )

        try Data(text.utf8).write(to: target, options: .atomic)
        try manager.setAttributes([.posixPermissions: permissions ?? 0o600], ofItemAtPath: target.path)
    }
}
