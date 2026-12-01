import Foundation

// MARK: - RepositoryLocation + Coding

extension RepositoryLocation {
    /// 持久化与显式链接中的位置类型。
    public enum Kind: String, Codable, Sendable {
        /// 当前客户端直接访问。
        case local

        /// 经主机别名访问。
        case remote
    }

    /// 平面位置记录的键。
    private enum Key: String, CodingKey {
        case kind
        case host
        case path
    }

    /// 旧的 Swift 枚举记录以 case 名称作外层键。
    private enum Legacy: Codable {
        case local(path: String)
        case remote(host: String, path: String)
    }

    /// 读取结构化位置，同时接受旧枚举记录及显示路径。
    public init(from decoder: any Decoder) throws {
        if let text = try? decoder.singleValueContainer().decode(String.self) {
            guard let location = Self(displayPath: text) else {
                throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "location"))
            }

            self = location
            return
        }

        let values = try decoder.container(keyedBy: Key.self)

        guard let kind = try values.decodeIfPresent(Kind.self, forKey: .kind) else {
            switch try Legacy(from: decoder) {
            case .local(let path): self = .local(path: path)
            case .remote(let host, let path): self = .remote(host: host, path: path)
            }

            return
        }

        let path = try values.decode(String.self, forKey: .path)
        switch kind {
        case .local: self = .local(path: path)
        case .remote: self = try .remote(host: values.decode(String.self, forKey: .host), path: path)
        }
    }

    /// 还原显示路径；为旧窗口恢复和链接保留已知的 POSIX 语义，通用入口优先识别 Windows 盘符。
    public init?(displayPath: String, kind: Kind? = nil, legacyPOSIX: Bool = false) {
        if
            kind == .local || displayPath.hasPrefix("/")
            || (!legacyPOSIX && kind == nil && LocalPath(displayPath).hasDriveRoot)
        {
            guard kind != .remote, !displayPath.isEmpty else { return nil }

            self = .local(path: displayPath)
            return
        }

        guard let separator = displayPath.firstIndex(of: ":") else {
            return nil
        }

        let host = String(displayPath[..<separator])
        let path = String(displayPath[displayPath.index(after: separator)...])

        guard !path.isEmpty, SSHHostAlias.isConnectable(host) else {
            return nil
        }

        self = .remote(host: host, path: path)
    }

    /// 明确区分本机与服务器路径，避免按冒号推断位置。
    public func encode(to encoder: any Encoder) throws {
        var values = encoder.container(keyedBy: Key.self)
        try values.encode(path, forKey: .path)

        if let host {
            try values.encode(Kind.remote, forKey: .kind)
            try values.encode(host, forKey: .host)
        } else {
            try values.encode(Kind.local, forKey: .kind)
        }
    }
}
