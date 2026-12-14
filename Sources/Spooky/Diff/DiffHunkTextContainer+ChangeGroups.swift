import AppKit
import SpookyDomain

// MARK: - DiffHunkTextContainer

extension DiffHunkTextContainer {
    /// 两栏里一段在本栏所占的位置，正文、行号栏与中缝的色带都按它画。
    struct SegmentSpan {
        /// 所在的段。
        let segment: DiffHunkSegment

        /// 本栏里这一段的显示行，是 `content.rows` 的下标；这一侧没有行时为空。
        let rows: Range<Int>

        /// 上沿，相对块容器。
        let top: CGFloat

        /// 下沿；这一侧没有行时与上沿相同，都在行界上。
        let bottom: CGFloat
    }

    /// 两栏里本栏各段的位置，按 `DiffTextContent.segments` 的顺序；单栏时为空。
    func segmentSpans() -> [SegmentSpan] {
        guard let content, let side else { return [] }

        let rows = textLayout?.rows ?? []
        var next = 0

        return content.segments.map { segment in
            let count = (side == .old ? segment.old : segment.new).count

            defer { next += count }

            // 上沿是首行的顶边；这一侧没有行时是下一行的顶边，段在块尾时是末行的底边
            let top = rows.indices.contains(next) ? rows[next].rect.minY : (rows.last?.rect.maxY ?? 0)

            // 各行的矩形首尾相接，下沿是末行的底边
            let last = next + count - 1
            let bottom = count > 0 && rows.indices.contains(last) ? rows[last].rect.maxY : top

            return SegmentSpan(segment: segment, rows: next ..< next + count, top: top, bottom: bottom)
        }
    }

    /// 一个改动组在本栏画出来的上下沿：有行时是行的上下沿；没有行时是行界上下各 1 pt 的细线。
    ///
    /// 行界在块的最顶或最底时，整条细线移进块内。
    func drawnEdges(of span: SegmentSpan) -> (top: CGFloat, bottom: CGFloat) {
        guard span.rows.isEmpty else { return (span.top, span.bottom) }

        // 块高到最后一行的底边为止
        let height = textLayout?.rows.last?.rect.maxY ?? 0
        let top = max(0, min(span.top - 1, height - 2))

        return (top, top + 2)
    }

    /// 两栏里本栏各改动组画出来的上下沿，从上往下排列；行号栏的边线让开这些区域。
    func changeGroupEdges() -> [(top: CGFloat, bottom: CGFloat)] {
        segmentSpans()
            .filter { $0.segment.kind != .unchanged }
            .map(drawnEdges(of:))
    }

    /// 在本栏的正文或行号栏里铺与 rect 相交的改动组，横贯 0 到 `width`；改动行没有上下边线。
    ///
    /// - Parameters:
    ///   - rect: 要重画的区域，按正文与行号栏共用的纵坐标。
    ///   - width: 正文或行号栏的宽度。
    ///   - forText: 铺在正文里：与单栏一样按有效着色选项把选中的行铺得更浓，有词级片段的组淡化底色、片段另铺整色；
    ///     行号栏一律铺整色，选中由行号格显示。
    func fillChangeGroups(in rect: CGRect, width: CGFloat, forText: Bool) {
        guard let style, let content, let rows = textLayout?.rows else { return }

        for (number, span) in segmentSpans().enumerated() {
            let edges = drawnEdges(of: span)

            guard
                edges.bottom > rect.minY,
                edges.top < rect.maxY,
                let color = style.changeColor(span.segment.kind)
            else { continue }

            // 这一侧没有行：在行界上画细线
            guard !span.rows.isEmpty else {
                color.setFill()
                CGRect(x: 0, y: edges.top, width: width, height: edges.bottom - edges.top).fill()
                continue
            }

            // 正文里有词级片段的组淡化底色，片段另铺整色
            let refined = forText && content.wordSegments.contains(number)

            for index in span.rows where rows.indices.contains(index) {
                let frame = rows[index].rect
                let area = CGRect(x: 0, y: frame.minY, width: width, height: frame.height)

                guard area.maxY > rect.minY, area.minY < rect.maxY else { continue }

                // 选中的行与单栏的增删行一样加浓
                let selected = forText
                    && colorsSyntax
                    && gutter.selected.contains(content.rows[index].line.lineID)

                guard refined else {
                    rowColor(color, selected: selected).setFill()
                    area.fill()
                    continue
                }

                fillWords(of: content.rows[index], in: area, color: color, selected: selected)
            }
        }
    }

