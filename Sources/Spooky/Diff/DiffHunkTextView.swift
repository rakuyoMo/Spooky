import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - DiffHunkTextView

/// 每块一个原生文本区和独立行号栏，外层 SwiftUI 继续负责分节与滚动。
struct DiffHunkTextView: NSViewRepresentable {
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

    /// 行号选区与正文字符选区分别持有。
    let selection: DiffLineSelection

    /// 有效着色选项不依赖当前片段是否为空。
    let colorsSyntax: Bool

    /// 创建同一份负责量高和绘制的文本栈。
    func makeNSView(context _: Context) -> DiffHunkTextContainer {
        DiffHunkTextContainer()
    }

    /// 只在内容或样式改变时更新文字，行号选择变化不重设全文。
    func updateNSView(_ view: DiffHunkTextContainer, context _: Context) {
        view.show(hunk: hunk, style: style, syntax: syntax, highlights: highlights, colorsSyntax: colorsSyntax)
        view.gutter.configure(hunk: hunk, enabled: enabled, readOnly: readOnly, selection: selection)
        view.updateLineSelection()
    }

    /// 按提议宽度布局正文，块高包括 TextKit 自带的末尾空片段。
    func sizeThatFits(_ proposal: ProposedViewSize, nsView: DiffHunkTextContainer, context _: Context) -> CGSize? {
        guard let width = proposal.width, width.isFinite, width > 0 else { return nil }

        return CGSize(width: width, height: nsView.measure(width: width))
    }
}

// MARK: - DiffHunkTextContainer

/// 并排放置行号与正文，没有内层滚动视图。
final class DiffHunkTextContainer: NSView {
    /// 可选择的正文。
    let document = DiffTextDocumentView.make()

    /// 处理逻辑行选择的行号栏。
    let gutter = DiffGutterView()

    /// 当前原文与显示映射。
    private(set) var content: DiffTextContent?

    /// 当前显示样式。
    private(set) var style: TextStyle?

    /// 当前宽度与段后间距下的布局。
    var textLayout: DiffTextLayout?

    /// 选中正文的样式由有效开关决定，不以片段读取结果代替。
    private(set) var colorsSyntax = false

    /// 已应用到正文属性的逻辑选区，用于只更新变化的行。
    var paintedSelection: Set<Int> = []

    /// 两栏视图里本栏所在的一侧；单栏为 nil。
    private(set) var side: DiffHunkSegment.Side?

    /// 两栏视图里同一块的另一栏，行选择变化时一起重画。
    weak var peer: DiffHunkTextContainer?

    /// 所在的两栏的块；单栏的块为 nil。
    var sideBySideBlock: DiffSideBySideBlock? {
        superview?.superview as? DiffSideBySideBlock
    }

    /// 两栏里行号栏为改动组图标留出的宽度；单栏与只读的 Diff 为 0。
    private(set) var actionWidth: CGFloat = 0

    /// 行号栏的宽度：各列行号，加上改动组图标的一列。
    var gutterWidth: CGFloat {
        (content?.columnWidth ?? 0) * CGFloat(content?.columns ?? 0) + actionWidth
    }

    /// 上次构造正文使用的块。
    private var hunk: DiffHunk?

    /// 上次构造正文使用的语法片段。
    private var syntax: DiffSyntax?

    /// 上次构造正文使用的行内范围。
    private var highlights: [Int: [Range<Int>]] = [:]

    /// 上次构造正文使用的词级片段。
    private var fragments: [Int: [DiffWordFragment]] = [:]

    /// 上次构造正文使用的共用行号列宽。
    private var sharedColumnWidth: CGFloat?

    /// 已量过的宽度；只有几何输入改变时才重新排版。
    private var measuredWidth: CGFloat?

    /// 与文字区一致的自上而下坐标。
    override var isFlipped: Bool { true }

    /// 建立正文与行号的共享内容所有权。
    init() {
        super.init(frame: .zero)

        // 原生子视图限制在本块内绘制，避免后面的块覆盖前面的内容与分节头。
        clipsToBounds = true
        document.clipsToBounds = true
        gutter.clipsToBounds = true
        document.owner = self
        gutter.owner = self
        addSubview(gutter)
        addSubview(document)
    }

