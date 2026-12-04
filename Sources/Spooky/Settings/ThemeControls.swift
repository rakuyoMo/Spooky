import AppKit
import SpookyDomain
import SwiftUI

// MARK: - ThemeColorWell

/// 主题颜色的系统色块：点击后激活并打开颜色面板，面板里调出的颜色连续写回这一种主题颜色，可以调不透明度。
///
/// 胶囊形、外圈、编辑中与禁用的样子都由系统色块决定；激活一个色块时，原来在编辑的色块随之停止。
struct ThemeColorWell: NSViewRepresentable {
    /// 色块的动作接收方，按最新的输入写回颜色。
    @MainActor
    final class Coordinator: NSObject {
        /// 最新的 SwiftUI 输入。
        var parent: ThemeColorWell

        /// 建立与 SwiftUI 输入的绑定。
        init(_ parent: ThemeColorWell) {
            self.parent = parent
        }

        /// 颜色面板改动了色块的颜色；只有面板精度下可见的改动才写回主题。
        @objc
        func colorChanged(_ sender: NSColorWell) {
            guard let color = PaletteColor(nsColor: sender.color, colorSpace: .genericRGB) else { return }

            // 面板以整数百分比编辑透明度，比较时把主题原色也换算到同一精度。
            let displayed = parent.color.flatMap { PaletteColor(nsColor: $0.calibratedNSColor, colorSpace: .genericRGB) }

            guard color != displayed else { return }

            parent.change(color)
        }
    }

    /// 当前颜色；主题缺少这个颜色时为 nil。
    let color: PaletteColor?

    /// 是否允许编辑。
    let isEnabled: Bool

    /// 色块的读屏名称。
    let label: String

    /// 用户在颜色面板里调出新颜色。
    let change: (PaletteColor) -> Void

    /// 建立色块的动作接收方。
    func makeCoordinator() -> Coordinator { Coordinator(self) }

    /// 默认样式的系统色块，颜色面板显示不透明度。
    func makeNSView(context: Context) -> NSColorWell {
        let well = NSColorWell(style: .default)
        well.supportsAlpha = true
        well.target = context.coordinator
        well.action = #selector(Coordinator.colorChanged(_:))
        return well
    }

    /// 同步颜色、可用性与读屏名称。
    func updateNSView(_ well: NSColorWell, context: Context) {
        context.coordinator.parent = self
        well.setAccessibilityLabel(label)
        well.isEnabled = isEnabled && color != nil

        // 用主题保存的完整精度更新色块，避免相近的透明度在换主题后仍显示旧色。
        if let displayed = color?.calibratedNSColor, well.color != displayed {
            well.color = displayed
        }

        // 没有文件可写时停止编辑：关闭颜色面板会让正在编辑的色块退出激活。
        if !well.isEnabled, well.isActive {
            NSColorPanel.shared.close()
        }
    }
}

// MARK: - ThemeFontPicker

/// 系统字体面板的接收方：把面板里选出的字体写回正在编辑的主题。
///
/// 编辑期间字体管理器的目标指向这里；结束或面板关闭后交还响应链，不影响其它文本视图。
@MainActor
final class ThemeFontPicker: NSObject, NSFontChanging {
    /// 设置窗口只有一个 Themes 页，共用同一个接收方。
    static let shared = ThemeFontPicker()

    /// 面板换算新字体时依据的当前字体。
    private var font: NSFont?

    /// 写回主题；nil 表示没有在编辑。
    private var apply: ((NSFont) -> Void)?

    /// 字体面板关闭的通知。
    private var closeObserver: NSObjectProtocol?

    /// 是否正在为某个主题编辑字体。
    var isEditing: Bool { apply != nil }

    /// 监听字体面板关闭：用户直接关掉面板时同样结束编辑。
    override private init() {
        super.init()

        closeObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.willCloseNotification,
            object: NSFontPanel.shared,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.finish() }
        }
    }

    /// 打开字体面板，从主题当前的字体开始编辑。
    ///
    /// - Parameters:
    ///   - font: 主题当前的字体。
    ///   - apply: 面板每次改动后写回主题。
    func show(_ font: NSFont, apply: @escaping (NSFont) -> Void) {
        self.font = font
        self.apply = apply

        let manager = NSFontManager.shared
        manager.target = self
        manager.setSelectedFont(font, isMultiple: false)
        manager.orderFrontFontPanel(self)
    }

    /// 结束编辑并关闭字体面板。
    func stop() {
        guard isEditing else {
            return
        }

        finish()
        NSFontPanel.shared.orderOut(nil)
    }

    /// 字体面板的改动：按面板的选择换算当前字体，再写回主题。
    func changeFont(_ sender: NSFontManager?) {
        guard let sender, let font, let apply else {
            return
        }

        let converted = sender.convert(font)
        self.font = converted
        apply(converted)
    }

    /// 主题只保存字体与字号，面板不显示颜色、下划线等效果。
    func validModesForFontPanel(_: NSFontPanel) -> NSFontPanel.ModeMask {
        [.collection, .face, .size]
    }

    /// 清掉编辑状态，字体面板的改动重新交给响应链。
    private func finish() {
        font = nil
        apply = nil

        if NSFontManager.shared.target === self {
            NSFontManager.shared.target = nil
        }
    }
}
