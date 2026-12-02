import Foundation

// MARK: - CustomToolbarButton

/// 工具栏上的自定义按钮：图标、名称与点按时在本机运行的脚本。
public struct CustomToolbarButton: Codable, Equatable, Identifiable, Sendable {
    /// 新按钮的图标。
    public static let defaultSymbol = "play"

    /// 按钮的稳定标识，也写进按钮在工具栏里的项标识。
    public var id: UUID

    /// 图标的系统符号名。
    public var symbol: String

    /// 按钮的名称，不限长度；工具栏上放不下时截短。
    public var name: String

    /// 点按时运行的脚本。
    public var script: String

    /// 创建工具栏自定义按钮。
    public init(id: UUID = UUID(), symbol: String = defaultSymbol, name: String = "", script: String = "") {
        self.id = id
        self.symbol = symbol
        self.name = name
        self.script = script
    }
}
