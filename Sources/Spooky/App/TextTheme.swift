import AppKit
import SpookyDomain
import UniformTypeIdentifiers

// MARK: - TextTheme + AppKit

extension TextTheme {
    /// 主题文件的类型：扩展名为 `spookytheme` 的 JSON。
    static let fileType = UTType(filenameExtension: fileExtension, conformingTo: .json) ?? .json

    /// 较早的主题没有行内增删色与修改色，Diff 改用这几种命名色，键是主题的颜色键；
    /// 预设缺少的修改色先按 `ThemeStore.displayed(_:)` 取预设的值。
    ///
    /// 修改色的命名色取 JetBrains IDE 默认配色的修改色。
    static let namedColorFallbacks = [
        "inlineAdded": "diff_inline_added_highlight_color",
        "inlineDeleted": "diff_inline_deleted_highlight_color",
        "modified": "diff_modified_background_color",
    ]

    /// 随 App 分发的主题。前两套 GitHub Light Default 与 GitHub Dark Default 是浅色、深色外观的默认主题。
    ///
    /// App 启动时写入 Themes 目录，内置主题的文件无法加载时用这里的版本。
    static let builtin: [Self] = {
        guard
            let url = Bundle.module.url(forResource: "BuiltinThemes", withExtension: "json"),
            let data = try? Data(contentsOf: url),
            let themes = try? JSONDecoder().decode([Self].self, from: data)
        else { preconditionFailure("内置主题资源无法读取") }
        return themes
    }()

    /// 文本区使用的字体；字体未安装时用系统等宽字体代替，字号不变。
    var font: NSFont {
        NSFont(name: fontName, size: fontSize) ?? .userFixedPitchFont(ofSize: fontSize)
            ?? .monospacedSystemFont(ofSize: fontSize, weight: .regular)
    }

    /// 按外观取当前主题：所选主题丢失或无法加载时，按名称回退到这一外观的默认主题，
    /// 它的文件也找不到或无法加载时用资源里的版本。预设缺少的修改色按 `ThemeStore.displayed(_:)` 补上。
    ///
    /// 读取的是可观察的主题存储，视图在 `body` 里调用即可随编辑、切换与外观变化刷新。
    ///
    /// - Parameters:
    ///   - dark: 是否为深色外观。
    ///   - store: 主题存储，测试传入使用临时目录的实例。
    @MainActor
    static func current(dark: Bool, in store: ThemeStore?) -> Self {
        let fallback = builtin[dark ? 1 : 0]

        guard let store else {
            return fallback
        }

        let selected = dark ? store.darkThemeID : store.lightThemeID

        // 先按标识找所选主题，再按名称找启动时写入目录的那份，最后才用资源里的版本。
        let theme = store.themes.first { $0.id == selected }
            ?? store.themes.first { $0.name == fallback.name }
            ?? fallback

        return store.displayed(theme)
    }

    /// 解码并校验一份主题文件，要求写出每个主题都要有的颜色。
    static func decode(_ data: Data) throws -> Self {
        try decode(data, requiredColors: requiredColors)
    }

    /// 一种语法类别使用的字体：按字形换成同族的粗体、斜体或粗斜体，字体没有这种字形时用常规字形。
    func font(_ style: FontStyle) -> NSFont {
        let base = font
        var traits = base.fontDescriptor.symbolicTraits

        if style.bold {
            traits.insert(.bold)
        }

        if style.italic {
            traits.insert(.italic)
        }

        guard traits != base.fontDescriptor.symbolicTraits else {
            return base
        }

        let descriptor = base.fontDescriptor.withSymbolicTraits(traits)
        return NSFont(descriptor: descriptor, size: base.pointSize) ?? base
    }
}
