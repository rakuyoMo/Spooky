import Foundation
import Synchronization

// MARK: - KeychainError

/// 凭据存储没有存下条目。
public enum KeychainError: Error, Equatable, Sendable, Hashable {
    /// 服务名或账户名带控制字符，或条目写成的命令超出系统凭据工具上限。
    case unsupportedItem

    /// 系统凭据工具以这个非零的退出码结束。
    case exit(Int32)
}

// MARK: - SecretStorePort

/// 宿主机安全凭据存储端口：按 `(service, account)` 读写与删除敏感令牌，核心层不直接依赖平台钥匙串 API。
public protocol SecretStorePort: Sendable {
    /// 读出指定服务名与账户名对应的凭据内容；条目不存在或不可读时返回 nil。
    func password(service: String, account: String) -> String?

    /// 读出指定服务名与账户名对应的凭据内容；确认条目不存在时返回 nil，底层钥匙串或系统错误时抛出异常。
    func readPassword(service: String, account: String) throws -> String?

    /// 存入或替换指定服务名与账户名对应的凭据内容。
    func setPassword(_ password: String, service: String, account: String) throws

    /// 仅当指定服务名与账户名尚不存在凭据时写入并返回 `true`；目标已存在时绝不覆盖并返回 `false`。
    func setPasswordIfAbsent(_ password: String, service: String, account: String) throws -> Bool

    /// 删除指定服务名与账户名对应的凭据；不存在时不做任何事。
    func removePassword(service: String, account: String)

    /// 删除指定服务名与账户名对应的凭据；条目不存在时直接返回，底层删除失败时抛出异常。
    func tryRemovePassword(service: String, account: String) throws

    /// 仅当指定服务名与账户名当前存储的值存在且与 `expectedPassword` 完全一致时删除并返回 `true`；
    /// 条目已不存在或值不相等时不删除并返回 `false`。
    func removePasswordIfMatching(
        _ expectedPassword: String,
        service: String,
        account: String
    ) throws -> Bool

    /// 列举指定服务名下的全部账户名列表（去重排序）；底层查询失败时抛出异常。
    func listAccounts(service: String) throws -> [String]

    /// 将一个服务名下的全部条目迁到另一个服务名下，账户名不变；目标服务下已有同名账户时绝不覆盖。
    func moveItems(fromService source: String, toService destination: String)

    /// 使指定服务名与账户名在进程内的读取缓存失效，强制下次读取穿透到底层凭据存储。
    func invalidateCachedPassword(service: String, account: String)
}

extension SecretStorePort {
    /// 未区分条目缺失与读取错误的旧实现默认回退到 ``password(service:account:)``。
    public func readPassword(service: String, account: String) throws -> String? {
        password(service: service, account: account)
    }

    /// 未实现原子非覆盖写入的旧实现默认先检查是否存在再写入。
    public func setPasswordIfAbsent(
        _ password: String,
        service: String,
        account: String
    ) throws -> Bool {
        if try readPassword(service: service, account: account) != nil {
            return false
        }

        try setPassword(password, service: service, account: account)
        return true
    }

    /// 未上报删除错误的旧实现默认回退到 ``removePassword(service:account:)``。
    public func tryRemovePassword(service: String, account: String) throws {
        removePassword(service: service, account: account)
    }

    /// 未实现原子条件删除的旧实现默认先核对值相等再执行删除。
    public func removePasswordIfMatching(
        _ expectedPassword: String,
        service: String,
        account: String
    ) throws -> Bool {
        guard try readPassword(service: service, account: account) == expectedPassword else {
            return false
        }

        try tryRemovePassword(service: service, account: account)
        return true
    }

    /// 未实现账户列举的旧实现默认返回空数组。
    public func listAccounts(service _: String) throws -> [String] {
        []
    }

    /// 不维护进程内读取缓存的实现默认无需执行缓存失效。
    public func invalidateCachedPassword(service _: String, account _: String) { }
}

// MARK: - InMemorySecretStore

/// 内存态凭据存储实现，供无头核心引擎默认配置与单元测试隔离读写，不触碰宿主钥匙串。
public final class InMemorySecretStore: SecretStorePort, Sendable {
    /// 以 `(service, account)` 拼接键保存的内存条目。
    private struct Key: Hashable, Sendable {
        /// 服务名。
        let service: String

        /// 账户名。
        let account: String
    }

    /// 线程安全的内存键值表。
    private let storage = Mutex<[Key: String]>([:])

    /// 创建空的内存凭据存储。
    public init() { }

    /// 读出指定服务与账户的凭据。
    public func password(service: String, account: String) -> String? {
        storage.withLock { $0[Key(service: service, account: account)] }
    }

    /// 读出指定服务与账户的凭据；内存实现不会发生底层 I/O 失败，不存在时返回 nil。
    public func readPassword(service: String, account: String) throws -> String? {
        password(service: service, account: account)
    }

    /// 存入或替换指定服务与账户的凭据。
    public func setPassword(_ password: String, service: String, account: String) throws {
        storage.withLock { $0[Key(service: service, account: account)] = password }
    }

    /// 在同一互斥锁内原子检查并仅在条目不存在时写入凭据。
    public func setPasswordIfAbsent(
        _ password: String,
        service: String,
        account: String
    ) throws -> Bool {
        storage.withLock { table in
            let key = Key(service: service, account: account)

            if table[key] != nil {
                return false
            }

            table[key] = password
            return true
        }
    }

    /// 删除指定服务与账户的凭据。
    public func removePassword(service: String, account: String) {
        storage.withLock { _ = $0.removeValue(forKey: Key(service: service, account: account)) }
    }

    /// 删除指定服务与账户的凭据；内存实现不存在时直接返回。
    public func tryRemovePassword(service: String, account: String) throws {
        removePassword(service: service, account: account)
    }

    /// 在同一互斥锁内原子核对当前值匹配后删除凭据。
    public func removePasswordIfMatching(
        _ expectedPassword: String,
        service: String,
        account: String
    ) throws -> Bool {
        storage.withLock { table in
            let key = Key(service: service, account: account)

            guard table[key] == expectedPassword else {
                return false
            }

            table.removeValue(forKey: key)
            return true
        }
    }

    /// 列举指定服务名下的全部账户名（去重排序）。
    public func listAccounts(service: String) throws -> [String] {
        storage.withLock { table in
            Array(Set(table.keys.filter { $0.service == service }.map(\.account))).sorted()
        }
    }

    /// 将源服务名下的全部条目迁移到目标服务名下；目标服务下该账户已存在凭据时绝不覆盖且保留源条目。
    public func moveItems(fromService source: String, toService destination: String) {
        guard source != destination else { return }

        storage.withLock { table in
            let moved = table.filter { $0.key.service == source }

            for (key, value) in moved {
                let destinationKey = Key(service: destination, account: key.account)

                if table[destinationKey] != nil {
                    continue
                }

                table.removeValue(forKey: key)
                table[destinationKey] = value
            }
        }
    }
}
