import AppKit

extension DiffHunkTextContainer {
    /// 一段显示行各自的自然高度：当前排出的高度减去已经垫上的段后间距。
    func naturalHeights(of rows: Range<Int>) -> [CGFloat] {
        guard let content, let manager = document.layoutManager else { return [] }

        return rows.map {
            let glyphs = manager.glyphRange(
                forCharacterRange: content.rows[$0].range,
                actualCharacterRange: nil
            )

            let first = manager.lineFragmentRect(forGlyphAt: glyphs.location, effectiveRange: nil)
            let last = manager.lineFragmentRect(forGlyphAt: NSMaxRange(glyphs) - 1, effectiveRange: nil)

            return first.union(last).height - padding[$0]
        }
    }

    /// 把一段显示行垫到给定的高度，只改写间距有变化的段落；有改写时本栏记下的布局作废。
    ///
    /// - Parameters:
    ///   - rows: 显示行的范围。
    ///   - natural: 这些行各自的自然高度。
    ///   - heights: 这些行要达到的高度，不低于自然高度。
    func pad(_ rows: Range<Int>, from natural: [CGFloat], to heights: [CGFloat]) {
        guard let content, let storage = document.textStorage else { return }

        storage.beginEditing()

        for (offset, index) in rows.enumerated() {
            let amount = max(0, heights[offset] - natural[offset])
            guard abs(amount - padding[index]) > 0.01 else { continue }

            // 间距写在段落样式里，段内最后一个视觉行的矩形随之加高
            let range = content.rows[index].range
            let current = storage.attribute(.paragraphStyle, at: range.location, effectiveRange: nil)

            let paragraph = NSMutableParagraphStyle()
            paragraph.setParagraphStyle(current as? NSParagraphStyle ?? .default)
            paragraph.paragraphSpacing = amount

            storage.addAttribute(.paragraphStyle, value: paragraph, range: range)
            padding[index] = amount

            // 间距变了，记下的各行矩形随之作废，排版时重新读取
            textLayout = nil
        }

        storage.endEditing()
    }
}
