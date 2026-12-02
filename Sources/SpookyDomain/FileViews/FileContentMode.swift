// MARK: - FileContentMode

/// 文件原文与 Blame 共用一个整页视图，分段控件在两者之间切换。
public enum FileContentMode: Hashable, Sendable {
    /// 带行号的原文。
    case raw

    /// 逐行追溯到引入它的提交。
    case blame
}
