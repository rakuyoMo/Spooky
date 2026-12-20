import Foundation

// MARK: - HostOperationError

/// 仓库还不存在时，目标机器上的路径或环境不能使用的原因；原始输出保留在关联的结果里。
public enum HostOperationError: Error, Sendable, Equatable {
    /// 目标路径必须是绝对路径。
    case absolutePathRequired

    /// 目录不存在。
    case missingDirectory(GitCommandResult?)

    /// 路径已存在，但不是目录。
    case notDirectory(GitCommandResult?)

    /// 登录用户没有读取或搜索这个目录的权限。
    case permissionDenied(GitCommandResult?)

    /// 系统的隐私保护拒绝读取目录（Operation not permitted），与文件权限无关。
    case diskAccessDenied(GitCommandResult?)

    /// 克隆选了 LFS，但目标机器上的 Git LFS 没有安装或没有启用。
    case lfsUnavailable(GitCommandResult)
}
