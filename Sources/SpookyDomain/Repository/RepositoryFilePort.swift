// MARK: - PathInspection

/// 仓库所在文件系统上的路径检查。
package enum PathInspection: Sendable {
    /// 判断路径存在，按该文件系统的常规解析规则。
    case exists

    /// 符号链接本身也算路径存在，供删除后的部分成功核对。
    case directoryEntry

    /// 判断 Git 钩子是否可用，沿用所在宿主的检查规则。
    case hook
}

// MARK: - RepositoryFilePort

/// 领域操作按仓库位置访问文件，链接与可执行权限由宿主检查。
package protocol RepositoryFilePort: Sendable {
    /// 结果与输入路径一一对应。
    func inspect(_ paths: [String], checking: PathInspection) async throws -> [Bool]

    /// 产生用于工作树路径核对的规范形式。
    func normalized(_ path: String) -> String
}
