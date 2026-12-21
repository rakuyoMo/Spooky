import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - GitHubDeviceFlow

/// `github.com` 的设备授权：Spooky 取得一次性验证码，用户在浏览器里输入并授权后，轮询换到 OAuth 令牌。
///
/// 只用 OAuth App 的公开 Client ID，不需要 Client Secret；令牌只交给调用方存进钥匙串。
public struct GitHubDeviceFlow: Sendable {
    /// 一次授权：用户要输入的验证码、输入验证码的网页，以及轮询用的设备码与间隔。
    public struct Authorization: Sendable, Equatable {
        /// 轮询时交给 GitHub 的设备码。
        public let deviceCode: String

        /// 用户在网页上输入的验证码，如 `WDJB-MJHT`。
        public let userCode: String

        /// 输入验证码的网页。
        public let verificationURL: URL

        /// 两次轮询之间至少间隔的秒数。
        public let interval: Int

        /// 验证码过期的时间。
        public let expiresAt: Date

        /// 创建设备授权信息。
        public init(
            deviceCode: String,
            userCode: String,
            verificationURL: URL,
            interval: Int,
            expiresAt: Date
        ) {
            self.deviceCode = deviceCode
            self.userCode = userCode
            self.verificationURL = verificationURL
            self.interval = interval
            self.expiresAt = expiresAt
        }
    }

    /// 申请的权限：读写私有仓库与 Pull Request，读取所属组织。
    public static let scopes = ["repo", "read:org"]

    /// OAuth App 的 Client ID。
    public let clientID: String

    /// 底层 Rust FFI 设备授权客户端句柄。
    private let ffi: FfiGitHubDeviceFlow

    /// 自定义等待闭包抛出非 ``HostingError`` 错误时的不透明暂存箱；使用 Rust 默认定时器时为 `nil`。
    private let opaqueErrors: OpaqueErrorBox?

    /// 创建授权流程，不立即发请求。
    ///
    /// - Parameters:
    ///   - clientID: OAuth App 的 Client ID。
    ///   - runtime: 共享的托管运行环境。
    ///   - sleep: 可选的两次轮询之间的等待闭包；省略时使用 Rust 核心的 Tokio 可取消定时器。
    public init(
        clientID: String,
        runtime: HostingRuntime,
        sleep: (@Sendable (Duration) async throws -> Void)? = nil
    ) {
        self.clientID = clientID

        // swiftformat:disable acronyms
        if let sleep {
            let box = OpaqueErrorBox()
            let sleeper = DeviceFlowSleeperBridge(sleep: sleep, opaqueErrors: box)

            opaqueErrors = box
            ffi = FfiGitHubDeviceFlow(clientId: clientID, runtime: runtime.ffi, sleeper: sleeper)
        } else {
            opaqueErrors = nil
            ffi = FfiGitHubDeviceFlow(clientId: clientID, runtime: runtime.ffi, sleeper: nil)
        }
        // swiftformat:enable acronyms
    }

    /// 申请验证码。
    public func start() async throws -> Authorization {
        let auth = try await invoke { flow, cancel in
            try await flow.start(cancelToken: cancel)
        }

        // swiftformat:disable acronyms
        guard let url = URL(string: auth.verificationUrl) else {
            throw HostingError.incompatible(auth.verificationUrl)
        }
        // swiftformat:enable acronyms

        return Authorization(
            deviceCode: auth.deviceCode,
            userCode: auth.userCode,
            verificationURL: url,
            interval: Int(auth.interval),
            expiresAt: Date(timeIntervalSince1970: auth.expiresAtEpochSecs)
        )
    }

    /// 按间隔轮询，直到用户在浏览器里授权、拒绝或验证码过期；任务取消时停止。
    ///
    /// - Parameter authorization: ``start()`` 得到的授权。
    /// - Returns: 包含访问令牌、刷新令牌与到期时间的 OAuth 令牌。
    public func token(for authorization: Authorization) async throws -> OAuthToken {
        // swiftformat:disable acronyms
        let ffiAuthorization = FfiDeviceAuthorization(
            deviceCode: authorization.deviceCode,
            userCode: authorization.userCode,
            verificationUrl: authorization.verificationURL.absoluteString,
            interval: Int64(authorization.interval),
            expiresAtEpochSecs: authorization.expiresAt.timeIntervalSince1970
        )
        // swiftformat:enable acronyms

        let token = try await invoke { flow, cancel in
            try await flow.token(authorization: ffiAuthorization, cancelToken: cancel)
        }

        return OAuthToken(ffi: token)
    }

