import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

/// UI 返回 `nil` 表示取消；应答通过本地回调中继交回请求进程。
public typealias RemoteCallbackHandler = @Sendable (RemoteCallbackRequest) async -> String?

// MARK: - RustCallbackRelay

/// 基于 Rust `TcpCallbackRelay` 与本地回环 TCP 传输层的本机回调中继封装。
package final class RustCallbackRelay: Sendable {
    /// 中继绑定的本地回环监听端口。
    package let port: UInt16

    /// 当前会话使用的 64 字符十六进制认证令牌。
    package let token: String

    /// 底层 Rust FFI 回调中继句柄。
    private let inner: FfiCallbackRelay

    /// 绑定本地回环随机端口并启动回调中继。
    ///
    /// - Parameters:
    ///   - host: 询问界面里显示的位置标识，如仓库显示路径。
    ///   - timeout: 单次回调请求超时时长；为 `nil` 时使用 Rust 核心默认超时。
    ///   - handler: 处理口令、编辑器与凭据请求的异步回调。
    package init(
        host: String,
        timeout: Duration? = nil,
        handler: @escaping RemoteCallbackHandler
    ) throws {
        let bridge = CallbackHandlerBridge(handler: handler)

        do {
            if let timeout {
                let timeoutMs = Self.milliseconds(from: timeout)
                inner = try FfiCallbackRelay.startWithTimeout(
                    host: host,
                    timeoutMs: timeoutMs,
                    handler: bridge
                )
            } else {
                inner = try FfiCallbackRelay.start(host: host, handler: bridge)
            }
        } catch {
            throw RemoteConnectionError(.deployment, diagnostic: error.localizedDescription)
        }

        port = inner.port()
        token = inner.token()
    }

    deinit {
        inner.stop()
    }

    /// 登记一个正在执行的操作及其交互权限。
    ///
    /// - Parameters:
    ///   - operation: 操作唯一标识。
    ///   - allowsInteraction: 是否允许向用户弹出交互界面。
    package func register(_ operation: String, allowsInteraction: Bool = true) {
        inner.register(operation: operation, allowsInteraction: allowsInteraction)
    }

    /// 注销已结束的操作并取消所有关联的在途请求。
    package func unregister(_ operation: String) {
        inner.unregister(operation: operation)
    }

    /// 读取指定操作当前累积的敏感口令字节列表快照，供输出脱敏器使用。
    package func sensitiveValues(for operation: String) -> [Data] {
        inner.sensitiveValues(operation: operation)
    }

    /// 停止中继服务并中止所有仍在等待应答的请求。
    package func stop() {
        inner.stop()
    }
}

// MARK: - Helpers

extension RustCallbackRelay {
    /// 将 `Duration` 转换为毫秒数供 Rust 中继使用，最小下限为 1 ms。
    private static func milliseconds(from duration: Duration) -> UInt64 {
        let (seconds, attoseconds) = duration.components

        guard seconds >= 0, attoseconds >= 0 else {
            return 1
        }

        let millis = seconds.multipliedReportingOverflow(by: 1000)

        guard !millis.overflow else {
            return UInt64.max
        }

        let subMillis = attoseconds / 1_000_000_000_000_000
        let total = millis.partialValue.addingReportingOverflow(subMillis)
        let raw = total.overflow ? UInt64.max : UInt64(clamping: total.partialValue)

        return max(raw, 1)
    }
}

// MARK: - CallbackHandlerBridge

/// 将 UniFFI 同步回调接口桥接为 Swift 异步 `RemoteCallbackHandler` 任务并支持立即取消。
package final class CallbackHandlerBridge: FfiCallbackHandler, Sendable {
    /// 受互斥锁保护的在途任务表与预取消请求集合。
    private struct State {
        /// 尚未完成的回调请求任务，按 `request.id` 索引。
        var tasks: [String: Task<Void, Never>] = [:]

        /// 在 `handle` 入表之前就已收到取消通知的请求标识集合。
        var cancelled: Set<String> = []

        /// 与 `cancelled` 对应的插入顺序队列，用于超出容量上限时按先进先出淘汰陈旧记录。
        var cancelledOrder: [String] = []
    }

    /// 预取消请求集合容量上限，防止已完成请求的滞后取消通知在长会话中无界累积。
    private static let maxPendingCancelledIDs = 1024

    /// 宿主提供的异步回调处理闭包。
    private let handler: RemoteCallbackHandler

    /// 并发任务与预取消状态锁。
    private let state = Mutex(State())

    /// 使用指定宿主异步处理器初始化桥接对象。
    package init(handler: @escaping RemoteCallbackHandler) {
        self.handler = handler
    }

    /// 接收一条来自 Rust 中继的回调请求并调度异步任务应答。
    package func handle(request: FfiCallbackRequest, responder: FfiCallbackResponder) {
        let mapped = Self.convert(request)

        let shouldRejectImmediately = state.withLock { state -> Bool in
            if state.cancelled.remove(request.id) != nil {
                state.cancelledOrder.removeAll { $0 == request.id }
                return true
            }

            let task = Task { [self] in
                let answer = await handler(mapped)

                self.state.withLock { state in
                    _ = state.tasks.removeValue(forKey: request.id)
                }

                if !Task.isCancelled {
                    responder.respond(value: answer)
                } else {
                    responder.respond(value: nil)
                }
            }

            state.tasks[request.id] = task
            return false
        }

        if shouldRejectImmediately {
            responder.respond(value: nil)
        }
    }

    // swiftformat:disable acronyms

    /// 立即取消对应请求标识关联的挂起任务，若尚未创建任务则记录预取消标记。
    package func cancel(requestId requestID: String) {
        let task = state.withLock { state -> Task<Void, Never>? in
            if let existing = state.tasks.removeValue(forKey: requestID) {
                return existing
            }

            if state.cancelled.insert(requestID).inserted {
                state.cancelledOrder.append(requestID)

                while state.cancelledOrder.count > Self.maxPendingCancelledIDs {
                    let evicted = state.cancelledOrder.removeFirst()
                    state.cancelled.remove(evicted)
                }
            }

            return nil
        }

        task?.cancel()
    }

    // swiftformat:enable acronyms
}

// MARK: - Private

extension CallbackHandlerBridge {
    /// 将 UniFFI 请求记录转换为领域层 `RemoteCallbackRequest`。
    private static func convert(_ request: FfiCallbackRequest) -> RemoteCallbackRequest {
        RemoteCallbackRequest(
            host: request.host,
            id: request.id,
            operation: request.operation,
            kind: convertKind(request.kind),
            prompt: request.prompt,
            content: request.content,
            isInteractive: request.isInteractive
        )
    }

    /// 将 UniFFI 回调类别转换为领域层枚举。
    private static func convertKind(_ kind: FfiCallbackKind) -> RemoteCallbackRequest.Kind {
        switch kind {
        case .askpass:
            .askpass

        case .sshAskpass:
            .sshAskpass

        case .editor:
            .editor

        case .signing:
            .signing

        case .credential:
            .credential
        }
    }
}
