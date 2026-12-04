import Foundation
import Testing

import SpookyDomain
@testable import Spooky

// MARK: - ThemeStoreTests + DefaultThemes

/// 启动时把内置的 GitHub 主题写进 Themes 目录：只在缺少或无法加载时写入，较早版本写入的 Default 与 Default (Dark)
/// 没改过的删掉、改过的留作普通主题；内置主题写入后与其它主题一样可以编辑，但不能改名和删除。
extension ThemeStoreTests {
    /// 空目录里写入全部内置主题，内容取自资源；没有选过主题时按名称用的是两套默认主题，编辑后立即生效。
    /// 再次启动时编辑过的文件保持不变；同名主题放在别的文件里时也不写入第二份。
    @Test("首次启动写入内置主题，已有的不覆盖")
    func installWritesDefaults() throws {
        let root = try Self.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let store = try Self.store(in: root)
        try store.installDefaultThemes()

        // 文件名取主题名称，内容与资源里的版本一致。
        let names = TextTheme.builtin.map(\.name)
        #expect(Set(try Self.themeFiles(root)) == Set(names.map(TextTheme.fileName(for:))))

        let file = Self.themes(root).appending(path: "GitHub Light Default.spookytheme")
        #expect(try TextTheme.decode(Data(contentsOf: file)) == TextTheme.builtin[0])

        // 编辑写回文件，没有选过主题的浅色外观按名称取到编辑后的内容。
        let day = try #require(store.themes.first { $0.name == "GitHub Light Default" })
        try store.update(day.id) { $0.colors["added"] = PaletteColor(hex: "#123456", alpha: 0.5) }

        #expect(TextTheme.current(dark: false, in: store).colors["added"]?.hex == "#123456")
        #expect(TextTheme.current(dark: true, in: store).name == "GitHub Dark Default")

        // 新的存储实例模拟下次启动：编辑过的文件原样保留，不多写一份。
        let edited = try Data(contentsOf: file)
        let relaunched = try Self.store(in: root)
        try relaunched.installDefaultThemes()

        #expect(try Data(contentsOf: file) == edited)
        #expect(TextTheme.current(dark: false, in: relaunched).colors["added"]?.hex == "#123456")
        #expect(relaunched.themes.count == TextTheme.builtin.count)

        // 名为 GitHub Dark Default 的主题放在另一个文件名下时，它已经占着这个名称，不再写入重名的文件。
        var night = try #require(relaunched.themes.first { $0.name == "GitHub Dark Default" })
        let nightFile = Self.themes(root).appending(path: "GitHub Dark Default.spookytheme")
        try FileManager.default.removeItem(at: nightFile)

        night.id = UUID().uuidString
        try night.encoded().write(to: Self.themes(root).appending(path: "Night.spookytheme"))

        let third = try Self.store(in: root)
        try third.installDefaultThemes()

        #expect(!FileManager.default.fileExists(atPath: nightFile.path))
        #expect(try Self.themeFiles(root).contains("Night.spookytheme"))
        #expect(third.invalidFiles.isEmpty)
    }

