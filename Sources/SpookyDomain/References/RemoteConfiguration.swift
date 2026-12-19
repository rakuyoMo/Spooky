import Foundation

// MARK: - RemoteConfiguration

/// 一个远端在 Git 配置里的设置：地址、refspec 与自动获取排除项。
public struct RemoteConfiguration: Sendable, Equatable, Identifiable {
    /// 远端名。
    public let name: String

    /// `remote.<名称>.url` 的全部值；获取用第一个。
    public var urls: [String] = []

    /// `remote.<名称>.pushurl` 的全部值；为空时推送也用获取地址。
    public var pushURLs: [String] = []

    /// 获取用的 refspec，按配置顺序。
    public var fetchRefspecs: [String] = []

    /// 推送用的 refspec，按配置顺序。
    public var pushRefspecs: [String] = []

    /// `remote.<名称>.skipFetchAll`：自动获取与获取全部远端时跳过这个远端。
    public var skipsFetchAll = false

    /// 以远端名作身份。
    public var id: String { name }

    /// 获取地址。
    public var url: String? { urls.first }

    /// 推送实际使用的地址：有推送地址时用它，否则用获取地址。
    public var effectivePushURL: String? { pushURLs.first ?? urls.first }

    /// 在浏览器中打开的网页地址；获取地址换算不出时为 nil。
    public var webURL: URL? { url.flatMap(Self.webURL(for:)) }

    /// 创建一份只有名字的配置，其余设置为空。
    public init(name: String) {
        self.name = name
    }

    /// 由远端地址换算网页地址：HTTP(S) 保留协议与端口，SSH、git 协议与 scp 写法换成 HTTPS 并去掉端口；
    /// 用户名、口令、末尾的 “/” 与 “.git” 都去掉。本机路径、`file://` 与其它协议换算不出，返回 nil。
    public static func webURL(for remoteURL: String) -> URL? {
        var components = URLComponents()
        let value = remoteURL.trimmingCharacters(in: .whitespaces)
        var path: String

        if value.contains("://") {
            guard
                let parsed = URLComponents(string: value),
                let scheme = parsed.scheme?.lowercased(),
                let host = parsed.host,
                !host.isEmpty
            else {
                return nil
            }

            switch scheme {
            case "http", "https":
                components.scheme = scheme
                components.port = parsed.port

            case "ssh", "git", "git+ssh", "ssh+git":
                components.scheme = "https"

            default:
                return nil
            }

            components.host = host
            path = parsed.path
        } else if let scp = scpParts(of: value) {
            components.scheme = "https"
            components.host = scp.host
            path = "/" + scp.path.drop { $0 == "/" }
        } else {
            return nil
        }

        while path.hasSuffix("/") {
            path.removeLast()
        }

        if path.lowercased().hasSuffix(".git") {
            path.removeLast(4)
        }

        guard path.count > 1 else {
            return nil
        }

        components.path = path
        return components.url
    }

    /// scp 写法 `[用户@]主机:路径` 的主机与路径；冒号前含 “/” 的是本机路径，不是 scp 写法。
    private static func scpParts(of value: String) -> (host: String, path: String)? {
        guard let colon = value.firstIndex(of: ":") else {
            return nil
        }

        let authority = value[..<colon]
        let path = String(value[value.index(after: colon)...])
        let host = authority.split(separator: "@", omittingEmptySubsequences: false).last.map(String.init) ?? ""

        guard !host.isEmpty, !authority.contains("/"), !path.isEmpty else {
            return nil
        }

        return (host, path)
    }
}
