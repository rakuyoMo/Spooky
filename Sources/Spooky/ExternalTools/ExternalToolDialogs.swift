import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - WorkingCopyComparison UI

extension WorkingCopyComparison {
    /// 文件右键 Compare ▸ 与主菜单共用的标题键。
    var titleKey: String {
        switch self {
        case .workingTreeToBase: "externalTool.compare.workingTreeToBase"
        case .workingTreeToIndex: "externalTool.compare.workingTreeToIndex"
        case .indexToBase: "externalTool.compare.indexToBase"
        case .oursToTheirs: "externalTool.compare.oursToTheirs"
        case .oursToBase: "externalTool.compare.oursToBase"
        case .theirsToBase: "externalTool.compare.theirsToBase"
        }
    }
}

// MARK: - ExternalToolDialogs

/// 外部工具与打开文件流程的表现层弹窗、文件面板与目录标签本地化辅助。
@MainActor
enum ExternalToolDialogs {
    /// 根提交对比时左侧空目录的本地化标签。
    static var emptySideName: String {
        AppLocalization.text("externalTool.side.empty")
    }

    /// 目录对比时两侧目录的本地化名称。
    static func directoryNames(for comparison: WorkingCopyComparison) -> (left: String, right: String) {
        let workingTree = AppLocalization.text("externalTool.side.workingTree")
        let index = AppLocalization.text("externalTool.side.index")
        let base = AppLocalization.text("externalTool.side.base")

        switch comparison {
        case .workingTreeToBase:
            return ("HEAD", workingTree)

        case .workingTreeToIndex:
            return (index, workingTree)

        case .indexToBase:
            return ("HEAD", index)

        case .oursToTheirs:
            return (
                AppLocalization.text("externalTool.side.theirs"),
                AppLocalization.text("externalTool.side.mine")
            )

        case .oursToBase:
            return (base, AppLocalization.text("externalTool.side.mine"))

        case .theirsToBase:
            return (base, AppLocalization.text("externalTool.side.theirs"))
        }
    }

    /// 让用户从 “应用程序” 文件夹里选一个程序。
    ///
    /// - Parameter chosen: 选好程序后的动作；取消时不调用。
    static func chooseApplication(_ chosen: @escaping (URL) -> Void) {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.application]
        panel.directoryURL = URL(fileURLWithPath: "/Applications")
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.prompt = AppLocalization.text("action.open")
        panel.message = AppLocalization.text("files.openWith.choose")

        let finish: (NSApplication.ModalResponse) -> Void = { response in
            guard response == .OK, let url = panel.url else { return }
            chosen(url)
        }

        // 从本窗口发起的动作，面板附在本窗口上
        if let window = NSApp.keyWindow {
            panel.beginSheetModal(for: window, completionHandler: finish)
        } else {
            panel.begin(completionHandler: finish)
        }
    }

    /// 构建文件已在别处改过时的覆盖确认视图。
    static func overwritePrompt(
        _ path: String,
        in repository: RepositoryLocation,
        close: @escaping () -> Void,
        overwrite: @escaping () -> Void
    ) -> ConfirmationDialog {
        ConfirmationDialog(
            title: AppLocalization.text("externalTool.fileChanged"),
            message: AppLocalization.text(
                "externalTool.fileChanged.message",
                RepositorySession.fileName(path),
                repository.displayPath
            ),
            submitTitle: AppLocalization.text("externalTool.overwrite"),
            close: close
        ) { _ in
            overwrite()
        }
    }

    /// 命令行先于合并窗口退出时，等用户在合并工具里保存结果后选择 Done。
    static func confirmMergeFinished(
        fileName: String,
        toolName: String,
        on window: NSWindow
    ) async -> Bool {
        await withCheckedContinuation { continuation in
            DialogWindow.present(on: window) { close in
                ConfirmationDialog(
                    title: AppLocalization.text("externalTool.finishMerge", toolName),
                    message: AppLocalization.text("externalTool.finishMerge.message", toolName, fileName),
                    submitTitle: AppLocalization.text("externalTool.done"),
                    close: close,
                    cancel: { _ in continuation.resume(returning: false) }
                ) { _ in
                    continuation.resume(returning: true)
                }
            }
        }
    }

    /// 提示外部合并工具退出后未生成合并结果。
    static func showNoMergeResult(fileName: String, toolName: String, on window: NSWindow) {
        showNotice(
            title: AppLocalization.text("externalTool.noResult"),
            message: AppLocalization.text("externalTool.noResult.message", fileName, toolName),
            on: window
        )
    }

    /// 提示因服务器断线导致合并结果未能写回。
    static func showMergeNotApplied(on window: NSWindow) {
        showNotice(
            title: AppLocalization.text("externalTool.notApplied"),
            message: AppLocalization.text("dialog.blocked"),
            on: window
        )
    }

    /// 在窗口上显示一条只有 Close 按钮的提示对话框。
    private static func showNotice(title: String, message: String, on window: NSWindow) {
        DialogWindow.present(on: window) { close in
            DialogLayout(
                title: title,
                message: message,
                submitTitle: AppLocalization.text("action.close"),
                cancel: nil,
                submit: close
            )
        }
    }
}

// MARK: - RepositorySession Overwrite Prompt

extension RepositorySession {
    /// 文件已在别处改过时的覆盖询问：说明写出文件名与仓库，主按钮是 Overwrite。
    static func overwritePrompt(
        _ path: String,
        in repository: RepositoryLocation,
        close: @escaping () -> Void,
        overwrite: @escaping () -> Void
    ) -> ConfirmationDialog {
        ExternalToolDialogs.overwritePrompt(path, in: repository, close: close, overwrite: overwrite)
    }
}
