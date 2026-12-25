import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - HostingClient

/// 一个账号对托管服务 REST API 的访问，经 Rust 核心层发起并执行协议处理。
///
/// 令牌只放在请求头里，不进 URL、日志与错误；失败按 ``HostingError`` 分类，保留服务端返回的原文。
public struct HostingClient: Sendable {
    /// 账号所在的实例。
    public let instance: HostingInstance

    /// 发请求与缓存项目编号的托管运行环境。
    package let runtime: HostingRuntime

    /// 底层 Rust FFI 托管客户端句柄。
    package let ffi: FfiHostingClient

    /// 动态令牌回调抛出非 ``HostingError`` 错误时的不透明暂存箱；静态令牌客户端为 `nil`。
    package let opaqueErrors: OpaqueErrorBox?

    /// 使用已构造的底层 Rust FFI 托管客户端句柄创建客户端（如带动态续期的账号客户端）。
    ///
    /// - Parameters:
    ///   - instance: 账号所在的实例。
    ///   - runtime: 发请求与缓存项目编号的托管运行环境。
    ///   - ffi: 底层 Rust FFI 托管客户端句柄。
    package init(instance: HostingInstance, runtime: HostingRuntime, ffi: FfiHostingClient) {
        self.instance = instance
        self.runtime = runtime
        opaqueErrors = nil
        self.ffi = ffi
    }

    /// 用固定的令牌创建客户端，不立即发请求；GitLab 的令牌按个人访问令牌放进 `PRIVATE-TOKEN` 头。
    ///
    /// - Parameters:
    ///   - instance: 账号所在的实例。
    ///   - token: `github.com` 的 OAuth 令牌或个人访问令牌。
    ///   - runtime: 发请求与缓存项目编号的托管运行环境。
    public init(instance: HostingInstance, token: String, runtime: HostingRuntime) {
        self.instance = instance
        self.runtime = runtime
        opaqueErrors = nil
        ffi = FfiHostingClient.withStaticToken(
            instance: instance.ffi,
            authentication: .personalAccessToken,
            token: token,
            runtime: runtime.ffi
        )
    }

    /// 创建每次请求前取令牌的客户端，不立即发请求。
    ///
    /// - Parameters:
    ///   - instance: 账号所在的实例。
    ///   - authentication: 账号的认证方式；用户名与密码登录的 GitLab 账号用 `Authorization: Bearer` 头。
    ///   - runtime: 发请求与缓存项目编号的托管运行环境。
    ///   - token: 取令牌；失败时这次请求以它的错误失败。
    public init(
        instance: HostingInstance,
        authentication: HostingAuthentication,
        runtime: HostingRuntime,
        token: @escaping @Sendable () async throws -> String
    ) {
        let box = OpaqueErrorBox()
        let bridge = TokenProviderBridge(provider: token, opaqueErrors: box)

        self.instance = instance
        self.runtime = runtime
        opaqueErrors = box
        ffi = FfiHostingClient.withTokenProvider(
            instance: instance.ffi,
            authentication: authentication.ffi,
            runtime: runtime.ffi,
            provider: bridge
        )
    }

    /// 令牌对应的用户；添加账号与重新认证时用它校验令牌。
    public func currentUser() async throws -> HostingUser {
        let user = try await invoke { client, cancel in
            try await client.currentUser(cancelToken: cancel)
        }

        return HostingUser(ffi: user)
    }

    /// 可以在其下新建仓库的所有者：账号本人在前，其后是 GitHub 的组织或 GitLab 的 Group。
    public func owners() async throws -> [HostingOwner] {
        let items = try await invoke { client, cancel in
            try await client.owners(cancelToken: cancel)
        }

        return items.map(HostingOwner.init(ffi:))
    }

    /// 项目是否已经存在；看不到的项目同样按不存在处理。
    ///
    /// - Parameter project: 项目路径，如 `owner/repo`。
    public func repositoryExists(_ project: String) async throws -> Bool {
        try await invoke { client, cancel in
            try await client.repositoryExists(project: project, cancelToken: cancel)
        }
    }

