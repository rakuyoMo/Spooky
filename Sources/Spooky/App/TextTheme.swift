import AppKit
import SpookyDomain
import UniformTypeIdentifiers

// MARK: - TextTheme + AppKit

extension TextTheme {
    /// 主题文件的类型：扩展名为 `spookytheme` 的 JSON。
    static let fileType = UTType(filenameExtension: fileExtension, conformingTo: .json) ?? .json

    /// 资源里的 Default 与 Default (Dark)：App 启动时写入 Themes 目录、替换旧默认配色的来源，也是它们的文件无法加载时的最后回退。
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

    /// 按外观取当前主题：所选主题丢失或无法加载时，按名称回退到这一外观的 Default 或 Default (Dark)，
    /// 它们的文件也找不到或无法加载时用资源里的版本。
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
        return store.themes.first { $0.id == selected }
            ?? store.themes.first { $0.name == fallback.name }
            ?? fallback
    }

    /// 使用内置主题的颜色键清单解码并校验一份主题文件。
    static func decode(_ data: Data) throws -> Self {
        try decode(data, requiredColors: Set(builtin[0].colors.keys))
    }
}
