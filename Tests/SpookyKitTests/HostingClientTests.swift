import Darwin
import Foundation
import SpookyDomain
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - HostingClientTests

/// 托管服务薄桥接、macOS `URLSessionHTTPTransport` 适配、错误映射与取消透传契约测试。
///
/// 请求经 ``HostingStub`` 返回固定响应，不离开本机；处理函数是全局的，所以这组测试依次执行。
@Suite(.serialized)
struct HostingClientTests {
    /// 验证基础客户端、单次 PR 详情、单次 Checks 与日志经 Rust FFI 与 ``URLSessionHTTPTransport`` 的往返。
    @Test("HostingClient 基础、PR 与 Checks 经 Rust FFI 薄桥接往返")
    func hostingClientBridgeRoundTrip() async throws {
        let client = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let prID = PullRequestID(instance: .github, project: "o/r", number: 7)

        HostingStub.respond { Self.bridgeStubResponse(for: $0) }

        #expect(try await client.currentUser() == HostingUser(username: "rakuyo", name: "鸡翅"))

        let pullRequest = try await client.pullRequest(prID)

        #expect(pullRequest.id == prID && pullRequest.conflictStatus == .clean)

        let checks = try await client.checks(for: pullRequest)

        #expect(checks.state == .failure && checks.items.map(\.id) == ["run-12"])

        let log = try #require(try await client.log(of: checks.items[0]))

        #expect(log.lines == ["Run"])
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
        _ = try await transport.send(HTTPRequest(url: targetURL, reloadsCache: false))
        #expect(captured.withLock { $0.map(\.cachePolicy) } == [.reloadIgnoringLocalCacheData, .useProtocolCachePolicy])

        let cases: [(URLError.Code, (any Error) -> Bool)] = [
            (.serverCertificateUntrusted, { if case HostingError.untrustedCertificate = $0 { true } else { false } }),
            (.cannotFindHost, { if case HostingError.unreachable = $0 { true } else { false } }),
            (.cancelled, { $0 is CancellationError }),
        ]

        for (code, matches) in cases {
            HostingStub.respond { _ in throw URLError(code) }

            do {
                _ = try await transport.send(reloadRequest)
                Issue.record("预期抛出错误：\(code)")
            } catch {
                #expect(matches(error), "错误码 \(code) 映射不符合预期：\(error)")
            }
        }

        let server = try LoopbackRedirectServer.start()
        defer { server.stop() }

        let realTransport = URLSessionHTTPTransport(session: URLSession(configuration: .ephemeral))
        let startURL = try #require(URL(string: "http://127.0.0.1:\(server.port)/start"))

        var noFollow = HTTPRequest(url: startURL, reloadsCache: true)
        noFollow.followsRedirects = false

        let redirectResponse = try await realTransport.send(noFollow)

        #expect(redirectResponse.statusCode == 302)
        #expect(server.recordedPaths() == ["/start"])

        var follow = HTTPRequest(url: startURL, reloadsCache: true)
        follow.followsRedirects = true

        let followedResponse = try await realTransport.send(follow)

        #expect(followedResponse.statusCode == 200)
        #expect(server.recordedPaths() == ["/start", "/start", "/target"])
    }

