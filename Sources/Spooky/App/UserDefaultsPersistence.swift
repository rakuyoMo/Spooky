import Foundation
import SpookyDomain
import SpookyKit

// MARK: - UserDefaultsPersistence

/// macOS 宿主持久化适配器：底层沿用现有 `UserDefaults` 键名与 `Application Support/Spooky` 目录，不做存量数据迁移。
final class UserDefaultsPersistence: PersistencePort, Sendable {
    /// 底层 `UserDefaults` 实例（`UserDefaults` 本身线程安全）。
    nonisolated(unsafe) let defaults: UserDefaults

    /// 应用数据根目录（`Application Support/Spooky`）。
    let applicationSupportDirectory: URL

    /// 缓存根目录（`Caches/Spooky`）。
    let cachesDirectory: URL

    /// 基于指定 `UserDefaults` 构造适配器。
    ///
    /// - Parameters:
    ///   - defaults: 读写键值的偏好域；默认使用应用标准偏好域。
    ///   - applicationSupportDirectory: 应用数据目录；默认使用 `Application Support/Spooky`。
    ///   - cachesDirectory: 缓存目录；默认使用 `Caches/Spooky`。
    init(
        defaults: UserDefaults = .standard,
        applicationSupportDirectory: URL = URL.applicationSupportDirectory
            .appending(path: "Spooky", directoryHint: .isDirectory),
        cachesDirectory: URL = URL.cachesDirectory
            .appending(path: "Spooky", directoryHint: .isDirectory)
    ) {
        self.defaults = defaults
        self.applicationSupportDirectory = applicationSupportDirectory
        self.cachesDirectory = cachesDirectory
    }

    /// 读取布尔值；未写入时返回 nil，避免将缺失键误判为 false。
    func bool(forKey key: String) -> Bool? {
        defaults.object(forKey: key) as? Bool
    }

    /// 读取整数值；未写入或非整数时返回 nil。
    func integer(forKey key: String) -> Int? {
        defaults.object(forKey: key) as? Int
    }

    /// 读取浮点数值；兼容以整数或双精度形式写入的值。
    func double(forKey key: String) -> Double? {
        if let value = defaults.object(forKey: key) as? Double {
            return value
        }

        if let value = defaults.object(forKey: key) as? Int {
            return Double(value)
        }

        return nil
    }

    /// 读取字符串值。
    func string(forKey key: String) -> String? {
        defaults.string(forKey: key)
    }

    /// 读取字符串数组。
    func stringArray(forKey key: String) -> [String]? {
        defaults.stringArray(forKey: key)
    }

    /// 读取二进制数据。
    func data(forKey key: String) -> Data? {
        defaults.data(forKey: key)
    }

    /// 读取日期值。
    func date(forKey key: String) -> Date? {
        defaults.object(forKey: key) as? Date
    }

    /// 读取字符串对数组。
    func stringPairs(forKey key: String) -> [[String]]? {
        defaults.array(forKey: key) as? [[String]]
    }

    /// 读取字符串字典。
    func stringDictionary(forKey key: String) -> [String: String]? {
        defaults.dictionary(forKey: key) as? [String: String]
    }

    /// 读取字符串到整数的字典。
    func integerDictionary(forKey key: String) -> [String: Int]? {
        defaults.dictionary(forKey: key) as? [String: Int]
    }

    /// 读取字符串到浮点数的字典。
    func doubleDictionary(forKey key: String) -> [String: Double]? {
        defaults.dictionary(forKey: key) as? [String: Double]
    }

    /// 读取按字符串分组的嵌套数值字典。
    func nestedDoubleDictionary(forKey key: String) -> [String: [String: Double]]? {
        guard let raw = defaults.dictionary(forKey: key) else {
            return nil
        }

        var result: [String: [String: Double]] = [:]

        for (outerKey, outerValue) in raw {
            if let inner = outerValue as? [String: Double] {
                result[outerKey] = inner
            }
        }

        return result
    }

    /// 读取按字符串分组的嵌套字符串字典。
    func nestedStringDictionary(forKey key: String) -> [String: [String: String]]? {
        guard let raw = defaults.dictionary(forKey: key) else {
            return nil
        }

        var result: [String: [String: String]] = [:]

        for (outerKey, outerValue) in raw {
            if let inner = outerValue as? [String: String] {
                result[outerKey] = inner
            }
        }

        return result
    }

