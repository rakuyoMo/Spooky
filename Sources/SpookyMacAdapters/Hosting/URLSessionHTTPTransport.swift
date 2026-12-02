import Foundation
import SpookyDomain

// MARK: - URLSessionHTTPTransport

/// 用会话发送托管 API 请求，传输错误分类后交给客户端。
struct URLSessionHTTPTransport: HTTPTransportPort {
    /// 同一托管运行环境的缓存及 Cookie 都只留在内存。
    let session: URLSession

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
            throw HostingClient.classify(error)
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
