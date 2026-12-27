import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HostAliasRecordsEngine

/// 主机别名改名时的跨存储迁移规则：薄转发至 Rust ``ffiHostAliasRecordsRename`` 与 ``ffiHostAliasRemap*``。
@MainActor
public enum HostAliasRecordsEngine {
    /// 侧边栏展开状态的持久化键（由界面层按仓库显示路径保存）。
    public static let sidebarExpansionKey = "sidebarExpansion"

    /// 远端主机凭据服务名前缀。
    public static let remoteKeychainPrefix = "com.rakuyo.spooky.remote."

    /// 主机别名改名后，将书签、持久化记录与凭据一并迁移到新别名。
    ///
    /// - Parameters:
    ///   - alias: 原来的主机别名。
    ///   - renamed: 新的主机别名。
    ///   - bookmarks: 书签引擎。
    ///   - persistence: 持久化端口。
    ///   - secrets: 凭据存储端口。
    public static func rename(
        _ alias: String,
        to renamed: String,
        bookmarks: BookmarkEngine,
        persistence: any PersistencePort,
        secrets: any SecretStorePort
    ) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffiHostAliasRecordsRenameInFile(
                oldAlias: alias,
                newAlias: renamed,
                bookmarks: bookmarks.ffi,
                persistence: fileStore.ffi,
                secrets: SecretStorePortBridge(secrets: secrets)
            )
            fileStore.notifyDidWrite()
        } else {
            ffiHostAliasRecordsRename(
                oldAlias: alias,
                newAlias: renamed,
                bookmarks: bookmarks.ffi,
                persistence: PersistencePortBridge(persistence: persistence),
                secrets: SecretStorePortBridge(secrets: secrets)
            )
        }
        bookmarks.refreshIfNoEventBus()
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

            updated[id] = nil
            updated[remapped] = value
            changed = true
        }

        return changed ? updated : nil
    }
}
