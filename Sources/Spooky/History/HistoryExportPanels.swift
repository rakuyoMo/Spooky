import AppKit
import UniformTypeIdentifiers

// MARK: - HistoryExportPanels

/// 补丁导出与版本文件导出面板的表现层构建器，避免在会话核心中引入本地化文本。
@MainActor
enum HistoryExportPanels {
    /// 创建选择补丁输出目录的面板。
    static func savePatchDirectoryPanel() -> NSOpenPanel {
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.prompt = AppLocalization.text("patch.prompt")
        return panel
    }

    /// 创建导出整棵树或压缩归档的保存面板。
    static func exportSavePanel(suggestedName: String, archive: Bool) -> NSSavePanel {
        let panel = NSSavePanel()
        panel.prompt = AppLocalization.text("export.prompt")
        panel.nameFieldLabel = AppLocalization.text("export.nameLabel")
        panel.canCreateDirectories = true

        if archive {
            panel.allowedContentTypes = [.zip]
            panel.nameFieldStringValue = suggestedName + ".zip"
        } else {
            panel.nameFieldStringValue = suggestedName
        }

        return panel
    }

    /// 创建导出部分条目时选择目标文件夹的面板。
    static func exportFolderPanel() -> NSOpenPanel {
        let panel = NSOpenPanel()
        panel.prompt = AppLocalization.text("export.prompt")
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        return panel
    }
}
