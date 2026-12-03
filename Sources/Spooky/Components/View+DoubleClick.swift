import SwiftUI

// MARK: - View

extension View {
    /// 列表行的双击，与列表的单击选中同时识别：单击时列表立即把这一行显示为选中。
    ///
    /// `onTapGesture(count: 2)` 会让列表等过系统的双击间隔才选中单击的行。
    ///
    /// - Parameter action: 双击时执行。
    func onDoubleClick(perform action: @escaping () -> Void) -> some View {
        simultaneousGesture(TapGesture(count: 2).onEnded(action))
    }
}
