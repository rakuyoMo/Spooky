import Foundation
import SpookyCoreBindings

// MARK: - PaletteColor

/// 保存 RGB 数值与不透明度；命名色与主题文件共用写法，由各平台渲染层选择解释的色彩空间。
public struct PaletteColor: Codable, Sendable, Equatable, Hashable {
    /// `#` 开头的六位 RGB 值。
    public let hex: String

    /// 不透明度（0–1）。
    public let alpha: Double

    /// 解析出的 RGB 三个归一化分量（0–1）。
    public var rgbComponents: (red: Double, green: Double, blue: Double) {
        let rgb = UInt32(hex.dropFirst(), radix: 16) ?? 0
        return (
            red: Double((rgb >> 16) & 255) / 255,
            green: Double((rgb >> 8) & 255) / 255,
            blue: Double(rgb & 255) / 255
        )
    }

    /// 值是否可以解释成颜色：六位十六进制，不透明度在 0–1 之间。
    public var isValid: Bool {
        hex.wholeMatch(of: /#[0-9A-Fa-f]{6}/) != nil && (0 ... 1).contains(alpha)
    }

    /// 红、绿、蓝三个分量都低于 0.5 时算深色，不看不透明度。
    public var isDark: Bool {
        ffiPaletteColorIsDark(color: FfiPaletteColor(hex: hex, alpha: alpha))
    }

    /// 创建纯色值模型。
    ///
    /// - Parameters:
    ///   - hex: `#RRGGBB` 格式的十六进制色值。
    ///   - alpha: 不透明度，取值范围 0–1。
    public init(hex: String, alpha: Double) {
        self.hex = hex
        self.alpha = alpha
    }

    /// 由这个颜色推出的颜色：红、绿、蓝分量各加上同一个值，夹在 0–1 之间，不透明度不变。
    ///
    /// - Parameter amount: 偏移量（正值变亮、负值变暗）。
    public func offset(by amount: Double) -> Self {
        let shifted = ffiPaletteColorOffset(
            color: FfiPaletteColor(hex: hex, alpha: alpha),
            amount: amount
        )

        return Self(hex: shifted.hex, alpha: shifted.alpha)
    }
}
