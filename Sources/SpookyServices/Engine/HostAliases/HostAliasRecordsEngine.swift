import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HostAliasRecordsEngine

// swiftformat:disable acronyms

/// 主机别名改名时的跨存储迁移规则：薄转发至 Rust ``HostAliasRecordsEngine`` 持久化锚点与分步状态机。
@MainActor
public enum HostAliasRecordsEngine {
    /// 侧边栏展开状态的持久化键（由界面层按仓库显示路径保存）。
    public static let sidebarExpansionKey = "sidebarExpansion"

    /// 远端主机凭据服务名前缀。
    public static let remoteKeychainPrefix = "com.rakuyo.spooky.remote."

    /// 主机别名改名后，将书签、持久化记录与凭据按序迁移到新别名，返回结构化迁移结果。
    ///
    /// - Parameters:
    ///   - alias: 原来的主机别名。
    ///   - renamed: 新的主机别名。
    ///   - bookmarks: 书签引擎。
    ///   - persistence: 持久化端口。
    ///   - secrets: 凭据存储端口。
    /// - Returns: 精确区分已落盘、仅排队、无变化、冲突与部分完成的迁移结果。
    @discardableResult
    public static func rename(
        _ alias: String,
        to renamed: String,
        bookmarks: BookmarkEngine,
        persistence: any PersistencePort,
        secrets: any SecretStorePort
    ) -> HostAliasMigrationOutcome {
        let ffiOutcome: FfiHostAliasMigrationOutcome

        if let fileStore = persistence as? FilePersistenceStore {
            ffiOutcome = ffiHostAliasRecordsRenameInFile(
                oldAlias: alias,
                newAlias: renamed,
                bookmarks: bookmarks.ffi,
                persistence: fileStore.ffi,
                secrets: SecretStorePortBridge(secrets: secrets)
            )
            fileStore.notifyDidWrite()
        } else {
            ffiOutcome = ffiHostAliasRecordsRename(
                oldAlias: alias,
                newAlias: renamed,
                bookmarks: bookmarks.ffi,
                persistence: PersistencePortBridge(persistence: persistence),
                secrets: SecretStorePortBridge(secrets: secrets)
            )
        }

        bookmarks.refreshIfNoEventBus()
        return EngineFFI.fromFFI(ffiOutcome)
    }

    /// 在改写 `~/.ssh/config` 之前先持久化主机别名迁移进度锚点，成功返回锚点标识，失败返回早期结果。
    public static func beginWithSSHConfig(
        _ alias: String,
        to renamed: String,
        sshBaseline: HostAliasSSHConfigBaseline,
        bookmarks: BookmarkEngine,
        persistence: any PersistencePort,
        secrets: any SecretStorePort
    ) -> HostAliasMigrationBeginResult {
        let result: FfiHostAliasBeginResult =
            if let fileStore = persistence as? FilePersistenceStore {
                ffiHostAliasBeginWithSshConfigInFile(
                    oldAlias: alias,
                    newAlias: renamed,
                    sshConfig: EngineFFI.toFFI(sshBaseline),
                    bookmarks: bookmarks.ffi,
                    persistence: fileStore.ffi,
                    secrets: SecretStorePortBridge(secrets: secrets)
                )
            } else {
                ffiHostAliasBeginWithSshConfig(
                    oldAlias: alias,
                    newAlias: renamed,
                    sshConfig: EngineFFI.toFFI(sshBaseline),
                    bookmarks: bookmarks.ffi,
                    persistence: PersistencePortBridge(persistence: persistence),
                    secrets: SecretStorePortBridge(secrets: secrets)
                )
            }

        if let id = result.migrationId {
            return .started(id)
        }

        return .earlyOutcome(result.earlyOutcome.map(EngineFFI.fromFFI) ?? .queuedPending)
    }

