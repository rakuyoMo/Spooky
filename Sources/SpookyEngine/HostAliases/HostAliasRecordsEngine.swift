import Foundation
import SpookyDomain

// MARK: - HostAliasRecordsEngine

/// 主机别名改名时的跨存储迁移规则：同步迁移书签树、按仓库键控的持久化记录、主机克隆目录记录与安全凭据。
@MainActor
public enum HostAliasRecordsEngine {
    /// 在指定主机上克隆仓库时记住的默认目录持久化键。
    public static let cloneDirectoriesKey = "serverCloneDirectories"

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
        // 书签里这台主机上的仓库改指向新别名
        for location in bookmarks.repositories.compactMap(\.location) where location.host == alias {
            bookmarks.relocate(location, to: .remote(host: renamed, path: location.path))
        }

        // 按仓库显示路径键控的各类强类型字典
        renameNestedStringDictionary(key: ServerLocalLocation.key, from: alias, to: renamed, in: persistence)
        renameStringDictionary(key: ServerLocalLocation.legacyKey, from: alias, to: renamed, in: persistence)
        renameIntegerDictionary(key: WorkingCopyListMode.repositoryStorageKey, from: alias, to: renamed, in: persistence)
        renameNestedDoubleDictionary(key: RemoteFetchTimes.key, from: alias, to: renamed, in: persistence)
        renameStringDictionary(key: PullRequestServices.key, from: alias, to: renamed, in: persistence)
        renameDoubleDictionary(key: BranchArchiving.lastCheckKey, from: alias, to: renamed, in: persistence)

        // 在该主机上克隆时记住的目录
        if
            var directories = persistence.stringDictionary(forKey: cloneDirectoriesKey),
            let directory = directories.removeValue(forKey: alias)
        {
            directories[renamed] = directory
            persistence.set(directories, forKey: cloneDirectoriesKey)
        }

        // 凭据存储中按主机别名保存的用户名、密码与口令
        secrets.moveItems(
            fromService: remoteKeychainPrefix + alias,
            toService: remoteKeychainPrefix + renamed
        )
    }

    /// 重命名字典中属于指定主机别名的仓库键。
    package static func remapKeys<Value>(
        in records: [String: Value],
        from alias: String,
        to renamed: String
    ) -> [String: Value]? {
        var updated = records
        var changed = false

        // 改名时已知目标 SSH 别名，匹配其 POSIX 根路径可识别 b:/srv/repo 这类旧键
        for (id, value) in records {
            let kind: RepositoryLocation.Kind? = id.hasPrefix(alias + ":/") ? .remote : nil

            guard let location = RepositoryLocation(displayPath: id, kind: kind), location.host == alias else {
                continue
            }

            updated[id] = nil
            updated[RepositoryLocation.remote(host: renamed, path: location.path).displayPath] = value
            changed = true
        }

        return changed ? updated : nil
    }

    /// 迁移字符串字典。
    private static func renameStringDictionary(
        key: String,
        from alias: String,
        to renamed: String,
        in persistence: any PersistencePort
    ) {
        guard
            let records = persistence.stringDictionary(forKey: key),
            let updated = remapKeys(in: records, from: alias, to: renamed)
        else { return }

        persistence.set(updated, forKey: key)
    }

    /// 迁移整数字典。
    private static func renameIntegerDictionary(
        key: String,
        from alias: String,
        to renamed: String,
        in persistence: any PersistencePort
    ) {
        guard
            let records = persistence.integerDictionary(forKey: key),
            let updated = remapKeys(in: records, from: alias, to: renamed)
        else { return }

        persistence.set(updated, forKey: key)
    }

    /// 迁移浮点数字典。
    private static func renameDoubleDictionary(
        key: String,
        from alias: String,
        to renamed: String,
        in persistence: any PersistencePort
    ) {
        guard
            let records = persistence.doubleDictionary(forKey: key),
            let updated = remapKeys(in: records, from: alias, to: renamed)
        else { return }

        persistence.set(updated, forKey: key)
    }

    /// 迁移嵌套字符串字典。
    private static func renameNestedStringDictionary(
        key: String,
        from alias: String,
        to renamed: String,
        in persistence: any PersistencePort
    ) {
        guard
            let records = persistence.nestedStringDictionary(forKey: key),
            let updated = remapKeys(in: records, from: alias, to: renamed)
        else { return }

        persistence.set(updated, forKey: key)
    }

    /// 迁移嵌套浮点数字典。
    private static func renameNestedDoubleDictionary(
        key: String,
        from alias: String,
        to renamed: String,
        in persistence: any PersistencePort
    ) {
        guard
            let records = persistence.nestedDoubleDictionary(forKey: key),
            let updated = remapKeys(in: records, from: alias, to: renamed)
        else { return }

        persistence.set(updated, forKey: key)
    }
}
