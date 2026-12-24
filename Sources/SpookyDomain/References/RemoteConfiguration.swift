import Foundation
import SpookyCoreBindings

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
        // swiftformat:disable:next acronyms
        ffiRemoteWebUrl(remoteUrl: remoteURL).flatMap { URL(string: $0) }
    }
}
