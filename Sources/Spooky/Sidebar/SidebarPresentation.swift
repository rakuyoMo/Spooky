import Foundation

// MARK: - SidebarPresentation

/// 常规版式的侧边栏呈现方式，所有仓库窗口共用；极窄版式始终使用悬浮。
enum SidebarPresentation: Int, CaseIterable {
    /// 侧边栏作为独立分栏占用宽度。
    case fixed

    /// 侧边栏覆盖在主内容左侧。
    case floating

    /// 保存常规版式选择的偏好键。
    static let key = "regularSidebarPresentation"

    /// 设置与菜单共用的选项名称。
    var title: String {
        switch self {
        case .fixed: AppLocalization.text("sidebar.presentation.fixed")
        case .floating: AppLocalization.text("sidebar.presentation.floating")
        }
    }

    /// 读取已保存的选择；缺失或值无效时沿用固定分栏。
    static func current(in defaults: UserDefaults = .standard) -> Self {
        Self(rawValue: defaults.integer(forKey: key)) ?? .fixed
    }
}
