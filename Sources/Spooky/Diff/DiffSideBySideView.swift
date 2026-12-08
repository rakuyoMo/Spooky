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

    /// 一批排版的用时上限：排到这么久就停下，让出主线程，剩下的在之后的运行循环里接着排。
    static let batchBudget = Duration.milliseconds(8)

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

    /// 两侧全文的语法片段，排各块时取用。
    private var syntax: DiffSyntax?

    /// 各块的行内高亮，键是块序号。
    private var highlights: [Int: [Int: [Range<Int>]]] = [:]

    /// 有效着色选项，排各块时取用。
    private var colorsSyntax = false

    /// 各块共用的行号列宽。
    private var lineNumberWidth: CGFloat?

    /// 还没有按当前内容与栏宽排版的块序号；这些块在两栏里按行数乘行高估高，看得见的先排，其余分批排。
    private(set) var pending = IndexSet()

    /// 估高或排版改变了各块的高度，对应关系与两栏的叠放要重建。
    private var mapIsStale = false

    /// 已经安排了下一批排版，还没有运行。
    private var batchScheduled = false

    /// 没有外部行选择模型的块由这里持有模型，键是块序号。
    private var ownSelections: [Int: DiffLineSelection] = [:]

    /// 各块排版所按的宽度；宽度变了各块回到估高，按新的栏宽重排。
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
    ///
    /// 内容或样式换过的块先按行数乘行高估高，由量高与之后的批次排好。
    func show(
        hunks: [DiffHunk],
        style: TextStyle,
        syntax: DiffSyntax?,
        highlights: [Int: [Int: [Range<Int>]]],
        colorsSyntax: Bool
    ) {
        // 补丁里的块按行号排列，最大的行号在最后一块；各块共用它的列宽，上下对齐
        let width = hunks.last.map {
            DiffDisplayLine.columnWidth(in: DiffDisplayLine.rows(in: $0), font: style.theme.font)
        }

        // 样式、着色、语法片段或行号列宽变了，每块都要重排；否则只重排原文或行内高亮换过的块
        let restyled = self.style != style
            || self.syntax != syntax
            || self.colorsSyntax != colorsSyntax
            || lineNumberWidth != width

        let changed = hunks.indices.filter { index in
            let hunk = hunks[index]

            return restyled
                || !self.hunks.indices.contains(index)
                || self.hunks[index] != hunk
                || self.highlights[hunk.id] != highlights[hunk.id]
        }

        if self.style != style {
            needsDisplay = true
        }

        self.hunks = hunks
        self.style = style
        self.syntax = syntax
        self.highlights = highlights
        self.colorsSyntax = colorsSyntax
        lineNumberWidth = width

        old.resize(to: hunks.count)
        new.resize(to: hunks.count)
        pending = pending.filteredIndexSet { hunks.indices.contains($0) }

        // 两栏互相记下对方，一栏的行选择变化时另一栏一起重画
        for (left, right) in zip(old.panes, new.panes) {
            left.peer = right
            right.peer = left
        }

        // 相邻两块之间两栏各一行折叠行，行数相同，与正文共用行号列宽
        for index in hunks.indices.dropLast() {
            let count = DiffFoldRowView.unchangedLines(between: hunks[index], and: hunks[index + 1])

            for column in [old, new] {
                column.folds[index].show(count: count, style: style, gutterWidth: width ?? 0)
            }
        }

        linkKeyViews()
        estimate(changed)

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

    /// 按宽度量块高：宽度变了各块回到估高，再排好看得见的块、重建对应关系。
    ///
    /// - Returns: 块高，即对应关系里虚拟坐标的总高。
    @discardableResult
    func measure(width: CGFloat) -> CGFloat {
        // 排版变化前记下锚线处的内容，排完之后把它滚回锚线，不让内容跳动；回到估高会丢掉旧的排版，要先记
        let mark = pendingAnchor ?? anchorMark()

        // 宽度变了，已经排好的块回到估高，按新的栏宽重排；还在估高的块估高与宽度无关
        if measuredWidth != width {
            measuredWidth = width
            estimate(IndexSet(integersIn: hunks.indices).subtracting(pending))

            // 锚线处的块当场按新的栏宽排好：估高的块找不回记下的行，排好之后才能把它滚回锚线
            if let mark, mark.item.isMultiple(of: 2) {
                layOut(mark.item / 2)
            }
        }

        // SwiftUI 先量高、再把块放进窗口，这时还不知道哪些块看得见：只按估高量，看得见的块由排版排
        let rebuilt = window == nil ? restack() : layOutVisible()

        if rebuilt {
            pendingAnchor = mark
        }

        return map.height
    }

    /// 两栏各占中缝一边，高度都是块高；栏内的内容按当前滚动位置平移，还在估高的块安排分批排。
    override func layout() {
        super.layout()

        let left = Self.columnWidth(in: bounds.width)
        let fold = style.map(DiffFoldRowView.height(style:)) ?? 0

        old.frame = CGRect(x: 0, y: 0, width: left, height: bounds.height)
        new.frame = CGRect(
            x: left + Self.seam,
            y: 0,
            width: max(1, bounds.width - left - Self.seam),
            height: bounds.height
        )

        // 量高时块可能还没摆到文档里的位置，按现在的视口再排一次看得见的块；
        // 不在窗口里时量高只按估高，这时没有视口，整块都算看得见
        measure(width: bounds.width)
        layOutVisible()

        old.stack(foldHeight: fold)
        new.stack(foldHeight: fold)

        // 排好的块与估高不同时块高跟着变，交给外层重新量；外层按像素取整的块高不算变了
        if abs(map.height - Double(bounds.height)) >= 0.5 {
            invalidateIntrinsicContentSize()
        }

        restoreAnchor()
        reanchor()
        scheduleBatch()
    }

    /// 排好视口里还在估高的块，直到看得见的块都排好；对应关系与两栏的叠放随之重建。
    ///
    /// - Returns: 对应关系重建过时为 true。
    @discardableResult
    func layOutVisible() -> Bool {
        var rebuilt = restack()

        // 排好的块与估高不同时，后面的块跟着挪动，可能又有估高的块进入视口
        while case let due = pending.intersection(visibleHunks()), !due.isEmpty {
            for index in due {
                layOut(index)
            }

            rebuilt = restack()
        }

        return rebuilt
    }

    /// 整块铺主题背景，中缝与较短一栏下方的空白都是这个颜色。
    override func draw(_ dirtyRect: NSRect) {
        guard let style else { return }

        (style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor).setFill()
        dirtyRect.fill()
    }

    /// 还有估高的块时，安排在之后的运行循环里排下一批。
    private func scheduleBatch() {
        guard !pending.isEmpty, !batchScheduled else { return }

        batchScheduled = true

        DispatchQueue.main.async { [weak self] in
            self?.layOutBatch()
        }
    }

    /// 按顺序排一批估高的块，用时到 `batchBudget` 为止；排完重建对应关系，排版时把锚线处的内容滚回原处。
    private func layOutBatch() {
        batchScheduled = false

        // 块离开窗口后不再排，回到窗口排版时接着安排
        guard window != nil, measuredWidth != nil, !pending.isEmpty else { return }

        let mark = pendingAnchor ?? anchorMark()
        let deadline = ContinuousClock.now + Self.batchBudget

        // 每批至少排一块，用时到上限就停
        while let next = pending.first {
            layOut(next)

            guard ContinuousClock.now < deadline else { break }
        }

        layOutVisible()
        pendingAnchor = mark
        needsLayout = true

        scheduleBatch()
    }

    /// 这些块回到估高：两栏各段按本侧的显示行数乘正文一行的高度，排到时再按实际排版校正。
    private func estimate(_ indices: some Sequence<Int>) {
        guard let style else { return }

        let row = Double(DiffFoldRowView.height(style: style))

        for index in indices {
            let segments = DiffHunkSegment.segments(in: DiffDisplayLine.rows(in: hunks[index]))

            old.estimates[index] = segments.map { Double($0.old.count) * row }
            new.estimates[index] = segments.map { Double($0.new.count) * row }
            pending.insert(index)
        }

        mapIsStale = true
    }

    /// 按当前内容与栏宽排好一块的两栏，这块不再估高。
    private func layOut(_ index: Int) {
        guard let style, let width = measuredWidth else { return }

        let hunk = hunks[index]
        let left = Self.columnWidth(in: width)

        // 上下文行在两栏里是同一个显示行，两栏共用一份渲染结果，只渲染一次
        let rendered = DiffTextContent.RenderedRows()

        for (column, columnWidth) in [(old, left), (new, max(1, width - left - Self.seam))] {
            let pane = column.panes[index]

            pane.show(
                hunk: hunk,
                side: column.side,
                style: style,
                syntax: syntax,
                highlights: highlights[hunk.id] ?? [:],
                colorsSyntax: colorsSyntax,
                rendered: rendered,
                columnWidth: lineNumberWidth
            )

            pane.prepare(width: columnWidth)
            _ = pane.finishLayout()

            // 块高可能与估高相同、叠放时不再改它的大小，行号栏与正文要按新的排版重新摆放
            pane.needsLayout = true
            column.estimates[index] = nil
        }

        pending.remove(index)
        mapIsStale = true
    }

    /// 估高或排版改变了各块的高度时，重建两栏的对应关系，并重新叠放两栏。
    ///
    /// 对应关系按显示顺序串起各段：每块的各段，相邻两块之间插一段两栏等高的折叠行。
    ///
    /// - Returns: 重建过时为 true。
    private func restack() -> Bool {
        guard mapIsStale else { return false }

        let fold = style.map(DiffFoldRowView.height(style:)) ?? 0
        var heights: [(old: Double, new: Double)] = []

        for index in hunks.indices {
            if index > 0 {
                heights.append((old: Double(fold), new: Double(fold)))
            }

            let segments = zip(old.segmentHeights(of: index), new.segmentHeights(of: index))
            heights += segments.map { (old: $0, new: $1) }
        }

        map = DiffScrollMap(heights: heights)
        mapIsStale = false

        old.stack(foldHeight: fold)
        new.stack(foldHeight: fold)

        return true
    }

    /// 视口里看得见的块序号，两栏合在一起；不在滚动区里时是全部的块。
    private func visibleHunks() -> IndexSet {
        guard let viewport else { return IndexSet(integersIn: hunks.indices) }

        let anchor = map.anchor(scrolled: Double(viewport.scrolled), viewport: Double(viewport.height))
        var visible = IndexSet()

        for (column, offset) in [(old, anchor.old), (new, anchor.new)] {
            // 栏的内容整体下移了 offset，视口在栏内的范围要减去它
            let top = viewport.scrolled - CGFloat(offset)
            let bottom = top + viewport.height

            let indices = column.panes.indices.filter {
                column.panes[$0].frame.maxY > top && column.panes[$0].frame.minY < bottom
            }

            visible.formUnion(IndexSet(indices))
        }

        return visible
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
