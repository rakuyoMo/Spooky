import Foundation

// MARK: - FileVersion

/// 交给外部比较工具的一侧文件版本。
public enum FileVersion: Sendable, Hashable {
    /// 某个提交里的文件，参数是提交的完整哈希。
    case commit(String)

    /// 当前 HEAD 里的文件；还没有提交时这一侧没有文件。
    case head

    /// 暂存区里的文件。
    case index

    /// 工作区里的文件。
    case workingTree

    /// 指定对象的内容，如冲突的某一方；nil 表示这一侧没有文件。
    case blob(String?)
}

// MARK: - ComparedFile

/// 参与比较的一个文件：重命名时左侧按原路径读取。
public struct ComparedFile: Sendable, Hashable {
    /// 右侧的路径，相对仓库根目录。
    public let path: String

    /// 左侧的路径；没有重命名时为 nil，与右侧相同。
    public let originalPath: String?

    /// 左侧读取时使用的路径。
    package var leftPath: String { originalPath ?? path }

    /// 创建一个比较文件。
    ///
    /// - Parameters:
    ///   - path: 右侧的路径。
    ///   - originalPath: 重命名前的路径，左侧按它读取。
    public init(path: String, originalPath: String? = nil) {
        self.path = path
        self.originalPath = originalPath
    }
}

// MARK: - ExternalToolError

/// 外部工具与编辑器副本写回前的核对失败，界面负责本地化。
public enum ExternalToolError: Error, Sendable, Equatable {
    /// 文件在仓库所在的机器上已被改动，与交给外部程序时的内容不同；覆盖前需要用户确认。
    case fileChanged
}

// MARK: - WorkingCopyComparison

/// Working Copy › Compare 与文件右键 Compare ▸ 的比较方式；“A to B” 左侧是 B、右侧是 A。
public enum WorkingCopyComparison: CaseIterable, Sendable, Equatable {
    /// 工作区对 HEAD。
    case workingTreeToBase

    /// 工作区对暂存区。
    case workingTreeToIndex

    /// 暂存区对 HEAD。
    case indexToBase

    /// 冲突文件：我方对对方。
    case oursToTheirs

    /// 冲突文件：我方对共同祖先。
    case oursToBase

    /// 冲突文件：对方对共同祖先。
    case theirsToBase

    /// 只对单个冲突文件提供的比较。
    public var isConflictComparison: Bool {
        [.oursToTheirs, .oursToBase, .theirsToBase].contains(self)
    }

    /// 这个文件的左右两侧；这种比较不适用于这个文件，或两侧没有差别时为 nil。
    ///
    /// 工作区对 HEAD 要有已暂存或未暂存的改动，工作区对暂存区要有未暂存的改动，暂存区对 HEAD 要有已暂存的改动。
    public func versions(of entry: StatusEntry) -> (left: FileVersion, right: FileVersion)? {
        guard !entry.path.hasSuffix("/") else {
            return nil
        }

        guard isConflictComparison else {
            return Self.workingVersions(self, entry: entry)
        }

        guard let stages = entry.conflict else {
            return nil
        }

        switch self {
        case .oursToTheirs:
            return stages.ours != nil && stages.theirs != nil ? (.blob(stages.theirs), .blob(stages.ours)) : nil

        case .oursToBase:
            return stages.ours != nil && stages.base != nil ? (.blob(stages.base), .blob(stages.ours)) : nil

        default:
            return stages.theirs != nil && stages.base != nil ? (.blob(stages.base), .blob(stages.theirs)) : nil
        }
    }
}

// MARK: - WorkingCopyComparison Private

extension WorkingCopyComparison {
    /// 非冲突文件的三种比较；两侧没有差别时不提供。
    ///
    /// 只看已暂存与未暂存的改动：未跟踪、被忽略与冲突文件三种比较都不提供。
    private static func workingVersions(
        _ comparison: Self,
        entry: StatusEntry
    ) -> (left: FileVersion, right: FileVersion)? {
        guard entry.kind != .conflicted, entry.kind != .untracked else {
            return nil
        }

        let workingTreeDiffers = entry.unstaged != nil
        let indexDiffers = entry.staged != nil

        switch comparison {
        case .workingTreeToBase where workingTreeDiffers || indexDiffers: return (.head, .workingTree)
        case .workingTreeToIndex where workingTreeDiffers: return (.index, .workingTree)
        case .indexToBase where indexDiffers: return (.head, .index)
        default: return nil
        }
    }
}
