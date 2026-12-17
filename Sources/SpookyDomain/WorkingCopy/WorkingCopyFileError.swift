// MARK: - WorkingCopyFileError

/// 工作区文件操作在交给 Git 之前就能判断的失败。
public enum WorkingCopyFileError: Error, Sendable, Equatable {
    /// 补丁要修改的文件已经不是生成补丁时的版本，关联值是这些文件的路径。
    case patchPreimageMismatch([String])

    /// 移动的目标位置已经有文件，不覆盖。
    case destinationExists
}

// MARK: CoreFailureConvertible

extension WorkingCopyFileError: CoreFailureConvertible {
    /// 归类工作区文件移动与补丁应用错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .patchPreimageMismatch(let paths):
            CoreFailureClassification(
                kind: .repository,
                reason: .workingCopy(.patchPreimageMismatch),
                diagnostic: paths.joined(separator: "\n")
            )

        case .destinationExists:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.destinationExists))
        }
    }
}
