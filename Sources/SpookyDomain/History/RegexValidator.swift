/// 按 Git 使用的 POSIX 规则校验基本或扩展正则。
package protocol RegexValidator: Sendable {
    /// 给定写法下能否编译。
    func accepts(_ pattern: String, extended: Bool) -> Bool
}
