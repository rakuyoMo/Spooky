import Foundation
import Testing

import SpookyDomain
@testable import Spooky

// MARK: - ThemeStoreTests + DefaultThemes

/// 启动时把主题预设写进 Themes 目录：只在缺少或无法加载时写入，较早版本写入的 Default 与 Default (Dark)
/// 没改过的删掉、改过的留作普通主题；内置主题写入后与其它主题一样可以编辑，但不能改名和删除。
extension ThemeStoreTests {

    /// 较早版本写入的 Default 与 Default (Dark) 在启动时清理：与当时写入的内容相同的删掉文件，
    /// 选着它的外观随标识落到接替它的默认主题上；改过一种颜色或字号的留作普通主题，可以改名，
    /// 它所在的外观还没选过主题时选中它，文本区的样子不变。
    /// 留下的旧主题没有后来加入的颜色与字形：新的语法类别按旧版本的归类取色，行内高亮用命名色。
    @Test("较早的默认主题没改过的删掉，改过的留作普通主题")
    func installRetiresLegacyDefaults() throws {
        let root = try Self.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        // Default 是最早的一版配色，浅色外观选着它；Default (Dark) 改过一种颜色，以 UUID 作标识，深色外观没选过主题。
        let day = try Self.legacyTheme(dark: false, version: 0)
        var night = try Self.legacyTheme(dark: true, version: 1)
        night.id = UUID().uuidString
        night.colors["keyword"] = PaletteColor(hex: "#123456", alpha: 1)

        try Self.writeTheme(day, in: root)
        try Self.writeTheme(night, in: root)

        let store = try Self.store(in: root)
        store.select(day.id, dark: false)
        try store.installDefaultThemes()

        let files = try Self.themeFiles(root)
        #expect(!files.contains("Default.spookytheme"))
        #expect(files.contains("Default (Dark).spookytheme"))
        #expect(files.count == TextTheme.builtin.count + 1)

        // 浅色外观的选择仍是原来的标识，落在接替它的 GitHub Light Default 上
        #expect(TextTheme.current(dark: false, in: store) == TextTheme.builtin[0])

        // 改过的 Default (Dark) 选给深色外观，不再是内置主题，可以改名
        let kept = try #require(store.themes.first { $0.id == night.id })
        #expect(TextTheme.current(dark: true, in: store) == kept)
        #expect(!store.isPreset(kept))

        try store.rename(kept.id, to: "My Night")
        #expect(store.themes.contains { $0.name == "My Night" })

        // 旧主题缺少的语法类别按旧版本的归类取色，正则沿用正文色，没有字形；行内高亮用命名色
        let style = TextStyle(theme: kept, tabWidth: 4, showsInvisibles: false)
        #expect(style.color("type") == style.color("keyword"))
        #expect(style.color("className") == style.color("identifier"))
        #expect(style.color("regexp") == style.color("text"))
        #expect(kept.fontStyle("heading") == .regular)
        #expect(style.inlineHighlightColor(added: true) != .clear)

        // 只改过字号的旧默认主题同样保留
        var resized = try Self.legacyTheme(dark: false, version: 1)
        resized.id = UUID().uuidString
        resized.fontSize += 1
        try Self.writeTheme(resized, in: root)

        let resizedFile = Self.themes(root).appending(path: "Default.spookytheme")
        let resizedData = try Data(contentsOf: resizedFile)

        try Self.store(in: root).installDefaultThemes()
        #expect(try Data(contentsOf: resizedFile) == resizedData)
    }
}

// MARK: - Helpers

extension ThemeStoreTests {
    /// 较早版本写进目录的默认主题：`version` 0 是最早的一版配色，1 是换成 GitHub 主题之前的那一版。
    private static func legacyTheme(dark: Bool, version: Int) throws -> TextTheme {
        let versions = try #require(ThemeStore.legacyDefaults[dark ? "dark" : "light"])
        return versions[version]
    }

    /// 把主题按名称写进临时目录的 Themes 目录，模拟之前写入或用户放进去的文件。
    private static func writeTheme(_ theme: TextTheme, in root: URL) throws {
        try FileManager.default.createDirectory(at: themes(root), withIntermediateDirectories: true)
        try theme.encoded().write(to: themes(root).appending(path: TextTheme.fileName(for: theme.name)))
    }
}
