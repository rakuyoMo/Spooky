import SwiftUI

// MARK: - SettingsThumbnailOption

/// 设置页里用缩略图表示的一个选项：85 pt 宽的缩略图与下方的名称，点一下即选中；选中的缩略图描一圈强调色。
struct SettingsThumbnailOption<Thumbnail: View>: View {
    /// 选项的名称：显示在缩略图下方，也是按钮的辅助功能标签。
    let title: String

    /// 是不是当前选中的一项。
    let isSelected: Bool

    /// 点下时执行，选中这一项。
    let action: () -> Void

    /// 缩略图的内容，铺满 85 × 53 pt 的槽位。
    @ViewBuilder
    let thumbnail: () -> Thumbnail

    /// 缩略图裁成圆角并描边，四周留出 3 pt 画选中圈，名称在选中时加粗。
    var body: some View {
        Button(action: action) {
            VStack(spacing: 6) {
                thumbnail()
                    .frame(width: 85, height: 53)
                    .clipShape(RoundedRectangle(cornerRadius: 6))
                    .overlay {
                        RoundedRectangle(cornerRadius: 6)
                            .strokeBorder(Color.primary.opacity(0.15), lineWidth: 1)
                    }
                    .padding(3)
                    .overlay {
                        RoundedRectangle(cornerRadius: 9)
                            .strokeBorder(isSelected ? Color.accentColor : .clear, lineWidth: 3)
                    }

                Text(title)
                    .font(.system(size: 11, weight: isSelected ? .semibold : .regular))
            }
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}