    /// 验证 Rust FFI 错误到 ``CoreFailure`` 的分类、动态令牌非 ``HostingError`` 透传与原生运行时初始化。
    @Test("FFI 错误分类、不透明宿主错误透传与 HostingRuntime.rustNative 构造")
    func ffiErrorMappingAndRustNative() async throws {
        let client = HostingClient(
            instance: .github,
            token: "secret-token",
            runtime: HostingRuntime(session: HostingStub.session())
        )

        HostingStub.respond { _ in
            (429, ["RateLimit-Reset": "1700000100"], Data("Retry later".utf8))
        }

        let rateError = await #expect(throws: HostingError.self) { try await client.currentUser() }
        let rateFailure = CoreFailure(error: try #require(rateError), opening: false, location: nil)

        #expect(rateFailure.kind == .environment)
        #expect(rateFailure.reason == .hosting(.rateLimited(resetAt: Date(timeIntervalSince1970: 1_700_000_100))))

        let keychainClient = HostingClient(
            instance: .github,
            authentication: .oauth,
            runtime: HostingRuntime(session: HostingStub.session())
        ) {
            throw KeychainError.exit(36)
        }

        let returned = await #expect(throws: KeychainError.self) { try await keychainClient.currentUser() }
        let keychainFailure = CoreFailure(error: try #require(returned), opening: false, location: nil)

        #expect(returned == .exit(36))
        #expect(keychainFailure.kind == .environment && keychainFailure.reason == .hosting(.keychain))

        let nativeRuntime = try HostingRuntime.rustNative()
        let nativeClient = HostingClient(instance: .github, token: "t", runtime: nativeRuntime)

        #expect(nativeClient.instance == .github)
    }

    /// 验证并发失败提前取消在途请求、外层 `Task` 取消透传与取消期动态令牌清理。
    @Test("HostingRuntime 并发取消、Task 取消透传与动态令牌取消清理")
    func cancellationPropagation() async throws {
        let (started, startedSignal) = AsyncStream<Void>.makeStream()
        let (finished, finishedSignal) = AsyncStream<Void>.makeStream()

        let concurrentTransport = ScriptedHTTPTransport { request in
            if request.url.path() == "/repos/o/r" {
                return try await Self.suspendUntilCancelled(started: startedSignal, finished: finishedSignal)
            }

            for await _ in started {
                break
            }

            throw HostingError.unreachable("second failed")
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

        for await _ in finished {
            break
        }

        #expect(concurrentTransport.cancellations == 1)

        // 验证外层 Swift `Task` 取消时动态令牌不泄漏内部错误。
        let (entered, enteredSignal) = AsyncStream<Void>.makeStream()
        let (release, releaseSignal) = AsyncStream<Void>.makeStream()

        let cancellingClient = HostingClient(
            instance: .github,
            authentication: .oauth,
            runtime: HostingRuntime(session: HostingStub.session())
        ) {
            enteredSignal.yield()

            for await _ in release {
                break
            }

            throw KeychainError.exit(36)
        }

        let task = Task { try await cancellingClient.currentUser() }

        for await _ in entered {
            break
        }

        task.cancel()
        releaseSignal.finish()

        await #expect(throws: CancellationError.self) {
            try await task.value
        }
    }
}

// MARK: - Helpers

extension HostingClientTests {
    /// 挂起请求直至收到任务取消并通知结束。
    private static func suspendUntilCancelled(
        started: AsyncStream<Void>.Continuation,
        finished: AsyncStream<Void>.Continuation
    ) async throws -> HTTPResponse {
        let (gate, gateControl) = AsyncStream<Void>.makeStream()

        defer { finished.finish() }

        return try await withTaskCancellationHandler {
            started.yield()

            for await _ in gate {
                break
            }

            throw CancellationError()
        } onCancel: {
            gateControl.finish()
        }
    }

    /// 为基础、PR 与 Checks 桥接往返提供固定 HTTP 桩响应。
    private static func bridgeStubResponse(for request: URLRequest) -> (Int, [String: String], Data) {
        if request.url?.host() == "storage.example.com" {
            return (200, [:], Data("\u{FEFF}2026-11-24T05:12:03.1Z ##[group]Run\n".utf8))
        }

        switch request.url?.path() {
        case "/user":
            return (200, [:], Data(#"{"login":"rakuyo","name":"鸡翅"}"#.utf8))

        case "/repos/o/r/pulls/7":
            let json = #"{"number":7,"title":"修复","body":"","state":"open","draft":false,"#
                + #""user":{"login":"alice"},"created_at":"2026-10-01T00:00:00Z","#
                + #""updated_at":"2026-10-02T00:00:00Z","merged_at":null,"#
                + #""head":{"ref":"feature/x","sha":"aaa","repo":{"full_name":"alice/r"}},"#
                + #""base":{"ref":"main","sha":"bbb","repo":{"full_name":"o/r"}},"#
                + #""mergeable":true,"mergeable_state":"clean"}"#

            return (200, [:], Data(json.utf8))

        case "/repos/o/r/commits/aaa/check-runs":
            let json = #"{"total_count":1,"check_runs":[{"id":12,"name":"test","#
                + #""status":"completed","conclusion":"failure","app":{"name":"GA","slug":"github-actions"}}]}"#

            return (200, [:], Data(json.utf8))

        case "/repos/o/r/commits/aaa/status":
            return (200, [:], Data(#"{"state":"success","statuses":[]}"#.utf8))

        case "/repos/o/r/actions/jobs/12/logs":
            return (302, ["Location": "https://storage.example.com/logs/12?sig=abc"], Data())

        default:
            return (404, [:], Data(#"{"message":"Not Found"}"#.utf8))
        }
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
        try #require(bound == 0 && Darwin.listen(listener, 8) == 0)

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

        Thread.detachNewThread { server.serve() }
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

    /// 使用 `poll` 等待新连接或停止信号并处理单次 HTTP 请求。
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
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:\(port)/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nredirected"
            }

        let bytes = Array(reply.utf8)

        _ = bytes.withUnsafeBytes { Darwin.send(client, $0.baseAddress, bytes.count, 0) }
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

// MARK: - ScriptedHTTPTransport

/// 可编程的 ``HTTPTransportPort`` 测试替身，用于确定性验证并发请求取消。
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
