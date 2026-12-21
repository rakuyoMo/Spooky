import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - OpaqueErrorBox

/// 线程安全地暂存跨越 Rust FFI 边界的非 ``HostingError`` 宿主错误，并在返回宿主时按请求编号无损还原。
package final class OpaqueErrorBox: Sendable {
    /// 按请求编号存放的宿主原始错误表。
    private let errors = Mutex<[UInt64: any Error]>([:])

    /// 创建空的不透明错误暂存箱。
    package init() { }

    /// 暂存指定请求编号关联的宿主原始错误。
    ///
    /// - Parameters:
    ///   - error: 宿主回调抛出的原始错误。
    ///   - requestID: Rust 分配的请求编号。
    package func store(_ error: any Error, forRequestID requestID: UInt64) {
        errors.withLock { $0[requestID] = error }
    }

    /// 按请求编号取出并移除暂存的宿主原始错误。
    ///
    /// - Parameter requestID: Rust 回传的不透明错误请求编号。
    /// - Returns: 若存在则返回原始错误，否则返回 `nil`。
    package func take(forRequestID requestID: UInt64) -> (any Error)? {
        errors.withLock { $0.removeValue(forKey: requestID) }
    }
}

// MARK: - RustErrorMapping + Hosting

extension RustErrorMapping {
    /// 将 Rust FFI 托管服务错误还原为领域层 ``HostingError``、``CancellationError`` 或宿主原始不透明错误。
    ///
    /// - Parameters:
    ///   - error: Rust 异步调用抛出的错误。
    ///   - opaqueErrors: 可选的宿主不透明错误暂存箱。
    /// - Returns: 映射后的 Swift 错误。
    package static func mapHostingError(
        _ error: any Error,
        opaqueErrors: OpaqueErrorBox? = nil
    ) -> any Error {
        guard let ffiError = error as? FfiHostingError else {
            return error
        }

        if let mapped = mapHostingProtocolError(ffiError) {
            return mapped
        }

        if let mapped = mapHostingAuthError(ffiError) {
            return mapped
        }

        switch ffiError {
        case .Cancelled:
            return CancellationError()

        case .ProviderOpaque(let requestID, let message):
            return opaqueErrors?.take(forRequestID: requestID)
                ?? HostingError.incompatible(message)

        default:
            return HostingError.incompatible(String(describing: ffiError))
        }
    }

    /// 将 Swift 宿主侧回调抛出的错误转换为 ``FfiHostingError``，非 ``HostingError`` 且非取消错误时存入不透明错误箱。
    ///
    /// - Parameters:
    ///   - error: 宿主回调抛出的错误。
    ///   - requestID: 当前回调关联的请求编号。
    ///   - opaqueErrors: 可选的宿主不透明错误暂存箱。
    /// - Returns: 传回 Rust 核心的 ``FfiHostingError``。
    package static func toFfiHostingError(
        _ error: any Error,
        requestID: UInt64,
        opaqueErrors: OpaqueErrorBox? = nil
    ) -> FfiHostingError {
        if error is CancellationError {
            return .Cancelled
        }

        guard let hostingError = error as? HostingError else {
            opaqueErrors?.store(error, forRequestID: requestID)

            // swiftformat:disable:next acronyms
            return .ProviderOpaque(requestId: requestID, message: String(describing: error))
        }

        if let converted = toFfiProtocolError(hostingError) {
            return converted
        }

        if let converted = toFfiAuthError(hostingError) {
            return converted
        }

        return .Incompatible(message: String(describing: hostingError))
    }

    /// 映射 HTTP 状态、合并与传输相关的 ``FfiHostingError`` 变体。
    private static func mapHostingProtocolError(_ error: FfiHostingError) -> HostingError? {
        switch error {
        case .Unauthorized(let message):
            .unauthorized(message)

        case .Forbidden(let message):
            .forbidden(message)

        case .RateLimited(let resetEpochSecs, let message):
            .rateLimited(
                reset: resetEpochSecs.map { Date(timeIntervalSince1970: $0) },
                message: message
            )

        case .NotFound(let message):
            .notFound(message)

        case .Rejected(let status, let message):
            .rejected(status: Int(status), message: message)

        case .MergeConflict(let message):
            .mergeConflict(message)

        case .MergeFailed(let message):
            .mergeFailed(message)

        case .Server(let status, let message):
            .server(status: Int(status), message: message)

        case .Unreachable(let message):
            .unreachable(message)

        case .UntrustedCertificate(let message):
            .untrustedCertificate(message)

        case .Incompatible(let message):
            .incompatible(message)

        default:
            nil
        }
    }

    /// 映射账号授权与密码认证相关的 ``FfiHostingError`` 变体。
    private static func mapHostingAuthError(_ error: FfiHostingError) -> HostingError? {
        switch error {
        case .AuthorizationExpired:
            .authorizationExpired

        case .AuthorizationDenied:
            .authorizationDenied

        case .DifferentUser(let message):
            .differentUser(message)

        case .PasswordRejected(let message):
            .passwordRejected(message)

        case .ClientCredentialsRequired(let message):
            .clientCredentialsRequired(message)

        case .PasswordGrantUnsupported(let message):
            .passwordGrantUnsupported(message)

        default:
            nil
        }
    }

    /// 将 HTTP 状态、合并与传输相关的 ``HostingError`` 转为 ``FfiHostingError``。
    private static func toFfiProtocolError(_ error: HostingError) -> FfiHostingError? {
        switch error {
        case .unauthorized(let message):
            .Unauthorized(message: message)

        case .forbidden(let message):
            .Forbidden(message: message)

        case .rateLimited(let reset, let message):
            .RateLimited(resetEpochSecs: reset?.timeIntervalSince1970, message: message)

        case .notFound(let message):
            .NotFound(message: message)

        case .rejected(let status, let message):
            .Rejected(status: Int64(status), message: message)

        case .mergeConflict(let message):
            .MergeConflict(message: message)

        case .mergeFailed(let message):
            .MergeFailed(message: message)

        case .server(let status, let message):
            .Server(status: Int64(status), message: message)

        case .unreachable(let message):
            .Unreachable(message: message)

        case .untrustedCertificate(let message):
            .UntrustedCertificate(message: message)

        case .incompatible(let message):
            .Incompatible(message: message)

        default:
            nil
        }
    }

    /// 将账号授权与密码认证相关的 ``HostingError`` 转为 ``FfiHostingError``。
    private static func toFfiAuthError(_ error: HostingError) -> FfiHostingError? {
        switch error {
        case .authorizationExpired:
            .AuthorizationExpired

        case .authorizationDenied:
            .AuthorizationDenied

        case .differentUser(let message):
            .DifferentUser(message: message)

        case .passwordRejected(let message):
            .PasswordRejected(message: message)

        case .clientCredentialsRequired(let message):
            .ClientCredentialsRequired(message: message)

        case .passwordGrantUnsupported(let message):
            .PasswordGrantUnsupported(message: message)

        default:
            nil
        }
    }

    /// 将 Rust FFI 请求仓库操作错误映射为 ``PullRequestCheckoutError``、``PullRequestFetchError``、引用或执行错误。
    package static func mapPullRequestRepositoryError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiPullRequestRepositoryError else {
            return error
        }

        switch ffiError {
        case .BranchMismatch(let name):
            return PullRequestCheckoutError.branchMismatch(name)

        case .HeadUnavailable(let reference):
            return PullRequestFetchError.headUnavailable(reference)

        case .Reference(let error):
            return mapReferenceError(error)

        case .Execution(let error):
            return mapGitExecutionError(error)
        }
    }
}
