import AppKit
import SpookyMacAdapters

// MARK: - PullRequestMarkdownImageLoader

/// Markdown 图片的纯内存异步加载器：仅允许 `http://` / `https://`，绝不向第三方主机发送认证令牌。
///
/// 使用临时内存 `URLSession` 与 `NSCache` 缓存解码后的 `NSImage`，同一地址并发请求自动合并去重。
@MainActor
final class PullRequestMarkdownImageLoader {
    /// 进程内共用的 Markdown 图片缓存加载器。
    static let shared = PullRequestMarkdownImageLoader()

    /// 单张图片响应体的最大允许字节数（25 MB），避免恶意超大载荷耗尽内存。
    private nonisolated static let maxPayloadBytes = 25 * 1024 * 1024

    /// 内存图片缓存上限（64 MB）。
    private static let memoryLimitBytes = 64 * 1024 * 1024

    /// 拦截重定向并移除跨主机潜在认证头的会话代理。
    private nonisolated static let redirectGuard = RedirectGuardDelegate()

    /// 仅驻留内存的临时 `URLSession`：禁用磁盘缓存与 Cookie 持久化。
    private nonisolated static let session: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.urlCache = nil
        configuration.httpCookieStorage = nil
        configuration.httpShouldSetCookies = false
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        return URLSession(configuration: configuration, delegate: redirectGuard, delegateQueue: nil)
    }()

    /// 纯内存解码图片缓存，按地址字符串索引。
    private let cache: NSCache<ImageCacheKey, NSImage> = {
        let cache = NSCache<ImageCacheKey, NSImage>()
        cache.countLimit = 200
        cache.totalCostLimit = memoryLimitBytes
        return cache
    }()

    /// 已确认无法读取或受限的地址键，避免列表滚动时重复请求失败地址。
    private var missing = Set<String>()

    /// 正在进行的异步加载任务，按请求键合并并发调用。
    private var loading: [String: Task<NSImage?, Never>] = [:]

    /// 允许单元测试注入自定义异步抓取实现；默认经临时 `URLSession` 拉取。
    var fetchPublic: @Sendable (URL) async -> FetchResult = { url in
        await PullRequestMarkdownImageLoader.performPublicFetch(url)
    }

    /// 私有构造以保持共享单例或独立测试实例可控。
    init() { }

    /// 同步读取纯内存缓存中的图片；仅接受合法 `http://` / `https://` 地址。
    func cachedImage(for rawURL: String) -> NSImage? {
        guard let url = Self.validatedHTTPURL(from: rawURL) else {
            return nil
        }

        return cache.object(forKey: ImageCacheKey(url.absoluteString))
    }

    /// 异步加载图片并写入纯内存缓存；失败或协议不合法时返回 nil。
    func loadImage(from rawURL: String, client: HostingClient?) async -> NSImage? {
        guard let url = Self.validatedHTTPURL(from: rawURL) else {
            return nil
        }

        let cacheKey = ImageCacheKey(url.absoluteString)

        if let cached = cache.object(forKey: cacheKey) {
            return cached
        }

        let requestKey = Self.requestKey(for: url, client: client)

        guard !missing.contains(requestKey) else {
            return nil
        }

        if let existing = loading[requestKey] {
            return await existing.value
        }

        let publicFetcher = fetchPublic

        let task = Task<NSImage?, Never> {
            await Self.fetchAndDecode(
                url: url,
                client: client,
                publicFetcher: publicFetcher
            )
        }

        loading[requestKey] = task

        let image = await task.value
        loading[requestKey] = nil

        if let image {
            cache.setObject(image, forKey: cacheKey, cost: Self.estimatedCost(of: image))
        } else {
            missing.insert(requestKey)
        }

        return image
    }
}

// MARK: - Nested Types

extension PullRequestMarkdownImageLoader {
    /// 公开抓取阶段返回的原始字节与 HTTP 状态码。
    struct FetchResult: Sendable {
        /// HTTP 状态码；网络错误时为 nil。
        let statusCode: Int?

        /// 响应体字节；未成功时为 nil。
        let data: Data?
    }

    /// 以图片 URL 字符串为键的 `NSCache` 键包装。
    private final class ImageCacheKey: NSObject {
        /// 规范化后的 URL 字符串。
        let value: String

        /// 构造缓存键。
        init(_ value: String) {
            self.value = value
        }

        /// 键的哈希值。
        override var hash: Int {
            value.hash
        }

        /// 判断两个键的 URL 字符串是否相同。
        override func isEqual(_ object: Any?) -> Bool {
            guard let other = object as? Self else {
                return false
            }

            return value == other.value
        }
    }

