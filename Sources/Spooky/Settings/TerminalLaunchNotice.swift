import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - TerminalLaunchNotice

/// 选中的其他终端对这类仓库只能启动时，“在终端中打开” 先挂的提示：说明要自己粘贴目标位置，
/// 内容区是要粘贴的文本与复制按钮，底栏是取消与打开这个终端。
///
/// 本机仓库给目录路径，服务器仓库给交互式 SSH 命令；复制只写剪贴板，不关对话框。
struct TerminalLaunchNotice: View {
    /// 选中的其他终端。
    let terminal: CustomTerminal

    /// 要在终端中打开的位置。
    let location: RepositoryLocation

    /// 关闭对话框。
    let close: () -> Void

    /// 启动终端，此时对话框已经关闭。
    let open: () -> Void

    /// 标题：要把什么粘贴到哪个终端里。
    var title: String {
        AppLocalization.text(
            isLocal ? "customTerminal.launchOnly.local.title" : "customTerminal.launchOnly.remote.title",
            name
        )
    }

    /// 说明：这个终端只能被打开，要自己把目录路径或 SSH 命令粘贴过去。
    var message: String {
        AppLocalization.text(
            isLocal ? "customTerminal.launchOnly.local.message" : "customTerminal.launchOnly.remote.message",
            name
        )
    }

    /// 要粘贴的文本：本机仓库是目录路径，服务器仓库是交互式 SSH 命令。
    var text: String {
        guard case .local(let path) = location else {
            return location.terminalCommand
        }

        return path
    }

    /// 复制按钮的标题。
    var copyTitle: String {
        AppLocalization.text(isLocal ? "action.copyPath" : "customTerminal.copyCommand")
    }

    /// 主按钮的标题：打开这个终端。
    var submitTitle: String {
        AppLocalization.text("customTerminal.open", name)
    }

    /// 骨架的表单版：内容区一行是截断显示的文本与复制按钮。
    var body: some View {
        DialogLayout(
            title: title,
            message: message,
            submitTitle: submitTitle,
            cancel: close,
            submit: submit
        ) {
            DialogForm {
                DialogFormField {
                    HStack(spacing: 8) {
                        Text(text)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                            .help(text)
                            .frame(maxWidth: .infinity, alignment: .leading)

                        Button(copyTitle, action: copy)
                    }
                }
            }
        }
    }
}

// MARK: - Private

extension TerminalLaunchNotice {
    /// 是否是本机仓库。
    private var isLocal: Bool {
        location.localURL != nil
    }

    /// 终端 App 的名称。
    private var name: String {
        CustomTerminal.displayName(of: terminal.application)
    }

    /// 把要粘贴的文本写进剪贴板，对话框不关。
    private func copy() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    /// 关闭对话框，再启动终端。
    private func submit() {
        close()
        open()
    }
}
