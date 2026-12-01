import Foundation

// MARK: - ReferenceNameProblem

/// 名称不合法的原因，供界面说明；按 Git 引用名的规则与执行前的检查归类。
public enum ReferenceNameProblem: String, Sendable, Equatable, Codable, Hashable {
    /// 以 “-” 开头，会被当成命令选项。
    case leadingHyphen

    /// 含空格、控制字符或 `~ ^ : ? * [ \` 之一。
    case character

    /// 含 “..”、“//” 或 “@{”。
    case sequence

    /// 以 “/” 开头或结尾，或以 “.” 结尾。
    case boundary

    /// 以 “/” 分隔的某一段以 “.” 开头或以 “.lock” 结尾。
    case component

    /// 是 HEAD 或完整的对象哈希，会与当前分支或提交混淆。
    case ambiguous

    /// Git 拒绝了名称，但不属于以上几类。
    case other
}
