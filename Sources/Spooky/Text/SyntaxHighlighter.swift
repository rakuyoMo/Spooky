import Foundation
import SpookyDomain

// MARK: - SyntaxHighlighter

/// 语法着色的应用层入口：将语言识别、开关判断与并行着色委托给 Rust `SyntaxHighlightCoordinator`。
enum SyntaxHighlighter {
    /// 路径识别的结果。
    typealias PathLanguage = SyntaxHighlightCoordinator.PathLanguage

    /// 扩展名无法识别时，只对不超过这个字符数的内容按内容识别语言。
    static let unknownFileLimit = SyntaxHighlightCoordinator.unknownFileLimit

    /// 进程内共享的跨平台语法协调器。
    private static let coordinator = SyntaxHighlightCoordinator.shared

    /// 判断总开关与 Diff 子开关组合后是否启用语法着色。
    static func effectiveEnabled(
        syntaxEnabled: Bool,
        isDiff: Bool = false,
        diffSyntaxEnabled: Bool = true
    ) -> Bool {
        coordinator.effectiveEnabled(
            syntaxEnabled: syntaxEnabled,
            isDiff: isDiff,
            diffSyntaxEnabled: diffSyntaxEnabled
        )
    }

    /// 按语言名或别名查找规范语言名，不区分大小写。
    static func language(named name: String) -> String? {
        coordinator.language(named: name)
    }

    /// 识别文件的语言；识别不了时为空，调用方按纯文本显示。
    static func language(forPath path: String, content: String?) -> String? {
        coordinator.language(forPath: path, content: content)
    }

    /// 依次按完整文件名、头文件内容、自带扩展名与语言别名识别；未知类型交给全文识别。
    static func pathLanguage(forPath path: String, content: String? = nil) -> PathLanguage {
        coordinator.pathLanguage(forPath: path, content: content)
    }

    /// 判断给定 Diff 的两侧路径是否值得进行语法着色。
    static func mayColorDiff(isBinary: Bool, oldPath: String, newPath: String) -> Bool {
        coordinator.mayColorDiff(isBinary: isBinary, oldPath: oldPath, newPath: newPath)
    }

    /// 给整段文本着色；禁用、超限或任务已取消时返回空数组。
    static func highlight(
        _ text: String,
        as language: String,
        scope: String? = nil,
        fingerprint: Data = Data(),
        syntaxEnabled: Bool = true,
        maxBytes: Int? = nil
    ) async -> [[SyntaxSpan]] {
        await coordinator.highlight(
            text,
            as: language,
            scope: scope,
            fingerprint: fingerprint,
            syntaxEnabled: syntaxEnabled,
            maxBytes: maxBytes
        )
    }

    /// 给 Diff 双侧全文并行着色；禁用、两侧均不可着色或任务已取消时返回 nil。
    static func highlightDiff(
        oldPath: String,
        oldText: String,
        newPath: String,
        newText: String,
        scope: String? = nil,
        fingerprint: Data = Data(),
        syntaxEnabled: Bool = true,
        diffSyntaxEnabled: Bool = true,
        maxBytes: Int? = nil
    ) async -> (old: [[SyntaxSpan]], new: [[SyntaxSpan]])? {
        await coordinator.highlightDiff(
            oldPath: oldPath,
            oldText: oldText,
            newPath: newPath,
            newText: newText,
            scope: scope,
            fingerprint: fingerprint,
            syntaxEnabled: syntaxEnabled,
            diffSyntaxEnabled: diffSyntaxEnabled,
            maxBytes: maxBytes
        )
    }
}
