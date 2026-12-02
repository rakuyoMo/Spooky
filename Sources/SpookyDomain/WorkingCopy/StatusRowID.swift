// MARK: - StatusRowID

/// 文件行的稳定标识，区分 `rm --cached` 后同路径的已跟踪与未跟踪记录。
public struct StatusRowID: Hashable, Sendable {
    /// Git 给出的相对路径。
    public let path: String

    /// 同一路径可以同时拥有已跟踪和未跟踪状态。
    public let kind: StatusEntry.Kind

    /// 创建文件行稳定标识。
    public init(path: String, kind: StatusEntry.Kind) {
        self.path = path
        self.kind = kind
    }
}
