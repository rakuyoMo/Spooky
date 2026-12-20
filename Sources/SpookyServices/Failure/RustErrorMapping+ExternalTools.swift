import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustErrorMapping + ExternalTools

extension RustErrorMapping {
    /// 将 Rust FFI 外部工具服务错误映射为 ``ExternalToolError``、``ConflictResolutionError``、``CocoaError``、``RepositoryReadError``、``NSError`` 或底层服务错误。
    package static func mapExternalToolError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiExternalToolServiceError else {
            return error
        }

        switch ffiError {
        case .FileChanged:
            return ExternalToolError.fileChanged

        case .VersionUnavailable:
            return ConflictResolutionError.versionUnavailable

        case .FileNotFound(let path):
            return CocoaError(.fileReadNoSuchFile, userInfo: [NSFilePathErrorKey: path])

        case .InvalidQuery:
            return RepositoryReadError.invalidQuery

        case .File(let error):
            return mapRepositoryFileError(error)

        case .WorkingCopy(let error):
            return mapWorkingCopyServiceError(error)

        case .FileView(let error):
            return mapHistoryError(error)

        case .Execution(let error):
            return mapGitExecutionError(error)

        case .Io(let message, let path):
            var userInfo: [String: Any] = [NSLocalizedDescriptionKey: message]

            if let path {
                userInfo[NSFilePathErrorKey] = path
            }

            return NSError(
                domain: NSCocoaErrorDomain,
                code: NSFileWriteUnknownError,
                userInfo: userInfo
            )
        }
    }
}