    /// 写入布尔值。
    func set(_ value: Bool, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入整数值。
    func set(_ value: Int, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入浮点数值。
    func set(_ value: Double, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串值。
    func set(_ value: String, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串数组。
    func set(_ value: [String], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入二进制数据。
    func set(_ value: Data, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入日期值。
    func set(_ value: Date, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串对数组。
    func set(_ value: [[String]], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串字典。
    func set(_ value: [String: String], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串到整数的字典。
    func set(_ value: [String: Int], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串到浮点数的字典。
    func set(_ value: [String: Double], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入嵌套数值字典。
    func set(_ value: [String: [String: Double]], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入嵌套字符串字典。
    func set(_ value: [String: [String: String]], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 移除指定键。
    func removeObject(forKey key: String) {
        defaults.removeObject(forKey: key)
    }
}

// MARK: - SecurityKeychain + SecretStorePort

extension SecurityKeychain: SecretStorePort { }

// MARK: - UserDefaults Adapters

extension RepositoryBookmarks {
    /// 经 `UserDefaults` 初始化书签存储。
    convenience init(defaults: UserDefaults = .standard) {
        self.init(persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension BookmarkWorktrees {
    /// 经 `UserDefaults` 初始化工作树展开状态存储。
    convenience init(defaults: UserDefaults, hosts: HostEngine) {
        self.init(persistence: UserDefaultsPersistence(defaults: defaults), hosts: hosts)
    }
}

extension HostingAccounts {
    /// 经 `UserDefaults` 初始化托管账号存储。
    convenience init(
        defaults: UserDefaults = .standard,
        credentials: any HostingCredentialStore = KeychainHostingCredentials(),
        session: URLSession = URLSession(configuration: .ephemeral),
        renewToken: (@Sendable (HostingInstance, String) async throws -> OAuthToken)? = nil
    ) {
        self.init(
            persistence: UserDefaultsPersistence(defaults: defaults),
            credentials: credentials,
            session: session,
            renewToken: renewToken
        )
    }
}

extension AccountGitCredentials {
    /// 经 `UserDefaults` 初始化 Git 凭据回答器。
    convenience init(accounts: HostingAccounts, defaults: UserDefaults = .standard) {
        self.init(accounts: accounts, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension ThemeStore {
    /// 经 `UserDefaults` 初始化主题存储。
    convenience init(directory: URL, defaults: UserDefaults) {
        self.init(directory: directory, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension CustomToolbarButtonStore {
    /// App 使用的自定义工具栏按钮存储。
    static let shared = CustomToolbarButtonStore(persistence: UserDefaultsPersistence())

    /// 经 `UserDefaults` 初始化自定义工具栏按钮存储。
    convenience init(defaults: UserDefaults) {
        self.init(persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension LocalExecutionPreferences {
    /// 经 `UserDefaults` 初始化本机执行环境偏好。
    convenience init(
        defaults: UserDefaults,
        readLoginShell: @escaping @Sendable () async throws -> [String: String] = { try await LoginShellEnvironment.read() },
        apply: @escaping @MainActor (LocalExecutionSettings) -> Void = { _ in }
    ) {
        self.init(
            persistence: UserDefaultsPersistence(defaults: defaults),
            readLoginShell: readLoginShell,
            apply: apply
        )
    }
}

extension PullRequestAssociations {
    /// 经 `UserDefaults` 读取远端与账号的手动关联。
    static func load(from defaults: UserDefaults = .standard) -> [String: PullRequestAssociation] {
        load(from: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 保存或删除远端与账号的手动关联。
    static func set(
        _ association: PullRequestAssociation?,
        for remoteURL: String,
        in defaults: UserDefaults = .standard
    ) {
        set(association, for: remoteURL, in: UserDefaultsPersistence(defaults: defaults))
    }
}

extension PullRequestServices {
    /// 经 `UserDefaults` 读取仓库上次认出的托管服务。
    static func stored(for repository: RepositoryLocation, defaults: UserDefaults = .standard) -> HostingService? {
        stored(for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 记录仓库认出的托管服务。
    static func store(_ service: HostingService?, for repository: RepositoryLocation, defaults: UserDefaults = .standard) {
        store(service, for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

extension BranchArchiving {
    /// 经 `UserDefaults` 检查是否到达自动归档检查间隔。
    static func isDue(
        for repository: RepositoryLocation,
        defaults: UserDefaults = .standard,
        now: Date = Date()
    ) -> Bool {
        isDue(for: repository, persistence: UserDefaultsPersistence(defaults: defaults), now: now)
    }

    /// 经 `UserDefaults` 记录自动归档检查时刻。
    static func recordCheck(
        for repository: RepositoryLocation,
        defaults: UserDefaults = .standard,
        now: Date = Date()
    ) {
        recordCheck(for: repository, persistence: UserDefaultsPersistence(defaults: defaults), now: now)
    }
}

extension ServerLocalLocation {
    /// 经 `UserDefaults` 读取服务器仓库的本机位置记录。
    static func stored(for repository: RepositoryLocation, defaults: UserDefaults = .standard) -> Self {
        stored(for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 保存或清除服务器仓库的本机位置记录。
    static func store(_ location: Self, for repository: RepositoryLocation, defaults: UserDefaults = .standard) {
        store(location, for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}
