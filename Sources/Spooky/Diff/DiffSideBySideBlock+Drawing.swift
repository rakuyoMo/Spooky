import AppKit

extension DiffSideBySideBlock {
    /// 两栏之间的中缝，按块的坐标。
    var seamRect: CGRect {
        CGRect(
            x: old.frame.maxX,
            y: 0,
            width: max(0, new.frame.minX - old.frame.maxX),
            height: bounds.height
        )
    }

    /// 在路径上接一段两端水平的三次曲线，控制点在两端横向距离的 30% 与 70%；从右往左接时同一条曲线反着走。
    private static func curve(_ path: NSBezierPath, from start: CGPoint, to end: CGPoint) {
        let width = end.x - start.x

        path.curve(
            to: end,
            controlPoint1: CGPoint(x: start.x + width * 0.3, y: start.y),
            controlPoint2: CGPoint(x: start.x + width * 0.7, y: end.y)
        )
    }

    /// 整块铺主题背景，中缝与较短一栏下方的空白都是这个颜色；中缝里再画连起两栏改动组的色带与连起两侧折叠行的线。
    override func draw(_ dirtyRect: NSRect) {
        guard let style else { return }

        let background = style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor
        background.setFill()
        dirtyRect.fill()

        let seam = seamRect
        let clip = seam.intersection(dirtyRect)

        guard !clip.isEmpty else { return }

        // 两栏的正文、行号栏与折叠行在块的背景上各自再铺一层主题背景；中缝也再铺一层，背景半透明时与两栏同色
        clip.fill()

        drawRibbons(in: seam, clip: clip, style: style)
        drawFoldLinks(in: seam, clip: clip, style: style)
    }

    /// 每个改动组一条色带，从左栏这一组的上下沿连到右栏这一组的上下沿；估高中的块还没有行的位置，跳过。
    private func drawRibbons(in seam: CGRect, clip: CGRect, style: TextStyle) {
        for index in old.panes.indices where !pending.contains(index) {
            let left = old.panes[index]
            let right = new.panes[index]

            let leftOffset = offset(of: left, in: old)
            let rightOffset = offset(of: right, in: new)

            // 两栏里这一块都不与重画区域相交时跳过
            guard
                min(leftOffset, rightOffset) < clip.maxY,
                max(leftOffset + left.frame.height, rightOffset + right.frame.height) > clip.minY
            else { continue }

            for (leftSpan, rightSpan) in zip(left.segmentSpans(), right.segmentSpans()) {
                guard let color = style.changeColor(leftSpan.segment.kind) else { continue }

                let start = left.drawnEdges(of: leftSpan)
                let end = right.drawnEdges(of: rightSpan)

                fillRibbon(
                    from: (start.top + leftOffset, start.bottom + leftOffset),
                    to: (end.top + rightOffset, end.bottom + rightOffset),
                    color: color,
                    seam: seam,
                    clip: clip
                )
            }
        }
    }

    /// 画一条色带：上下沿都是 S 形三次曲线，填组的颜色、没有边线；沿带的中线再描一道 1 px 的同色线，带再陡也不断开。
    ///
    /// 填充与中线先合成一层，再按颜色的透明度叠到背景上：半透明的颜色不在两者重叠处加深，与正文的底色看起来一样。
    private func fillRibbon(
        from start: (top: CGFloat, bottom: CGFloat),
        to end: (top: CGFloat, bottom: CGFloat),
        color: NSColor,
        seam: CGRect,
        clip: CGRect
    ) {
        let top = min(start.top, end.top)
        let bottom = max(start.bottom, end.bottom)

        // 合成层只开在色带所在的一小块里
        let area = clip.intersection(CGRect(x: seam.minX, y: top - 1, width: seam.width, height: bottom - top + 2))

        guard !area.isEmpty, let context = NSGraphicsContext.current?.cgContext else { return }

        let band = NSBezierPath()
        band.move(to: CGPoint(x: seam.minX, y: start.top))
        Self.curve(band, from: CGPoint(x: seam.minX, y: start.top), to: CGPoint(x: seam.maxX, y: end.top))
        band.line(to: CGPoint(x: seam.maxX, y: end.bottom))
        Self.curve(band, from: CGPoint(x: seam.maxX, y: end.bottom), to: CGPoint(x: seam.minX, y: start.bottom))
        band.close()

        let middle = NSBezierPath()
        let from = CGPoint(x: seam.minX, y: (start.top + start.bottom) / 2)
        middle.move(to: from)
        Self.curve(middle, from: from, to: CGPoint(x: seam.maxX, y: (end.top + end.bottom) / 2))
        middle.lineWidth = 1 / (window?.backingScaleFactor ?? 2)

        NSGraphicsContext.saveGraphicsState()
        NSBezierPath.clip(area)

        context.setAlpha(color.alphaComponent)
        context.beginTransparencyLayer(auxiliaryInfo: nil)

        color.withAlphaComponent(1).set()
        band.fill()
        middle.stroke()

        context.endTransparencyLayer()
        NSGraphicsContext.restoreGraphicsState()
    }

    /// 两侧折叠行的波浪线都在中缝两端落在行的竖直中线上，中缝里用同色、同粗细的线连起来。
    ///
    /// 两端高低相差不到中缝宽的 0.2 倍时，连线接着两侧的波浪线画成波形，否则画成 S 形曲线。
    private func drawFoldLinks(in seam: CGRect, clip: CGRect, style: TextStyle) {
        DiffGutterView.borderColor(style: style).setStroke()

        // 波形上下起伏，加粗时线更宽，判断是否与重画区域相交时留出余量
        let margin = DiffFoldRowView.amplitude + 2

        for (left, right) in zip(old.folds, new.folds) where !left.isHidden {
            let start = CGPoint(x: seam.minX, y: offset(of: left, in: old) + left.frame.height / 2)
            let end = CGPoint(x: seam.maxX, y: offset(of: right, in: new) + right.frame.height / 2)

            guard min(start.y, end.y) - margin < clip.maxY, max(start.y, end.y) + margin > clip.minY else { continue }

            let path = NSBezierPath()
            path.move(to: start)

            // 左栏的波浪线到中缝时在中线上、往下沿走，中缝里走一个半周期，到右栏时在中线上、往上沿走
            if abs(end.y - start.y) / seam.width < 0.2 {
                DiffFoldRowView.wave(path, from: start, to: end, phase: 1)
            } else {
                Self.curve(path, from: start, to: end)
            }

            path.lineWidth = left.lineWidth
            path.stroke()
        }
    }

    /// 栏里的一项换到块的坐标要加的偏移：栏的位置，减去栏内容按锚线的平移，再加这一项在栏里的位置。
    private func offset(of item: NSView, in column: DiffSideBySideColumn) -> CGFloat {
        column.frame.minY - column.bounds.minY + item.frame.minY
    }
}
