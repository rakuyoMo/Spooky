// MARK: - RepositoryFileError

/// 文件访问失败的类别，界面负责本地化，底层诊断保留在关联的命令结果中。
public enum RepositoryFileError: Error, Sendable {
    /// 路径包含不受支持的换行或空字符。
    case unsupportedPath

    /// 文件超过当前内容读取上限。
    case tooLarge

    /// 服务器上没有可用的废纸篓。
    case trashUnavailable

    /// 要从废纸篓移回的项位置不明、已不在废纸篓里，或原位置已被占用。
    case trashedItemsUnavailable
}

// MARK: CoreFailureConvertible

extension RepositoryFileError: CoreFailureConvertible {
    /// 归类仓库文件访问错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .unsupportedPath:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.unsupportedPath))

        case .tooLarge:
            CoreFailureClassification(kind: .output, reason: .workingCopy(.fileTooLarge))

        case .trashUnavailable:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.trashUnavailable))

        case .trashedItemsUnavailable:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.trashedItemsUnavailable))
        }
    }
}
