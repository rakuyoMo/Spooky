import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - HostAliasRecords

/// 按主机别名记下的内容：委托无头 `HostAliasRecordsEngine` 迁移跨平台存储与凭据，并同步迁移纯 UI 的侧边栏展开态。
@MainActor
enum HostAliasRecords {
    /// 以仓库的显示路径（`<别名>:<路径>`）为键的偏好。
    static let repositoryKeys = [
        ServerLocalLocation.key,
        ServerLocalLocation.legacyKey,
        SidebarExpansion.storageKey,
        WorkingCopyListMode.repositoryStorageKey,
        RemoteFetchTimes.key,
        PullRequestServices.key,
        BranchArchiving.lastCheckKey,
    ]

    /// 主机别名改名后，把按原来的别名记下的内容都换到新别名。
    ///
    /// - Parameters:
    ///   - alias: 原来的别名。
    ///   - renamed: 新别名。
    ///   - bookmarks: 仓库书签。
    ///   - persistence: 存放跨平台记录的持久化端口；为 nil 时回退 `UserDefaultsPersistence(defaults:)`。
    ///   - defaults: 存放纯 UI 偏好（`sidebarExpansion`）的位置，测试使用独立的偏好域。
    ///   - keychain: 存放凭据的钥匙串，测试使用临时钥匙串。
    static func rename(
        _ alias: String,
        to renamed: String,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: SecurityKeychain = .shared
    ) {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)

        HostAliasRecordsEngine.rename(
            alias,
            to: renamed,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )

        // 侧边栏展开态属于纯 macOS UI 偏好，字典值为数组而非强类型标量，留在 UI 层按原格式迁移
        guard
            let records = defaults.dictionary(forKey: SidebarExpansion.storageKey),
            let updated = HostAliasRecordsEngine.remapKeys(in: records, from: alias, to: renamed)
        else { return }

        defaults.set(updated, forKey: SidebarExpansion.storageKey)
    }
}
