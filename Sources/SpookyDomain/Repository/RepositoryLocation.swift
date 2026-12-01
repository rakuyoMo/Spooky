import Foundation

/// 仓库所在的位置：本机，或某台 SSH 主机上
///
/// 远端仓库以 “主机别名 + 远端路径” 标识。别名取自 `~/.ssh/config`，
/// 择路、连接复用、密钥与主机指纹都交给系统 ssh 处理。
public enum RepositoryLocation: Hashable, Sendable, Codable {
    /// 本机仓库，`path` 为工作区的绝对路径
    case local(path: String)

    /// 远端仓库，`host` 为 `~/.ssh/config` 里的主机别名，`path` 为远端工作区的路径
    case remote(host: String, path: String)

    /// 工作区绝对路径；远端路径不经过本机文件系统归一化。
    public var path: String {
        switch self {
        case .local(let path), .remote(_, let path): path
        }
    }

    /// 服务器别名，本机仓库没有主机前缀。
    public var host: String? {
        guard case .remote(let host, _) = self else { return nil }
        return host
    }

    /// 仓库名在服务器模式下始终带主机前缀。
    public var name: String {
        switch self {
        case .local(let path): LocalPath(path).name
        case .remote(let host, let path): host + ":" + RemotePosixPath(path).name
        }
    }

    /// 复制路径与标题使用同一种不会混淆机器的表示。
    public var displayPath: String { (host.map { $0 + ":" } ?? "") + path }

    /// 服务器上的位置按别名与路径的 UTF-8 字节区分：服务器的文件系统可以并存规范等价、字节不同的两个目录；
    /// 本机路径按字符串比较，与 macOS 文件系统不区分 Unicode 规范化一致。
    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.matches(rhs, localPaths: .canonicalUnicode)
    }

    /// 各平台可按本机路径语义比较仓库；服务器别名与路径始终按 UTF-8 字节比较。
    public func matches(_ other: Self, localPaths: LocalPath.Equivalence) -> Bool {
        switch (self, other) {
        case (.local(let left), .local(let right)):
            LocalPath(left).matches(LocalPath(right), using: localPaths)

        case (.remote(let leftHost, let leftPath), .remote(let rightHost, let rightPath)):
            leftHost.utf8.elementsEqual(rightHost.utf8) && leftPath.utf8.elementsEqual(rightPath.utf8)

        default:
            false
        }
    }

    /// 与相等判断的区分方式一致：服务器上的位置按 UTF-8 字节取哈希。
    public func hash(into hasher: inout Hasher) {
        switch self {
        case .local(let path):
            hasher.combine(path)

        case .remote(let host, let path):
            hasher.combine(Array(host.utf8))
            hasher.combine(Array(path.utf8))
        }
    }
}
