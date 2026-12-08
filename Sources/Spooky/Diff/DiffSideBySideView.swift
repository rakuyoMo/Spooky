import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - DiffSideBySideView

/// 两栏视图里一个文件的整块：左栏旧版、右栏新版，中间是中缝；外层滚动时两栏按对应关系在块内各自平移。
struct DiffSideBySideView: NSViewRepresentable {
    /// 文件段，各块都是普通补丁块。
    let file: DiffFile

    /// 字体、颜色与显示设置。
    let style: TextStyle

    /// 两侧全文的语法片段。
    let syntax: DiffSyntax?

    /// 各块的行内高亮，键是块序号。
    let highlights: [Int: [Int: [Range<Int>]]]

    /// 各块的行选择模型，与 `file.hunks` 一一对应；没有时由块自己持有。
    let selections: [DiffLineSelection?]

    /// 是否允许行号选择。
    let enabled: Bool

    /// 只读文本不暴露行号写入动作。
    let readOnly: Bool

    /// 有效着色选项不依赖当前片段是否为空。
    let colorsSyntax: Bool

    /// 创建两栏的块。
    func makeNSView(context _: Context) -> DiffSideBySideBlock {
        DiffSideBySideBlock()
    }

    /// 只在内容或样式改变时更新文字，行号选择变化不重设全文。
    func updateNSView(_ view: DiffSideBySideBlock, context _: Context) {
        view.show(
            hunks: file.hunks,
            style: style,
            syntax: syntax,
            highlights: highlights,
            colorsSyntax: colorsSyntax
        )

        view.configure(selections: selections, enabled: enabled, readOnly: readOnly)
    }

    /// 按提议宽度排两栏，块高是两栏对应关系里虚拟坐标的总高。
    func sizeThatFits(
        _ proposal: ProposedViewSize,
        nsView: DiffSideBySideBlock,
        context _: Context
    ) -> CGSize? {
        guard let width = proposal.width, width.isFinite, width > 0 else { return nil }

        return CGSize(width: width, height: nsView.measure(width: width))
    }
}

// MARK: - DiffSideBySideBlock

/// 两栏并排、中间 24 pt 的中缝；每栏依次叠放各块在这一侧的正文，相邻两块之间是折叠行。
///
/// 两栏各自连续排版，块高取 `DiffScrollMap` 的虚拟高度；两栏都裁在块内，按锚线换算出的距离各自下移。
final class DiffSideBySideBlock: NSView {
    /// 两栏之间中缝的宽度。
    static let seam: CGFloat = 24

    /// 左栏，旧版一侧。
    let old = DiffSideBySideColumn(side: .old)

    /// 右栏，新版一侧。
    let new = DiffSideBySideColumn(side: .new)

    /// 各段在两栏里的对应关系，每次排版后重建。
    private(set) var map = DiffScrollMap(heights: [])

    /// 当前显示样式，背景色由它取。
    private(set) var style: TextStyle?

    /// 正在显示的各块。
    private var hunks: [DiffHunk] = []

    /// 没有外部行选择模型的块由这里持有模型，键是块序号。
    private var ownSelections: [Int: DiffLineSelection] = [:]

    /// 已量过的宽度；只有几何输入改变时才重建对应关系。
    private var measuredWidth: CGFloat?

    /// 排版改变前锚线所在的内容，排版之后把它滚回锚线。
    var pendingAnchor: DiffSideBySideColumn.Mark?

    /// 块之后原有的焦点顺序里的下一项，由窗口或外层设给块；Tab 走完各块的行号栏后回到这里。
    weak var followingKeyView: NSView?

    /// 与文字区一致的自上而下坐标。
    override var isFlipped: Bool { true }

    /// 建立两栏；中缝不参与辅助功能。
    init() {
        super.init(frame: .zero)

        // 两栏与中缝都限制在本块内绘制
        clipsToBounds = true

        addSubview(old)
        addSubview(new)
    }

