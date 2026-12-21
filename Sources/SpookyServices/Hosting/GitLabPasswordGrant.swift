import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GitLabPasswordGrant

/// 私有部署 GitLab 的 OAuth 密码授权：用用户名与密码换 API 令牌，到期前用刷新令牌续期。
///
/// 不带 OAuth 应用凭据；密码只放在换令牌这一次请求的表单里，不保存，也不进日志与错误。
/// 失败一律不自动重试，以免累计的登录失败把账号锁住。
public struct GitLabPasswordGrant: Sendable {
    /// 申请的权限范围。
    public static let scope = "api"

    /// 账号所在的实例。
    public let instance: HostingInstance

    /// 底层 Rust FFI GitLab 密码授权句柄。
    private let ffi: FfiGitLabPasswordGrant

    /// 创建授权，不立即发请求。
    ///
    /// - Parameters:
    ///   - instance: 账号所在的实例。
    ///   - runtime: 共享的托管运行环境。
    public init(instance: HostingInstance, runtime: HostingRuntime) {
        self.instance = instance
        ffi = FfiGitLabPasswordGrant(instance: instance.ffi, runtime: runtime.ffi)
    }

    /// 用用户名与密码换令牌。
    ///
    /// - Parameters:
    ///   - username: GitLab 或 LDAP 的用户名，也可以是邮箱。
    ///   - password: 密码。
    public func token(username: String, password: String) async throws -> OAuthToken {
        let token = try await invoke { grant, cancel in
            try await grant.token(username: username, password: password, cancelToken: cancel)
        }

        return OAuthToken(ffi: token)
    }

    /// 用刷新令牌换新的令牌；刷新令牌过期或被撤销时报 ``HostingError/unauthorized(_:)``。
    ///
    /// - Parameter refreshToken: 上一次得到的刷新令牌。
    public func refresh(_ refreshToken: String) async throws -> OAuthToken {
        let token = try await invoke { grant, cancel in
            try await grant.refresh(refreshToken: refreshToken, cancelToken: cancel)
        }

        return OAuthToken(ffi: token)
    }

    /// 统一桥接 Swift 任务取消并映射 Rust 返回的托管错误。
    private func invoke<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitLabPasswordGrant, FfiCancelToken) async throws -> T
    ) async throws -> T {
        let grant = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(grant, token)
            }
        } catch {
            throw RustErrorMapping.mapHostingError(error)
        }
    }
}
