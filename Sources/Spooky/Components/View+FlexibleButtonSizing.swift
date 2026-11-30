import SwiftUI

// MARK: - View

extension View {
    /// 让弹出菜单填满表单输入列的可用宽度。
    @ViewBuilder
    func flexibleButtonSizing() -> some View {
        // macOS 26 起默认贴合内容宽度，macOS 15 的默认样式会按提议宽度展开
        if #available(macOS 26.0, *) {
            buttonSizing(.flexible)
        } else {
            self
        }
    }
}
