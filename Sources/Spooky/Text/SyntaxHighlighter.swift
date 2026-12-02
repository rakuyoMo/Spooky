import Foundation
import SpookyDomain
import SpookyEngine
import SpookyMacAdapters

// MARK: - SyntaxHighlighter

/// 语法着色的应用层入口：将语言识别与分词委托给无头 `SyntaxHighlightCoordinator` 和 macOS highlight.js 适配器。
enum SyntaxHighlighter {
    /// 路径识别的结果。
    typealias PathLanguage = SyntaxHighlightCoordinator.PathLanguage

    /// 扩展名无法识别时，只对不超过这个字符数的内容按内容识别语言。
    static let unknownFileLimit = SyntaxHighlightCoordinator.unknownFileLimit

    /// 使用 macOS highlight.js 引擎的共享协调器。
    private static let coordinator = SyntaxHighlightCoordinator(engine: HighlightSyntaxEngine.shared)

    /// 识别文件的语言；识别不了时为空，调用方按纯文本显示。
    static func language(forPath path: String, content: String?) async -> String? {
        await coordinator.language(forPath: path, content: content)
    }

    /// 依次按完整文件名、头文件内容、自带扩展名与语言别名识别；未知类型交给全文识别。
    static func pathLanguage(forPath path: String, content: String?) async -> PathLanguage {
        await coordinator.pathLanguage(forPath: path, content: content)
    }

    /// 给整段文本着色；任务已取消或着色失败时返回空数组。
    static func highlight(_ text: String, as language: String) async -> [[SyntaxSpan]] {
        await coordinator.highlight(text, as: language)
    }
}
