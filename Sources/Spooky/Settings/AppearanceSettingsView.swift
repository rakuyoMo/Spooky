import SwiftUI

// MARK: - AppearanceSettingsView

/// Appearance 页：跟随系统、浅色、深色三张缩略图，点一张即切换整个 App 的外观；下方选择窗口配色与应用图标。
struct AppearanceSettingsView: View {
    /// 当前外观的 `rawValue`；与快捷操作的外观项读写同一个偏好。
    @AppStorage(AppAppearance.key)
    private var selection = AppAppearance.dark.rawValue

    /// 右对齐的标签与 510 pt 宽控件列里从左缘起的缩略图选择器，下方是应用图标一行。
    var body: some View {
        SettingsForm(layout: .appearance) {
            SettingsRow(AppLocalization.text("settings.appearance.label"), alignment: .center) {
                HStack(spacing: 6) {
                    ForEach(AppAppearance.allCases) { appearance in
                        SettingsThumbnailOption(
                            title: appearance.title,
                            isSelected: selection == appearance.rawValue
                        ) {
                            appearance.select()
                        } thumbnail: {
                            AppearanceThumbnail(appearance: appearance)
                        }
                    }
                }
            }

            SettingsRow(AppLocalization.text("appearance.palette.label"), alignment: .center) {
                HStack(spacing: 6) {
                    ForEach(WindowTheme.allCases, id: \.self) { theme in
                        SettingsThumbnailOption(title: theme.title, isSelected: WindowTheme.current == theme) {
                            WindowTheme.current = theme
                        } thumbnail: {
                            ThemeThumbnail(theme: theme)
                        }
                    }
                }
            }

            AppIconSettingsRow()
        }
    }
}

// MARK: - ThemeThumbnail

/// 用背景、分栏、节点与选中行预览当前深浅外观下的配色。
private struct ThemeThumbnail: View {
    /// 当前选项的配色。
    let theme: WindowTheme

    /// 缩略图取与历史列表相同的颜色。
    var body: some View {
        HStack(spacing: 0) {
            theme.panel.frame(width: 19)
            VStack(spacing: 3) {
                ForEach(0 ..< 3) { index in
                    HStack(spacing: 5) {
                        Circle().fill(theme.accent).frame(width: 6, height: 6)
                        Capsule().fill(index == 1 ? Color.white : theme.accent).frame(height: 3)
                    }
                    .padding(.horizontal, 5)
                    .frame(height: 12)
                    .background(index == 1 ? theme.selection : .clear, in: .rect(cornerRadius: 3))
                }
            }
            .padding(.horizontal, 5)
        }
        .background(theme.surface)
    }
}

// MARK: - AppearanceThumbnail

/// 自绘的外观缩略图：桌面上的一扇窗口；跟随系统的一张左半浅色、右半深色。
private struct AppearanceThumbnail: View {
    /// 要画的外观。
    let appearance: AppAppearance

    /// 跟随系统时把深色的一半盖在右侧。
    var body: some View {
        switch appearance {
        case .light:
            WindowSketch(dark: false)

        case .dark:
            WindowSketch(dark: true)

        case .system:
            ZStack {
                WindowSketch(dark: false)

                WindowSketch(dark: true)
                    .mask(alignment: .trailing) {
                        GeometryReader { proxy in
                            Rectangle()
                                .frame(width: proxy.size.width / 2)
                                .frame(maxWidth: .infinity, alignment: .trailing)
                        }
                    }
            }
        }
    }
}

// MARK: - WindowSketch

/// 缩略图里的一个场景：渐变的桌面，左上方露出一扇带红绿灯、侧边栏与几行内容的窗口。
///
/// 各部分都用系统的语义色，按这张缩略图自己的外观解析，与 App 当前的外观无关。
private struct WindowSketch: View {
    /// 画深色外观。
    let dark: Bool

    /// 窗口从左上方伸出画面，右下角被裁掉。
    var body: some View {
        ZStack(alignment: .topLeading) {
            LinearGradient(colors: desktop, startPoint: .topLeading, endPoint: .bottomTrailing)

            window
                .frame(width: 90, height: 56)
                .offset(x: 12, y: 10)
        }
        .environment(\.colorScheme, dark ? .dark : .light)
    }

    /// 桌面渐变的两端。
    private var desktop: [Color] {
        dark ? [.indigo, .black] : [.blue, .cyan]
    }

    /// 标题栏与红绿灯、侧边栏和内容区的几行文字。
    private var window: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 2) {
                ForEach([Color.red, .yellow, .green], id: \.self) { color in
                    Circle()
                        .fill(color.opacity(0.85))
                        .frame(width: 4, height: 4)
                }
            }
            .padding(.leading, 4)
            .frame(height: 9)

            HStack(spacing: 0) {
                Rectangle()
                    .fill(Color(nsColor: .windowBackgroundColor))
                    .frame(width: 20)

                VStack(alignment: .leading, spacing: 4) {
                    ForEach([40.0, 28, 34, 22], id: \.self) { width in
                        Capsule()
                            .fill(Color(nsColor: .tertiaryLabelColor))
                            .frame(width: width, height: 3)
                    }
                }
                .padding(6)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .textBackgroundColor))
        .clipShape(RoundedRectangle(cornerRadius: 4))
        .shadow(color: .black.opacity(0.25), radius: 2, y: 1)
    }
}
