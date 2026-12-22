import SwiftUI

// MARK: - WindowTheme

/// 窗口配色与系统深浅外观独立，每套配色都有浅色和深色两个版本。
enum WindowTheme: String, CaseIterable {
    /// 中性灰蓝。
    case graphite

    /// 低饱和灰绿。
    case sage

    /// 暖色沙棕。
    case sand

    /// 灰紫色。
    case dusk

    /// 带网格与节点光晕的青色。
    case neon = "console"

    /// 记录并广播窗口配色，未选择时使用石墨灰。
    @MainActor
    @Observable
    fileprivate final class Selection {
        /// 全部窗口共用的选择。
        static let shared = Selection()

        /// 保存的是主题标识，语言和外观变化时保持选择。
        var theme = WindowTheme(rawValue: UserDefaults.standard.string(forKey: WindowTheme.key) ?? "") ?? .graphite {
            didSet { UserDefaults.standard.set(theme.rawValue, forKey: WindowTheme.key) }
        }
    }

    /// 窗口配色偏好。
    static let key = "windowTheme"

    /// 各窗口共用当前配色，切换时只更新读取配色的视图。
    @MainActor
    static var current: Self {
        get { Selection.shared.theme }
        set { Selection.shared.theme = newValue }
    }

    /// 设置页缩略图的标题。
    var title: String {
        switch self {
        case .graphite: AppLocalization.text("appearance.palette.graphite")
        case .sage: AppLocalization.text("appearance.palette.sage")
        case .sand: AppLocalization.text("appearance.palette.sand")
        case .dusk: AppLocalization.text("appearance.palette.dusk")
        case .neon: AppLocalization.text("appearance.palette.neon")
        }
    }

    /// 分支与提交的标识色。
    var accentColor: NSColor { AppPalette.nsColor(rawValue + "_accent") }

    /// 内容区底色。
    var surfaceColor: NSColor { AppPalette.nsColor(rawValue + "_surface") }

    /// 分栏标题底色。
    var panelColor: NSColor { AppPalette.nsColor(rawValue + "_panel") }

    /// 带白色文字的选中行底色。
    var selectionColor: NSColor { AppPalette.nsColor(rawValue + "_selection") }

    /// 窗口里的强调色。
    var accent: Color { Color(nsColor: accentColor) }

    /// 列表与内容区背景。
    var surface: Color { Color(nsColor: surfaceColor) }

    /// 头部与面板背景。
    var panel: Color { Color(nsColor: panelColor) }

    /// 主按钮底色。
    var selection: Color { Color(nsColor: selectionColor) }
}
