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

/// 文本区主题的纯值模型：Diff 与文件视图的字体配置与语义配色；内置主题与用户主题共用这一结构。
public struct TextTheme: Codable, Identifiable, Sendable, Equatable {
    /// 主题文件里标识的键名为 `identifier`，其余与属性同名。
    private enum CodingKeys: String, CodingKey {
        case id = "identifier"
        case name
        case fontName
        case fontSize
        case colors
    }

    /// 主题文件的扩展名。
    public static let fileExtension = "spookytheme"

    /// 主题标识：写入目录的 Default 与 Default (Dark) 沿用资源里的固定字符串，已被别的主题占用时换成 UUID；
    /// 新建的主题是生成的 UUID。外观的主题选择按它记录。
    public var id: String

    /// 列表里显示、也用作文件名的主题名称。
    public var name: String

    /// 文本区字体的 PostScript 名称。
    public var fontName: String

    /// 文本区字号，单位 pt。
    public var fontSize: Double

    /// 正文、背景、选区、不可见字符、增删行及各语法色，键与 `BuiltinThemes.json` 一致。
    public var colors: [String: PaletteColor]

    /// 构造文本区主题。
    ///
    /// - Parameters:
    ///   - id: 主题唯一标识。
    ///   - name: 主题名称。
    ///   - fontName: 字体名称。
    ///   - fontSize: 字号（pt）。
    ///   - colors: 语义色字典。
    public init(id: String, name: String, fontName: String, fontSize: Double, colors: [String: PaletteColor]) {
        self.id = id
        self.name = name
        self.fontName = fontName
        self.fontSize = fontSize
        self.colors = colors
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

    /// 主题文件的内容：键名排序、缩进排版，便于用户查看与比较。
    public func encoded() throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return try encoder.encode(self)
    }
}
