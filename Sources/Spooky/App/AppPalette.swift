import AppKit
import SpookyDomain
import SwiftUI

// MARK: - PaletteColor + AppKit

extension PaletteColor {
    /// 按 sRGB 分量构造的命名色与推导色。
    var nsColor: NSColor {
        let (red, green, blue) = rgbComponents
        return NSColor(srgbRed: red, green: green, blue: blue, alpha: alpha)
    }

    /// SwiftUI 使用的 sRGB 色。
    var color: Color { Color(nsColor: nsColor) }

    /// 主题文件的分量直接按 calibrated RGB 构造，不从 sRGB 转换颜色。
    var calibratedNSColor: NSColor {
        let (red, green, blue) = rgbComponents
        return NSColor(calibratedRed: red, green: green, blue: blue, alpha: alpha)
    }

    /// SwiftUI 直接显示的主题色。
    var calibratedColor: Color { Color(nsColor: calibratedNSColor) }

    /// 取颜色的 sRGB 分量；无法转换的颜色（如图案）返回 nil。
    init?(nsColor: NSColor) {
        self.init(nsColor: nsColor, colorSpace: .sRGB)
    }

    /// 转到指定色彩空间，再把 RGB 分量与不透明度保存为主题文件的格式。
    init?(nsColor: NSColor, colorSpace: NSColorSpace) {
        guard let rgb = nsColor.usingColorSpace(colorSpace) else {
            return nil
        }

        // 分量先夹到 0–1，扩展色域的颜色超出范围时取目标色域内的边界值。
        let components = [rgb.redComponent, rgb.greenComponent, rgb.blueComponent]
            .map { Int((min(max(Double($0), 0), 1) * 255).rounded()) }

        // 颜色面板的不透明度以百分比调节，保留两位小数即可还原面板上的值。
        self.init(
            hex: String(format: "#%02X%02X%02X", components[0], components[1], components[2]),
            alpha: (min(max(Double(rgb.alphaComponent), 0), 1) * 100).rounded() / 100
        )
    }
}

// MARK: - AppPalette

/// 当前界面使用的命名色，外观改变时由 AppKit 自动切换。
enum AppPalette {
    /// 两种外观对应的颜色。
    struct Variants: Decodable, Sendable {
        /// 浅色外观。
        let light: PaletteColor

        /// 深色外观。
        let dark: PaletteColor
    }

    /// 资源只包含当前视图使用的颜色。
    static let colors: [String: Variants] = {
        guard
            let url = Bundle.module.url(forResource: "NamedColors", withExtension: "json"),
            let data = try? Data(contentsOf: url),
            let colors = try? JSONDecoder().decode([String: Variants].self, from: data)
        else { preconditionFailure("命名色资源无法读取") }
        return colors
    }()

    /// 通过命名颜色映射动态外观，未定义的名称属于资源错误。
    static func color(_ name: String) -> Color {
        Color(nsColor: nsColor(name))
    }

    /// AppKit 绘制使用的动态命名色，外观切换时自动取对应的值。
    static func nsColor(_ name: String) -> NSColor {
        guard let pair = colors[name] else { preconditionFailure("命名色缺失：\(name)") }
        return NSColor(name: NSColor.Name(name)) { appearance in
            appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
                ? pair.dark.nsColor
                : pair.light.nsColor
        }
    }
}