    /// 在正文里铺有词级片段的组的一行：片段铺各自种类的整色，其余部分铺这一组的淡化色。
    ///
    /// 淡化色与片段的颜色不叠在一起，半透明的组色铺出的片段与行号栏的整色相同。
    ///
    /// - Parameters:
    ///   - row: 本栏的一个显示行。
    ///   - area: 这一行横贯正文的区域。
    ///   - color: 这一组的颜色。
    ///   - selected: 这一行是否选中。
    private func fillWords(of row: DiffTextContent.Row, in area: CGRect, color: NSColor, selected: Bool) {
        guard let style, let context = NSGraphicsContext.current?.cgContext else { return }

        let words = fragmentRects(of: row)

        // 片段之外的部分：区域与各片段按奇偶规则裁出
        let outside = CGMutablePath()
        outside.addRect(area)
        outside.addRects(words.map(\.rect))

        // 淡化色是 40% 组色叠 60% 背景，即组色的不透明度缩到四成叠在背景上；半透明的组色同样按叠到背景上之后的颜色算。
        // 选中的行在淡化色上再按单栏的规则加浓：组色不透明时整色加浓后不变，淡化色加浓后仍看得出选中
        let faded = rowColor(color.withAlphaComponent(color.alphaComponent * 0.4), selected: selected)

        context.saveGState()
        context.addPath(outside)
        context.clip(using: .evenOdd)
        faded.setFill()
        area.fill()
        context.restoreGState()

        for word in words {
            // 片段按自己的种类取整色：删除取删除色，新增取新增色，修改取修改色
            let kind: DiffHunkSegment.Kind =
                switch word.kind {
                case .deletion: .deletion
                case .addition: .addition
                case .modification: .modification
                }

            guard let full = style.changeColor(kind) else { continue }

            rowColor(full, selected: selected).setFill()
            word.rect.intersection(area).fill()
        }
    }

    /// 一行里各词级片段在正文里的区域：跨软折行的片段每段折行各一块，高度取所在视觉行的整行，边缘对齐像素。
    func fragmentRects(of row: DiffTextContent.Row) -> [(kind: DiffWordFragment.Kind, rect: CGRect)] {
        guard let manager = document.layoutManager, let container = document.textContainer else { return [] }

        var result: [(kind: DiffWordFragment.Kind, rect: CGRect)] = []
        let unselected = NSRange(location: NSNotFound, length: 0)
        let origin = document.textContainerOrigin

        for fragment in row.fragments {
            let glyphs = manager.glyphRange(forCharacterRange: fragment.range, actualCharacterRange: nil)

            manager.enumerateLineFragments(forGlyphRange: glyphs) { line, _, _, lineGlyphs, _ in
                let piece = NSIntersectionRange(glyphs, lineGlyphs)

                guard piece.length > 0 else { return }

                // TextKit 返回文本容器坐标，背景在正文视图里绘制，先换算再对齐像素。
                // 一个视觉行里片段的字形只围出一块，左右取字形的位置，上下取整行
                manager.enumerateEnclosingRects(
                    forGlyphRange: piece,
                    withinSelectedGlyphRange: unselected,
                    in: container
                ) { enclosing, _ in
                    let rect = CGRect(
                        x: enclosing.minX + origin.x,
                        y: line.minY + origin.y,
                        width: enclosing.width,
                        height: line.height
                    )
                    let aligned = self.document.backingAlignedRect(rect, options: .alignAllEdgesNearest)

                    result.append((fragment.kind, aligned))
                }
            }
        }

        return result
    }

    /// 选中的行把颜色加浓，与单栏的增删行相同。
    private func rowColor(_ color: NSColor, selected: Bool) -> NSColor {
        selected ? color.withAlphaComponent(min(1, color.alphaComponent + 0.25)) : color
    }
}

// MARK: - TextStyle

extension TextStyle {
    /// 两栏里改动组的颜色：纯删除取删除色，纯新增取新增色，两侧都有行取修改色；未改动的段没有颜色。
    ///
    /// 主题缺少修改色时取命名色，按绘制时的外观取值。
    func changeColor(_ kind: DiffHunkSegment.Kind) -> NSColor? {
        switch kind {
        case .unchanged:
            return nil

        case .deletion:
            return theme.colors["deleted"]?.calibratedNSColor

        case .addition:
            return theme.colors["added"]?.calibratedNSColor

        case .modification:
            if let color = theme.colors["modified"] {
                return color.calibratedNSColor
            }

            return TextTheme.namedColorFallbacks["modified"]
                .map(AppPalette.nsColor)?
                .usingColorSpace(.genericRGB)
        }
    }
}
