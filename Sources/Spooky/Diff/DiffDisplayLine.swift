import AppKit
import SpookyDomain

// MARK: - DiffDisplayLine + Measurement

extension DiffDisplayLine {
    /// 每列按块内最大行号量宽，留出符号、左右间距、额外留宽与边线。
    static func columnWidth(in rows: [Self], font: NSFont) -> CGFloat {
        let maximum = rows.flatMap(\.numbers).compactMap { Int($0) }.map(abs).max() ?? 0
        return ceil(27 + NSAttributedString(string: "+\(maximum)", attributes: [.font: font]).size().width)
    }
}
