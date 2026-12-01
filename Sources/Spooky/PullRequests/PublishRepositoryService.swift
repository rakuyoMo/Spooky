import Foundation
import SpookyKit

// MARK: - PublishOwner

/// 发布仓库的 Account 下拉项：新建仓库用的账号，以及仓库归属的所有者。
struct PublishOwner: Hashable, Identifiable {
    /// 新建仓库用的账号。
    let account: HostingAccount

    /// 账号本人或所属组织。
    let owner: HostingOwner

    /// 账号与所有者组合后的唯一标识。
    var id: String {
        account.id.uuidString + "/" + owner.id
    }

    /// 本人显示 “用户名 – 实例”，组织显示路径。
    var title: String {
        owner.isUser ? account.username + " – " + account.instance.displayName : owner.path
    }
}

// MARK: - PublishRepositoryService

/// 发布仓库前的托管服务查询与规则：推算默认远端名、排序归属列表、并发读取可发布所有者与检查重名仓库。
@MainActor
struct PublishRepositoryService {
    /// 已登录的托管账号存储。
    let accounts: HostingAccounts

    /// 写入托管服务查询记录的活动列表。
    let activities: RepositoryActivities

    /// 当前待发布的仓库位置。
    let repository: RepositoryLocation?

    /// 预填的远端名：`origin` 未被占用时直接选用，否则依次尝试 `origin-2`、`origin-3`……
    ///
    /// - Parameter names: 仓库已有的远端名列表。
    static func remoteName(avoiding names: [String]) -> String {
        guard names.contains("origin") else {
            return "origin"
        }

        var suffix = 2

        while names.contains("origin-" + String(suffix)) {
            suffix += 1
        }

        return "origin-" + String(suffix)
    }

    /// 生成 Account 下拉项：按账号列表顺序排列，每个账号先放本人，再放按路径升序的组织；尚未读到所有者的账号不产出项。
    ///
    /// - Parameters:
    ///   - accounts: 已登录的托管账号。
    ///   - owners: 各账号已加载的可建仓所有者。
    static func items(of accounts: [HostingAccount], owners: [UUID: [HostingOwner]]) -> [PublishOwner] {
        accounts.flatMap { account in
            let loaded = owners[account.id] ?? []
            let users = loaded.filter(\.isUser)

            let organizations = loaded
                .filter { !$0.isUser }
                .sorted { $0.path.localizedStandardCompare($1.path) == .orderedAscending }

            return (users + organizations).map { PublishOwner(account: account, owner: $0) }
        }
    }

    /// 并发读取每个账号下可新建仓库的所有者，按到达顺序通过回调交付结果，并将每次请求记入 Activity。
    ///
    /// - Parameters:
    ///   - targetAccounts: 待读取所有者的账号列表。
    ///   - onResult: 单个账号读取完成后的回调。
    func loadOwners(
        for targetAccounts: [HostingAccount],
        onResult: @MainActor (UUID, Result<[HostingOwner], any Error>) -> Void
    ) async {
        let title = AppLocalization.text("publish.loadOwners.title")
        let repository = repository
        let activities = activities

        let clients = targetAccounts.compactMap { account in
            accounts.client(for: account).map { (account.id, $0) }
        }

        await withTaskGroup(of: (UUID, Result<[HostingOwner], any Error>).self) { group in
            for (id, client) in clients {
                group.addTask {
                    await (id, Self.owners(using: client, title: title, repository: repository, activities: activities))
                }
            }

            for await (id, result) in group {
                onResult(id, result)
            }
        }
    }

    /// 检查指定路径的同名仓库是否已存在于托管服务，并将查询记入 Activity。
    ///
    /// - Parameters:
    ///   - path: 包含所有者与仓库名的完整路径（如 `owner/repo`）。
    ///   - account: 执行查询的托管账号。
    /// - Returns: 仓库是否已存在；账号暂无可用客户端时返回 false。
    func repositoryExists(path: String, account: HostingAccount) async throws -> Bool {
        guard let client = accounts.client(for: account) else {
            return false
        }

        return try await activities.recordHosting(
            title: AppLocalization.text("publish.checkName.title"),
            repository: repository
        ) {
            try await client.repositoryExists(path)
        }
    }
}

// MARK: - Private

extension PublishRepositoryService {
    /// 用单个账号的 API 客户端读取所有者，失败封装为 Result 供并发聚合。
    private static func owners(
        using client: HostingClient,
        title: String,
        repository: RepositoryLocation?,
        activities: RepositoryActivities
    ) async -> Result<[HostingOwner], any Error> {
        do {
            let owners = try await activities.recordHosting(title: title, repository: repository) {
                try await client.owners()
            }

            return .success(owners)
        } catch {
            return .failure(error)
        }
    }
}
