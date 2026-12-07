import Foundation

// MARK: - DiffViewMode

/// 文本 Diff 的两种视图，由一个全局偏好决定用哪一种；原始值是偏好里保存的值。
enum DiffViewMode: String {
    /// 单栏：旧行与新行按补丁顺序排在同一列。
    case unified

    /// 两栏：左栏是旧版一侧，右栏是新版一侧。
    case sideBySide

    /// 视图的偏好键。
    static let preferenceKey = "diffViewMode"

    /// 当前偏好；没有设置过或值无法识别时是单栏。
    ///
    /// - Parameter defaults: 读取的偏好，测试使用独立的域。
    static func current(in defaults: UserDefaults = .standard) -> Self {
        defaults.string(forKey: preferenceKey).flatMap(Self.init(rawValue:)) ?? .unified
    }
}
