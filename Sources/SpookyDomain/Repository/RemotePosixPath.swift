/// 远端位置按 POSIX 的斜杠切分，不依赖客户端的文件系统。
public struct RemotePosixPath: Sendable {
    /// 服务器使用的原始路径。
    public let value: String

    /// 路径里的最后一段，根目录显示为斜杠。
    public var name: String {
        value.split(separator: "/").last.map(String.init) ?? (value.hasPrefix("/") ? "/" : value)
    }

    /// 上级目录；服务器根目录的上级仍是根目录。
    public var parent: Self {
        let parts = value.split(separator: "/").dropLast().joined(separator: "/")
        return Self(value.hasPrefix("/") ? "/" + parts : parts)
    }

    /// 消去点路径成分，不访问服务器文件系统。
    public var standardized: Self {
        var components: [Substring] = []

        for component in value.split(separator: "/") {
            switch component {
            case ".": continue
            case ".." where !components.isEmpty && components.last != "..": components.removeLast()
            case ".." where value.hasPrefix("/"): continue
            default: components.append(component)
            }
        }

        return Self((value.hasPrefix("/") ? "/" : "") + components.joined(separator: "/"))
    }

    /// 只按原始文本存放远端路径。
    public init(_ value: String) {
        self.value = value
    }

    /// 以服务器路径分隔符追加相对路径。
    public func appending(_ path: String) -> Self {
        Self(value + (value.hasSuffix("/") || value.isEmpty ? "" : "/") + path)
    }
}
