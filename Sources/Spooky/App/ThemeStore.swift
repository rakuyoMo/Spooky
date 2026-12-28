import Foundation
import Observation
import SpookyDomain
import SpookyServices

// MARK: - ThemeStore

/// Themes 目录里的主题与两种外观的主题选择：薄 `@Observable` 桥接层，业务逻辑委托给无头 ``HeadlessThemeEngine``。
///
/// 同步后的主题列表、无效文件与外观选中标识均缓存在 `@Observable` 属性中，
/// 使 `TextTheme.current(dark:in:)` 在 SwiftUI `body` 内读取时无需跨越 FFI 并完整保留自动依赖追踪。
@MainActor
@Observable
final class ThemeStore {
    /// 较早版本写进 Themes 目录的 Default 与 Default (Dark) 各版的内容，按外观（`light`、`dark`）分组。
    static let legacyDefaults: [String: [TextTheme]] = {
        guard
            let url = Bundle.module.url(forResource: "LegacyBuiltinThemes", withExtension: "json"),
            let data = try? Data(contentsOf: url),
            let themes = try? JSONDecoder().decode([String: [TextTheme]].self, from: data)
        else { preconditionFailure("较早的内置主题资源无法读取") }

        return themes
    }()

    /// 主题所在的目录，首次写入时创建。
    let directory: URL

    /// 列表顺序：按名称排序的全部主题。
    private(set) var themes: [TextTheme] = []

    /// 无法解码，或无法保存独立名称、标识的主题文件。
    private(set) var invalidFiles: [URL] = []

    /// 浅色外观所选主题的标识；nil 表示按名称使用浅色外观的默认主题。
    private(set) var lightThemeID: String? = nil

    /// 深色外观所选主题的标识；nil 表示按名称使用深色外观的默认主题。
    private(set) var darkThemeID: String? = nil

    /// 底层无头主题引擎。
    @ObservationIgnored
    let core: HeadlessThemeEngine

    /// 本地缓存的受保护预设表（含内置主题与额外预设），用于无 FFI 开销的 `isPreset` 与 `displayed`。
    @ObservationIgnored
    private let presets: [TextTheme]

    /// 按小写文件名键索引的预设映射，加速 `displayed(_:)` 查找。
    @ObservationIgnored
    private let presetsByKey: [String: TextTheme]

    /// 记录可用预设，读取持久化端口里的外观选择与目录里的主题文件。
    ///
    /// - Parameters:
    ///   - directory: 主题所在的目录。
    ///   - persistence: 记录外观选择的持久化端口。
    ///   - additionalPresets: 从本机读取的额外预设。
    convenience init(directory: URL, persistence: any PersistencePort, additionalPresets: [TextTheme] = []) {
        let engine = HeadlessThemeEngine(
            directory: directory,
            persistence: persistence,
            additionalPresets: additionalPresets,
            copyNameFormatter: { name in
                AppLocalization.text("themes.copyName", name)
            }
        )

        self.init(core: engine, additionalPresets: additionalPresets)
    }

    /// 绑定一个无头主题引擎实例。
    ///
    /// - Parameters:
    ///   - core: 无头主题引擎。
    ///   - additionalPresets: 额外预设列表（用于本地零 FFI 开销的 `displayed(_:)` 补全）。
    init(core: HeadlessThemeEngine, additionalPresets: [TextTheme] = []) {
        let allPresets = TextTheme.builtin + additionalPresets
        self.core = core
        directory = core.directory
        presets = allPresets
        presetsByKey = Dictionary(
            allPresets.map { (Self.nameKey($0.name), $0) },
            uniquingKeysWith: { first, _ in first }
        )

        syncFromCore()

        core.onChange = { [weak self] in
            self?.syncFromCore()
        }
    }

    /// 比较重名用的键：主题名称对应的文件名，不区分大小写。
    private static func nameKey(_ name: String) -> String {
        TextTheme.fileName(for: name.trimmingCharacters(in: .whitespacesAndNewlines)).lowercased()
    }

    /// 按名称识别受保护的预设；它们可以编辑，不能改名、删除。
    func isPreset(_ theme: TextTheme) -> Bool {
        presetsByKey[Self.nameKey(theme.name)] != nil
    }

    /// 重新读取 Themes 目录，为外部放入的同名或同标识主题保存独立的名称与标识。
    func reload() {
        core.reload()
        syncFromCore()
    }

    /// 把可用预设写进 Themes 目录，App 启动时调用。
    func installDefaultThemes() throws {
        defer { syncFromCore() }
        try core.installDefaultThemes()
    }