    /// 默认主题的文件损坏或在 Finder 里被删掉后，下次启动在原位置写回资源里的内容，之后能正常加载与选用；
    /// 另一个主题文件仍用着资源里的标识时，新写入的那份换成新标识，两份文件不共用标识。
    @Test("损坏或删掉的默认主题文件在启动时恢复")
    func installRestoresFiles() throws {
        let root = try Self.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let store = try Self.store(in: root)
        try store.installDefaultThemes()

        let day = try #require(store.themes.first { $0.name == "GitHub Light Default" })
        store.select(day.id, dark: false)

        // 手动复制默认主题的文件并改掉文件里的名称，再在 Finder 里删掉原来的文件。
        var mine = day
        mine.name = "Mine"
        try mine.encoded().write(to: Self.themes(root).appending(path: "Mine.spookytheme"))
        try FileManager.default.removeItem(at: Self.themes(root).appending(path: "GitHub Light Default.spookytheme"))

        // 写坏深色的默认主题：下次启动时它列为无法加载。
        let nightFile = Self.themes(root).appending(path: "GitHub Dark Default.spookytheme")
        try Data("{".utf8).write(to: nightFile)

        let relaunched = try Self.store(in: root)
        #expect(relaunched.invalidFiles.map(\.lastPathComponent) == ["GitHub Dark Default.spookytheme"])

        try relaunched.installDefaultThemes()

        #expect(try Self.themeFiles(root).contains("GitHub Light Default.spookytheme"))
        #expect(try Self.themeFiles(root).contains("Mine.spookytheme"))

        // Mine 留着资源里的标识，浅色外观的选择随标识落在它上面；新写入的默认主题换成新标识。
        let restored = try #require(relaunched.themes.first { $0.name == "GitHub Light Default" })
        #expect(restored.id != day.id)
        #expect(restored.colors == TextTheme.builtin[0].colors)
        #expect(TextTheme.current(dark: false, in: relaunched).name == "Mine")

        // 损坏的深色默认主题写回资源里的内容，标识没有被占用，沿用资源里的标识。
        #expect(try TextTheme.decode(Data(contentsOf: nightFile)) == TextTheme.builtin[1])
        #expect(relaunched.invalidFiles.isEmpty)

        // 恢复的主题可以选用，再次启动时从文件加载。
        let night = try #require(relaunched.themes.first { $0.name == "GitHub Dark Default" })
        relaunched.select(night.id, dark: false)

        let reopened = try Self.store(in: root)
        #expect(reopened.invalidFiles.isEmpty)
        #expect(TextTheme.current(dark: false, in: reopened) == night)
        #expect(TextTheme.current(dark: true, in: reopened) == night)
    }

    /// 内置主题按名称认出，标识换成了 UUID 的也一样：改名、删除都不动文件，字体、颜色与字形仍可以编辑；
    /// 自建的主题照旧能改名、删除。
    @Test("内置主题不能改名、删除，仍可以编辑")
    func builtinThemesKeepNames() throws {
        let root = try Self.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        // 浅色默认主题用资源里的标识，深色默认主题用 UUID，模拟写入时标识被占用的那一份。
        var night = TextTheme.builtin[1]
        night.id = UUID().uuidString
        try Self.writeTheme(TextTheme.builtin[0], in: root)
        try Self.writeTheme(night, in: root)

        let store = try Self.store(in: root)
        let files = try Self.themeFiles(root)
        #expect(store.themes.allSatisfy { ThemeStore.isBuiltin($0) })

        try store.rename(TextTheme.builtin[0].id, to: "Mine")
        try store.delete(night.id)

        #expect(try Self.themeFiles(root) == files)
        #expect(Set(store.themes.map(\.name)) == ["GitHub Light Default", "GitHub Dark Default"])

        // 编辑照常写回文件，字形与字号一样。
        let bold = TextTheme.FontStyle(bold: true, italic: false)

        try store.update(night.id) {
            $0.fontSize = 14
            $0.fontStyles["keyword"] = bold
        }

        let nightFile = Self.themes(root).appending(path: "GitHub Dark Default.spookytheme")
        let saved = try TextTheme.decode(Data(contentsOf: nightFile))
        #expect(saved.fontSize == 14)
        #expect(saved.fontStyle("keyword") == bold)

        // 自建的主题不是内置主题，可以改名、删除。
        let custom = try store.create(named: "Custom", dark: false)
        #expect(!ThemeStore.isBuiltin(custom))

        try store.rename(custom.id, to: "Ours")
        #expect(store.themes.contains { $0.name == "Ours" })

        try store.delete(custom.id)
        #expect(try Self.themeFiles(root) == files)
    }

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
        #expect(!ThemeStore.isBuiltin(kept))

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
