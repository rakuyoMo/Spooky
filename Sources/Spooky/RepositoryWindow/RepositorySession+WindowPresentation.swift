import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - RepositorySession + Window Presentation

extension RepositorySession {
    /// 本会话所在的仓库窗口；外部程序退出时本程序可能不在前台，不能依赖 key window。
    var presentingWindow: NSWindow? {
        NSApp.windows.first { ($0.windowController as? RepositoryWindowController)?.session === self }
    }

    /// 把仓库内的路径放进指定剪贴板，每行一个；供需要独立剪贴板的测试与菜单调用。
    ///
    /// - Parameters:
    ///   - paths: 仓库内的相对路径。
    ///   - relative: 只写相对路径。
    ///   - pasteboard: 放入的剪贴板。
    func copyPaths(_ paths: [String], relative: Bool, to pasteboard: NSPasteboard) {
        guard let text = formattedPaths(paths, relative: relative) else {
            return
        }

        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
    }
}

// MARK: - RepositoryWindowController + External Tool Prompts

extension RepositoryWindowController {
    /// 为当前会话绑定外部对比与合并工具的表现层弹窗回调，使会话层脱离 `NSWindow` 与 `DialogWindow`。
    func configureExternalToolPrompts() {
        session.externalToolPrompts = ExternalToolPrompts(
            selectTool: { [weak self] merge in
                await ExternalToolPicker.tool(merge: merge, in: self?.window)
            },
            confirmOverwrite: { [weak self] path, repository, overwrite in
                guard let window = self?.window else {
                    return
                }

                DialogWindow.present(on: window) { close in
                    ExternalToolDialogs.overwritePrompt(path, in: repository, close: close, overwrite: overwrite)
                }
            },
            confirmMergeFinished: { [weak self] fileName, toolName in
                guard let window = self?.window else {
                    return false
                }

                return await ExternalToolDialogs.confirmMergeFinished(
                    fileName: fileName,
                    toolName: toolName,
                    on: window
                )
            },
            showNoMergeResult: { [weak self] fileName, toolName in
                guard let window = self?.window else {
                    return
                }

                ExternalToolDialogs.showNoMergeResult(
                    fileName: fileName,
                    toolName: toolName,
                    on: window
                )
            },
            showMergeNotApplied: { [weak self] in
                guard let window = self?.window else {
                    return
                }

                ExternalToolDialogs.showMergeNotApplied(on: window)
            }
        )
    }
}
