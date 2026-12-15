import Foundation
import SpookyCoreBindings

// MARK: - DiffFileMode

/// Git 扩展头中的六位八进制模式，原数值与文件类别分别保存。
public struct DiffFileMode: Sendable, Equatable, Hashable {
    /// 摘要支持的文件类别。
    public enum Kind: String, Sendable {
        /// 普通文件。
        case regular

        /// 可执行文件。
        case executable

        /// 符号链接。
        case symbolicLink

        /// 目录树。
        case directory

        /// 子模块。
        case submodule

        /// 不存在或其它合法模式。
        case unspecified = "none"
    }

    /// Git 输出的原始模式文本。
    public let value: String

    /// 模式对应的摘要类别。
    public var kind: Kind {
        switch value {
        case "100644": .regular
        case "100755": .executable
        case "120000": .symbolicLink
        case "040000": .directory
        case "160000": .submodule
        default: .unspecified
        }
    }

    /// 零模式表示该侧没有文件。
    public var exists: Bool { value != "000000" }

    /// 只接受六位八进制数字，不将损坏字段解释成普通文件。
    package init?(_ value: String) {
        guard value.utf8.count == 6, value.utf8.allSatisfy({ (48 ... 55).contains($0) }) else { return nil }

        self.value = value
    }

    /// 从 FFI 文件模式构造领域模型。
    init(ffi mode: FfiDiffFileMode) {
        value = mode.value
    }
}

// MARK: - DiffFileMetadata

/// 解析时提取的文件摘要信息；原始扩展头仍用于对象哈希与补丁写回。
public struct DiffFileMetadata: Sendable, Equatable {
    /// 已解码的重命名路径与相似度。
    public struct Rename: Sendable, Equatable {
        /// 原文件的完整相对路径。
        public let oldPath: String

        /// 新文件的完整相对路径。
        public let newPath: String

        /// Git 检测的百分比，范围为 0–100。
        public let similarity: Int
    }

    /// 各父侧的模式，按父顺序保留重复项和零模式。
    public let oldModes: [DiffFileMode]

    /// 结果侧的模式，缺失或无合法字段时为空。
    public let newMode: DiffFileMode?

    /// 新建文件的明确标记。
    public let isAdded: Bool

    /// 删除文件的明确标记。
    public let isDeleted: Bool

    /// 三个必需字段均合法时才保留重命名信息。
    public let rename: Rename?

    /// 从 FFI 文件元数据构造领域模型。
    init(ffi metadata: FfiDiffFileMetadata) {
        oldModes = metadata.oldModes.map(DiffFileMode.init(ffi:))
        newMode = metadata.newMode.map(DiffFileMode.init(ffi:))
        isAdded = metadata.isAdded
        isDeleted = metadata.isDeleted
        rename = metadata.rename.map {
            Rename(
                oldPath: $0.oldPath,
                newPath: $0.newPath,
                similarity: Int($0.similarity)
            )
        }
    }
}
