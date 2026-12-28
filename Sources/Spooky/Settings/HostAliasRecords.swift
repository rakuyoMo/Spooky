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
        let sidebarSourceKeys = extractSidebarSourceKeys(for: alias, in: defaults)

        let result = HostAliasRecordsEngine.renameWithSidebarKeys(
            alias,
            to: renamed,
            sidebarSourceKeys: sidebarSourceKeys,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )

        if result.outcome == .persisted, let migrationID = result.migrationID, !sidebarSourceKeys.isEmpty {
            return finalizeSidebarMigrationIfNeeded(
                migrationID: migrationID,
                expectsSidebar: true,
                persistence: resolvedPersistence,
                defaults: defaults
            )
        }

        return result.outcome
    }

    /// 在改写 `~/.ssh/config` 之前先持久化主机别名迁移进度锚点（含冻结的侧边栏源键）。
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
        let sidebarSourceKeys = extractSidebarSourceKeys(for: alias, in: defaults)

        return HostAliasRecordsEngine.beginWithSSHConfig(
            alias,
            to: renamed,
            sshBaseline: sshBaseline,
            sidebarSourceKeys: sidebarSourceKeys,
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

    /// 在 `~/.ssh/config` 落盘后继续推进剩余书签、六类字典与凭据迁移，并在迁移收敛后按绑定计划同步侧边栏偏好。
    @discardableResult
    static func continueAfterSSHConfigPersisted(
        _ migrationID: String,
        from _: String,
        to _: String,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) -> HostAliasMigrationOutcome {
        let resolvedPersistence = persistence ?? UserDefaultsPersistence(defaults: defaults)
        let expectsSidebar = HostAliasRecordsEngine.pendingMigrations(persistence: resolvedPersistence)
            .first { $0.id == migrationID }?
            .sidebarPending ?? false

        let outcome = HostAliasRecordsEngine.continueAfterSSHConfigPersisted(
            migrationID,
            bookmarks: bookmarks.core,
            persistence: resolvedPersistence,
            secrets: keychain
        )

        if outcome == .persisted {
            return finalizeSidebarMigrationIfNeeded(
                migrationID: migrationID,
                expectsSidebar: expectsSidebar,
                persistence: resolvedPersistence,
                defaults: defaults
            )
        }

        return outcome
    }

    /// 显式重试指定持久化迁移锚点；记录已缺失或被取消时返回 `.notFound` 且绝不改写侧边栏偏好。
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

        if outcome == .persisted {
            return finalizeSidebarMigrationIfNeeded(
                migrationID: summary.id,
                expectsSidebar: summary.sidebarPending,
                persistence: resolvedPersistence,
                defaults: defaults
            )
        }

        return outcome
    }

    /// 显式取消指定持久化迁移锚点，并返回结构化清理结果。
    @discardableResult
    static func cancel(
        _ migrationID: String,
        bookmarks: RepositoryBookmarks,
        persistence: (any PersistencePort)? = nil,
        defaults: UserDefaults = .standard,
        keychain: any SecretStorePort = SecurityKeychain.shared
    ) -> HostAliasCancelOutcome {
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

    /// 提取发起迁移时刻 `defaults["sidebarExpansion"]` 中归属指定主机别名的源键列表。
    private static func extractSidebarSourceKeys(
        for alias: String,
        in defaults: UserDefaults
    ) -> [String] {
        guard let records = defaults.dictionary(forKey: SidebarExpansion.storageKey) else {
            return []
        }

        return records.keys
            .filter { HostAliasRecordsEngine.remapDisplayPathKey($0, from: alias, to: alias) != nil }
            .sorted()
    }

    /// 当指定迁移锚点仍有效且携带待执行的冻结侧边栏源键计划时，迁移 `sidebarExpansion` 并向引擎确认移除锚点；
    /// 锁阻塞或并发取消时按结构化领取状态精确穿透，绝不折叠为 `.persisted`。
    static func finalizeSidebarMigrationIfNeeded(
        migrationID: String,
        expectsSidebar: Bool,
        persistence: any PersistencePort,
        defaults: UserDefaults
    ) -> HostAliasMigrationOutcome {
        let plan: PendingSidebarMigrationPlan

        switch HostAliasRecordsEngine.pendingSidebarMigration(
            migrationID,
            expectsSidebar: expectsSidebar,
            persistence: persistence
        ) {
        case .ready(let claimed):
            plan = claimed

        case .notNeeded:
            return .persisted

        case .conflict:
            return .conflict

        case .transientFailure(let partiallyCompleted):
            return partiallyCompleted ? .partiallyCompleted : .queuedPending
        }

        // 仅迁移冻结计划中的源键；目标键已存在偏好时绝不覆盖（同时保证重启重试幂等）。
        if var records = defaults.dictionary(forKey: SidebarExpansion.storageKey) {
            var changed = false

            for sourceKey in plan.sourceKeys {
                guard
                    let destinationKey = HostAliasRecordsEngine.remapDisplayPathKey(
                        sourceKey,
                        from: plan.oldAlias,
                        to: plan.newAlias
                    )
                else {
                    continue
                }

                if records[destinationKey] != nil {
                    continue
                }

                if let value = records.removeValue(forKey: sourceKey) {
                    records[destinationKey] = value
                    changed = true
                }
            }

            if changed {
                defaults.set(records, forKey: SidebarExpansion.storageKey)
            }
        }

        return HostAliasRecordsEngine.completeSidebarMigration(
            plan.migrationID,
            persistence: persistence
        )
    }
}
