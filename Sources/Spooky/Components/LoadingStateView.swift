import SwiftUI

// MARK: - LoadingStateView

/// 通用的读取中占位：铺满容器，中间一个小号转圈。
///
/// 点选之后内容还没读出时立即换上，读完换成内容；与 `EmptyStateView` 一样以整块代替留空的区域。
struct LoadingStateView: View {
    /// 转圈在宽高内居中。
    var body: some View {
        ProgressView()
            .controlSize(.small)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
