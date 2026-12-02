import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - RepositoryManagerPreferences

/// 仓库管理列表的显示设置：所有窗口共用，存在偏好里，General 页以 `@AppStorage` 读写同一组键。
enum RepositoryManagerPreferences {
    /// 有别的工作树的仓库可以展开，下一层列出这些工作树。
    static let showsWorktreesKey = "showWorktreesInRepositoryList"

    /// 服务器仓库的行在名称前写主机别名。
    static let showsHostAliasesKey = "showHostAliasesInRepositoryList"

    /// 是否列出工作树；没有记录时不列。
    static func showsWorktrees(in persistence: any PersistencePort) -> Bool {
        persistence.bool(forKey: showsWorktreesKey) ?? false
    }

    /// 是否在服务器仓库的行上写主机别名；没有记录时写。
    static func showsHostAliases(in persistence: any PersistencePort) -> Bool {
        persistence.bool(forKey: showsHostAliasesKey) ?? true
    }

    /// 经 `UserDefaults` 读取是否列出工作树；没有记录时不列。
    static func showsWorktrees(in defaults: UserDefaults = .standard) -> Bool {
        showsWorktrees(in: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 读取是否在服务器仓库的行上写主机别名；没有记录时写。
    static func showsHostAliases(in defaults: UserDefaults = .standard) -> Bool {
        showsHostAliases(in: UserDefaultsPersistence(defaults: defaults))
    }
}
