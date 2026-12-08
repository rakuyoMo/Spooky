import AppKit
import SpookyMacAdapters

// MARK: - DiffGutterView

extension DiffGutterView {
    /// 两栏里一个改动组的图标：左栏丢弃，右栏暂存或取消暂存。
    struct ActionIcon {
        /// 所在的组，是 `DiffTextContent.segments` 的下标。
        let group: Int

        /// 图标所在的显示行。
        let row: DiffTextLayout.Row

        /// 图标在行号栏里的区域，供点按、光标与悬停提示共用。
        let rect: CGRect
    }

    /// 所在的两栏的块显示的是已暂存的改动。
    private var showsStaged: Bool {
        owner?.sideBySideBlock?.staged ?? false
    }

    /// 行号栏为改动组图标留出的一列：图标的字宽，两边各留 4 pt。
    static func actionWidth(font: NSFont) -> CGFloat {
        ceil(NSAttributedString(string: "»", attributes: [.font: font]).size().width) + 8
    }

    /// 本栏各改动组的图标；单栏、只读的块与已暂存时的左栏没有。
    func actionIcons() -> [ActionIcon] {
        guard
            !readOnly,
            let owner,
            let side = owner.side,
            owner.actionWidth > 0,
            let rows = owner.textLayout?.rows,
            side == .new || !showsStaged
        else {
            return []
        }

        // 图标的一列在行号外侧、挨着边线：左栏在边线右边，右栏在边线左边
        let x = side == .old ? 1 : bounds.width - 1 - owner.actionWidth

        return owner.segmentSpans().enumerated().compactMap { group, span in
            guard span.segment.kind != .unchanged else { return nil }

            // 这一侧有行时放在首行；没有行时放在细线下面那一行，下面没有行时放在上面那一行
            let index = span.rows.isEmpty && span.rows.lowerBound >= rows.count
                ? span.rows.lowerBound - 1
                : span.rows.lowerBound

            guard rows.indices.contains(index) else { return nil }

            let row = rows[index]

            return ActionIcon(
                group: group,
                row: row,
                rect: CGRect(x: x, y: row.rect.minY, width: owner.actionWidth, height: row.rect.height)
            )
        }
    }

    /// 点中的改动组图标。
    func actionIcon(at point: CGPoint) -> ActionIcon? {
        actionIcons().first { $0.rect.contains(point) }
    }

    /// 一个改动组里两侧的增删行，按补丁行标识；上下文行与无换行提示不算。
    func lineIDs(ofGroup group: Int) -> Set<Int> {
        guard let segments = owner?.content?.segments, segments.indices.contains(group) else { return [] }

        let segment = segments[group]

        // 一组里旧版一侧紧接着新版一侧，两侧的显示行连成一段；行选择模型按同样的显示行位置记着可选的补丁行
        let positions = segment.old.lowerBound ..< segment.new.upperBound

        return Set(positions.compactMap { position in
            selection.rows.indices.contains(position) ? selection.rows[position] : nil
        })
    }

    /// 图标的悬停提示与辅助功能标签：组里有选中的行时按选中的行数取行的文案，否则取整组的文案。
    func actionTitle(group: Int) -> String {
        let count = selected.intersection(lineIDs(ofGroup: group)).count
        let action = side == .old ? "discard" : (showsStaged ? "unstage" : "stage")
        let suffix = count == 0 ? "Group" : (count == 1 ? "Line" : "Lines")

        return AppLocalization.text("working." + action + suffix)
    }

    /// 写入一个改动组：组里有选中的行时只写这些行，否则写整组；左栏的图标丢弃，右栏的暂存或取消暂存。
    ///
    /// 确认、命令与写入后清掉这一块的行选择都由会话处理。
    @discardableResult
    func performAction(group: Int) -> Bool {
        guard
            enabled,
            let hunk,
            let apply = owner?.sideBySideBlock?.apply,
            actionIcons().contains(where: { $0.group == group })
        else {
            return false
        }

        let lines = lineIDs(ofGroup: group)
        let chosen = selected.intersection(lines)

        apply(hunk.id, chosen.isEmpty ? lines : chosen, side == .old)
        return true
    }

    /// 画出与 rect 相交的改动组图标：字体与颜色同行号，与所在行的行号同一条基线。
    ///
    /// 不能写入时图标与单栏块头里停用的按钮一样，取停用控件的文字色。
    func drawActions(in rect: CGRect, style: TextStyle) {
        guard let owner else { return }

        let icons = actionIcons().filter { $0.rect.intersects(rect) }

        guard !icons.isEmpty else { return }

        let font = style.theme.font
        var attributes = DiffTextContent.attributes(style: style)
        attributes[.foregroundColor] = enabled ? NSColor(style.lineNumberColor) : .disabledControlTextColor

        let paragraph = NSMutableParagraphStyle()
        paragraph.setParagraphStyle(attributes[.paragraphStyle] as? NSParagraphStyle ?? .default)
        paragraph.alignment = .center
        attributes[.paragraphStyle] = paragraph

        // 与行号的文字一样，从首行的基线减去字体的基线位置得到文字框的上沿
        let manager = owner.document.layoutManager
        let baseline = (manager?.defaultBaselineOffset(for: font) ?? 0)
            + max(0, paragraph.minimumLineHeight - (manager?.defaultLineHeight(for: font) ?? 0))

        let glyph = side == .old ? "»" : (showsStaged ? "−" : "+")
        let text = NSAttributedString(string: glyph, attributes: attributes)

        for icon in icons {
            text.draw(in: CGRect(
                x: icon.rect.minX,
                y: icon.row.baseline - baseline,
                width: icon.rect.width,
                height: icon.row.rect.height
            ))
        }
    }
}

// MARK: - DiffGutterView + NSViewToolTipOwner

extension DiffGutterView: NSViewToolTipOwner {
    /// 悬停提示随行选择变化，指针停到图标上时才取文案。
    func view(
        _: NSView,
        stringForToolTip _: NSView.ToolTipTag,
        point: NSPoint,
        userData _: UnsafeMutableRawPointer?
    ) -> String {
        actionIcon(at: point).map { actionTitle(group: $0.group) } ?? ""
    }
}
