import Foundation
import SpookyCoreBindings

// MARK: - RustCancellationBridge

/// 将 Swift 任务取消桥接为 Rust `FfiCancelToken`，确保等待 Rust 完成进程树清理后再返回。
///
/// - Parameter operation: 接收协作取消令牌并执行异步 Rust 调用的闭包。
package func withRustCancellation<T: Sendable>(
    _ operation: @escaping @Sendable (FfiCancelToken) async throws -> T
) async throws -> T {
    let token = FfiCancelToken()

    if Task.isCancelled {
        token.cancel()
    }

    // 用非结构化任务持有 Rust Future，防止 Swift 取消提前 drop Future 而中断进程组清理与回收。
    let task = Task {
        try await operation(token)
    }

    return try await withTaskCancellationHandler {
        try await task.value
    } onCancel: {
        token.cancel()
    }
}
