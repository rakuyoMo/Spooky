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
    ///   - marksSelection: 正文与单栏一样，按有效着色选项把选中的行铺得更浓；行号栏的选中由行号格显示。
    func fillChangeGroups(in rect: CGRect, width: CGFloat, marksSelection: Bool) {
        guard let style, let content, let rows = textLayout?.rows else { return }

        for span in segmentSpans() {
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

            for index in span.rows where rows.indices.contains(index) {
                let area = rows[index].rect

                guard area.maxY > rect.minY, area.minY < rect.maxY else { continue }

                // 选中的行把这一组的颜色加浓，与单栏的增删行相同
                let selected = marksSelection
                    && colorsSyntax
                    && gutter.selected.contains(content.rows[index].line.lineID)

                let rowColor = selected
                    ? color.withAlphaComponent(min(1, color.alphaComponent + 0.25))
                    : color

                rowColor.setFill()
                CGRect(x: 0, y: area.minY, width: width, height: area.height).fill()
            }
        }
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
