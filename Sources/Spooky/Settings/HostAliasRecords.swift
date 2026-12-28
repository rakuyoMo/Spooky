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

    /// 主机别名改名后，把按原来的别名记下的内容都换到新别名，并返回结构化迁移结果。
    ///
    /// - Parameters:
    ///   - alias: 原来的别名。
    ///   - renamed: 新别名。
    ///   - bookmarks: 仓库书签。
    ///   - persistence: 存放跨平台记录的持久化端口；为 nil 时回退 `UserDefaultsPersistence(defaults:)`。
    ///   - defaults: 存放纯 UI 偏好（`sidebarExpansion`）的位置，测试使用独立的偏好域。
    ///   - keychain: 存放凭据的安全存储端口，测试使用临时钥匙串或内存存储。
    @discardableResult
    static func rename(
        _ alias: String,
        to renamed: String,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) -> HostAliasMigrationOutcome {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)

        let outcome = HostAliasRecordsEngine.rename(
            alias,
            to: renamed,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )

        if outcome == .persisted || outcome == .unchanged {
            migrateSidebarExpansion(from: alias, to: renamed, defaults: defaults)
        }

        return outcome
    }

    /// 在改写 `~/.ssh/config` 之前先持久化主机别名迁移进度锚点。
    static func beginWithSSHConfig(
        _ alias: String,
        to renamed: String,
        sshBaseline: HostAliasSSHConfigBaseline,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) -> HostAliasMigrationBeginResult {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)

        return HostAliasRecordsEngine.beginWithSSHConfig(
            alias,
            to: renamed,
            sshBaseline: sshBaseline,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )
    }

    /// 清理 `~/.ssh/config` 写入失败后尚未开始执行的预置锚点。
    static func abortUnstarted(
        _ migrationID: String,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard
    ) {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)
        HostAliasRecordsEngine.abortUnstarted(migrationID, persistence: resolvedPersistence)
    }

    /// 在 `~/.ssh/config` 落盘后继续推进剩余书签、六类字典与凭据迁移，并在迁移收敛后同步侧边栏偏好。
    @discardableResult
    static func continueAfterSSHConfigPersisted(
        _ migrationID: String,
        from alias: String,
        to renamed: String,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) -> HostAliasMigrationOutcome {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)

        let outcome = HostAliasRecordsEngine.continueAfterSSHConfigPersisted(
            migrationID,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )

        if outcome == .persisted || outcome == .unchanged {
            migrateSidebarExpansion(from: alias, to: renamed, defaults: defaults)
        }

        return outcome
    }

    /// 显式重试指定持久化迁移锚点，成功收敛时同步迁移纯 UI 侧边栏偏好。
    @discardableResult
    static func retry(
        _ summary: PendingHostAliasMigrationSummary,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) -> HostAliasMigrationOutcome {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)

        let outcome = HostAliasRecordsEngine.retry(
            summary.id,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )

        if outcome == .persisted || outcome == .unchanged {
            migrateSidebarExpansion(from: summary.oldAlias, to: summary.newAlias, defaults: defaults)
        }

        return outcome
    }

    /// 显式取消指定持久化迁移锚点，撤销未落盘队列项并安全清理半途凭据副本。
    @discardableResult
    static func cancel(
        _ migrationID: String,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) -> Bool {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)

        return HostAliasRecordsEngine.cancel(
            migrationID,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )
    }

    /// 读取全部待恢复的主机别名迁移摘要。
    static func pendingMigrations(
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard
    ) -> [PendingHostAliasMigrationSummary] {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)
        return HostAliasRecordsEngine.pendingMigrations(persistence: resolvedPersistence)
    }

    /// 迁移纯 macOS UI 偏好中的侧边栏展开态。
    private static func migrateSidebarExpansion(
        from alias: String,
        to renamed: String,
        defaults: UserDefaults
    ) {
        // 侧边栏展开态属于纯 macOS UI 偏好，字典值为数组而非强类型标量，留在 UI 层按原格式迁移
        guard
            let records = defaults.dictionary(forKey: SidebarExpansion.storageKey),
            let updated = HostAliasRecordsEngine.remapKeys(in: records, from: alias, to: renamed)
        else { return }

        defaults.set(updated, forKey: SidebarExpansion.storageKey)
    }
}
