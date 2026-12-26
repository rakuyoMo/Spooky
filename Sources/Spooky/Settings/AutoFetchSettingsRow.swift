import SpookyServices
import SwiftUI

// MARK: - AutoFetchSettingsRow

/// Settings → General 里自动获取间隔的一行：从只手动获取到每小时一次。
struct AutoFetchSettingsRow: View {
    /// 可选的引擎配置存储；保留供既有构造调用兼容。
    var settings: EngineSettingsStore? = nil

    /// 当前应用共享的跨平台配置桥接。
    @Environment(\.appSettings)
    private var appSettings

    /// 右对齐的标签与占满控件列的弹出菜单。
    var body: some View {
        SettingsRow(AppLocalization.text("settings.autoFetch")) {
            Picker("", selection: appSettings.binding(\.autoFetchInterval)) {
                ForEach(RepositoryAutoFetch.intervals, id: \.self) { seconds in
                    Text(Self.title(seconds)).tag(seconds)
                }
            }
            .labelsHidden()
            .settingsColumnWidth()
            .accessibilityLabel(AppLocalization.text("settings.autoFetch"))
        }
    }

    /// 间隔的显示名称。
    private static func title(_ seconds: Int) -> String {
        switch seconds {
        case 0: AppLocalization.text("settings.autoFetch.never")
        case 3600: AppLocalization.text("settings.autoFetch.hour")
        default: AppLocalization.text("settings.autoFetch.minutes", seconds / 60)
        }
    }
}
