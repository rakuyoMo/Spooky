import Foundation

// MARK: - ThemeStoreError

/// 主题文件读写中需要单独提示用户的失败。
public enum ThemeStoreError: Error, Equatable, Sendable {
    /// 文件不是可用的主题：无法解码，或缺少名称、标识与颜色。
    case invalidFile

    /// 另一个主题已经使用这个名称（按文件名比较，不区分大小写）。
    case nameInUse(String)

    /// 导入的目标位置已有同名主题文件，需要用户确认是否覆盖。
    case fileExists(URL)
}

// MARK: - TextTheme

/// 文本区主题的纯值模型：Diff 与文件视图的字体配置、语义配色与各语法类别的字形；内置主题与用户主题共用这一结构。
public struct TextTheme: Codable, Identifiable, Sendable, Equatable {
    /// 一种语法类别的字形：粗体与斜体可以同时打开，都关着时是常规字形。
    public struct FontStyle: Codable, Sendable, Equatable, Hashable {
        /// 常规字形。
        public static let regular = Self(bold: false, italic: false)

        /// 是否粗体。
        public var bold: Bool

        /// 是否斜体。
        public var italic: Bool

        /// 构造字形。
        ///
        /// - Parameters:
        ///   - bold: 是否粗体。
        ///   - italic: 是否斜体。
        public init(bold: Bool, italic: Bool) {
            self.bold = bold
            self.italic = italic
        }
    }

    /// 主题文件里标识的键名为 `identifier`，其余与属性同名。
    private enum CodingKeys: String, CodingKey {
        case id = "identifier"
        case name
        case fontName
        case fontSize
        case colors
        case fontStyles
    }

    /// 主题文件的扩展名。
    public static let fileExtension = "spookytheme"

    /// 每个主题文件都要写出的颜色：正文、背景、选区、不可见字符、增删行的底色与最早的十八种语法色。
    ///
    /// 其余颜色是后来加入的，较早的主题文件里没有：语法色按 `colorFallbacks` 改用相近的颜色，
    /// 行内增删高亮与修改色由 App 补上：预设缺少的修改色取预设的值，其余改用命名色。
    public static let requiredColors: Set<String> = [
        "text",
        "background",
        "selection",
        "invisible",
        "added",
        "deleted",
        "keyword",
        "identifier",
        "function",
        "number",
        "string",
        "symbol",
        "comment",
        "preprocessor",
        "xmlTag",
        "attributeName",
        "attributeValue",
        "cssSelector",
        "heading",
        "codeBlock",
        "delimiter",
        "emphasized",
        "stronglyEmphasized",
        "url",
    ]

    /// 后来加入的语法色在主题缺少时改用的颜色键。
    ///
    /// 较早的版本把这些记号算在改用的那一类里，或让它们沿用外层记号的颜色，所以较早的主题照旧显示。
    public static let colorFallbacks: [String: String] = [
        "type": "keyword",
        "builtIn": "keyword",
        "literal": "keyword",
        "parameter": "identifier",
        "className": "identifier",
        "interpolation": "string",
        "regexp": "text",
        "operator": "symbol",
        "punctuation": "symbol",
        "docTag": "comment",
        "tagName": "xmlTag",
        "cssTagSelector": "cssSelector",
        "quote": "text",
        "addition": "text",
        "deletion": "text",
    ]

    /// 主题标识：内置主题写入目录时沿用资源里的固定字符串，已被别的主题占用时换成 UUID；
    /// 新建的主题是生成的 UUID。外观的主题选择按它记录。
    public var id: String

    /// 列表里显示、也用作文件名的主题名称。
    public var name: String

    /// 文本区字体的 PostScript 名称。
    public var fontName: String

    /// 文本区字号，单位 pt。
    public var fontSize: Double

    /// 正文、背景、选区、不可见字符、增删行、修改组、行内增删高亮及各语法色，键与 `BuiltinThemes.json` 一致。
    ///
    /// 修改色 `modified` 是两栏 Diff 里两侧都有行的改动组的底色。
    public var colors: [String: PaletteColor]

    /// 各语法类别的字形，键与 `colors` 相同；没有列出的类别用常规字形。
    public var fontStyles: [String: FontStyle]

    /// 构造文本区主题。
    ///
    /// - Parameters:
    ///   - id: 主题唯一标识。
    ///   - name: 主题名称。
    ///   - fontName: 字体名称。
    ///   - fontSize: 字号（pt）。
    ///   - colors: 语义色字典。
    ///   - fontStyles: 各语法类别的字形。
    public init(
        id: String,
        name: String,
        fontName: String,
        fontSize: Double,
        colors: [String: PaletteColor],
        fontStyles: [String: FontStyle] = [:]
    ) {
        self.id = id
        self.name = name
        self.fontName = fontName
        self.fontSize = fontSize
        self.colors = colors
        self.fontStyles = fontStyles
    }

    /// 从主题文件解码；较早的主题文件没有字形，各类别都用常规字形。
    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        name = try container.decode(String.self, forKey: .name)
        fontName = try container.decode(String.self, forKey: .fontName)
        fontSize = try container.decode(Double.self, forKey: .fontSize)
        colors = try container.decode([String: PaletteColor].self, forKey: .colors)
        fontStyles = try container.decodeIfPresent([String: FontStyle].self, forKey: .fontStyles) ?? [:]
    }

    /// 解码并校验一份主题文件：名称与标识不能为空，字号为正，所要求的颜色键均须具备合法色值。
    ///
    /// - Parameters:
    ///   - data: 主题文件 JSON 数据。
    ///   - requiredColors: 必须包含的颜色语义键集合；为空时不校验键覆盖范围。
    public static func decode(_ data: Data, requiredColors: Set<String> = []) throws -> Self {
        guard
            let theme = try? JSONDecoder().decode(Self.self, from: data),
            !theme.id.isEmpty,
            !theme.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
            theme.fontSize.isFinite,
            theme.fontSize > 0,
            requiredColors.isSubset(of: theme.colors.keys),
            theme.colors.values.allSatisfy(\.isValid)
        else { throw ThemeStoreError.invalidFile }

        return theme
    }

    /// 主题名称对应的文件名；`/` 与 `:` 不能出现在文件名里，换成 `-`。
    public static func fileName(for name: String) -> String {
        let safe = name
            .replacingOccurrences(of: "/", with: "-")
            .replacingOccurrences(of: ":", with: "-")

        return safe + "." + fileExtension
    }

    /// 取一种颜色；主题缺少时按 `colorFallbacks` 依次改用相近的颜色，都没有时为 nil。
    public func color(_ key: String) -> PaletteColor? {
        var key = key

        while colors[key] == nil, let fallback = Self.colorFallbacks[key] {
            key = fallback
        }

        return colors[key]
    }

    /// 一种语法类别的字形；没有列出的类别是常规字形。
    public func fontStyle(_ key: String) -> FontStyle {
        fontStyles[key] ?? .regular
    }

    /// 主题文件的内容：键名排序、缩进排版，便于用户查看与比较。
    public func encoded() throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return try encoder.encode(self)
    }
}
