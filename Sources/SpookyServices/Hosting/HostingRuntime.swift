import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - HostingRuntime

/// 一组托管客户端共用的 HTTP 传输环境与 GitLab 项目编号缓存，随所属引擎释放。
public final class HostingRuntime: Sendable {
    /// 底层跨平台 Rust 托管运行时句柄。
    package let ffi: FfiHostingRuntime

    /// 使用宿主平台提供的异步 HTTP 传输端口创建托管运行时。
    ///
    /// - Parameter transport: 宿主平台的 HTTP 传输实现。
    package init(transport: any HTTPTransportPort) {
        let bridge = HttpTransportPortBridge(transport: transport)
        ffi = FfiHostingRuntime.withTransport(transport: bridge)
    }

    /// 使用已构造的 Rust FFI 运行时句柄初始化。
    ///
    /// - Parameter ffi: 底层托管运行时句柄。
    package init(ffi: FfiHostingRuntime) {
        self.ffi = ffi
    }

    /// 使用 Rust 原生跨平台 HTTP 传输层创建托管运行时。
    package static func rustNative() throws -> HostingRuntime {
        do {
            return try HostingRuntime(ffi: FfiHostingRuntime())
        } catch {
            throw RustErrorMapping.mapHostingError(error)
        }
    }
}

// MARK: - HttpTransportPortBridge

/// 将 UniFFI HTTP 传输回调接口桥接为 Swift 异步 ``HTTPTransportPort`` 并支持按请求编号取消。
private final class HttpTransportPortBridge: FfiHttpTransportPort, Sendable {
    /// 宿主平台提供的 HTTP 传输端口。
    private let transport: any HTTPTransportPort

    /// 尚未完成的 HTTP 请求任务，按 `requestID` 索引。
    private let tasks = Mutex<[UInt64: Task<Void, Never>]>([:])

    /// 使用指定宿主 HTTP 传输端口构造桥接对象。
    ///
    /// - Parameter transport: 宿主平台的 HTTP 传输端口。
    init(transport: any HTTPTransportPort) {
        self.transport = transport
    }

    // swiftformat:disable acronyms

    /// 接收一次来自 Rust 的 HTTP 请求并调度异步任务执行，完成后通过响应器回传结果。
    func send(requestId requestID: UInt64, request: FfiHttpRequest, responder: FfiHttpTransportResponder) {
        guard let mapped = Self.convertRequest(request) else {
            responder.fail(error: .Incompatible(message: request.url))
            return
        }

        tasks.withLock { tasks in
            tasks[requestID] = Task { [self] in
                await execute(mapped, requestID: requestID, responder: responder)
            }
        }
    }

    /// 立即取消指定请求编号关联的在途 HTTP 任务。
    func cancel(requestId requestID: UInt64) {
        tasks.withLock { $0.removeValue(forKey: requestID) }?.cancel()
    }

    // swiftformat:enable acronyms

    /// 执行转换后的请求、及时清理在途记录并回传响应或映射后的错误。
    private func execute(
        _ request: HTTPRequest,
        requestID: UInt64,
        responder: FfiHttpTransportResponder
    ) async {
        defer {
            tasks.withLock { _ = $0.removeValue(forKey: requestID) }
        }

        // 若任务在被调度执行前已被取消，立即结束并避免发起多余的网络请求。
        if Task.isCancelled {
            responder.fail(error: .Cancelled)
            return
        }

        do {
            let response = try await transport.send(request)

            if Task.isCancelled {
                responder.fail(error: .Cancelled)
                return
            }

            let headers = response.headers.map { FfiHttpHeader(name: $0.key, value: $0.value) }
            let ffiResponse = FfiHttpResponse(
                statusCode: UInt16(clamping: response.statusCode),
                headers: headers,
                body: response.data
            )

            responder.succeed(response: ffiResponse)
        } catch {
            if Task.isCancelled {
                responder.fail(error: .Cancelled)
                return
            }

            let ffiError = RustErrorMapping.toFfiHostingError(error, requestID: requestID)
            responder.fail(error: ffiError)
        }
    }
}

extension HttpTransportPortBridge {
    /// 将 UniFFI HTTP 请求记录转换为领域层 ``HTTPRequest``。
    private static func convertRequest(_ request: FfiHttpRequest) -> HTTPRequest? {
        guard let url = URL(string: request.url) else {
            return nil
        }

        var mapped = HTTPRequest(url: url, reloadsCache: request.reloadsCache)
        mapped.httpMethod = request.method
        mapped.httpBody = request.body
        mapped.followsRedirects = request.followsRedirects

        for header in request.headers {
            mapped.setValue(header.value, forHTTPHeaderField: header.name)
        }

        return mapped
    }
}
