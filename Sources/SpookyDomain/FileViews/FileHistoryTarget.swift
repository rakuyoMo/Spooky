import SpookyCoreBindings

// MARK: - FileHistoryTarget

/// 历史目标在所选提交与第一父提交中的对象身份，内容能力不由 HEAD 推断。
public struct FileHistoryTarget: Sendable, Equatable {
    /// 所选提交中的目标，删除后为空。
    public let current: TreeEntry?

    /// 第一父提交中的目标，根提交为空。
    public let parent: TreeEntry?

    /// 任一侧为目录时，Diff 必须展示目录内全部变更。
    public var needsDirectoryDiff: Bool {
        fileViewsTargetNeedsDirectoryDiff(target: ffiValue)
    }

    /// 缺失文件保留缺失说明；目录对象不能读取为文件内容。
    public var allowsContent: Bool {
        fileViewsTargetAllowsContent(target: ffiValue)
    }

    /// 转换为 Rust FFI 目标对象记录。
    package var ffiValue: FfiFileHistoryTarget {
        FfiFileHistoryTarget(
            current: current?.ffiValue,
            parent: parent?.ffiValue
        )
    }

    /// 创建文件历史目标。
    public init(current: TreeEntry?, parent: TreeEntry?) {
        self.current = current
        self.parent = parent
    }

    /// 从 Rust FFI 目标对象记录构造领域模型。
    package init(ffi: FfiFileHistoryTarget) {
        self.init(
            current: ffi.current.map(TreeEntry.init(ffi:)),
            parent: ffi.parent.map(TreeEntry.init(ffi:))
        )
    }
}