    /// 把主题设为一种外观的所选主题。
    func select(_ identifier: String, dark: Bool) {
        core.select(identifier, dark: dark)
        syncFromCore()
    }

    /// 以资源里这一外观的内置主题为底新建主题，并设为这一外观的所选主题。
    ///
    /// - Parameters:
    ///   - baseName: 新主题的默认名称；已被占用时依次加上 2、3……
    ///   - dark: 新建时所在的外观。
    @discardableResult
    func create(named baseName: String, dark: Bool) throws -> TextTheme {
        defer { syncFromCore() }
        return try core.create(named: baseName, dark: dark)
    }

    /// 复制源主题的字体、颜色与字形，为当前外观选用可独立编辑的副本。
    func duplicate(_ identifier: String, dark: Bool) throws {
        defer { syncFromCore() }
        _ = try core.duplicate(identifier, dark: dark)
    }

    /// 用实际存放的位置定位主题，包括文件名与主题名称不同的文件。
    func fileURL(for identifier: String) -> URL? {
        core.fileURL(for: identifier)
    }

    /// 修改主题的字体或颜色并写回文件；目录里没有这个主题时不做改动。
    func update(_ identifier: String, _ change: (inout TextTheme) -> Void) throws {
        defer { syncFromCore() }
        try core.update(identifier, change)
    }

    /// 改名并把文件移到新名称；内置主题、名称为空或未变时不做改动。
    func rename(_ identifier: String, to newName: String) throws {
        defer { syncFromCore() }
        try core.rename(identifier, to: newName)
    }

    /// 基于开始编辑时冻结的主题快照改名并移动磁盘文件。
    func rename(from expectedBase: TextTheme, to newName: String) throws {
        defer { syncFromCore() }
        try core.rename(from: expectedBase, to: newName)
    }

    /// 删除主题的文件；内置主题不做改动。
    ///
    /// - Parameter identifier: 要删除的主题。
    func delete(_ identifier: String) throws {
        defer { syncFromCore() }
        try core.delete(identifier)
    }

    /// 基于确认删除时冻结的主题快照删除主题文件；并发替换或修改时抛出 ``ThemeStoreError/conflict``。
    ///
    /// - Parameter theme: 确认弹窗弹出时冻结的主题快照。
    func delete(_ theme: TextTheme) throws {
        defer { syncFromCore() }
        try core.delete(theme)
    }

    /// 导入一份主题文件，复制到 Themes 目录。
    ///
    /// - Parameters:
    ///   - url: 要导入的文件。
    ///   - replacing: 用户已确认覆盖同名主题。
    @discardableResult
    func importTheme(at url: URL, replacing: Bool) throws -> TextTheme {
        defer { syncFromCore() }
        return try core.importTheme(at: url, replacing: replacing)
    }

    /// 两阶段主题导入阶段 1：读取并固定外部主题内容，无冲突直接落盘，存在重名占用时返回确认凭证。
    func prepareImport(at url: URL) throws -> ThemeImportPreparation {
        defer { syncFromCore() }
        return try core.prepareImport(at: url)
    }

    /// 两阶段主题导入阶段 2：核对目标基准未发生并发变更后写入阶段 1 固定的待导入主题。
    @discardableResult
    func confirmImport(_ pending: PendingThemeReplace) throws -> TextTheme {
        defer { syncFromCore() }
        return try core.confirmImport(pending)
    }

    /// 文本区与 Themes 页显示的主题：预设缺少修改色时取这个预设现在的值，主题文件保持原样。
    ///
    /// 在 Swift 内存缓存中直接完成补全，保证 `TextTheme.current(dark:in:)` 零 FFI 开销。
    func displayed(_ theme: TextTheme) -> TextTheme {
        guard
            theme.colors["modified"] == nil,
            let preset = presetsByKey[Self.nameKey(theme.name)]
        else { return theme }

        var copy = theme
        copy.colors["modified"] = preset.colors["modified"]
        return copy
    }

    /// 从无头引擎同步状态到 `@Observable` 属性。
    private func syncFromCore() {
        if themes != core.themes {
            themes = core.themes
        }

        if invalidFiles != core.invalidFiles {
            invalidFiles = core.invalidFiles
        }

        if lightThemeID != core.lightThemeID {
            lightThemeID = core.lightThemeID
        }

        if darkThemeID != core.darkThemeID {
            darkThemeID = core.darkThemeID
        }
    }
}
