import SpookyCoreBindings

// MARK: - MergePreview

/// 合并预览以退出状态判定，检查失败保留原始诊断。
public enum MergePreview: Sendable, Equatable {
    /// 目标已是 HEAD 的祖先。
    case unchanged

    /// Git 预览没有冲突。
    case clean

    /// Git 预览发现冲突，路径按 NUL 读取。
    case conflicts([String])

    /// 当前环境无法计算预览，不能当作可干净合并。
    case unavailable(String)

    /// 从 Rust FFI 合并预览构造服务模型。
    package init(ffi preview: FfiReferenceMergePreview) {
        switch preview {
        case .unchanged:
            self = .unchanged

        case .clean:
            self = .clean

        case .conflicts(let paths):
            self = .conflicts(paths)

        case .unavailable(let message):
            self = .unavailable(message)
        }
    }
}
