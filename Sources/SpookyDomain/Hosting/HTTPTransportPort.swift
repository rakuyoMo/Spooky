import Foundation

// MARK: - HTTPRequest

/// HTTP 请求保持值语义，TLS、会话和重定向由宿主处理。
package struct HTTPRequest: Sendable {
    /// 请求的绝对地址。
    package let url: URL

    /// 默认读取资源，写入显式指定方法。
    package var httpMethod = "GET"

    /// 发出的请求头。
    package var headers: [String: String] = [:]

    /// 写入请求的原始字节。
    package var httpBody: Data?

    /// 与 API 的时效性一起决定是否从本机缓存读取。
    package let reloadsCache: Bool

    /// 认证请求可把跳转交给调用方判断，再以独立请求读取新地址。
    package var followsRedirects = true

    /// 从绝对地址建立请求。
    package init(url: URL, reloadsCache: Bool = false) {
        self.url = url
        self.reloadsCache = reloadsCache
    }

    /// 设置单个请求头。
    package mutating func setValue(_ value: String, forHTTPHeaderField field: String) {
        headers[field] = value
    }
}

// MARK: - HTTPResponse

/// 服务端的原始状态、头部与内容。
package struct HTTPResponse: Sendable {
    /// 服务器返回的状态码。
    package let statusCode: Int

    /// 响应头的小写名称与原始值。
    private let headers: [String: String]

    /// 不经字符串转码的响应体。
    package let data: Data

    /// 创建在 HTTP 传输层收到的响应。
    package init(statusCode: Int, headers: [String: String], data: Data) {
        self.statusCode = statusCode
        self.headers = headers
        self.data = data
    }

    /// HTTP 头的名称不区分大小写。
    package func value(forHTTPHeaderField field: String) -> String? {
        headers[field.lowercased()]
    }
}

// MARK: - HTTPTransportPort

/// 异步发送请求，取消方的任务同时取消该请求。
package protocol HTTPTransportPort: Sendable {
    /// 返回同一次响应的原始 HTTP 数据，状态码由上层协议解释。
    func send(_ request: HTTPRequest) async throws -> HTTPResponse
}
