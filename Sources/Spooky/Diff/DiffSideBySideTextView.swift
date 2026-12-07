import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - DiffSideBySideTextView

/// 两栏视图里一个块的正文：左栏是旧版一侧，右栏是新版一侧，各有自己的行号栏与原生文本区。
struct DiffSideBySideTextView: NSViewRepresentable {
    /// 原始补丁块。
    let hunk: DiffHunk

    /// 字体、颜色与显示设置。
    let style: TextStyle

    /// 两侧全文的语法片段。
    let syntax: DiffSyntax?

    /// 逻辑行上的行内高亮。
    let highlights: [Int: [Range<Int>]]

    /// 是否允许行号选择。
    let enabled: Bool

    /// 只读文本不暴露行号写入动作。
    let readOnly: Bool

    /// 两栏的行号栏共用的行选择模型。
    let selection: DiffLineSelection

    /// 有效着色选项不依赖当前片段是否为空。
    let colorsSyntax: Bool

    /// 创建并排的两栏。
    func makeNSView(context _: Context) -> DiffSideBySideContainer {
        DiffSideBySideContainer()
    }

    /// 只在内容或样式改变时更新文字，行号选择变化不重设全文。
    func updateNSView(_ view: DiffSideBySideContainer, context _: Context) {
        view.show(
            hunk: hunk,
            style: style,
            syntax: syntax,
            highlights: highlights,
            colorsSyntax: colorsSyntax
        )

        view.configure(hunk: hunk, enabled: enabled, readOnly: readOnly, selection: selection)
    }

    /// 按提议宽度排两栏，块高是两栏垫齐后的高度。
    func sizeThatFits(
        _ proposal: ProposedViewSize,
        nsView: DiffSideBySideContainer,
        context _: Context
    ) -> CGSize? {
        guard let width = proposal.width, width.isFinite, width > 0 else { return nil }

        return CGSize(width: width, height: nsView.measure(width: width))
    }
}

// MARK: - DiffSideBySideContainer

/// 并排放置两栏，各占一半宽度，中间一条分隔线；同一排在两栏里等高、顶端对齐。
final class DiffSideBySideContainer: NSView {
    /// 一批核对等高的排数。
    private static let batch = 512

    /// 左栏，旧版一侧。
    let old = DiffHunkTextContainer()

    /// 右栏，新版一侧。
    let new = DiffHunkTextContainer()

    /// 当前显示样式，分隔线的颜色由它的背景色推出。
    private var style: TextStyle?

    /// 与文字区一致的自上而下坐标。
    override var isFlipped: Bool { true }

    /// 建立两栏，让它们在行选择变化时互相重画，并各带区分左右的辅助功能标签。
    init() {
        super.init(frame: .zero)

        // 与单栏的块容器相同，绘制限制在本块内
        clipsToBounds = true

        // 两栏互相记下对方，一栏的行选择变化时另一栏一起重画
        old.peer = new
        new.peer = old

        addSubview(old)
        addSubview(new)

        // 两栏的文本区与行号栏各带旧版、新版的辅助功能标签，VoiceOver 靠它分清左右
        for (pane, key) in [(old, "diff.old"), (new, "diff.new")] {
            let label = AppLocalization.text(key)
            pane.document.setAccessibilityLabel(label)
            pane.gutter.setAccessibilityLabel(label)
        }
    }

    /// 两栏容器仅从代码构造。
    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("两栏文本区仅从代码构造") }

    /// 分隔线两侧各一栏的宽度。
    private static func columnWidth(in width: CGFloat) -> CGFloat {
        max(1, ((width - 1) / 2).rounded(.down))
    }

    /// 两栏各显示同一个块的一侧。
    func show(
        hunk: DiffHunk,
        style: TextStyle,
        syntax: DiffSyntax?,
        highlights: [Int: [Range<Int>]],
        colorsSyntax: Bool = false
    ) {
        // 上下文行在两栏里是同一个显示行，两栏共用一份渲染结果，只渲染一次
        let rendered = DiffTextContent.RenderedRows()

        for (pane, side) in [(old, DiffSideBySideRow.Side.old), (new, .new)] {
            pane.show(
                hunk: hunk,
                side: side,
                style: style,
                syntax: syntax,
                highlights: highlights,
                colorsSyntax: colorsSyntax,
                rendered: rendered
            )
        }

        if self.style != style {
            self.style = style
            needsDisplay = true
        }

        needsLayout = true
    }

    /// 两栏的行号栏绑定同一个行选择模型，各自只操作本侧的增删行。
    func configure(hunk: DiffHunk, enabled: Bool, readOnly: Bool, selection: DiffLineSelection) {
        old.gutter.configure(
            hunk: hunk,
            side: .old,
            enabled: enabled,
            readOnly: readOnly,
            selection: selection
        )

        new.gutter.configure(
            hunk: hunk,
            side: .new,
            enabled: enabled,
            readOnly: readOnly,
            selection: selection
        )

        old.updateLineSelection()
        new.updateLineSelection()
    }

    /// 两栏按同一个宽度折行，同一排垫到等高之后的块高。
    @discardableResult
    func measure(width: CGFloat) -> CGFloat {
        let column = Self.columnWidth(in: width)
        let isStale = [old.prepare(width: column), new.prepare(width: column)].contains(true)

        if isStale {
            equalize()
        }

        return max(old.finishLayout(), new.finishLayout())
    }

    /// 左栏占分隔线左边的一半，右栏占其余的宽度。
    override func layout() {
        super.layout()

        let height = measure(width: bounds.width)
        let column = Self.columnWidth(in: bounds.width)

        old.frame = CGRect(x: 0, y: 0, width: column, height: height)
        new.frame = CGRect(
            x: column + 1,
            y: 0,
            width: max(1, bounds.width - column - 1),
            height: height
        )
    }

    /// 两栏之间的分隔线与行号栏的边线同色。
    override func draw(_ dirtyRect: NSRect) {
        guard let style else { return }

        let line = CGRect(x: old.frame.maxX, y: dirtyRect.minY, width: 1, height: dirtyRect.height)

        // 行号栏的边线画在主题背景之上，分隔线同样先铺背景：背景半透明时两条线才同色
        (style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor).setFill()
        line.fill()

        DiffGutterView.borderColor(style: style).setFill()
        line.fill()
    }

    /// 把两栏的同一排垫到等高：读出两侧各排的自然高度，较矮的一格在段后补上差值。
    ///
    /// 分批读取：TextKit 只排到被读取的行为止，垫高之后顺延的是本批后面还没有排过的行，不用把整块再排一遍。
    private func equalize() {
        let count = min(old.padding.count, new.padding.count)

        for start in stride(from: 0, to: count, by: Self.batch) {
            let rows = start ..< min(start + Self.batch, count)

            let left = old.naturalHeights(of: rows)
            let right = new.naturalHeights(of: rows)
            let heights = zip(left, right).map { max($0, $1) }

            old.pad(rows, from: left, to: heights)
            new.pad(rows, from: right, to: heights)
        }
    }
}
