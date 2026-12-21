import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - HostingResponse

/// 一次 API 请求解码后的结果，以及分页时的下一页页码。
package struct HostingResponse<Value: Sendable>: Sendable {
    /// 解码后的结果。
    package let value: Value

    /// 下一页的页码；没有下一页时为 `nil`。
    package let nextPage: Int?
}

// MARK: - HostingClient

/// 一个账号对托管服务 REST API 的访问，经 Rust 核心层发起并执行协议处理。
///
/// 令牌只放在请求头里，不进 URL、日志与错误；失败按 ``HostingError`` 分类，保留服务端返回的原文。
public struct HostingClient: Sendable {
    /// JSON 结果的解码器：字段名从蛇形转成驼峰，时间兼容带与不带小数秒的 ISO 8601。
    package static let decoder: JSONDecoder = {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        decoder.dateDecodingStrategy = .custom { decoder in
            let text = try decoder.singleValueContainer().decode(String.self)

            guard let date = Self.date(from: text) else {
                throw DecodingError.dataCorrupted(
                    .init(codingPath: decoder.codingPath, debugDescription: text)
                )
            }

            return date
        }
        return decoder
    }()

    /// 账号所在的实例。
    public let instance: HostingInstance

    /// 发请求与缓存项目编号的托管运行环境。
    package let runtime: HostingRuntime

    /// 底层 Rust FFI 托管客户端句柄。
    private let ffi: FfiHostingClient

    /// 动态令牌回调抛出非 ``HostingError`` 错误时的不透明暂存箱；静态令牌客户端为 `nil`。
    private let opaqueErrors: OpaqueErrorBox?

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

    /// 读取纯文本的响应体，如作业的日志。
    ///
    /// - Parameter path: API 根地址之后的路径，已按需转义。
    package func text(_ path: String) async throws -> String {
        try await invoke { client, cancel in
            try await client.text(path: path, cancelToken: cancel)
        }
    }

    /// 发出请求并解码 JSON 结果（供未迁移的 Pull Request 扩展复用）。
    ///
    /// - Parameters:
    ///   - method: HTTP 方法。
    ///   - path: API 根地址之后的路径，已按需转义。
    ///   - query: 查询参数。
    ///   - body: JSON 请求体。
    package func send<Value: Decodable & Sendable>(
        _ method: String,
        _ path: String,
        query: [URLQueryItem] = [],
        body: Data? = nil
    ) async throws -> HostingResponse<Value> {
        let queryItems = query.map { FfiQueryItem(name: $0.name, value: $0.value ?? "") }

        let raw = try await invoke { client, cancel in
            try await client.rawSend(
                method: method,
                path: path,
                query: queryItems,
                body: body,
                cancelToken: cancel
            )
        }

        do {
            let value = try Self.decoder.decode(Value.self, from: raw.body)
            return HostingResponse(value: value, nextPage: raw.nextPage.map(Int.init))
        } catch {
            throw HostingError.incompatible(Self.describe(error))
        }
    }

    /// 发出不需要解码结果的请求，如删除与没有响应体的操作。
    package func perform(_ method: String, _ path: String, body: Data? = nil) async throws {
        try await invoke { client, cancel in
            try await client.rawPerform(method: method, path: path, body: body, cancelToken: cancel)
        }
    }

    /// 统一桥接 Swift 任务取消并映射 Rust 返回的托管错误。
    private func invoke<T: Sendable>(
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

// MARK: - Helpers

extension HostingClient {
    /// GitLab 的项目路径作为 API 路径的一段：除字母、数字与 `-._~` 外都转义，“/” 写成 `%2F`。
    package static func encodedSegment(_ text: String) -> String {
        hostingEncodedSegment(text: text)
    }

    /// GitHub 仓库的 API 路径：`repos/<owner>/<repo>`，每段单独转义。
    package static func githubRepository(_ project: String) -> String {
        hostingGithubRepositoryPath(project: project)
    }

    /// GitLab 项目的 API 路径：`projects/<转义后的完整路径>`，“/” 写成 `%2F`。
    package static func gitlabProject(_ project: String) -> String {
        hostingGitlabProjectPath(project: project)
    }

    /// 解析 ISO 8601 时间，带不带小数秒都可以。
    package static func date(from text: String) -> Date? {
        let fractional = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
        return (try? Date(text, strategy: fractional)) ?? (try? Date(text, strategy: .iso8601))
    }

    /// 解码失败的简短说明。
    private static func describe(_ error: any Error) -> String {
        guard let decoding = error as? DecodingError else {
            return String(describing: error)
        }

        switch decoding {
        case .typeMismatch(_, let context), .valueNotFound(_, let context), .keyNotFound(_, let context),
             .dataCorrupted(let context):
            let path = context.codingPath.map(\.stringValue).joined(separator: ".")
            return path.isEmpty ? context.debugDescription : path + ": " + context.debugDescription

        @unknown default:
            return String(describing: error)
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
