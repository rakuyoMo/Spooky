import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GitRunner + LFS FFI

extension GitRunner {
    /// 确认远端包装器就绪，经协作取消执行 Git LFS FFI 调用，并统一转换服务层错误。
    func withLfsFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await remote?.requireBundledWrapper()
        let ffiRunner = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapLfsError(error)
        }
    }
}

// MARK: - LFSStatus + FFI

extension LFSStatus {
    /// 从 Rust FFI Git LFS 状态记录构造服务模型。
    package init(ffi status: FfiLfsStatus) {
        self.init(
            version: status.version,
            isEnabled: status.isEnabled
        )
    }
}
