import Foundation

// MARK: - HostingOwner

/// 可以在其下新建仓库的所有者：账号本人，或 GitHub 的组织、GitLab 的 Group。
public struct HostingOwner: Sendable, Hashable, Identifiable {
    /// GitHub 是登录名，GitLab 是命名空间编号。
    public let id: String

    /// 显示与拼项目路径用的名字：GitHub 的登录名，GitLab 的完整命名空间路径。
    public let path: String

    /// 是账号本人。
    public let isUser: Bool

    /// 创建所有者；解析与测试使用。
    ///
    /// - Parameters:
    ///   - id: 所有者标识。
    ///   - path: 用于显示与拼接项目路径的名称或完整路径。
    ///   - isUser: 是否为当前账号本人。
    public init(id: String, path: String, isUser: Bool) {
        self.id = id
        self.path = path
        self.isUser = isUser
    }
}

// MARK: - HostingVisibility

/// 新仓库的可见性；`internal` 只有 GitLab 有。
public enum HostingVisibility: String, Sendable, Hashable, CaseIterable {
    /// 只有成员可见。
    case `private`

    /// 实例里登录的用户都可见。
    case `internal`

    /// 所有人可见。
    case `public`
}

// MARK: - HostingRepository

/// 新建好的远端仓库：项目路径、网页地址与 HTTPS 克隆地址。
public struct HostingRepository: Sendable, Hashable {
    /// 项目路径，如 `owner/repo`。
    public let project: String

    /// 网页地址。
    public let webURL: URL?

    /// HTTPS 克隆地址。
    public let httpsURL: String

    /// 创建仓库描述；解析与测试使用。
    ///
    /// - Parameters:
    ///   - project: 完整项目路径。
    ///   - webURL: 网页地址。
    ///   - httpsURL: HTTPS 克隆地址。
    public init(project: String, webURL: URL?, httpsURL: String) {
        self.project = project
        self.webURL = webURL
        self.httpsURL = httpsURL
    }
}

// MARK: - HostingIssue

/// 托管服务上一个打开着的 Issue，提交信息里的 `#` 补全列出它们。
public struct HostingIssue: Sendable, Hashable, Identifiable {
    /// 项目内的编号。
    public let number: Int

    /// 标题。
    public let title: String

    /// 以编号区分。
    public var id: Int {
        number
    }

    /// 创建 Issue；解析与测试使用。
    ///
    /// - Parameters:
    ///   - number: 项目内编号。
    ///   - title: Issue 标题。
    public init(number: Int, title: String) {
        self.number = number
        self.title = title
    }
}
