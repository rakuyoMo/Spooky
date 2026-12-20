import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping + Host

extension RustErrorMapping {
    /// 将 Rust FFI 主机级操作错误映射为 ``HostOperationError``、``ReferenceError``、``RepositoryReadError``、``SVNFailure``、``NSError`` 或底层执行错误。
    package static func mapHostOperationError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiHostOperationError else {
            return error
        }

        switch ffiError {
        case .AbsolutePathRequired:
            return HostOperationError.absolutePathRequired

        case .MissingDirectory(let result):
            return HostOperationError.missingDirectory(result.map(GitCommandResult.init(ffiResult:)))

        case .NotDirectory(let result):
            return HostOperationError.notDirectory(result.map(GitCommandResult.init(ffiResult:)))

        case .PermissionDenied(let result):
            return HostOperationError.permissionDenied(result.map(GitCommandResult.init(ffiResult:)))

        case .DiskAccessDenied(let result):
            return HostOperationError.diskAccessDenied(result.map(GitCommandResult.init(ffiResult:)))

        case .LfsUnavailable(let result):
            return HostOperationError.lfsUnavailable(GitCommandResult(ffiResult: result))

        // swiftformat:disable:next acronyms
        case .InvalidUrl(let url):
            return ReferenceError.invalidURL(url)

        case .MalformedOutput(let context):
            return RepositoryReadError.malformedOutput(context)

        case .Svn(let failure):
            return mapSvnFailure(failure)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .Io(let message, let path):
            var userInfo: [String: Any] = [NSLocalizedDescriptionKey: message]

            if let path {
                userInfo[NSFilePathErrorKey] = path
            }

            return NSError(
                domain: NSCocoaErrorDomain,
                code: NSFileReadUnknownError,
                userInfo: userInfo
            )
        }
    }
}
