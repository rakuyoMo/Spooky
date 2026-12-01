import Foundation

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

    /// 存入或替换指定服务名与账户名对应的凭据内容。
    func setPassword(_ password: String, service: String, account: String) throws

    /// 删除指定服务名与账户名对应的凭据；不存在时不做任何事。
    func removePassword(service: String, account: String)

    /// 将一个服务名下的全部条目迁到另一个服务名下，账户名不变。
    func moveItems(fromService source: String, toService destination: String)
}
