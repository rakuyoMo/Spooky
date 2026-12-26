import Foundation
import SpookyMacAdapters
import SwiftUI

// MARK: - MergeDiffMode

extension MergeDiffMode {
    /// Settings → General 的 “Show diffs for merge commits” 偏好键。
    static let preferenceKey = "historyMergeDiffMode"

    /// 当前偏好；没有设置过时与第一父提交比较。
    static var preferred: MergeDiffMode {
        let value = UserDefaults.standard.object(forKey: preferenceKey) as? Int
        return value.flatMap(MergeDiffMode.init(rawValue:)) ?? .firstParent
    }

    /// 设置里显示的选项文字。
    var title: String {
        switch self {
        case .off: AppLocalization.text("history.mergeDiff.off")
        case .firstParent: AppLocalization.text("history.mergeDiff.firstParent")
        case .mergedFilePaths: AppLocalization.text("history.mergeDiff.mergedFilePaths")
        }
    }
}

// MARK: - MergeDiffModeRow

/// General 页的合并提交 Diff 方式：提交详情与整页详情都按它读取合并提交的改动。
struct MergeDiffModeRow: View {
    /// 当前应用共享的跨平台配置桥接。
    @Environment(\.appSettings)
    private var appSettings

    /// 右对齐的标签与占满控件列的弹出菜单。
    var body: some View {
        SettingsRow(AppLocalization.text("history.mergeDiff")) {
            Picker("", selection: appSettings.binding(\.defaultMergeDiffModeRaw)) {
                ForEach(MergeDiffMode.allCases, id: \.self) {
                    Text($0.title).tag($0.rawValue)
                }
            }
            .labelsHidden()
            .settingsColumnWidth()
            .accessibilityLabel(AppLocalization.text("history.mergeDiff"))
        }
    }
}
