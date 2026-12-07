import AppKit

extension DiffGutterView {
    /// CIE Lab 色彩空间，白点与 sRGB 相同（D65）。
    private static let labColorSpace = CGColorSpace(
        labWhitePoint: [0.950_47, 1, 1.088_83],
        blackPoint: nil,
        range: [-128, 128, -128, 128]
    )
    .flatMap(NSColorSpace.init(cgColorSpace:))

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

    /// 两栏视图里空白格的底色：背景显示出来的颜色，CIE 亮度 L* 加减 5，背景是深色时加、浅色时减，色相与透明度不变。
    ///
    /// 背景按 calibrated RGB 显示，同样的分量比按 sRGB 构色亮：从显示出来的颜色、按感知亮度取差值，
    /// 空白格与背景的差别在各主题里才一样大。
    static func blankColor(style: TextStyle) -> NSColor {
        guard
            let background = style.theme.colors["background"],
            let space = labColorSpace,
            let shown = background.calibratedNSColor.usingColorSpace(space)
        else { return .windowBackgroundColor }

        // Lab 的分量依次是 L*、a*、b* 与不透明度
        var components = [CGFloat](repeating: 0, count: shown.numberOfComponents)
        shown.getComponents(&components)
        components[0] += background.isDark ? 5 : -5

        return NSColor(colorSpace: space, components: components, count: components.count)
    }

    /// 绘制可见行号与选区，每列右边线覆盖块的全部高度。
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

        let color = NSColor(style.lineNumberColor)
        let font = style.theme.font
        let baseAttributes = DiffTextContent.attributes(style: style)

        for item in layout.rows(intersecting: dirtyRect) {
            guard let line = content.rows[item.index].line else {
                // 空白格没有行号，底色与正文里的空白格相连
                Self.blankColor(style: style).setFill()
                CGRect(
                    x: 0,
                    y: item.rect.minY,
                    width: bounds.width - 1,
                    height: item.rect.height
                ).fill()
                continue
            }

            let isSelected = selected.contains(line.lineID)

            for (column, number) in line.numbers.enumerated() {
                let x = CGFloat(column) * width

                let cell = CGRect(
                    x: x,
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
                    x: x + 8,
                    y: item.baseline - baseline,
                    width: width - 17,
                    height: item.rect.height
                ))
            }
        }

        Self.borderColor(style: style).setFill()

        for column in 1 ... count {
            CGRect(
                x: CGFloat(column) * width - 1,
                y: dirtyRect.minY,
                width: 1,
                height: dirtyRect.height
            ).fill()
        }

        if window?.firstResponder === self, let focusedID {
            NSColor.keyboardFocusIndicatorColor.setStroke()
            NSBezierPath(rect: frame(for: focusedID).insetBy(dx: 1, dy: 1)).stroke()
        }
    }

}
