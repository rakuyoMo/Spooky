import AppKit
import SpookyDomain

extension DiffSideBySideBlock {
    /// 外层滚动区里的视口：已经滚进块里的距离（视口顶减块顶），以及视口的高度；不在滚动区里时为 nil。
    var viewport: (scrolled: CGFloat, height: CGFloat)? {
        guard let clip = enclosingScrollView?.contentView else { return nil }

        let frame = clip.convert(bounds, from: self)
        let visible = clip.bounds
        let insets = clip.contentInsets

        // 视口顶与块顶都按自上而下的方向量，与裁切视图是否翻转无关
        let scrolled = clip.isFlipped
            ? visible.minY + insets.top - frame.minY
            : frame.maxY - (visible.maxY - insets.top)

        return (scrolled: scrolled, height: visible.height - insets.top - insets.bottom)
    }

    /// 换到新窗口时改为监听新的外层滚动区：滚动位置一变，或块在文档里的位置一变，两栏重新对齐锚线。
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()

        NotificationCenter.default.removeObserver(self)

        guard let clip = enclosingScrollView?.contentView else { return }

        clip.postsBoundsChangedNotifications = true

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(outerScrolled),
            name: NSView.boundsDidChangeNotification,
            object: clip
        )

        // 块在文档里的位置由块自己到文档视图的各层 frame 决定：块之前的内容懒加载出来、变高变矮，
        // 或外层把块挪了位置，都是其中某一层的 frame 变了；文档高度不变时也要当场重新对齐
        var view: NSView? = self

        while let current = view, current !== clip {
            NotificationCenter.default.addObserver(
                self,
                selector: #selector(outerScrolled),
                name: NSView.frameDidChangeNotification,
                object: current
            )

            view = current.superview
        }

        reanchor()
    }

    /// 按外层滚动位置把两栏内容各自下移，让两栏对应的位置落在锚线上。
    func reanchor() {
        let offsets = viewport.map {
            map.anchor(scrolled: Double($0.scrolled), viewport: Double($0.height))
        }

        shift(old, by: offsets?.old ?? 0)
        shift(new, by: offsets?.new ?? 0)
    }

    /// 锚线处的内容，记在锚线上正随滚动移动的一栏里；块不比视口高、或锚线不在块里时为 nil。
    func anchorMark() -> DiffSideBySideColumn.Mark? {
        guard let viewport, map.height > Double(viewport.height) else { return nil }

        let anchor = map.anchor(scrolled: Double(viewport.scrolled), viewport: Double(viewport.height))

        guard anchor.virtual > 0, anchor.virtual < map.height else { return nil }

        // 另一栏可能停在改动组末尾等着，它的位置换回虚拟坐标不在锚线上
        let positions = map.positions(at: anchor.virtual)
        let moving = abs(map.virtual(at: positions.new, in: .new) - anchor.virtual) < 0.5
        let column = moving ? new : old

        return column.mark(
            at: CGFloat(moving ? positions.new : positions.old),
            line: CGFloat(anchor.virtual) - viewport.scrolled
        )
    }

    /// 重新排版之后，把排版前锚线处的内容滚回锚线：锚线离视口顶的距离不变。
    func restoreAnchor() {
        guard let mark = pendingAnchor else { return }

        pendingAnchor = nil

        guard
            let viewport,
            let position = (mark.side == .old ? old : new).position(of: mark)
        else { return }

        let virtual = CGFloat(map.virtual(at: Double(position), in: mark.side))

        scrollOuter(by: virtual - mark.line - viewport.scrolled)
    }

    /// 把一栏里的一段区域滚进视口：已经在视口里时不动，否则滚到它落在锚线上。
    ///
    /// - Parameters:
    ///   - rect: 区域，按所在视图的坐标。
    ///   - view: 区域所在的行号栏或文字区，属于本块的某一栏。
    func scrollToVisible(_ rect: CGRect, in view: NSView) {
        guard
            let viewport,
            let column: DiffSideBySideColumn = [old, new].first(where: { view.isDescendant(of: $0) })
        else { return }

        // 区域在栏内的位置，以及它现在离视口顶的距离
        let position = column.convert(rect, from: view).minY
        let top = position - column.bounds.minY - viewport.scrolled

        guard top < 0 || top + rect.height > viewport.height else { return }

        // 按对应关系换成虚拟坐标，滚到锚线平时所在的视口三分之一处
        let virtual = CGFloat(map.virtual(at: Double(position), in: column.side))

        scrollOuter(by: virtual - viewport.height / 3 - viewport.scrolled)
    }

    /// 外层滚动位置或块在文档里的位置变了，两栏重新对齐锚线。
    ///
    /// 滚进视口的块还在估高时当场排好，排版时再把排之前锚线处的内容滚回锚线。
    @objc
    private func outerScrolled(_: Notification) {
        if !pending.isEmpty {
            let mark = pendingAnchor ?? anchorMark()

            if layOutVisible() {
                pendingAnchor = mark
                needsLayout = true
            }
        }

        reanchor()
    }

    /// 把一栏的内容下移给定的距离，按屏幕像素取整；中缝的色带与行号栏的手形光标区随之更新。
    private func shift(_ column: DiffSideBySideColumn, by offset: Double) {
        let scale = window?.backingScaleFactor ?? 2
        let origin = CGPoint(x: 0, y: -(CGFloat(offset) * scale).rounded() / scale)

        guard column.bounds.origin != origin else { return }

        column.setBoundsOrigin(origin)

        // 色带连着两栏的改动组，一栏平移时中缝跟着重画
        setNeedsDisplay(seamRect)

        for pane in column.panes {
            window?.invalidateCursorRects(for: pane.gutter)
        }
    }

    /// 让外层滚动区往下滚动给定的距离，不超出文档的范围。
    private func scrollOuter(by distance: CGFloat) {
        guard abs(distance) >= 0.5, let clip = enclosingScrollView?.contentView else { return }

        var target = clip.bounds
        target.origin.y += clip.isFlipped ? distance : -distance

        clip.scroll(to: clip.constrainBoundsRect(target).origin)
        enclosingScrollView?.reflectScrolledClipView(clip)
    }
}