    /// 新建空的远端仓库。
    ///
    /// - Parameters:
    ///   - name: 仓库名。
    ///   - description: 描述。
    ///   - visibility: 可见性；GitHub 没有 `internal`，按私有处理。
    ///   - owner: 所有者。
    public func createRepository(
        named name: String,
        description: String,
        visibility: HostingVisibility,
        owner: HostingOwner
    ) async throws -> HostingRepository {
        let repository = try await invoke { client, cancel in
            try await client.createRepository(
                name: name,
                description: description,
                visibility: visibility.ffi,
                owner: owner.ffi,
                cancelToken: cancel
            )
        }

        return HostingRepository(ffi: repository)
    }

    /// 项目的全部成员，逐页读完，评论里的 `@` 补全列出他们。
    ///
    /// - Parameter project: 项目路径。
    public func members(of project: String) async throws -> [HostingUser] {
        let items = try await invoke { client, cancel in
            try await client.members(project: project, cancelToken: cancel)
        }

        return items.map(HostingUser.init(ffi:))
    }

    /// 最近更新的一百个打开着的 Issue；GitHub 的 Issue 列表里混有 Pull Request，已过滤。
    ///
    /// - Parameter project: 项目路径。
    public func openIssues(in project: String) async throws -> [HostingIssue] {
        let items = try await invoke { client, cancel in
            try await client.openIssues(project: project, cancelToken: cancel)
        }

        return items.map(HostingIssue.init(ffi:))
    }

    /// 仅在目标地址与托管实例同主机时附带认证头读取原始字节；跨主机、不存在或超过限制时返回 nil。
    ///
    /// - Parameters:
    ///   - url: 目标 HTTP(S) 资源地址。
    ///   - maxBytes: 允许接收的最大响应体字节数，默认 16 MB。
    public func sameHostBytes(at url: URL, maxBytes: Int = 16 * 1024 * 1024) async throws -> Data? {
        let limit = UInt64(max(0, maxBytes))

        return try await invoke { client, cancel in
            try await client.sameHostBytes(
                url: url.absoluteString,
                maxBytes: limit,
                cancelToken: cancel
            )
        }
    }

    /// 统一桥接 Swift 任务取消并映射 Rust 返回的托管错误。
    func invoke<T: Sendable>(
        _ operation: @escaping @Sendable (FfiHostingClient, FfiCancelToken) async throws -> T
    ) async throws -> T {
        let client = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(client, token)
            }
        } catch {
            throw RustErrorMapping.mapHostingError(error, opaqueErrors: opaqueErrors)
        }
    }
}

// MARK: - TokenProviderBridge

/// 将 UniFFI 动态令牌回调接口桥接为 Swift 异步取令牌闭包并支持协作取消与不透明错误透传。
private final class TokenProviderBridge: FfiTokenProvider, Sendable {
    /// 宿主提供的异步取令牌闭包。
    private let provider: @Sendable () async throws -> String

    /// 暂存非 ``HostingError`` 错误的不透明错误箱。
    private let opaqueErrors: OpaqueErrorBox

    /// 尚未完成的令牌获取任务，按 `requestID` 索引。
    private let tasks = Mutex<[UInt64: Task<Void, Never>]>([:])

    /// 使用取令牌闭包与错误暂存箱初始化桥接对象。
    ///
    /// - Parameters:
    ///   - provider: 宿主异步取令牌闭包。
    ///   - opaqueErrors: 不透明错误暂存箱。
    init(
        provider: @escaping @Sendable () async throws -> String,
        opaqueErrors: OpaqueErrorBox
    ) {
        self.provider = provider
        self.opaqueErrors = opaqueErrors
    }

    // swiftformat:disable acronyms

