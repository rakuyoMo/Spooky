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

    /// 配置键 `remote.<远端名>.<变量>` 里的远端名：第一个点与最后一个点之间的部分，远端名本身可以含点。
    ///
    /// `remote.pushDefault` 这类只有一个点、不属于某个远端的键返回 nil。
    package static func remoteName(inKey key: String) -> String? {
        guard
            key.hasPrefix("remote."),
            let last = key.lastIndex(of: "."),
            last > key.index(key.startIndex, offsetBy: 6)
        else {
            return nil
        }

        return String(key[key.index(key.startIndex, offsetBy: 7) ..< last])
    }

    /// 解析 `config -z --get-regexp ^remote\.` 的记录：每条是键、换行、值，没有值的键只有键本身。
    ///
    /// 键的第一个点与最后一个点之间是远端名，远端名本身可以含点；结果按远端名排序。
    package static func parse(_ data: Data) throws -> [Self] {
        var result: [String: Self] = [:]

        for record in data.split(separator: 0) {
            let key = String(decoding: record.prefix { $0 != 10 }, as: UTF8.self)
            let value = record.firstIndex(of: 10).map { String(decoding: record[($0 + 1)...], as: UTF8.self) }

            guard key.hasPrefix("remote.") else {
                throw RepositoryReadError.malformedOutput("remote config")
            }

            // `remote.pushDefault` 这类不属于某个远端的键不产生远端
            guard let name = remoteName(inKey: key), let last = key.lastIndex(of: ".") else { continue }

            var remote = result[name] ?? Self(name: name)

            // 变量名不分大小写，Git 输出时已转成小写；不认识的变量只保留远端名
            switch key[key.index(after: last)...].lowercased() {
            case "url":
                remote.urls += value.map { [$0] } ?? []

            case "pushurl":
                remote.pushURLs += value.map { [$0] } ?? []

            case "fetch":
                remote.fetchRefspecs += value.map { [$0] } ?? []

            case "push":
                remote.pushRefspecs += value.map { [$0] } ?? []

            case "skipfetchall":
                remote.skipsFetchAll = isTrue(value)

            default:
                break
            }

            result[name] = remote
        }

        return result.values.sorted { $0.name < $1.name }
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

    /// Git 把 true、yes、on、1 与空值都当作真。
    private static func isTrue(_ value: String?) -> Bool {
        guard let value else { return true }
        return ["true", "yes", "on", "1", ""].contains(value.lowercased())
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