    /// 校验重定向协议并剥离任何认证头的 `URLSessionTaskDelegate`。
    private final class RedirectGuardDelegate: NSObject, URLSessionTaskDelegate, Sendable {
        /// 仅允许重定向到 `http://` / `https://`，并剥离潜在敏感请求头。
        func urlSession(
            _: URLSession,
            task _: URLSessionTask,
            willPerformHTTPRedirection _: HTTPURLResponse,
            newRequest request: URLRequest,
            completionHandler: @escaping (URLRequest?) -> Void
        ) {
            guard let url = request.url, PullRequestMarkdownImageLoader.validatedHTTPURL(from: url.absoluteString) != nil else {
                completionHandler(nil)
                return
            }

            var sanitized = request
            sanitized.setValue(nil, forHTTPHeaderField: "Authorization")
            sanitized.setValue(nil, forHTTPHeaderField: "PRIVATE-TOKEN")
            sanitized.setValue(nil, forHTTPHeaderField: "Cookie")
            completionHandler(sanitized)
        }
    }
}

// MARK: - Private

extension PullRequestMarkdownImageLoader {
    /// 先执行无凭据普通请求；若同主机返回 401/403 或私有 GitLab `/uploads/` 再经托管客户端走同源安全请求。
    private nonisolated static func fetchAndDecode(
        url: URL,
        client: HostingClient?,
        publicFetcher: @Sendable (URL) async -> FetchResult
    ) async -> NSImage? {
        let sameHost = isSameHost(url, client: client)

        if sameHost, isPrivateGitLabUpload(url, client: client), let client {
            if
                let authData = await fetchAuthenticatedIfSupported(url: url, client: client),
                let image = decodeImage(from: authData)
            {
                return image
            }
        }

        let publicResult = await publicFetcher(url)

        if
            let data = publicResult.data,
            let status = publicResult.statusCode,
            (200 ..< 300).contains(status),
            let image = decodeImage(from: data)
        {
            return image
        }

        // 严禁向第三方主机发送任何认证令牌：仅当与托管实例同主机且遇 401/403 时尝试同源安全拉取
        if
            sameHost,
            let client,
            let status = publicResult.statusCode,
            status == 401 || status == 403,
            let authData = await fetchAuthenticatedIfSupported(url: url, client: client)
        {
            return decodeImage(from: authData)
        }

        return nil
    }

    /// 经 `HostingClient` 同源安全通道拉取受保护资源，绝不向第三方主机发送认证令牌。
    private nonisolated static func fetchAuthenticatedIfSupported(
        url: URL,
        client: HostingClient
    ) async -> Data? {
        guard isSameHost(url, client: client) else {
            return nil
        }

        return try? await client.sameHostBytes(at: url, maxBytes: maxPayloadBytes)
    }

    /// 使用临时内存 `URLSession` 执行无凭据 HTTP(S) GET 请求。
    private nonisolated static func performPublicFetch(_ url: URL) async -> FetchResult {
        var request = URLRequest(url: url)
        request.httpMethod = "GET"
        request.cachePolicy = .reloadIgnoringLocalCacheData
        request.timeoutInterval = 20

        guard let (data, response) = try? await session.data(for: request) else {
            return FetchResult(statusCode: nil, data: nil)
        }

        let status = (response as? HTTPURLResponse)?.statusCode

        guard data.count <= maxPayloadBytes else {
            return FetchResult(statusCode: status, data: nil)
        }

        return FetchResult(statusCode: status, data: data)
    }

    /// 把原始字节解码为有效非空尺寸的 `NSImage`。
    private nonisolated static func decodeImage(from data: Data) -> NSImage? {
        guard !data.isEmpty, data.count <= maxPayloadBytes, let image = NSImage(data: data) else {
            return nil
        }

        return image.size.width > 0 && image.size.height > 0 ? image : nil
    }

    /// 校验 URL 必须为合法的 `http://` 或 `https://` 且包含非空主机名。
    private nonisolated static func validatedHTTPURL(from raw: String) -> URL? {
        guard
            let url = URL(string: raw),
            let scheme = url.scheme?.lowercased(),
            scheme == "http" || scheme == "https",
            let host = url.host,
            !host.isEmpty
        else { return nil }

        return url
    }

    /// 判断目标图片 URL 与当前托管实例是否同源（同主机且端口一致）。
    private nonisolated static func isSameHost(_ url: URL, client: HostingClient?) -> Bool {
        guard
            let client,
            let targetHost = url.host?.lowercased(),
            let instanceHost = client.instance.webURL.host?.lowercased()
        else { return false }

        return targetHost == instanceHost && url.port == client.instance.webURL.port
    }

    /// 识别私有 GitLab 实例上的 `/uploads/` 附件图片路径。
    private nonisolated static func isPrivateGitLabUpload(_ url: URL, client: HostingClient?) -> Bool {
        guard client?.instance.service == .gitlab else {
            return false
        }

        return url.path.contains("/uploads/")
    }

    /// 组合请求去重键，区分是否带同主机客户端上下文。
    private nonisolated static func requestKey(for url: URL, client: HostingClient?) -> String {
        let hostTag = isSameHost(url, client: client) ? (client?.instance.webURL.host ?? "") : ""
        return "\(hostTag)|\(url.absoluteString)"
    }

    /// 估算缓存图片占用的内存字节数，供 `NSCache` 淘汰策略参考。
    private nonisolated static func estimatedCost(of image: NSImage) -> Int {
        let width = max(1, Int(image.size.width.rounded()))
        let height = max(1, Int(image.size.height.rounded()))
        return width * height * 4
    }
}
