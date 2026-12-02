import AppKit
import Foundation
import SpookyDomain
import UniformTypeIdentifiers

// MARK: - MacHostInteraction

/// macOS 宿主桌面交互适配器：将提示音、剪贴板、打开文件 / 网址、Finder 定位与保存 / 应用选择面板
/// 收口到 ``HostInteractionPort``，使会话与业务引擎彻底脱离 AppKit。
package struct MacHostInteraction: HostInteractionPort {
    /// 为保存或目录选择面板生成本地化文案的回调。
    package typealias PanelTextProvider = @MainActor @Sendable (SavePanelKind) -> PanelLabels

    /// 为应用选择面板生成本地化文案的回调。
    package typealias ApplicationPanelTextProvider = @MainActor @Sendable () -> PanelLabels

    /// 面板所需的本地化文案，由表现层注入以避免适配层依赖本地化资源。
    package struct PanelLabels: Sendable {
        /// 面板标题。
        package let title: String?

        /// 确认按钮标题。
        package let prompt: String?

        /// 顶部提示说明。
        package let message: String?

        /// 文件名输入框前的标签。
        package let nameFieldLabel: String?

        /// 创建面板本地化文案组合。
        package init(
            title: String? = nil,
            prompt: String? = nil,
            message: String? = nil,
            nameFieldLabel: String? = nil
        ) {
            self.title = title
            self.prompt = prompt
            self.message = message
            self.nameFieldLabel = nameFieldLabel
        }
    }

    /// 供单元测试替换 Finder 定位行为的可选钩子；默认调用 `NSWorkspace.shared.activateFileViewerSelecting`。
    private let revealHandler: @MainActor @Sendable ([URL]) -> Void

    /// 可选的保存 / 目录面板本地化文案提供器。
    private let panelText: PanelTextProvider

    /// 可选的应用选择面板本地化文案提供器。
    private let applicationPanelText: ApplicationPanelTextProvider

    /// 创建 macOS 桌面交互适配器。
    package init(
        revealHandler: @escaping @MainActor @Sendable ([URL]) -> Void = {
            NSWorkspace.shared.activateFileViewerSelecting($0)
        },
        panelText: @escaping PanelTextProvider = { _ in PanelLabels() },
        applicationPanelText: @escaping ApplicationPanelTextProvider = { PanelLabels() }
    ) {
        self.revealHandler = revealHandler
        self.panelText = panelText
        self.applicationPanelText = applicationPanelText
    }

    /// 播放系统提示音。
    @MainActor
    package func beep() {
        NSSound.beep()
    }

    /// 将文本写入系统通用剪贴板。
    @MainActor
    package func copyText(_ text: String) {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
    }

    /// 用系统默认处理程序打开网址。
    @MainActor
    package func openURL(_ url: URL) async throws {
        NSWorkspace.shared.open(url)
    }

    /// 用指定程序打开本机文件；未指定程序时交由各文件默认程序打开。
    @MainActor
    package func openFiles(_ urls: [URL], withApplication application: URL?) async throws {
        guard let application else {
            for url in urls {
                _ = try await NSWorkspace.shared.open(url, configuration: NSWorkspace.OpenConfiguration())
            }

            return
        }

        guard !urls.isEmpty else { return }

        _ = try await NSWorkspace.shared.open(urls, withApplicationAt: application, configuration: .init())
    }

    /// 在 Finder 中选中并显示文件。
    @MainActor
    package func revealInFileManager(_ urls: [URL]) {
        revealHandler(urls)
    }

    /// 按面板场景弹出 `NSSavePanel` 或 `NSOpenPanel`，返回用户确认的路径。
    @MainActor
    package func chooseDestination(for kind: SavePanelKind) async -> URL? {
        let labels = panelText(kind)

        let panel: NSSavePanel =
            switch kind {
            case .exportSingleFile(let name):
                makeSavePanel(suggestedName: name, zipOnly: false, labels: labels, createsDirectories: false)

            case .exportRevision(let name, let archive):
                makeSavePanel(
                    suggestedName: archive ? name + ".zip" : name,
                    zipOnly: archive,
                    labels: labels,
                    createsDirectories: true
                )

            case .savePatchDirectory, .exportEntriesDirectory:
                makeDirectoryPanel(labels: labels)
            }

        return await runModalPanel(panel)
    }

    /// 在 “应用程序” 目录中弹出应用选择面板。
    @MainActor
    package func chooseApplication() async -> URL? {
        let labels = applicationPanelText()
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.application]
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        panel.directoryURL = URL(fileURLWithPath: "/Applications")

        if let prompt = labels.prompt {
            panel.prompt = prompt
        }

        if let message = labels.message {
            panel.message = message
        }

        return await runModalPanel(panel)
    }

    /// 按文件名推断本机默认打开程序。
    @MainActor
    package func defaultApplication(forFileName fileName: String) -> URL? {
        let pathExtension = URL(fileURLWithPath: fileName).pathExtension
        let type = UTType(filenameExtension: pathExtension) ?? .data
        return NSWorkspace.shared.urlForApplication(toOpen: type)
    }

    /// 读取本机应用程序的 Bundle Identifier。
    @MainActor
    package func applicationIdentifier(at application: URL) -> String? {
        Bundle(url: application)?.bundleIdentifier
    }

    /// 构造保存文件或归档面板。
    @MainActor
    private func makeSavePanel(
        suggestedName: String,
        zipOnly: Bool,
        labels: PanelLabels,
        createsDirectories: Bool
    ) -> NSSavePanel {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = suggestedName
        panel.canCreateDirectories = createsDirectories

        if let prompt = labels.prompt {
            panel.prompt = prompt
        }

        if let nameFieldLabel = labels.nameFieldLabel {
            panel.nameFieldLabel = nameFieldLabel
        }

        if zipOnly {
            panel.allowedContentTypes = [.zip]
        }

        return panel
    }

    /// 构造选择目录面板。
    @MainActor
    private func makeDirectoryPanel(labels: PanelLabels) -> NSOpenPanel {
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true

        if let title = labels.title {
            panel.title = title
        }

        if let prompt = labels.prompt {
            panel.prompt = prompt
        }

        return panel
    }

    /// 在当前 key window 上以 sheet 或独立模态弹出面板，关闭后返回所选地址。
    @MainActor
    private func runModalPanel(_ panel: NSSavePanel) async -> URL? {
        await withCheckedContinuation { continuation in
            let completion: (NSApplication.ModalResponse) -> Void = { response in
                panel.orderOut(nil)
                continuation.resume(returning: response == .OK ? panel.url : nil)
            }

            if let window = NSApp.keyWindow {
                panel.beginSheetModal(for: window, completionHandler: completion)
            } else {
                panel.begin(completionHandler: completion)
            }
        }
    }
}
