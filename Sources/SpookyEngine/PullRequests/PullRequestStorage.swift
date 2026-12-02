import Foundation
import SpookyDomain

// MARK: - PullRequestTarget

/// 一个远端在托管服务上对应的账号与项目，或对应不上的原因。
public enum PullRequestTarget: Equatable, Sendable {
    /// 对应到账号与项目。
    case resolved(account: HostingAccount, project: String)

    /// 远端在已知的实例上，但还没有登录这个实例的账号。
    case noAccount(HostingInstance)

    /// 同一实例上有多个账号，需要选一个；带上候选与项目路径。
    case chooseAccount([HostingAccount], project: String)

    /// 远端地址不属于支持的托管服务，或别名、地址与实例不一致，需要手动关联。
    case unsupported

    /// 选中的远端对应的服务；对应不上时为 nil。
    public var service: HostingService? {
        switch self {
        case .resolved(let account, _): account.instance.service
        case .noAccount(let instance): instance.service
        case .chooseAccount(let accounts, _): accounts.first?.instance.service
        case .unsupported: nil
        }
    }

    /// 按手动关联、已登录账号的实例与已知实例的顺序找出远端对应的账号与项目。
    public static func resolve(
        remoteURL: String,
        accounts: [HostingAccount],
        associations: [String: PullRequestAssociation]
    ) -> Self {
        // 手动关联优先，账号已被移除时当作没有关联
        if let association = associations[remoteURL], let account = accounts.first(where: { $0.id == association.account }) {
            guard let project = association.project ?? account.instance.projectPath(forRemote: remoteURL) else {
                return .unsupported
            }

            return .resolved(account: account, project: project)
        }

        // 地址属于某个已登录账号的实例
        let matches = accounts.compactMap { account in
            account.instance.projectPath(forRemote: remoteURL).map { (account, $0) }
        }

        if let (account, project) = matches.first {
            return matches.count == 1
                ? .resolved(account: account, project: project)
                : .chooseAccount(
                    matches.map(\.0),
                    project: project
                )
        }

        // 地址在 github.com 或 GitLab.com 上，只是还没有账号
        for instance in [HostingInstance.github, .gitlabCom] where instance.projectPath(forRemote: remoteURL) != nil {
            return .noAccount(instance)
        }

        return .unsupported
    }
}

// MARK: - PullRequestAssociation

/// 一个远端地址手动关联或选定的账号，以及手动填写的项目路径。
public struct PullRequestAssociation: Codable, Equatable, Sendable {
    /// 账号标识。
    public var account: UUID

    /// 手动填写的项目路径；为 nil 时按账号的实例从地址推出。
    public var project: String?

    /// 创建远端与托管账号的关联记录。
    public init(account: UUID, project: String? = nil) {
        self.account = account
        self.project = project
    }
}

// MARK: - PullRequestAssociations

/// 远端地址到账号与项目的手动关联，经持久化端口读写，全部窗口共用。
public enum PullRequestAssociations {
    /// 持久化键，值为远端地址到关联的 JSON。
    public static let key = "hostingAssociations"

    /// 读出全部关联；内容损坏时视为没有关联。
    public static func load(from persistence: any PersistencePort) -> [String: PullRequestAssociation] {
        persistence.data(forKey: key)
            .flatMap { try? JSONDecoder().decode([String: PullRequestAssociation].self, from: $0) } ?? [:]
    }

    /// 保存或删除一个远端地址的关联。
    public static func set(
        _ association: PullRequestAssociation?,
        for remoteURL: String,
        in persistence: any PersistencePort
    ) {
        var all = load(from: persistence)
        all[remoteURL] = association

        if let data = try? JSONEncoder().encode(all) {
            persistence.set(data, forKey: key)
        }
    }
}

// MARK: - PullRequestServices

/// 各仓库上次认出的托管服务，经持久化端口读写：打开仓库后、读出远端之前，界面按它取 Pull Request 或 Merge Request 的叫法。
public enum PullRequestServices {
    /// 持久化键，值以仓库的显示路径为键，记服务的原始值。
    public static let key = "hostingServices"

    /// 上次打开这个仓库时认出的服务；没有记过或记录无法识别时为 nil。
    public static func stored(for repository: RepositoryLocation, persistence: any PersistencePort) -> HostingService? {
        persistence.stringDictionary(forKey: key)?[repository.displayPath].flatMap(HostingService.init)
    }

    /// 记下这个仓库的服务；与已记的相同时不写存储。
    public static func store(
        _ service: HostingService?,
        for repository: RepositoryLocation,
        persistence: any PersistencePort
    ) {
        guard service != stored(for: repository, persistence: persistence) else {
            return
        }

        var services = persistence.stringDictionary(forKey: key) ?? [:]
        services[repository.displayPath] = service?.rawValue
        persistence.set(services, forKey: key)
    }
}