    /// 用刷新令牌换新的令牌；刷新令牌过期、失效或被撤销时报 ``HostingError/unauthorized(_:)``。
    ///
    /// - Parameter refreshToken: 上一次得到的刷新令牌。
    public func refresh(_ refreshToken: String) async throws -> OAuthToken {
        let token = try await invoke { flow, cancel in
            try await flow.refresh(refreshToken: refreshToken, cancelToken: cancel)
        }

        return OAuthToken(ffi: token)
    }

    /// 统一桥接 Swift 任务取消并映射 Rust 返回的托管错误。
    private func invoke<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitHubDeviceFlow, FfiCancelToken) async throws -> T
    ) async throws -> T {
        let flow = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(flow, token)
            }
        } catch {
            throw RustErrorMapping.mapHostingError(error, opaqueErrors: opaqueErrors)
        }
    }
}

// MARK: - DeviceFlowSleeperBridge

/// 将 UniFFI 设备授权等待回调接口桥接为 Swift 异步等待闭包并支持协作取消。
private final class DeviceFlowSleeperBridge: FfiDeviceFlowSleeper, Sendable {
    /// 宿主提供的异步等待闭包。
    private let sleep: @Sendable (Duration) async throws -> Void

    /// 暂存非 ``HostingError`` 错误的不透明错误箱。
    private let opaqueErrors: OpaqueErrorBox

    /// 尚未完成的等待任务，按 `requestID` 索引。
    private let tasks = Mutex<[UInt64: Task<Void, Never>]>([:])

    /// 使用等待闭包与错误暂存箱构造桥接对象。
    ///
    /// - Parameters:
    ///   - sleep: 宿主异步等待闭包。
    ///   - opaqueErrors: 不透明错误暂存箱。
    init(
        sleep: @escaping @Sendable (Duration) async throws -> Void,
        opaqueErrors: OpaqueErrorBox
    ) {
        self.sleep = sleep
        self.opaqueErrors = opaqueErrors
    }

    // swiftformat:disable acronyms

    /// 接收 Rust 发起的轮询等待请求并调度异步等待任务。
    func sleep(requestId requestID: UInt64, seconds: Double, responder: FfiSleepResponder) {
        tasks.withLock { tasks in
            tasks[requestID] = Task { [self] in
                await execute(requestID: requestID, seconds: seconds, responder: responder)
            }
        }
    }

    /// 立即取消指定请求编号关联的等待任务。
    func cancel(requestId requestID: UInt64) {
        tasks.withLock { $0.removeValue(forKey: requestID) }?.cancel()
    }

    // swiftformat:enable acronyms

    /// 执行等待闭包、清理在途记录并通知完成或回传映射后的错误。
    private func execute(requestID: UInt64, seconds: Double, responder: FfiSleepResponder) async {
        defer {
            tasks.withLock { _ = $0.removeValue(forKey: requestID) }
        }

        // 若任务在被调度执行前已被取消，立即结束并避免进入等待闭包。
        if Task.isCancelled {
            responder.fail(error: .Cancelled)
            return
        }

        do {
            try await sleep(.seconds(seconds))

            if Task.isCancelled {
                responder.fail(error: .Cancelled)
                return
            }

            responder.complete()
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

// MARK: - OAuthToken + FFI

extension OAuthToken {
    /// 从 Rust FFI 令牌记录构造领域层 ``OAuthToken``。
    package init(ffi token: FfiOAuthToken) {
        self.init(
            accessToken: token.accessToken,
            refreshToken: token.refreshToken,
            expiresAt: token.expiresAtEpochSecs.map { Date(timeIntervalSince1970: $0) }
        )
    }
}
