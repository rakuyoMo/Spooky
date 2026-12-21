import Darwin
import Foundation
import SpookyDomain
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - HostingClientTests

/// 托管服务薄桥接、macOS `URLSessionHTTPTransport` 适配与 FFI 错误映射测试。
///
/// 请求经 ``HostingStub`` 返回固定响应，不离开本机；处理函数是全局的，所以这组测试依次执行。
@Suite(.serialized)
struct HostingClientTests {
    /// 验证 ``HostingClient`` 的核心接口经 Rust FFI 与 ``URLSessionHTTPTransport`` 往返正确。
    @Test("HostingClient 核心接口经 Rust FFI 薄桥接往返")
    func hostingClientBridgeRoundTrip() async throws {
        let githubClient = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(session: HostingStub.session())
        )

        _ = HostingStub.respond { request in
            switch request.url?.path() {
            case "/user":
                return (200, [:], Data(#"{"login":"rakuyo","name":"鸡翅"}"#.utf8))

            case "/user/orgs":
                return (200, [:], Data(#"[{"login":"acme"}]"#.utf8))

            case "/orgs/acme/repos":
                let json = #"{"full_name":"acme/新仓库","html_url":"https://github.com/acme/x","#
                    + #""clone_url":"https://github.com/acme/x.git"}"#

                return (201, [:], Data(json.utf8))

            case "/repos/acme/x/assignees":
                let page = request.url?.query()?.contains("page=2") ?? false

                return page
                    ? (200, [:], Data(#"[{"login":"bob"}]"#.utf8))
                    : (
                        200,
                        ["Link": #"<https://api.github.com/repos/acme/x/assignees?page=2>; rel="next""#],
                        Data(#"[{"login":"alice"}]"#.utf8)
                    )

            case "/repos/acme/x/issues":
                let json = #"[{"number":3,"title":"崩溃"},{"number":4,"title":"PR","pull_request":{"url":"x"}}]"#

                return (200, [:], Data(json.utf8))

            default:
                return (404, [:], Data(#"{"message":"Not Found"}"#.utf8))
            }
        }

        #expect(try await githubClient.currentUser() == HostingUser(username: "rakuyo", name: "鸡翅"))

        #expect(
            try await githubClient.owners() == [
                HostingOwner(id: "rakuyo", path: "rakuyo", isUser: true),
                HostingOwner(id: "acme", path: "acme", isUser: false),
            ]
        )

        let created = try await githubClient.createRepository(
            named: "新仓库",
            description: "描述",
            visibility: .internal,
            owner: HostingOwner(id: "acme", path: "acme", isUser: false)
        )

        #expect(
            created == HostingRepository(
                project: "acme/新仓库",
                webURL: URL(string: "https://github.com/acme/x"),
                httpsURL: "https://github.com/acme/x.git"
            )
        )

        #expect(try await githubClient.members(of: "acme/x").map(\.username) == ["alice", "bob"])
        #expect(try await githubClient.openIssues(in: "acme/x") == [HostingIssue(number: 3, title: "崩溃")])

        // GitLab 项目路径转义与存在性判断薄桥接
        let gitlab = HostingClient(
            instance: .gitlabCom,
            token: "glpat",
            runtime: HostingRuntime(session: HostingStub.session())
        )

        _ = HostingStub.respond { request in
            request.url?.absoluteString.hasSuffix("projects/group%2Fsub%2Fx") ?? false
                ? (200, [:], Data("{}".utf8))
                : (404, [:], Data(#"{"message":"404 Project Not Found"}"#.utf8))
        }

        #expect(try await gitlab.repositoryExists("group/sub/x"))
        #expect(try await !gitlab.repositoryExists("group/sub/missing"))
    }

    /// 验证 ``GitHubDeviceFlow``（含自定义 `sleep` 桥接与 `refresh`）和 ``GitLabPasswordGrant``（`token` 与 `refresh`）往返。
    @Test("GitHubDeviceFlow 与 GitLabPasswordGrant 经 Rust FFI 薄桥接往返")
    func authFlowBridgeRoundTrips() async throws {
        let pollReplies = Mutex([
            #"{"error":"authorization_pending"}"#,
            #"{"access_token":"ghu_1","expires_in":28800,"refresh_token":"ghr_1","#
                + #""refresh_token_expires_in":15897600,"token_type":"bearer","scope":""}"#,
        ])

        _ = HostingStub.respond { request in
            if request.url?.path() == "/login/device/code" {
                let code = #"{"device_code":"dc","user_code":"WDJB-MJHT","#
                    + #""verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#

                return (200, [:], Data(code.utf8))
            }

            return (200, [:], Data(pollReplies.withLock { $0.removeFirst() }.utf8))
        }

        let waits = Mutex<[Duration]>([])

        let flow = GitHubDeviceFlow(clientID: "client-id", session: HostingStub.session()) { duration in
            waits.withLock { $0.append(duration) }
        }

        let authorization = try await flow.start()
        let oauth = try await flow.token(for: authorization)

        #expect(authorization.userCode == "WDJB-MJHT")
        #expect(oauth.accessToken == "ghu_1" && oauth.refreshToken == "ghr_1")
        #expect(waits.withLock { $0 } == [.seconds(5), .seconds(5)])

        _ = HostingStub.respond { _ in
            (200, [:], Data(#"{"access_token":"ghu_2","expires_in":3600,"refresh_token":"ghr_2"}"#.utf8))
        }

        let renewedGitHub = try await flow.refresh("ghr_1")

        #expect(renewedGitHub.accessToken == "ghu_2" && renewedGitHub.refreshToken == "ghr_2")

        // GitLab Password Grant 的换令牌与续期往返
        let grant = GitLabPasswordGrant(instance: .gitlabCom, session: HostingStub.session())

        _ = HostingStub.respond { _ in
            (200, [:], Data(#"{"access_token":"gl_at","expires_in":7200,"refresh_token":"gl_rt"}"#.utf8))
        }

        let passwordToken = try await grant.token(username: "rakuyo", password: "secret")

        #expect(passwordToken.accessToken == "gl_at" && passwordToken.refreshToken == "gl_rt")

        _ = HostingStub.respond { _ in
            (200, [:], Data(#"{"access_token":"gl_at2","refresh_token":"gl_rt2"}"#.utf8))
        }

        let refreshedGitLab = try await grant.refresh("gl_rt")

        #expect(refreshedGitLab == OAuthToken(accessToken: "gl_at2", refreshToken: "gl_rt2", expiresAt: nil))
    }

    /// 验证 macOS ``URLSessionHTTPTransport`` 的缓存策略、重定向拒绝代理与 ``URLError`` 分类映射。
    @Test("macOS URLSessionHTTPTransport：缓存策略、禁止重定向与 URLError 映射")
    func urlSessionHTTPTransportAdapter() async throws {
        let transport = URLSessionHTTPTransport(session: HostingStub.session())
        let captured = HostingStub.respond { _ in (200, ["X-Test": "ok"], Data("pong".utf8)) }
        let targetURL = try #require(URL(string: "https://api.github.com/user"))

        var reloadRequest = HTTPRequest(url: targetURL, reloadsCache: true)
        reloadRequest.httpMethod = "GET"

        let reloadResponse = try await transport.send(reloadRequest)

        #expect(reloadResponse.statusCode == 200)
        #expect(reloadResponse.value(forHTTPHeaderField: "X-Test") == "ok")

        let cachedRequest = HTTPRequest(url: targetURL, reloadsCache: false)
        _ = try await transport.send(cachedRequest)

        let policies = captured.withLock { $0.map(\.cachePolicy) }

        #expect(policies == [.reloadIgnoringLocalCacheData, .useProtocolCachePolicy])

        // 验证 URLError 到领域错误与取消错误的映射
        let cases: [(URLError.Code, (any Error) -> Bool)] = [
            (.serverCertificateUntrusted, { if case HostingError.untrustedCertificate = $0 { true } else { false } }),
            (.cannotFindHost, { if case HostingError.unreachable = $0 { true } else { false } }),
            (.timedOut, { if case HostingError.unreachable = $0 { true } else { false } }),
            (.secureConnectionFailed, { if case HostingError.unreachable = $0 { true } else { false } }),
            (.cancelled, { $0 is CancellationError }),
        ]

        for (code, matches) in cases {
            _ = HostingStub.respond { _ in throw URLError(code) }

            do {
                _ = try await transport.send(reloadRequest)
                Issue.record("预期抛出错误：\(code)")
            } catch {
                #expect(matches(error), "错误码 \(code) 映射不符合预期：\(error)")
            }
        }

        // 在真实本地回环端口上核对 RedirectRefusal 代理（followsRedirects 为 false 时不跟随 302 跳转）
        let server = try LoopbackRedirectServer.start()
        defer { server.stop() }

        let realTransport = URLSessionHTTPTransport(session: URLSession(configuration: .ephemeral))
        let startURL = try #require(URL(string: "http://127.0.0.1:\(server.port)/start"))

        var noFollow = HTTPRequest(url: startURL, reloadsCache: true)
        noFollow.followsRedirects = false

        let redirectResponse = try await realTransport.send(noFollow)

        #expect(redirectResponse.statusCode == 302)
        #expect(redirectResponse.value(forHTTPHeaderField: "Location") == "http://127.0.0.1:\(server.port)/target")
        #expect(server.recordedPaths() == ["/start"])

        var follow = HTTPRequest(url: startURL, reloadsCache: true)
        follow.followsRedirects = true

        let followedResponse = try await realTransport.send(follow)

        #expect(followedResponse.statusCode == 200)
        #expect(String(decoding: followedResponse.data, as: UTF8.self) == "redirected")
        #expect(server.recordedPaths() == ["/start", "/start", "/target"])
    }

    /// 验证 Rust FFI 错误到 ``CoreFailure`` 的分类、动态令牌非 ``HostingError`` 透传与取消场景不泄漏。
    @Test("FFI 错误分类、不透明宿主错误无损透传与取消清理")
    func ffiErrorAndOpaqueErrorRoundTrip() async throws {
        let client = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(session: HostingStub.session())
        )

        // 1. 429 限流错误经 Rust 映射与 CoreFailure 分类
        _ = HostingStub.respond { _ in
            (429, ["RateLimit-Reset": "1700000100"], Data("Retry later".utf8))
        }

        let rateError = await #expect(throws: HostingError.self) { try await client.currentUser() }
        let rateFailure = CoreFailure(error: try #require(rateError), opening: false, location: nil)

        #expect(rateFailure.kind == .environment)
        #expect(rateFailure.reason == .hosting(.rateLimited(resetAt: Date(timeIntervalSince1970: 1_700_000_100))))

        // 2. 证书不受信任经 URLSessionHTTPTransport -> Rust -> CoreFailure 分类
        _ = HostingStub.respond { _ in throw URLError(.serverCertificateUntrusted) }

        let certError = await #expect(throws: HostingError.self) { try await client.currentUser() }
        let certFailure = CoreFailure(error: try #require(certError), opening: false, location: nil)

        #expect(certFailure.kind == .connection)
        #expect(certFailure.reason == .hosting(.certificate))

        // 3. GitLab 密码被拒经 Rust -> CoreFailure 分类
        let grant = GitLabPasswordGrant(instance: .gitlabCom, session: HostingStub.session())

        _ = HostingStub.respond { _ in
            (400, [:], Data(#"{"error":"invalid_grant","error_description":"bad password"}"#.utf8))
        }

        let passwordError = await #expect(throws: HostingError.self) {
            try await grant.token(username: "u", password: "p")
        }
        let passwordFailure = CoreFailure(error: try #require(passwordError), opening: false, location: nil)

        #expect(passwordFailure.kind == .environment)
        #expect(passwordFailure.reason == .hosting(.passwordRejected))

        // 4. 动态 token 闭包抛出非 HostingError（KeychainError.exit(36)）经 Rust 往返无损还原
        let keychainClient = HostingClient(
            instance: .github,
            authentication: .oauth,
            runtime: HostingRuntime(session: HostingStub.session())
        ) {
            throw KeychainError.exit(36)
        }

        let returned = await #expect(throws: KeychainError.self) { try await keychainClient.currentUser() }

        #expect(returned == .exit(36))

        let keychainFailure = CoreFailure(error: try #require(returned), opening: false, location: nil)

        #expect(keychainFailure.kind == .environment)
        #expect(keychainFailure.reason == .hosting(.keychain))

        // 5. 任务取消时即使动态 token 闭包在取消后抛出非 HostingError，也应返回 CancellationError
        let entered = AsyncStream<Void>.makeStream()
        let release = AsyncStream<Void>.makeStream()

        let cancellingClient = HostingClient(
            instance: .github,
            authentication: .oauth,
            runtime: HostingRuntime(session: HostingStub.session())
        ) {
            entered.continuation.yield()

            for await _ in release.stream {
                break
            }

            throw KeychainError.exit(36)
        }

        let task = Task {
            try await cancellingClient.currentUser()
        }

        for await _ in entered.stream {
            break
        }

        task.cancel()
        release.continuation.finish()

        await #expect(throws: CancellationError.self) {
            try await task.value
        }
    }

    /// 验证 `HostingRuntime.rustNative()` 在 macOS 上可经 FFI 正常初始化底层 `ReqwestHttpTransport`。
    @Test("HostingRuntime.rustNative 构造可用性")
    func rustNativeRuntimeInitialization() throws {
        let runtime = try HostingRuntime.rustNative()
        let client = HostingClient(instance: .github, token: "t", runtime: runtime)

        #expect(client.instance == .github)
    }
}

// MARK: - Cancellation Propagation

extension HostingClientTests {
    /// 验证 `HostingRuntime(transport:)` 在并发失败提前丢弃在途请求、正常完成与外层任务取消时的取消传播。
    @Test("HostingRuntime 并发请求提前失败取消、正常完成与任务取消")
    func hostingRuntimeTransportCancellationPropagation() async throws {
        // 1. `mergeOptions` 并发两条请求时第二条提前失败，第一条在途请求必须收到精确 1 次取消。
        let firstRequest = SuspendableHTTPRequest()

        let concurrentTransport = ScriptedHTTPTransport { request in
            switch request.url.path() {
            case "/repos/o/r":
                return try await firstRequest.suspend()

            case "/repos/o/r/pulls/7":
                await firstRequest.waitUntilStarted()
                throw HostingError.unreachable("second failed")

            default:
                throw HostingError.incompatible("unexpected path: \(request.url.path())")
            }
        }

        let concurrentClient = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(transport: concurrentTransport)
        )

        let pullRequest = PullRequest(
            id: PullRequestID(instance: .github, project: "o/r", number: 7),
            title: "t",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: .distantPast,
            updatedAt: .distantPast,
            source: PullRequestBranch(project: "alice/r", branch: "feature/x", sha: "aaa"),
            target: PullRequestBranch(project: "o/r", branch: "main", sha: "bbb")
        )

        let concurrentError = await #expect(throws: HostingError.self) {
            try await concurrentClient.mergeOptions(for: pullRequest)
        }

        #expect(concurrentError == .unreachable("second failed"))
        await firstRequest.waitUntilFinished()
        #expect(firstRequest.cancellations == 1)
        #expect(concurrentTransport.cancellations == 1)

        // 2. 正常完成时不得向传输层触发任何取消。
        let normalTransport = ScriptedHTTPTransport { _ in
            HTTPResponse(
                statusCode: 200,
                headers: [:],
                data: Data(#"{"login":"rakuyo","name":"鸡翅"}"#.utf8)
            )
        }

        let normalClient = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(transport: normalTransport)
        )

        #expect(try await normalClient.currentUser() == HostingUser(username: "rakuyo", name: "鸡翅"))
        #expect(normalTransport.cancellations == 0)

        // 3. 外层 Swift `Task` 取消时应向下传播并触发精确 1 次取消。
        let hangingRequest = SuspendableHTTPRequest()

        let hangingTransport = ScriptedHTTPTransport { _ in
            try await hangingRequest.suspend()
        }

        let hangingClient = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(transport: hangingTransport)
        )

        let task = Task {
            try await hangingClient.currentUser()
        }

        await hangingRequest.waitUntilStarted()
        task.cancel()

        await #expect(throws: CancellationError.self) {
            try await task.value
        }

        await hangingRequest.waitUntilFinished()
        #expect(hangingRequest.cancellations == 1)
        #expect(hangingTransport.cancellations == 1)
    }
}

// MARK: - LoopbackRedirectServer

/// 绑定 `127.0.0.1:0` 的极简回环 HTTP 服务器，用于真实验证 ``URLSessionHTTPTransport`` 的重定向拒绝代理。
private final class LoopbackRedirectServer: Sendable {
    /// 已监听的本地端口。
    let port: UInt16

    /// 监听套接字。
    private let listener: Int32

    /// 用于唤醒 `poll` 循环的退出通知管道读端。
    private let stopReadFD: Int32

    /// 用于唤醒 `poll` 循环的退出通知管道写端。
    private let stopWriteFD: Int32

    /// 接收线程退出同步信号量。
    private let stopped = DispatchSemaphore(value: 0)

    /// 按顺序记录的请求路径。
    private let paths = Mutex<[String]>([])

    /// 构造已绑定端口的服务器实例。
    private init(listener: Int32, port: UInt16, stopReadFD: Int32, stopWriteFD: Int32) {
        self.listener = listener
        self.port = port
        self.stopReadFD = stopReadFD
        self.stopWriteFD = stopWriteFD
    }

    /// 绑定本地回环随机端口并启动接收线程。
    static func start() throws -> LoopbackRedirectServer {
        let listener = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        try #require(listener >= 0)

        var reuse: Int32 = 1
        _ = Darwin.setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &reuse, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = 0

        let bound = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listener, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        try #require(bound == 0)
        try #require(Darwin.listen(listener, 8) == 0)

        var resolved = sockaddr_in()
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        let named = withUnsafeMutablePointer(to: &resolved) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.getsockname(listener, $0, &len)
            }
        }
        try #require(named == 0)

        var pipes: [Int32] = [0, 0]
        try #require(Darwin.pipe(&pipes) == 0)

        let server = LoopbackRedirectServer(
            listener: listener,
            port: UInt16(bigEndian: resolved.sin_port),
            stopReadFD: pipes[0],
            stopWriteFD: pipes[1]
        )

        Thread.detachNewThread {
            server.serve()
        }

        return server
    }

    /// 返回服务器按先后顺序接收到的请求路径列表。
    func recordedPaths() -> [String] {
        paths.withLock { $0 }
    }

    /// 通知接收线程退出并关闭所有底层文件描述符。
    func stop() {
        var byte: UInt8 = 1
        _ = Darwin.write(stopWriteFD, &byte, 1)
        stopped.wait()

        _ = Darwin.close(listener)
        _ = Darwin.close(stopReadFD)
        _ = Darwin.close(stopWriteFD)
    }

    /// 使用 `poll` 等待新连接或停止信号，处理单次 HTTP 请求并写入固定响应。
    private func serve() {
        defer { stopped.signal() }

        while true {
            var pollFDs = [
                pollfd(fd: listener, events: Int16(POLLIN), revents: 0),
                pollfd(fd: stopReadFD, events: Int16(POLLIN), revents: 0),
            ]

            let ready = Darwin.poll(&pollFDs, 2, -1)

            if ready <= 0 || pollFDs[1].revents != 0 {
                break
            }

            if pollFDs[0].revents & Int16(POLLIN) != 0 {
                let client = Darwin.accept(listener, nil, nil)

                guard client >= 0 else { continue }
                handle(client: client)
                _ = Darwin.close(client)
            }
        }
    }

    /// 读取请求首行路径并返回 `/start` 的 302 跳转或 `/target` 的 200 响应。
    private func handle(client: Int32) {
        var buffer = [UInt8](repeating: 0, count: 4096)
        let received = Darwin.recv(client, &buffer, buffer.count, 0)

        guard received > 0 else { return }

        let text = String(decoding: buffer.prefix(received), as: UTF8.self)
        let path = text.split(separator: "\r\n", maxSplits: 1).first?
            .split(separator: " ")
            .dropFirst()
            .first
            .map(String.init) ?? "/"

        paths.withLock { $0.append(path) }

        let reply =
            if path == "/start" {
                "HTTP/1.1 302 Found\r\n"
                    + "Location: http://127.0.0.1:\(port)/target\r\n"
                    + "Content-Length: 0\r\n"
                    + "Connection: close\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\n"
                    + "Content-Length: 10\r\n"
                    + "Connection: close\r\n\r\n"
                    + "redirected"
            }

        let bytes = Array(reply.utf8)

        _ = bytes.withUnsafeBytes { ptr in
            Darwin.send(client, ptr.baseAddress, bytes.count, 0)
        }
    }
}

// MARK: - HostingStub

/// 返回固定响应的 URL 协议：请求交给测试给出的处理函数，不离开本机。
final class HostingStub: URLProtocol {
    /// 处理函数：收到请求，返回状态码、响应头与响应体，或抛出网络错误。
    typealias Handler = @Sendable (URLRequest) throws -> (Int, [String: String], Data)

    /// 读取 ``HostingStub`` 收到的请求。
    struct RequestLog: Sendable {
        /// 在锁里读取收到的请求。
        func withLock<Result>(_ body: ([URLRequest]) -> Result) -> Result {
            HostingStub.requests.withLock { body($0) }
        }
    }

    /// 当前测试的处理函数。
    private static let handler = Mutex<Handler?>(nil)

    /// 收到的请求，按顺序记录。
    private static let requests = Mutex<[URLRequest]>([])

    /// 换上处理函数并清空记录，返回之后收到的请求。
    @discardableResult
    static func respond(_ handler: @escaping Handler) -> RequestLog {
        self.handler.withLock { $0 = handler }
        requests.withLock { $0 = [] }
        return RequestLog()
    }

    /// 只经这个协议发请求的会话。
    static func session() -> URLSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [HostingStub.self]
        return URLSession(configuration: configuration)
    }

    /// 请求体：经会话发出的请求把它放在流里。
    static func body(of request: URLRequest) -> Data {
        if let body = request.httpBody {
            return body
        }

        guard let stream = request.httpBodyStream else {
            return Data()
        }

        stream.open()
        defer { stream.close() }

        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)

        while stream.hasBytesAvailable {
            let count = stream.read(&buffer, maxLength: buffer.count)

            guard count > 0 else { break }
            data.append(buffer, count: count)
        }

        return data
    }

    /// 接管所有请求。
    override class func canInit(with _: URLRequest) -> Bool { true }

    /// 请求原样使用。
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    /// 交给处理函数并把结果返回给会话。
    override func startLoading() {
        Self.requests.withLock { $0.append(request) }

        do {
            guard let handler = Self.handler.withLock({ $0 }), let url = request.url else {
                throw URLError(.unknown)
            }

            let (status, headers, data) = try handler(request)

            guard
                let response = HTTPURLResponse(
                    url: url,
                    statusCode: status,
                    httpVersion: "HTTP/1.1",
                    headerFields: headers
                )
            else {
                throw URLError(.badServerResponse)
            }

            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: data)
            client?.urlProtocolDidFinishLoading(self)
        } catch {
            client?.urlProtocol(self, didFailWithError: error)
        }
    }

    /// 没有需要停止的工作。
    override func stopLoading() { }
}

// MARK: - SuspendableHTTPRequest

/// 支持协作取消的挂起请求状态机，确保 `CheckedContinuation` 至多恢复一次。
private final class SuspendableHTTPRequest: Sendable {
    /// 挂起状态机枚举。
    private enum State {
        /// 尚未进入 continuation 构造。
        case initial

        /// 已挂起并持有等待恢复的 continuation。
        case waiting(CheckedContinuation<HTTPResponse, any Error>)

        /// 在进入 continuation 前已被取消。
        case cancelled

        /// 已恢复并结束。
        case finished
    }

    /// 状态机互斥锁。
    private let state = Mutex<State>(.initial)

    /// 收到的取消次数。
    private let cancelCount = Mutex(0)

    /// 首次进入挂起态时发出的启动通知流。
    private let started = AsyncStream<Void>.makeStream()

    /// 请求结束时收尾的完成通知流。
    private let finished = AsyncStream<Void>.makeStream()

    /// 当前累计收到的取消次数。
    var cancellations: Int {
        cancelCount.withLock { $0 }
    }

    /// 等待请求进入挂起状态。
    func waitUntilStarted() async {
        for await _ in started.stream {
            break
        }
    }

    /// 等待请求完成或取消后彻底退出。
    func waitUntilFinished() async {
        for await _ in finished.stream {
            break
        }
    }

    /// 在任务取消处理器中挂起等待外部取消或唤醒。
    func suspend() async throws -> HTTPResponse {
        defer {
            finished.continuation.finish()
        }

        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                let wasCancelled = state.withLock { state in
                    switch state {
                    case .initial:
                        state = .waiting(continuation)
                        return false

                    case .cancelled:
                        state = .finished
                        return true

                    case .waiting, .finished:
                        fatalError("SuspendableHTTPRequest 不支持重复挂起")
                    }
                }

                // 仅在 continuation 已安全登记或确认已取消后再发出启动信号。
                started.continuation.yield()
                started.continuation.finish()

                if wasCancelled {
                    continuation.resume(throwing: CancellationError())
                }
            }
        } onCancel: {
            cancelCount.withLock { $0 += 1 }

            let continuation = state.withLock { state -> CheckedContinuation<HTTPResponse, any Error>? in
                switch state {
                case .initial:
                    state = .cancelled
                    return nil

                case .waiting(let continuation):
                    state = .finished
                    return continuation

                case .cancelled, .finished:
                    return nil
                }
            }

            continuation?.resume(throwing: CancellationError())
        }
    }
}

// MARK: - ScriptedHTTPTransport

/// 可编程的 ``HTTPTransportPort`` 测试替身，用于确定性验证并发请求取消与正常完成路径。
private final class ScriptedHTTPTransport: HTTPTransportPort, Sendable {
    /// 收到请求时的异步处理闭包。
    private let handler: @Sendable (HTTPRequest) async throws -> HTTPResponse

    /// 累计触发的任务取消次数。
    private let cancelCount = Mutex(0)

    /// 当前累计取消次数。
    var cancellations: Int {
        cancelCount.withLock { $0 }
    }

    /// 使用请求处理闭包初始化传输替身。
    init(_ handler: @escaping @Sendable (HTTPRequest) async throws -> HTTPResponse) {
        self.handler = handler
    }

    /// 在取消计数处理器包裹下执行请求闭包。
    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        try await withTaskCancellationHandler {
            try await handler(request)
        } onCancel: {
            cancelCount.withLock { $0 += 1 }
        }
    }
}
