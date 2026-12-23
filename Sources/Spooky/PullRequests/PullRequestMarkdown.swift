import AppKit
import SpookyDomain

// MARK: - PullRequestMarkdown

/// 评论与描述的正文：经 Rust 核心解析为 AST，供原生块级视图与传统富文本排版共用。
///
/// 正文 13 pt、段后 12，列表里的段落段后 0；软换行与硬换行都换行，换行前的一行没有段后间距。
/// 代码块与引用块是 `NSTextBlock`，表格是 `NSTextTable`，列表每层缩进 8。
enum PullRequestMarkdown {
    /// 为指定 Pull Request / Merge Request 构造平台感知的 Markdown 解析上下文。
    static func context(for request: PullRequest) -> MarkdownContext {
        MarkdownContext(
            service: request.id.instance.service.rawValue,
            baseURL: request.id.instance.webURL.absoluteString,
            project: request.id.project
        )
    }

    /// 解析并转成带格式的文字，保持与既有 `NSAttributedString` 排版结构兼容。
    static func convert(_ text: String, context: MarkdownContext? = nil) -> NSAttributedString {
        let document = MarkdownDocument.parse(text, context: context)
        return buildAttributedString(from: document)
    }

    /// 从已解析的 `MarkdownDocument` 生成带格式的文字。
    static func buildAttributedString(from document: MarkdownDocument) -> NSAttributedString {
        var builder = AttributedBuilder()
        builder.appendDocument(document)
        return builder.finish()
    }

    /// 文字在给定宽度下排版后的高度，向上取整；行片段边距为 0，与文字区相同。
    static func height(of string: NSAttributedString, width: CGFloat) -> CGFloat {
        let storage = NSTextStorage(attributedString: string)
        let layoutManager = NSLayoutManager()

        let container = NSTextContainer(size: NSSize(width: width, height: .greatestFiniteMagnitude))
        container.lineFragmentPadding = 0

        layoutManager.addTextContainer(container)
        storage.addLayoutManager(layoutManager)
        layoutManager.ensureLayout(for: container)

        return ceil(layoutManager.usedRect(for: container).height)
    }
}

// MARK: - Cache

@MainActor
extension PullRequestMarkdown {
    /// 解析文档缓存：列表滚动时按 `(text, context)` 复用 AST，避免重复跨 FFI 解析。
    private static let documentCache = NSCache<CacheKey, DocumentBox>()

    /// 富文本转换缓存：列宽变化时只重新排版，不重新转换。
    private static let attributedCache = NSCache<CacheKey, NSAttributedString>()

    /// 解析并缓存 `MarkdownDocument` AST。
    static func document(for text: String, context: MarkdownContext? = nil) -> MarkdownDocument {
        let key = CacheKey(text: text, context: context)

        if let cached = documentCache.object(forKey: key) {
            return cached.document
        }

        let parsed = MarkdownDocument.parse(text, context: context)
        documentCache.setObject(DocumentBox(parsed), forKey: key)
        return parsed
    }

    /// 正文转成带格式的文字；同一段正文与上下文只转换一次。
    static func attributedString(_ text: String, context: MarkdownContext? = nil) -> NSAttributedString {
        let key = CacheKey(text: text, context: context)

        if let cached = attributedCache.object(forKey: key) {
            return cached
        }

        let parsed = document(for: text, context: context)
        let string = buildAttributedString(from: parsed)
        attributedCache.setObject(string, forKey: key)
        return string
    }
}

// MARK: PullRequestMarkdown.Style

extension PullRequestMarkdown {
    /// 字体、间距与框的规格。
    enum Style {
        /// 正文：系统字体 13 pt。
        static var body: NSFont { .systemFont(ofSize: 13) }

        /// 行内代码与代码块：用户的等宽字体 12 pt。
        static var code: NSFont {
            NSFont.userFixedPitchFont(ofSize: 12) ?? .monospacedSystemFont(ofSize: 12, weight: .regular)
        }

        /// 段落与标题的段后间距。
        static let paragraphSpacing: CGFloat = 12

        /// 列表每一层的缩进，首行与续行相同。
        static let listIndentation: CGFloat = 8

        /// 标题字体：H1 22 pt、H2 18 pt、H3 15 pt、H4 14 pt、H5–H6 13 pt 粗体。
        static func header(level: Int) -> NSFont {
            let size: CGFloat =
                switch level {
                case 1: 22
                case 2: 18
                case 3: 15
                case 4: 14
                default: 13
                }

            return .systemFont(ofSize: size, weight: .bold)
        }

        /// 数学公式使用的衬线斜体字体。
        static func serifItalic(size: CGFloat) -> NSFont {
            let base = NSFont.systemFont(ofSize: size)

            if let serif = base.fontDescriptor.withDesign(.serif) {
                let italic = serif.withSymbolicTraits(serif.symbolicTraits.union(.italic))

                if let font = NSFont(descriptor: italic, size: size) {
                    return font
                }
            }

            return adding(.italic, to: base)
        }

        /// 在字体原有的特征上加上粗体或斜体；字体没有对应的字形时保持原样。
        static func adding(_ traits: NSFontDescriptor.SymbolicTraits, to font: NSFont) -> NSFont {
            guard !traits.isEmpty else {
                return font
            }

            let combined = font.fontDescriptor.symbolicTraits.union(traits)
            let descriptor = font.fontDescriptor.withSymbolicTraits(combined)

            return NSFont(descriptor: descriptor, size: font.pointSize) ?? font
        }
    }
}

// MARK: - Private

extension PullRequestMarkdown {
    /// 以 `(text, context)` 为组合键的 `NSCache` 包装对象。
    private final class CacheKey: NSObject {
        /// Markdown 原文。
        let text: String

        /// 可选托管上下文。
        let context: MarkdownContext?

        /// 构造缓存键。
        init(text: String, context: MarkdownContext?) {
            self.text = text
            self.context = context
        }

        /// 基于文本与上下文的哈希值。
        override var hash: Int {
            var hasher = Hasher()
            hasher.combine(text)
            hasher.combine(context)
            return hasher.finalize()
        }

        /// 比较两枚缓存键的文本与上下文是否一致。
        override func isEqual(_ object: Any?) -> Bool {
            guard let other = object as? Self else {
                return false
            }

            return text == other.text && context == other.context
        }
    }

    /// 包裹 `MarkdownDocument` 值类型的引用盒，供 `NSCache` 存储。
    private final class DocumentBox: NSObject {
        /// 解析得到的文档 AST。
        let document: MarkdownDocument

        /// 构造缓存值盒。
        init(_ document: MarkdownDocument) {
            self.document = document
        }
    }
}
