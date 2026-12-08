import AppKit
import SpookyDomain

// MARK: - DiffDisplayLine + Measurement

extension DiffDisplayLine {
    /// 每列按块内最大行号量宽，留出符号、左右间距、额外留宽与边线。
    static func columnWidth(in rows: [Self], font: NSFont) -> CGFloat {
        let maximum = rows.flatMap(\.numbers).compactMap { Int($0) }.map(abs).max() ?? 0
        return columnWidth(of: "+\(maximum)", font: font)
    }

    /// 按一列里最宽的行号文字量宽，留出左右间距、额外留宽与边线；两栏的一栏只画本侧的行号，不带符号。
    static func columnWidth(of number: String, font: NSFont) -> CGFloat {
        ceil(27 + NSAttributedString(string: number, attributes: [.font: font]).size().width)
    }
}