    /// 响应 Rust 发起的异步取令牌请求。
    func fetchToken(requestId requestID: UInt64, responder: FfiTokenResponder) {
        tasks.withLock { tasks in
            tasks[requestID] = Task { [self] in
                await execute(requestID: requestID, responder: responder)
            }
        }
    }

    /// 立即取消指定请求编号关联的令牌获取任务。
    func cancel(requestId requestID: UInt64) {
        tasks.withLock { $0.removeValue(forKey: requestID) }?.cancel()
    }

    // swiftformat:enable acronyms

    /// 执行取令牌闭包、清理在途记录并回传令牌或映射后的错误。
    private func execute(requestID: UInt64, responder: FfiTokenResponder) async {
        defer {
            tasks.withLock { _ = $0.removeValue(forKey: requestID) }
        }

        // 若任务在被调度执行前已被取消，立即结束并避免触发取令牌闭包。
        if Task.isCancelled {
            responder.fail(error: .Cancelled)
            return
        }

        do {
            let token = try await provider()

            if Task.isCancelled {
                responder.fail(error: .Cancelled)
                return
            }

            responder.succeed(token: token)
        } catch {
            if Task.isCancelled {
                responder.fail(error: .Cancelled)
                return
            }

            let ffiError = RustErrorMapping.toFfiHostingError(
                error,
                requestID: requestID,
                opaqueErrors: opaqueErrors
            )

            responder.fail(error: ffiError)
        }
    }
}

// MARK: - FFI Conversions

// swiftformat:disable acronyms

extension HostingInstance {
    /// 转换为 Rust FFI 实例记录。
    package var ffi: FfiHostingInstance {
        FfiHostingInstance(
            service: service.ffi,
            webUrl: webURL.absoluteString
        )
    }
}

extension HostingService {
    /// 转换为 Rust FFI 托管服务枚举。
    package var ffi: FfiHostingService {
        switch self {
        case .github: .gitHub
        case .gitlab: .gitLab
        }
    }
}

extension HostingAuthentication {
    /// 转换为 Rust FFI 认证方式枚举。
    package var ffi: FfiHostingAuthentication {
        switch self {
        case .oauth: .oAuth
        case .personalAccessToken: .personalAccessToken
        case .password: .password
        }
    }
}

extension HostingVisibility {
    /// 转换为 Rust FFI 可见性枚举。
    package var ffi: FfiHostingVisibility {
        switch self {
        case .private: .private
        case .internal: .internal
        case .public: .public
        }
    }
}

extension HostingOwner {
    /// 转换为 Rust FFI 所有者记录。
    package var ffi: FfiHostingOwner {
        FfiHostingOwner(id: id, path: path, isUser: isUser)
    }

    /// 从 Rust FFI 所有者记录构造领域模型。
    package init(ffi owner: FfiHostingOwner) {
        self.init(id: owner.id, path: owner.path, isUser: owner.isUser)
    }
}

extension HostingUser {
    /// 转换为 Rust FFI 用户记录。
    package var ffi: FfiHostingUser {
        FfiHostingUser(
            username: username,
            name: name,
            avatarUrl: avatarURL?.absoluteString
        )
    }

    /// 从 Rust FFI 用户记录构造领域模型。
    package init(ffi user: FfiHostingUser) {
        self.init(
            username: user.username,
            name: user.name,
            avatarURL: user.avatarUrl.flatMap { URL(string: $0) }
        )
    }
}

extension HostingRepository {
    /// 从 Rust FFI 仓库记录构造领域模型。
    package init(ffi repository: FfiHostingRepository) {
        self.init(
            project: repository.project,
            webURL: repository.webUrl.flatMap { URL(string: $0) },
            httpsURL: repository.httpsUrl
        )
    }
}

// swiftformat:enable acronyms

extension HostingIssue {
    /// 从 Rust FFI Issue 记录构造领域模型。
    package init(ffi issue: FfiHostingIssue) {
        self.init(number: Int(issue.number), title: issue.title)
    }
}
