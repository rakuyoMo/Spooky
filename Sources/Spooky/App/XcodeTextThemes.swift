import AppKit
import SpookyDomain

// MARK: - XcodeTextThemes

/// 将本机 Xcode 的编辑器预设转换成 Spooky 主题。
enum XcodeTextThemes {
    /// 由 Launch Services 定位 Xcode，支持安装在其它位置的 App。
    @MainActor
    static let installed = load(from: NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.dt.Xcode"))

    /// Xcode 与 Spooky 对语法类别的划分不同，取语义最接近的编辑器颜色。
    private static let syntaxCategories = [
        "keyword": "keyword",
        "type": "identifier.type",
        "builtIn": "identifier.type.system",
        "literal": "identifier.constant",
        "identifier": "identifier.variable",
        "parameter": "identifier.variable",
        "className": "identifier.class",
        "function": "identifier.function",
        "number": "number",
        "string": "string",
        "interpolation": "plain",
        "regexp": "string",
        "symbol": "character",
        "operator": "plain",
        "punctuation": "plain",
        "comment": "comment",
        "docTag": "comment.doc.keyword",
        "preprocessor": "preprocessor",
        "xmlTag": "plain",
        "tagName": "keyword",
        "attributeName": "attribute",
        "attributeValue": "string",
        "cssSelector": "identifier.type",
        "cssTagSelector": "keyword",
        "heading": "mark",
        "delimiter": "plain",
        "emphasized": "plain",
        "stronglyEmphasized": "plain",
        "codeBlock": "markup.code",
        "url": "url",
        "quote": "comment.doc",
    ]

    /// 逐个读取 Xcode App 包里的编辑器预设。没有安装 Xcode 或预设目录无法读取时返回空列表。
    static func load(from application: URL?) -> [TextTheme] {
        guard let application else { return [] }

        // Xcode 将编辑器的经典预设放在共享框架中；只扫描这一目录，避免收进调试器配色。
        let directory = application.appending(
            path: "Contents/SharedFrameworks/DVTUserInterfaceKit.framework/Resources/FontAndColorThemes",
            directoryHint: .isDirectory
        )
        let urls = try? FileManager.default.contentsOfDirectory(
            at: directory,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        )

        return (urls ?? []).compactMap { url in
            guard url.pathExtension == "xccolortheme", let data = try? Data(contentsOf: url) else { return nil }

            return decode(data, named: url.deletingPathExtension().lastPathComponent)
        }
    }

    /// 解码一份 Xcode 预设；正文与背景用来判断文件是否可用及应采用哪套 Diff 配色。
    private static func decode(_ data: Data, named name: String) -> TextTheme? {
        guard
            let source = (try? PropertyListSerialization.propertyList(from: data, format: nil)) as? [String: Any],
            let syntax = source["DVTSourceTextSyntaxColors"] as? [String: String],
            let background = color(source["DVTSourceTextBackground"] as? String),
            let text = color(syntax["xcode.syntax.plain"])
        else { return nil }

        // Xcode 的编辑器配色没有 Diff 底色与行内高亮，沿用同外观的 GitHub 默认配色。
        var theme = TextTheme.builtin[background.isDark ? 1 : 0]
        theme.id = "xcode:" + name
        theme.name = "Xcode " + name
        theme.colors["background"] = background
        theme.colors["text"] = text
        theme.colors["selection"] = color(source["DVTSourceTextSelectionColor"] as? String)
            ?? theme.colors["selection"]
        theme.colors["invisible"] = color(source["DVTSourceTextInvisiblesColor"] as? String)
            ?? theme.colors["invisible"]

        // Spooky 为整个文本区用同一字体和字号，各语法类别只记录粗体、斜体。
        let fonts = source["DVTSourceTextSyntaxFonts"] as? [String: String] ?? [:]

        if
            let plainFont = fonts["xcode.syntax.plain"]?.components(separatedBy: " - "),
            plainFont.count == 2,
            !plainFont[0].isEmpty,
            let size = Double(plainFont[1]),
            size.isFinite,
            size > 0
        {
            theme.fontName = plainFont[0]
            theme.fontSize = size
        }

        // 上游缺少某种语法色时用正文色，确保简洁的预设仍保留原有的配色层次。
        for (target, category) in syntaxCategories {
            let key = "xcode.syntax." + category
            theme.colors[target] = color(syntax[key]) ?? text

            if let font = fonts[key]?.lowercased() {
                let style = TextTheme.FontStyle(
                    bold: font.contains("bold") || font.contains("heavy") || font.contains("black"),
                    italic: font.contains("italic") || font.contains("oblique")
                )

                if style != .regular {
                    theme.fontStyles[target] = style
                }
            }
        }

        return theme
    }

    /// 编辑器预设用空白分隔 RGBA 分量，转换为主题文件的六位 RGB 与独立透明度。
    private static func color(_ value: String?) -> PaletteColor? {
        let fields = value?.split(whereSeparator: \.isWhitespace) ?? []
        let components = fields.compactMap { Double($0) }

        guard fields.count == 4, components.count == 4, components.allSatisfy({ (0 ... 1).contains($0) }) else {
            return nil
        }

        let bytes = components.prefix(3).map { Int(($0 * 255).rounded()) }
        let hex = String(format: "#%02X%02X%02X", bytes[0], bytes[1], bytes[2])

        return PaletteColor(hex: hex, alpha: components[3])
    }
}
