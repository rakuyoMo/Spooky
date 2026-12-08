import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - DiffFoldRowView

/// 两栏视图里相邻两块之间的折叠行：“⋯ N 行未改动”，两栏各一行、等高。
final class DiffFoldRowView: NSView {
    /// 两块之间未改动的行数。
    private(set) var count = 0

    /// 当前显示样式。
    private var style: TextStyle?

    /// 与同一栏正文对齐的行号栏宽度。
    private var gutterWidth: CGFloat = 0

    /// 左栏镜像：行号栏在右边。
    private let mirrored: Bool

    /// 显示的文字。
    private var label: String {
        AppLocalization.text("diff.unchangedLines", count)
    }

    /// 与文字区一致的自上而下坐标。
    override var isFlipped: Bool { true }

    /// 建立一栏里的折叠行。
    ///
    /// - Parameter side: 所在的一栏；旧版一栏镜像。
    init(side: DiffSideBySideRow.Side) {
        mirrored = side == .old

        super.init(frame: .zero)
    }

    /// 折叠行仅从代码构造。
    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("折叠行仅从代码构造") }

    /// 折叠行的高度：与正文的一行等高。
    static func height(style: TextStyle) -> CGFloat {
        let paragraph = DiffTextContent.attributes(style: style)[.paragraphStyle] as? NSParagraphStyle

        return (paragraph?.minimumLineHeight ?? 0) + (paragraph?.lineSpacing ?? 0)
    }

    /// 前一块在旧版里的最后一行之后、后一块在旧版里的首行之前，未改动的行数。
    static func unchangedLines(between upper: DiffHunk, and lower: DiffHunk) -> Int {
        // 块在旧版里占的行；没有旧版行时，起点是插入位置的前一行，这里取它的下一行
        func lines(of hunk: DiffHunk) -> Range<Int> {
            let count = hunk.lines.count { $0.oldNumber != nil }
            let start = count == 0 ? hunk.oldStart + 1 : hunk.oldStart

            return start ..< start + count
        }

        return max(0, lines(of: lower).lowerBound - lines(of: upper).upperBound)
    }

    /// 更新行数、样式与行号栏宽度，有变化时重画。
    func show(count: Int, style: TextStyle, gutterWidth: CGFloat) {
        guard self.count != count || self.style != style || self.gutterWidth != gutterWidth else { return }

        self.count = count
        self.style = style
        self.gutterWidth = gutterWidth

        needsDisplay = true
    }

    /// 铺主题背景，文字与正文左端对齐；行号栏靠正文的边线穿过折叠行，与上下的行号栏相连。
    override func draw(_: NSRect) {
        guard let style else { return }

        (style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor).setFill()
        bounds.fill()

        DiffGutterView.borderColor(style: style).setFill()

        CGRect(
            x: mirrored ? bounds.width - gutterWidth : gutterWidth - 1,
            y: 0,
            width: 1,
            height: bounds.height
        ).fill()

        var attributes = DiffTextContent.attributes(style: style)
        attributes[.foregroundColor] = NSColor(style.lineNumberColor)

        // 与正文的左内边距相同，文字与上下各行的正文对齐
        let text = NSAttributedString(string: label, attributes: attributes)
        let size = text.size()

        text.draw(at: CGPoint(
            x: (mirrored ? 0 : gutterWidth) + 4,
            y: ((bounds.height - size.height) / 2).rounded()
        ))
    }

    /// 折叠行是一段静态文字。
    override func isAccessibilityElement() -> Bool { true }

    /// 辅助功能角色是静态文字。
    override func accessibilityRole() -> NSAccessibility.Role? { .staticText }

    /// 读出与屏幕上相同的文字。
    override func accessibilityValue() -> Any? { label }
}