    /// 两栏的块仅从代码构造。
    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("两栏的块仅从代码构造") }

    /// 左栏的宽度：两栏等宽，除不尽的 1 pt 归右栏。
    static func columnWidth(in width: CGFloat) -> CGFloat {
        max(1, ((width - seam) / 2).rounded(.down))
    }

    /// 两栏各显示各块的一侧；块数变了时增删各块的两栏与折叠行。
    func show(
        hunks: [DiffHunk],
        style: TextStyle,
        syntax: DiffSyntax?,
        highlights: [Int: [Int: [Range<Int>]]],
        colorsSyntax: Bool
    ) {
        self.hunks = hunks
        old.resize(to: hunks.count)
        new.resize(to: hunks.count)

        // 补丁里的块按行号排列，最大的行号在最后一块；各块共用它的列宽，上下对齐
        let width = hunks.last.map {
            DiffDisplayLine.columnWidth(in: DiffDisplayLine.rows(in: $0), font: style.theme.font)
        }

        for (index, hunk) in hunks.enumerated() {
            // 上下文行在两栏里是同一个显示行，两栏共用一份渲染结果，只渲染一次
            let rendered = DiffTextContent.RenderedRows()

            for column in [old, new] {
                column.panes[index].show(
                    hunk: hunk,
                    side: column.side,
                    style: style,
                    syntax: syntax,
                    highlights: highlights[hunk.id] ?? [:],
                    colorsSyntax: colorsSyntax,
                    rendered: rendered,
                    columnWidth: width
                )
            }

            // 两栏互相记下对方，一栏的行选择变化时另一栏一起重画
            old.panes[index].peer = new.panes[index]
            new.panes[index].peer = old.panes[index]
        }

        // 相邻两块之间两栏各一行折叠行，行数相同
        for index in hunks.indices.dropLast() {
            let count = DiffFoldRowView.unchangedLines(between: hunks[index], and: hunks[index + 1])

            for column in [old, new] {
                column.folds[index].show(count: count, style: style, gutterWidth: column.panes[index].gutterWidth)
            }
        }

        linkKeyViews()

        if self.style != style {
            self.style = style
            measuredWidth = nil
            needsDisplay = true
        }

        needsLayout = true
    }

    /// 两栏的行号栏各自绑定所属块的行选择模型，各自只操作本侧的增删行。
    func configure(selections: [DiffLineSelection?], enabled: Bool, readOnly: Bool) {
        for (index, hunk) in hunks.enumerated() {
            let selection = selections.indices.contains(index) ? selections[index] : nil
            let model = selection ?? ownSelection(for: hunk)

            for column in [old, new] {
                let pane = column.panes[index]

                pane.gutter.configure(
                    hunk: hunk,
                    side: column.side,
                    enabled: enabled && model.isActive,
                    readOnly: readOnly,
                    selection: model
                )

                pane.updateLineSelection()
            }
        }
    }

    /// 两栏各按自己的宽度折行，量出各段在两栏的高度，重建对应关系。
    ///
    /// - Returns: 块高，即对应关系里虚拟坐标的总高。
    @discardableResult
    func measure(width: CGFloat) -> CGFloat {
        let left = Self.columnWidth(in: width)
        let right = max(1, width - left - Self.seam)

        // 排版变化前记下锚线处的内容，排完之后把它滚回锚线，不让内容跳动；准备折行会丢掉旧的排版，要先记
        let mark = pendingAnchor ?? anchorMark()
        let stale = [old.prepare(width: left), new.prepare(width: right)].contains(true)

        guard stale || measuredWidth != width else { return map.height }

        pendingAnchor = mark

        let fold = style.map(DiffFoldRowView.height(style:)) ?? 0
        var heights: [(old: Double, new: Double)] = []

        // 按显示顺序串起各段：每块的各段，相邻两块之间插一段两栏等高的折叠行
        for index in hunks.indices {
            if index > 0 {
                heights.append((old: fold, new: fold))
            }

            let segments = zip(old.segmentHeights(of: index), new.segmentHeights(of: index))
            heights += segments.map { (old: $0, new: $1) }
        }

        map = DiffScrollMap(heights: heights)
        measuredWidth = width

        return map.height
    }

    /// 两栏各占中缝一边，高度都是块高；栏内的内容按当前滚动位置平移。
    override func layout() {
        super.layout()

        measure(width: bounds.width)

        let left = Self.columnWidth(in: bounds.width)
        let fold = style.map(DiffFoldRowView.height(style:)) ?? 0

        old.frame = CGRect(x: 0, y: 0, width: left, height: bounds.height)
        new.frame = CGRect(
            x: left + Self.seam,
            y: 0,
            width: max(1, bounds.width - left - Self.seam),
            height: bounds.height
        )

        old.stack(foldHeight: fold)
        new.stack(foldHeight: fold)

        restoreAnchor()
        reanchor()
    }

    /// 整块铺主题背景，中缝与较短一栏下方的空白都是这个颜色。
    override func draw(_ dirtyRect: NSRect) {
        guard let style else { return }

        (style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor).setFill()
        dirtyRect.fill()
    }

    /// 没有外部模型的块用自己持有的模型，按块序号复用；块原文变了由行号栏重新绑定。
    private func ownSelection(for hunk: DiffHunk) -> DiffLineSelection {
        if let existing = ownSelections[hunk.id] {
            return existing
        }

        let created = DiffLineSelection()
        ownSelections[hunk.id] = created

        return created
    }
}
