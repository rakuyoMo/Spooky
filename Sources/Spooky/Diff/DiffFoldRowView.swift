import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - DiffFoldRowView

/// 两栏视图里相邻两块之间的折叠行：“⋯ N 行未改动”，两栏各一行、等高；点击后两栏在这里展开这一段。
///
/// 指针在任一栏的折叠行上时，同一段在两栏与中缝里的波浪线一起加粗。
final class DiffFoldRowView: NSView {
    /// 波浪线的四分之一周期：中缝宽的六分之一，中缝里的波形正好走一个半周期。
    static let quarter = DiffSideBySideBlock.seam / 6

    /// 波浪线离行的竖直中线的最大距离。
    static let amplitude: CGFloat = 3

    /// 两块之间未改动的行数；为 0 时两块紧挨着，不显示折叠行。
    private(set) var count = 0

    /// 指针在同一段的折叠行上，波浪线加粗。
    var isHighlighted = false {
        didSet {
            guard isHighlighted != oldValue else { return }

            needsDisplay = true
        }
    }

    /// 波浪线与中缝里连线的线宽：平时 1 pt，悬停时 2 pt。
    var lineWidth: CGFloat {
        isHighlighted ? 2 : 1
    }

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

    /// 所在的两栏块：折叠行放在一栏里，一栏放在块里。
    private var block: DiffSideBySideBlock? {
        superview?.superview as? DiffSideBySideBlock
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

    /// 前一块之后、后一块之前未改动的一段：在旧版、新版里的首行行号，以及行数。
    static func gap(between upper: DiffHunk, and lower: DiffHunk) -> (old: Int, new: Int, count: Int) {
        // 块在一侧占的行；这一侧没有行时，起点是插入位置的前一行，这里取它的下一行
        func lines(of hunk: DiffHunk, from start: Int, numbered number: KeyPath<DiffLine, Int?>) -> Range<Int> {
            let count = hunk.lines.count { $0[keyPath: number] != nil }
            let first = count == 0 ? start + 1 : start

            return first ..< first + count
        }

        let upperOld = lines(of: upper, from: upper.oldStart, numbered: \.oldNumber)
        let lowerOld = lines(of: lower, from: lower.oldStart, numbered: \.oldNumber)
        let upperNew = lines(of: upper, from: upper.newStart, numbered: \.newNumber)

        return (
            old: upperOld.upperBound,
            new: upperNew.upperBound,
            count: max(0, lowerOld.lowerBound - upperOld.upperBound)
        )
    }

    /// 在路径上接一段波浪线：沿 `start` 到 `end` 的连线上下起伏，每四分之一周期一段二次曲线，横向每段走 `quarter`。
    ///
    /// 一个周期从上沿起，依次经中线、下沿、中线回到上沿；控制点在每段的横向正中，纵向贴着这一段靠近的上沿或下沿。
    ///
    /// - Parameters:
    ///   - path: 当前点在 `start` 的路径。
    ///   - start: 起点，在连线上。
    ///   - end: 终点，与起点的横向距离是 `quarter` 的整数倍。
    ///   - phase: 起点在周期里的位置，按四分之一周期计：0 在上沿，1 在中线、往下沿走，2 在下沿，3 在中线、往上沿走。
    static func wave(_ path: NSBezierPath, from start: CGPoint, to end: CGPoint, phase: Int) {
        let steps = max(1, Int((abs(end.x - start.x) / quarter).rounded()))

        // 连线上第 step 段处的点，纵向再偏 offset；上沿在上方，坐标自上而下
        func point(_ step: CGFloat, _ offset: CGFloat) -> CGPoint {
            let progress = step / CGFloat(steps)

            return CGPoint(
                x: start.x + (end.x - start.x) * progress,
                y: start.y + (end.y - start.y) * progress + offset
            )
        }

        for step in 0 ..< steps {
            let from = (phase + step) % 4
            let to = (from + 1) % 4

            // 从上沿起、回到上沿前的两段靠近上沿，经过下沿的两段靠近下沿
            let control = from == 0 || from == 3 ? -amplitude : amplitude

            // 终点：0 在上沿，2 在下沿，1 与 3 在中线
            let landing: CGFloat =
                switch to {
                case 0: -amplitude
                case 2: amplitude
                default: 0
                }

            path.curve(
                to: point(CGFloat(step + 1), landing),
                controlPoint: point(CGFloat(step) + 0.5, control)
            )
        }
    }

    /// 更新行数、样式与行号栏宽度，有变化时重画；行数为 0 时隐藏。
    func show(count: Int, style: TextStyle, gutterWidth: CGFloat) {
        isHidden = count == 0

        if isHidden {
            isHighlighted = false
        }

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

    /// 整行跟踪指针进出，悬停时同一段的波浪线一起加粗。
    override func updateTrackingAreas() {
        super.updateTrackingAreas()

        for area in trackingAreas {
            removeTrackingArea(area)
        }

        addTrackingArea(NSTrackingArea(
            rect: .zero,
            options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
            owner: self
        ))
    }

    /// 指针进入时加粗同一段的波浪线。
    override func mouseEntered(with _: NSEvent) {
        block?.highlightFold(self, true)
    }

    /// 指针离开时复原同一段的波浪线。
    override func mouseExited(with _: NSEvent) {
        block?.highlightFold(self, false)
    }

    /// 整行显示手形光标。
    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .pointingHand)
    }

    /// 按下时不做事，接住事件，抬起时才展开。
    override func mouseDown(with _: NSEvent) { }

    /// 在折叠行上抬起时展开这一段，移出折叠行再抬起不展开。
    override func mouseUp(with event: NSEvent) {
        guard bounds.contains(convert(event.locationInWindow, from: nil)) else { return }

        block?.expand(self)
    }

    /// 折叠行是一个按钮。
    override func isAccessibilityElement() -> Bool { true }

    /// 辅助功能角色是按钮。
    override func accessibilityRole() -> NSAccessibility.Role? { .button }

    /// 读出与屏幕上相同的文字。
    override func accessibilityLabel() -> String? { label }

    /// 按下按钮即展开这一段。
    override func accessibilityPerformPress() -> Bool {
        block?.expand(self)

        return true
    }

    /// 横贯整栏的波浪线：从贴着中缝的一端起，在行的竖直中线上下各 `amplitude` 起伏，越过栏的另一端为止。
    ///
    /// 两栏的线在中缝两端都落在中线上、往上沿走，由中缝里的连线接成一条；左栏镜像，两侧的线关于中缝对称地起伏。
    private func wave() -> NSBezierPath {
        let seam = mirrored ? bounds.width : 0
        let length = ((bounds.width / Self.quarter).rounded(.up) + 1) * Self.quarter

        let start = CGPoint(x: seam, y: bounds.midY)
        let end = CGPoint(x: mirrored ? seam - length : seam + length, y: bounds.midY)

        let path = NSBezierPath()
        path.lineWidth = lineWidth
        path.move(to: start)

        Self.wave(path, from: start, to: end, phase: 3)

        return path
    }
}
