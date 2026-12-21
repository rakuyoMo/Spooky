import Foundation
import SpookyDomain
import SpookyServices

// MARK: - URLSessionHTTPTransport

/// 用会话发送托管 API 请求，传输错误分类后交给客户端。
struct URLSessionHTTPTransport: HTTPTransportPort {
    /// 同一托管运行环境的缓存及 Cookie 都只留在内存。
    let session: URLSession

    /// 网络失败分成证书问题与连不上两类；取消照常按取消传出。
    ///
    /// 只有明确是证书的错误码算证书问题：TLS 握手失败也可能来自代理或网络，归入连不上。
    private static func classify(_ error: URLError) -> any Error {
        switch error.code {
        case .cancelled:
            CancellationError()

        case .serverCertificateUntrusted,
             .serverCertificateHasBadDate,
             .serverCertificateHasUnknownRoot,
             .serverCertificateNotYetValid,
             .clientCertificateRejected,
             .clientCertificateRequired:
            HostingError.untrustedCertificate(error.localizedDescription)

        default:
            HostingError.unreachable(error.localizedDescription)
        }
    }

    /// 将请求值换成 Foundation 网络请求，再保留响应的状态码、头部和内容。
    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        var outgoing = URLRequest(
            url: request.url,
            cachePolicy: request.reloadsCache ? .reloadIgnoringLocalCacheData : .useProtocolCachePolicy
        )
        outgoing.httpMethod = request.httpMethod
        outgoing.httpBody = request.httpBody
        outgoing.allHTTPHeaderFields = request.headers

        let delegate = request.followsRedirects ? nil : RedirectRefusal()
        let data: Data
        let response: URLResponse

        do {
            (data, response) = try await session.data(for: outgoing, delegate: delegate)
        } catch let error as URLError {
            throw Self.classify(error)
        }

        guard let http = response as? HTTPURLResponse else {
            throw HostingError.incompatible(String(describing: type(of: response)))
        }

        var headers: [String: String] = [:]

        for (name, value) in http.allHeaderFields {
            guard let field = name as? String else { continue }
            headers[field.lowercased()] = String(describing: value)
        }

        return HTTPResponse(statusCode: http.statusCode, headers: headers, data: data)
    }
}

// MARK: - RedirectRefusal

/// 不跟随跳转的请求代理：跳转的响应原样交回，由调用方决定怎么取跳转到的地址。
private final class RedirectRefusal: NSObject, URLSessionTaskDelegate {
    /// 不发出跳转后的请求。
    func urlSession(
        _: URLSession,
        task _: URLSessionTask,
        willPerformHTTPRedirection _: HTTPURLResponse,
        newRequest _: URLRequest
    ) async -> URLRequest? {
        nil
    }
}

// MARK: - macOS Convenience Initializers

extension HostingRuntime {
    /// 默认仅在内存中缓存响应与 Cookie；测试可注入返回固定响应的 `URLSession`。
    ///
    /// - Parameter session: 发请求用的 `URLSession`。
    public convenience init(session: URLSession = URLSession(configuration: .ephemeral)) {
        self.init(transport: URLSessionHTTPTransport(session: session))
    }
}

extension HostingClient {
    /// 用默认内存 `URLSession` 与固定令牌创建客户端。
    ///
    /// - Parameters:
    ///   - instance: 账号所在的实例。
    ///   - token: `github.com` 的 OAuth 令牌或个人访问令牌。
    public init(instance: HostingInstance, token: String) {
        self.init(instance: instance, token: token, runtime: HostingRuntime())
    }

    /// 用默认内存 `URLSession` 与动态取令牌闭包创建客户端。
    ///
    /// - Parameters:
    ///   - instance: 账号所在的实例。
    ///   - authentication: 账号的认证方式。
    ///   - token: 取令牌闭包。
    public init(
        instance: HostingInstance,
        authentication: HostingAuthentication,
        token: @escaping @Sendable () async throws -> String
    ) {
        self.init(
            instance: instance,
            authentication: authentication,
            runtime: HostingRuntime(),
            token: token
        )
    }
}

extension GitHubDeviceFlow {
    /// 使用指定 `URLSession` 创建设备授权流程，不立即发请求。
    ///
    /// - Parameters:
    ///   - clientID: OAuth App 的 Client ID。
    ///   - session: 发请求用的 `URLSession`。
    ///   - sleep: 可选的两次轮询之间的等待闭包。
    public init(
        clientID: String,
        session: URLSession = URLSession(configuration: .ephemeral),
        sleep: (@Sendable (Duration) async throws -> Void)? = nil
    ) {
        self.init(clientID: clientID, runtime: HostingRuntime(session: session), sleep: sleep)
    }
}

extension GitLabPasswordGrant {
    /// 使用指定 `URLSession` 创建私有部署 GitLab 的密码授权客户端，不立即发请求。
    ///
    /// - Parameters:
    ///   - instance: 账号所在的实例。
    ///   - session: 发请求用的 `URLSession`。
    public init(
        instance: HostingInstance,
        session: URLSession = URLSession(configuration: .ephemeral)
    ) {
        self.init(instance: instance, runtime: HostingRuntime(session: session))
    }
}