    /// 清理 `~/.ssh/config` 写入失败后尚未开始执行的预置迁移锚点。
    public static func abortUnstarted(
        _ migrationID: String,
        persistence: any PersistencePort
    ) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffiHostAliasAbortUnstartedInFile(
                migrationId: migrationID,
                persistence: fileStore.ffi
            )
        } else {
            ffiHostAliasAbortUnstarted(
                migrationId: migrationID,
                persistence: PersistencePortBridge(persistence: persistence)
            )
        }
    }

    /// 在 `~/.ssh/config` 已确认落盘后推进剩余书签、六类字典与安全凭据迁移。
    @discardableResult
    public static func continueAfterSSHConfigPersisted(
        _ migrationID: String,
        bookmarks: BookmarkEngine,
        persistence: any PersistencePort,
        secrets: any SecretStorePort
    ) -> HostAliasMigrationOutcome {
        let ffiOutcome: FfiHostAliasMigrationOutcome

        if let fileStore = persistence as? FilePersistenceStore {
            ffiOutcome = ffiHostAliasContinueAfterSshConfigInFile(
                migrationId: migrationID,
                bookmarks: bookmarks.ffi,
                persistence: fileStore.ffi,
                secrets: SecretStorePortBridge(secrets: secrets)
            )
            fileStore.notifyDidWrite()
        } else {
            ffiOutcome = ffiHostAliasContinueAfterSshConfig(
                migrationId: migrationID,
                bookmarks: bookmarks.ffi,
                persistence: PersistencePortBridge(persistence: persistence),
                secrets: SecretStorePortBridge(secrets: secrets)
            )
        }

        bookmarks.refreshIfNoEventBus()
        return EngineFFI.fromFFI(ffiOutcome)
    }

    /// 显式重试指定标识的持久化主机别名迁移记录。
    @discardableResult
    public static func retry(
        _ migrationID: String,
        bookmarks: BookmarkEngine,
        persistence: any PersistencePort,
        secrets: any SecretStorePort
    ) -> HostAliasMigrationOutcome {
        let ffiOutcome: FfiHostAliasMigrationOutcome

        if let fileStore = persistence as? FilePersistenceStore {
            ffiOutcome = ffiHostAliasRetryInFile(
                migrationId: migrationID,
                bookmarks: bookmarks.ffi,
                persistence: fileStore.ffi,
                secrets: SecretStorePortBridge(secrets: secrets)
            )
            fileStore.notifyDidWrite()
        } else {
            ffiOutcome = ffiHostAliasRetry(
                migrationId: migrationID,
                bookmarks: bookmarks.ffi,
                persistence: PersistencePortBridge(persistence: persistence),
                secrets: SecretStorePortBridge(secrets: secrets)
            )
        }

        bookmarks.refreshIfNoEventBus()
        return EngineFFI.fromFFI(ffiOutcome)
    }

    /// 显式取消指定标识的持久化主机别名迁移记录，撤销未落盘队列项并安全清理半途目标凭据副本。
    @discardableResult
    public static func cancel(
        _ migrationID: String,
        bookmarks: BookmarkEngine,
        persistence: any PersistencePort,
        secrets: any SecretStorePort
    ) -> Bool {
        let cancelled: Bool

        if let fileStore = persistence as? FilePersistenceStore {
            cancelled = ffiHostAliasCancelInFile(
                migrationId: migrationID,
                bookmarks: bookmarks.ffi,
                persistence: fileStore.ffi,
                secrets: SecretStorePortBridge(secrets: secrets)
            )
            fileStore.notifyDidWrite()
        } else {
            cancelled = ffiHostAliasCancel(
                migrationId: migrationID,
                bookmarks: bookmarks.ffi,
                persistence: PersistencePortBridge(persistence: persistence),
                secrets: SecretStorePortBridge(secrets: secrets)
            )
        }

        bookmarks.refreshIfNoEventBus()
        return cancelled
    }

    /// 查询持久化锚点中全部待恢复的主机别名迁移摘要。
    public static func pendingMigrations(
        persistence: any PersistencePort
    ) -> [PendingHostAliasMigrationSummary] {
        let items: [FfiPendingHostAliasMigrationSummary] =
            if let fileStore = persistence as? FilePersistenceStore {
                ffiHostAliasPendingMigrationsInFile(persistence: fileStore.ffi)
            } else {
                ffiHostAliasPendingMigrations(
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

        return items.map(EngineFFI.fromFFI)
    }

    /// 重命名字典中属于指定主机别名的仓库键。
    package static func remapKeys<Value>(
        in records: [String: Value],
        from alias: String,
        to renamed: String
    ) -> [String: Value]? {
        var updated = records
        var changed = false

        for (id, value) in records {
            guard let remapped = ffiHostAliasRemapDisplayPathKey(id: id, oldAlias: alias, newAlias: renamed) else {
                continue
            }

            if updated[remapped] != nil {
                continue
            }

            updated[id] = nil
            updated[remapped] = value
            changed = true
        }

        return changed ? updated : nil
    }
}

// swiftformat:enable acronyms
