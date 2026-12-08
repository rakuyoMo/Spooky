import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - DiffFoldRowView

/// 两栏视图里相邻两块之间的折叠行：“⋯ N 行未改动”，两栏各一行、等高。
final class DiffFoldRowView: NSView {
    /// 波浪线与中缝里连线的线宽。
    static let lineWidth: CGFloat = 1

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

    /// 铺主题背景，一条波浪线横贯整栏，绕开文字底下背景色的圆角框；文字与正文左端对齐。
    override func draw(_: NSRect) {
        guard let style else { return }

        (style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor).setFill()
        bounds.fill()

        var attributes = DiffTextContent.attributes(style: style)
        attributes[.foregroundColor] = NSColor(style.lineNumberColor)

        // 与正文的左内边距相同，文字与上下各行的正文对齐
        let text = NSAttributedString(string: label, attributes: attributes)
        let size = text.size()

        let origin = CGPoint(
            x: (mirrored ? 0 : gutterWidth) + 4,
            y: ((bounds.height - size.height) / 2).rounded()
        )

        // 文字底下是一块背景色的圆角框：波浪线绕开它，不穿过文字
        let clip = NSBezierPath(rect: bounds)
        clip.windingRule = .evenOdd

        clip.append(NSBezierPath(
            roundedRect: CGRect(x: origin.x - 4, y: 1, width: size.width + 8, height: bounds.height - 2),
            xRadius: 4,
            yRadius: 4
        ))

        NSGraphicsContext.saveGraphicsState()
        clip.addClip()

        DiffGutterView.borderColor(style: style).setStroke()
        wave().stroke()

        NSGraphicsContext.restoreGraphicsState()

        text.draw(at: origin)
    }

    /// 折叠行是一段静态文字。
    override func isAccessibilityElement() -> Bool { true }

    /// 辅助功能角色是静态文字。
    override func accessibilityRole() -> NSAccessibility.Role? { .staticText }

    /// 读出与屏幕上相同的文字。
    override func accessibilityValue() -> Any? { label }

    /// 横贯整栏的波浪线：从贴着中缝的一端起，在行的竖直中线上下各 3 pt 来回折，四分之一周期 4 pt。
    ///
    /// 两栏的线在中缝两端都落在中线上，由中缝里的连线接成一条；左栏镜像，两侧的线关于中缝对称地起伏。
    private func wave() -> NSBezierPath {
        #warning("TODO: 核实 JetBrains 折叠段的波浪线是折线还是平滑曲线；目前照四分之一周期 4 pt、半高 3 pt 画成折线")

        // 离中缝的距离换成本栏的横坐标：左栏的中缝在右端
        func point(_ distance: CGFloat, _ height: CGFloat) -> CGPoint {
            CGPoint(x: mirrored ? bounds.width - distance : distance, y: bounds.midY + height)
        }

        let path = NSBezierPath()
        path.lineWidth = Self.lineWidth
        path.move(to: point(0, 0))

        // 折点在离中缝 4、12、20… pt 处上下交替，最后一个折点越过栏的另一端
        for (step, distance) in stride(from: 4, through: bounds.width + 8, by: 8).enumerated() {
            let up = step.isMultiple(of: 2) != mirrored

            path.line(to: point(distance, up ? -3 : 3))
        }

        return path
    }
}
