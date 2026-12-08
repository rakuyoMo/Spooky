import AppKit

extension DiffGutterView {
    /// 原始 sRGB 分量直接加减 0.1，不经八位颜色的取整，透明度保持不变。
    static func borderColor(style: TextStyle) -> NSColor {
        guard let background = style.theme.colors["background"] else { return .separatorColor }

        let color = background.nsColor
        let amount = background.isDark ? 0.1 : -0.1
        return NSColor(
            srgbRed: max(0, color.redComponent + amount),
            green: max(0, color.greenComponent + amount),
            blue: max(0, color.blueComponent + amount),
            alpha: color.alphaComponent
        )
    }

    /// 绘制可见行号与选区，每列靠正文的边线覆盖块的全部高度。
    ///
    /// 两栏视图的左栏镜像：行号栏在正文右边、贴着中缝，边线在行号栏左边；改动组的底色铺满行号栏。
    override func draw(_ dirtyRect: NSRect) {
        guard
            let owner,
            let content = owner.content,
            let layout = owner.textLayout,
            let style = owner.style
        else {
            return
        }

        (style.theme.colors["background"]?.calibratedNSColor ?? .textBackgroundColor).setFill()
        dirtyRect.fill()

        let width = content.columnWidth
        let count = content.columns

        // 镜像时边线在每列左边，行号格与文字随之右移 1 pt
        let mirrored = owner.side == .old
        let inset: CGFloat = mirrored ? 1 : 0

        // 每列靠正文的一边画边线；两栏里边线让开改动组，改动组的底色与正文、中缝的色带连成一片
        Self.borderColor(style: style).setFill()

        let gaps = owner.side == nil ? [] : owner.changeGroupEdges()

        for column in 1 ... count {
            let x = mirrored ? CGFloat(column - 1) * width : CGFloat(column) * width - 1
            var top = dirtyRect.minY

            for gap in gaps where gap.bottom > top && gap.top < dirtyRect.maxY {
                CGRect(x: x, y: top, width: 1, height: max(0, gap.top - top)).fill()
                top = gap.bottom
            }

            CGRect(x: x, y: top, width: 1, height: max(0, dirtyRect.maxY - top)).fill()
        }

        if owner.side != nil {
            owner.fillChangeGroups(in: dirtyRect, width: bounds.width, marksSelection: false)
        }

        let color = NSColor(style.lineNumberColor)
        let font = style.theme.font
        let baseAttributes = DiffTextContent.attributes(style: style)

        for item in layout.rows(intersecting: dirtyRect) {
            let line = content.rows[item.index].line
            let isSelected = selected.contains(line.lineID)

            for (column, number) in line.numbers.enumerated() {
                let x = CGFloat(column) * width

                let cell = CGRect(
                    x: x + inset,
                    y: item.rect.minY,
                    width: width - 1,
                    height: item.rect.height
                )

                let isHovered = hoveredIndex == item.index && !isSelected

                if isSelected {
                    NSColor.selectedContentBackgroundColor.setFill()
                    cell.fill()
                } else if isHovered {
                    NSColor.white.setFill()
                    cell.fill()
                    NSColor.selectedContentBackgroundColor.withAlphaComponent(0.6).setFill()
                    cell.fill()
                }

                var attributes = baseAttributes
                attributes[.foregroundColor] = isSelected
                    ? NSColor.alternateSelectedControlTextColor
                    : (isHovered ? .white : color)

                let paragraph = NSMutableParagraphStyle()
                paragraph.setParagraphStyle(baseAttributes[.paragraphStyle] as? NSParagraphStyle ?? .default)
                paragraph.alignment = .right
                attributes[.paragraphStyle] = paragraph

                let text = NSAttributedString(string: number, attributes: attributes)

                let manager = owner.document.layoutManager
                let baseline = (manager?.defaultBaselineOffset(for: font) ?? 0)
                    + max(0, paragraph.minimumLineHeight - (manager?.defaultLineHeight(for: font) ?? 0))

                text.draw(in: CGRect(
                    x: x + 8 + inset,
                    y: item.baseline - baseline,
                    width: width - 17,
                    height: item.rect.height
                ))
            }
        }

        if window?.firstResponder === self, let focusedID {
            NSColor.keyboardFocusIndicatorColor.setStroke()
            NSBezierPath(rect: frame(for: focusedID).insetBy(dx: 1, dy: 1)).stroke()
        }
    }

}
