import Foundation
import SpookyCoreBindings

// MARK: - IndexFile

/// 暂存区里的一个文件，供工作区列表补出未改动与 assume-unchanged 的文件。
public struct IndexFile: Sendable, Equatable {
    /// 文件路径，相对仓库根目录。
    public var path: String

    /// 是否标记了 assume-unchanged：Git 不再检查它在工作区里的改动。
    public var assumeUnchanged: Bool

    /// 创建索引条目。
    public init(path: String, assumeUnchanged: Bool) {
        self.path = path
        self.assumeUnchanged = assumeUnchanged
    }

    /// 从 FFI 索引条目构造领域模型。
    package init(ffi file: FfiIndexFile) {
        self.init(path: file.path, assumeUnchanged: file.assumeUnchanged)
    }
}
