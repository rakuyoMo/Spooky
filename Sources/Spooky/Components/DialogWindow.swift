import AppKit
import SwiftUI

// MARK: - DialogWindow

/// 对话框骨架所在的窗口：有发起的窗口时挂成它的 sheet，没有时是应用级的模态窗口。
///
/// 窗口不参与系统标签页与窗口恢复，尺寸随内容，显示期间的变化经 `DialogSizing` 与内容同步；
/// 给了尺寸记录名的对话框可以拉大，拉大后的尺寸按这个名字记住。
@MainActor
enum DialogWindow {
    /// 呈现对话框。
    ///
    /// 挂成 sheet 时立即返回，发起的窗口已有 sheet 时由 AppKit 排在它之后。
    /// 没有发起的窗口时进入模态循环，对话框关闭后才返回；窗口带标题栏、居中，标题栏的关闭按钮与 Cancel 相同，只关掉窗口。
    ///
    /// - Parameters:
    ///   - parent: 发起的窗口；为 nil 时成为应用级的模态窗口。
    ///   - autosaveName: 记住尺寸用的名字；为 nil 时不能拉大。
    ///   - appSettings: 注入对话框内容的跨平台配置桥接；为 nil 时自动从发起窗口或应用委托解析。
    ///   - content: 用关闭动作构建对话框内容。
    static func present(
        on parent: NSWindow?,
        autosaveName: String? = nil,
        appSettings: AppSettingsStore? = nil,
        @ViewBuilder content: (_ close: @escaping () -> Void) -> some View
    ) {
        let window = NSWindow()
        window.styleMask = parent == nil ? [.titled, .closable] : [.titled]
        window.title = ""
        window.tabbingMode = .disallowed
        window.isRestorable = false
        window.isReleasedWhenClosed = false

        let close = { [weak window] in
            guard let window else {
                return
            }

            if let parent {
                parent.endSheet(window)
            } else {
                window.close()
            }
        }

        let resolvedSettings = appSettings
            ?? (parent?.windowController as? RepositoryWindowController)?.session.engine.appSettings
            ?? (NSApp.delegate as? SpookyApplicationController)?.engine.appSettings
            ?? .fallback

        let sizing = DialogSizing(window: window)
        let controller = NSHostingController(
            rootView: DialogWindowContent(
                content: content(close),
                sizing: sizing,
                appSettings: resolvedSettings
            )
        )
        window.contentViewController = controller

        if let autosaveName {
            // 可以拉大的对话框以内容的最小尺寸为下限：先按约束把窗口排成这个尺寸再接上尺寸记录名，
            // 否则记下的是还没排版的空窗口；记住过尺寸的随即换成记住的尺寸
            controller.sizingOptions = [.minSize]
            sizing.tracksMinimumSize = { [weak controller] tracks in
                controller?.sizingOptions = tracks ? [.minSize] : []
            }

            window.styleMask.insert(.resizable)
            window.updateConstraintsIfNeeded()
            window.setFrameAutosaveName(autosaveName)
        } else {
            // 尺寸由骨架报上的理想尺寸驱动，窗口不随约束自动变化；首次显示前先排成理想尺寸，说明折成几行就留几行的高度
            controller.sizingOptions = []
            window.setContentSize(controller.sizeThatFits(in: DialogSizing.unconstrained))
        }

        guard let parent else {
            runModal(window)
            return
        }

        parent.beginSheet(window)
    }
}

// MARK: - Private

extension DialogWindow {
    /// 居中显示并进入模态循环，窗口关闭时结束。
    private static func runModal(_ window: NSWindow) {
        window.center()

        // 关窗时窗口自己关掉，模态循环要另外结束
        let closing = NotificationCenter.default.addObserver(
            forName: NSWindow.willCloseNotification,
            object: window,
            queue: .main
        ) { _ in
            MainActor.assumeIsolated { NSApp.stopModal() }
        }

        _ = NSApp.runModal(for: window)
        NotificationCenter.default.removeObserver(closing)
    }
}

// MARK: - DialogWindowContent

/// 对话框窗口的根视图：把窗口的尺寸跟随与跨平台配置桥接交给里面的骨架。
struct DialogWindowContent<Content: View>: View {
    /// 对话框的内容。
    let content: Content

    /// 对话框所在窗口的尺寸跟随。
    let sizing: DialogSizing

    /// 跨平台配置桥接存储。
    var appSettings = AppSettingsStore.fallback

    /// 带上尺寸跟随与跨平台配置环境的内容。
    var body: some View {
        content
            .environment(\.dialogSizing, sizing)
            .environment(\.appSettings, appSettings)
    }
}
