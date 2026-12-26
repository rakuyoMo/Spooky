import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - GeneralSettingsView

/// 通用设置，改动立即生效。
struct GeneralSettingsView: View {
    /// 可选的引擎配置存储；保留供既有构造调用兼容。
    var settings: EngineSettingsStore? = nil

    /// 当前应用共享的跨平台配置桥接。
    @Environment(\.appSettings)
    private var appSettings

    /// 创建和发布分支时实时规范引用名。
    @AppStorage("cleanRefNames")
    private var cleanRefNames = true

    /// 自动归档陈旧或请求已合并的分支，与侧边栏视图设置同一个偏好。
    @AppStorage(SidebarPreferences.autoArchiveKey)
    private var autoArchiveBranches = SidebarPreferences.defaultFlag(SidebarPreferences.autoArchiveKey)

    /// 在主菜单显示 Developer 菜单。
    @AppStorage(DeveloperPreferences.showsMenuKey)
    private var showsDeveloperMenu = false

    /// General 表单按功能分为八组，组间以分隔线隔开；控件列宽 278 pt。
    var body: some View {
        SettingsForm {
            CloneDirectoryRow()

            TerminalSettingsRow()
                .padding(.top, SettingsFormLayout.popUpSpacing)

            SettingsSeparator()

            operationRows

            SettingsSeparator(next: .checkbox)

            confirmationRows

            SettingsSeparator()

            historyRows

            SettingsSeparator(previous: .comboBox)

            WorkingCopySettingsRows()

            SettingsSeparator()

            WindowSettingsRows()

            SettingsSeparator(next: .checkbox)

            toggleRow(
                "settings.showWorktreesInRepositoryList",
                isOn: appSettings.binding(\.showsWorktreesInRepositoryList)
            )

            toggleRow(
                "settings.showHostAliasesInRepositoryList",
                isOn: appSettings.binding(\.showsHostAliasesInRepositoryList)
            )
            .padding(.top, SettingsFormLayout.checkboxSpacing)

            SettingsSeparator(next: .checkbox)

            toggleRow("settings.showDeveloperMenu", isOn: $showsDeveloperMenu)
        }
    }
}

// MARK: - Private

extension GeneralSettingsView {
    /// 大 Diff 警告阈值组合框里的预设值，单位为 1000 字节。
    private static let diffWarningChoices = [20, 50, 500, 1000, 5000, 10_000]

    /// 操作相关的设置：自动获取的间隔、进入仓库视图时获取远端、被本地改动挡住时询问储藏、自动更新子模块、输入时规范引用名、自动归档分支。
    @ViewBuilder
    private var operationRows: some View {
        AutoFetchSettingsRow(settings: settings)

        // 勾选框组与上方的弹出菜单相隔 12，组内相隔 6
        toggleRow("settings.fetchOnEnter", isOn: appSettings.binding(\.fetchesOnEnter))
            .padding(.top, SettingsFormLayout.checkboxGroupSpacing)

        toggleRow("stash.offerAutoStash", isOn: appSettings.binding(\.offersAutoStash))
            .padding(.top, SettingsFormLayout.checkboxSpacing)

        toggleRow("settings.autoUpdateSubmodules", isOn: appSettings.binding(\.alwaysUpdateSubmodules))
            .padding(.top, SettingsFormLayout.checkboxSpacing)

        toggleRow("branch.cleanNames", isOn: $cleanRefNames)
            .padding(.top, SettingsFormLayout.checkboxSpacing)

        toggleRow("settings.autoArchive", isOn: $autoArchiveBranches)
            .padding(.top, SettingsFormLayout.checkboxSpacing)
    }

    /// 丢弃块的警告与服务器仓库的删除、覆盖确认列在一组，逐项打开或关闭；组内相隔 6。
    private var confirmationRows: some View {
        ForEach(Array(ServerConfirmation.allCases.enumerated()), id: \.element) { index, confirmation in
            ConfirmationRow(confirmation: confirmation)
                .padding(.top, index == 0 ? 0 : SettingsFormLayout.checkboxSpacing)
        }
    }

    /// 历史每页条数、提交日期格式、合并提交的 Diff 方式与大 Diff 的警告阈值。
    @ViewBuilder
    private var historyRows: some View {
        SettingsRow(AppLocalization.text("history.pageSize")) {
            Picker("", selection: appSettings.binding(\.historyPageSize)) {
                // 条数不带千位分隔
                ForEach([100, 200, 500, 1000], id: \.self) {
                    Text(String(format: AppLocalization.format("history.commitCount"), $0)).tag($0)
                }
            }
            .labelsHidden()
            .settingsColumnWidth()
            .accessibilityLabel(AppLocalization.text("history.pageSize"))
        }

        CommitDateFormatRow()
            .padding(.top, SettingsFormLayout.popUpSpacing)

        MergeDiffModeRow()
            .padding(.top, SettingsFormLayout.popUpSpacing)

        // 组合框是 AppKit 控件，没有文字基线可对，标签与它按竖直居中对齐。
        SettingsRow(AppLocalization.text("working.diffThreshold"), alignment: .center) {
            LimitComboBox(
                value: appSettings.binding(\.diffWarningKilobytes),
                choices: Self.diffWarningChoices,
                range: 0 ... 268_435,
                label: AppLocalization.text("working.diffThreshold")
            )
            .settingsColumnWidth()
        }
        .padding(.top, SettingsFormLayout.rowSpacing)
    }

    /// 标签列留空、控件列放一个勾选框的一行。
    private func toggleRow(_ key: String, isOn: Binding<Bool>) -> some View {
        SettingsRow {
            Toggle(AppLocalization.text(key), isOn: isOn)
                .fixedSize(horizontal: false, vertical: true)
                .settingsColumnWidth()
        }
    }
}

// MARK: - ConfirmationRow

/// 一项可以关掉的确认：与确认框里的 “Do not ask me again” 读写同一个偏好，勾选后重新确认。
private struct ConfirmationRow: View {
    /// 这一项对应的确认。
    let confirmation: ServerConfirmation

    /// 当前应用共享的跨平台配置桥接。
    @Environment(\.appSettings)
    private var appSettings

    /// 标签列留空，控件列放勾选框。
    var body: some View {
        SettingsRow {
            Toggle(
                AppLocalization.text(confirmation.titleKey),
                isOn: appSettings.confirmationBinding(confirmation)
            )
            .fixedSize(horizontal: false, vertical: true)
            .settingsColumnWidth()
        }
    }
}