    /// 块容器仅从代码构造。
    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("块文本区仅从代码构造") }

    /// 内容变更时重建映射；颜色变化只更新属性，不触碰字符选区。
    ///
    /// 两栏视图里两栏经 `rendered` 共用上下文行的渲染结果，一个文件的各块经 `columnWidth` 共用行号列宽，
    /// 经 `actionWidth` 在行号栏里为改动组图标留出同样宽的一列。
    /// 单栏按 `highlights` 铺行内高亮，两栏按 `fragments` 铺词级片段。
    func show(
        hunk: DiffHunk,
        side: DiffHunkSegment.Side? = nil,
        style: TextStyle,
        syntax: DiffSyntax?,
        highlights: [Int: [Range<Int>]] = [:],
        fragments: [Int: [DiffWordFragment]] = [:],
        colorsSyntax: Bool = false,
        rendered: DiffTextContent.RenderedRows? = nil,
        columnWidth: CGFloat? = nil,
        actionWidth: CGFloat = 0
    ) {
        guard
            self.hunk != hunk
            || self.side != side
            || self.style != style
            || self.syntax != syntax
            || self.highlights != highlights
            || self.fragments != fragments
            || self.colorsSyntax != colorsSyntax
            || sharedColumnWidth != columnWidth
            || self.actionWidth != actionWidth
        else {
            return
        }

        let previousStyle = self.style
        let previousHunk = self.hunk

        let next = DiffTextContent(
            hunk: hunk,
            side: side,
            style: style,
            syntax: syntax,
            highlights: highlights,
            fragments: fragments,
            rendered: rendered,
            columnWidth: columnWidth
        )

        let sameText = self.side == side && content?.attributed.string == next.attributed.string
        let sameMetrics = previousStyle?.theme.fontName == style.theme.fontName
            && previousStyle?.theme.fontSize == style.theme.fontSize
            && sharedColumnWidth == columnWidth
            && self.actionWidth == actionWidth

        self.hunk = hunk
        self.side = side
        self.style = style
        self.syntax = syntax
        self.highlights = highlights
        self.fragments = fragments
        self.colorsSyntax = colorsSyntax
        sharedColumnWidth = columnWidth
        self.actionWidth = actionWidth
        content = next

        if sameText, sameMetrics, previousHunk == hunk {
            updateColors(next.attributed)
        } else {
            document.textStorage?.setAttributedString(next.attributed)
            document.typingAttributes = DiffTextContent.attributes(style: style)
            measuredWidth = nil
            textLayout = nil
        }

        document.backgroundColor = style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor

        document.selectedTextAttributes = [
            .backgroundColor: style.theme.colors["selection"]?.calibratedNSColor ?? NSColor.selectedTextBackgroundColor,
        ]

        paintedSelection = []
        updateLineSelection()

        needsLayout = true
        document.needsDisplay = true
        gutter.needsDisplay = true
    }

    /// 同一宽度复用布局，重排时同时刷新行号命中范围。
    @discardableResult
    func measure(width: CGFloat) -> CGFloat {
        prepare(width: width)
        return finishLayout()
    }

    /// 按宽度设好正文的折行宽度。
    ///
    /// - Returns: 宽度或内容变过、各行要重新排版时为 true。
    @discardableResult
    func prepare(width: CGFloat) -> Bool {
        guard content != nil, measuredWidth != width || textLayout == nil else { return false }

        document.textContainer?.containerSize = CGSize(
            width: max(1, width - gutterWidth - 8),
            height: CGFloat.greatestFiniteMagnitude
        )

        measuredWidth = width
        textLayout = nil

        return true
    }

    /// 读出当前折行宽度下各行的矩形，返回正文的高度。
    func finishLayout() -> CGFloat {
        guard let content, let style else { return 0 }

        if textLayout == nil {
            textLayout = DiffTextLayout(content: content, document: document, style: style)
        }

        return textLayout?.height ?? 0
    }

    /// 宿主宽度改变时重排，并把实际高度交给文字区。
    override func layout() {
        super.layout()

        // 两栏里的一栏由两栏的块按栏宽排版，这里只摆放子视图
        let height = side == nil ? measure(width: bounds.width) : (textLayout?.height ?? 0)
        let textWidth = max(1, bounds.width - gutterWidth)

        // 两栏的左栏镜像：行号栏在正文右边、贴着中缝
        let mirrored = side == .old

        gutter.frame = CGRect(
            x: mirrored ? textWidth : 0,
            y: 0,
            width: gutterWidth,
            height: height
        )

        document.frame = CGRect(
            x: mirrored ? 0 : gutterWidth,
            y: 0,
            width: textWidth,
            height: height
        )

        window?.invalidateCursorRects(for: gutter)
    }

    /// 只写入绘制属性，避免颜色更新使字形和段落重新布局。
    private func updateColors(_ attributed: NSAttributedString) {
        guard let storage = document.textStorage else { return }

        let markers = [TextInvisibleLayoutManager.symbol, TextInvisibleLayoutManager.color]
        let keys = Set([.foregroundColor, .backgroundColor] + markers)
        storage.beginEditing()
        for key in [.backgroundColor] + markers {
            storage.removeAttribute(key, range: NSRange(location: 0, length: storage.length))
        }
        attributed.enumerateAttributes(in: NSRange(location: 0, length: attributed.length)) { values, range, _ in
            storage.addAttributes(values.filter { keys.contains($0.key) }, range: range)
        }
        storage.endEditing()
    }
}
