import AppKit
import SwiftUI

// MARK: - TerminalSettingsRow

/// General 页的终端选择：已安装的内置终端、已配置的其他终端，末尾的 “Other Terminal…” 打开其他终端的配置对话框。
struct TerminalSettingsRow: View {
    /// 选中终端的 Bundle Identifier，或选中其他终端时的标记值。
    @AppStorage(TerminalApplication.key)
    private var terminal = TerminalApplication.terminal.rawValue

    /// 其他终端配置的 JSON；保存配置后菜单随之列出它。
    @AppStorage(CustomTerminal.key)
    private var customTerminal: Data?

    /// 右对齐的标签与占满控件列的弹出菜单，每个候选显示应用图标与名称。
    var body: some View {
        SettingsRow(AppLocalization.text("settings.terminal")) {
            Picker(AppLocalization.text("settings.terminal"), selection: selection) {
                ForEach(
                    TerminalApplication.allCases.filter { $0.applicationURL != nil }
                ) { application in
                    if let url = application.applicationURL {
                        Self.item(application.displayName, application: url.path)
                            .tag(application.rawValue)
                    }
                }

                if let custom = CustomTerminal.decode(customTerminal) {
                    Divider()

                    Self.item(
                        CustomTerminal.displayName(of: custom.application),
                        application: custom.application
                    )
                    .tag(CustomTerminal.selectionTag)
                }

                Divider()

                Text(AppLocalization.text("settings.terminal.other"))
                    .tag(Self.otherTag)
            }
            .labelsHidden()
            .settingsColumnWidth()
            .accessibilityIdentifier("terminal-application")
        }
    }
}

// MARK: - Private

extension TerminalSettingsRow {
    /// “Other Terminal…” 一项的标记，不是任何 Bundle Identifier，也不是其他终端的标记值。
    private static let otherTag = ""

    /// 选中终端时直接保存；选中 “Other Terminal…” 时等待菜单关闭后再打开配置对话框，菜单仍显示原来的终端。
    private var selection: Binding<String> {
        Binding(
            get: { terminal },
            set: { value in
                guard value != Self.otherTag else {
                    MenuAction.afterDismissal { [weak window = NSApp.keyWindow] in
                        CustomTerminalDialog.present(
                            editing: CustomTerminal.decode(customTerminal),
                            on: window ?? NSApp.keyWindow
                        )
                    }
                    return
                }

                terminal = value
            }
        )
    }

    /// 菜单里的一项：16 pt 的应用图标与名称。
    private static func item(_ name: String, application path: String) -> some View {
        HStack(spacing: 8) {
            Image(nsImage: NSWorkspace.shared.menuIcon(forFile: path))
                .accessibilityHidden(true)

            Text(name)
        }
    }
}
