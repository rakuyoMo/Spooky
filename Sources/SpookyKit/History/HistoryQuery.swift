import Darwin
import SpookyDomain

// MARK: - POSIXRegexValidator

/// 使用与本机 Git 一致的 POSIX 选项试编译历史搜索条件。
struct POSIXRegexValidator: RegexValidator {
    /// 基本与扩展正则只在 REG_EXTENDED 标志上不同。
    func accepts(_ pattern: String, extended: Bool) -> Bool {
        let flags = REG_NEWLINE | REG_ICASE | REG_NOSUB | (extended ? REG_EXTENDED : 0)
        var regex = regex_t()

        guard regcomp(&regex, pattern, flags) == 0 else {
            return false
        }

        regfree(&regex)
        return true
    }
}

extension HistoryQuery {
    /// 用当前平台的校验器判断是否可在 Git 上执行。
    var hasInvalidPattern: Bool {
        hasInvalidPattern(using: POSIXRegexValidator())
    }
}
