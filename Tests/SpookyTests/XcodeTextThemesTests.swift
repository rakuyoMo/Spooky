import Foundation
import SpookyDomain
import Testing
@testable import Spooky

// MARK: - XcodeTextThemesTests

/// 本机 Xcode 预设进入实际主题存储，并按其它主题预设的规则使用。
@MainActor
struct XcodeTextThemesTests {
    /// 用临时 App 包验证发现、转换与安装，测试不依赖机器是否装有 Xcode。
    @Test("本机 Xcode 的有效预设可选用，重启保留编辑")
    func installsEditorPresets() throws {
        let root = try ThemeStoreTests.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let application = root.appending(path: "Xcode.app")
        let directory = application.appending(
            path: "Contents/SharedFrameworks/DVTUserInterfaceKit.framework/Resources/FontAndColorThemes"
        )
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        // 一份深色预设只定义常用记号，另放一份损坏的文件，验证好文件仍然可以安装。
        let preset: [String: Any] = [
            "DVTSourceTextBackground": "0.2 0.25 0.3 1",
            "DVTSourceTextSelectionColor": "0.4 0.5 0.6 0.75",
            "DVTSourceTextSyntaxColors": [
                "xcode.syntax.plain": "0.8 0.9 1 1",
                "xcode.syntax.keyword": "1 0.4 0.8 1",
                "xcode.syntax.number": "2 0 1 1",
            ],
            "DVTSourceTextSyntaxFonts": [
                "xcode.syntax.plain": "Menlo-Regular - 14",
                "xcode.syntax.keyword": "Menlo-BoldItalic - 14",
            ],
        ]
        let data = try PropertyListSerialization.data(fromPropertyList: preset, format: .xml, options: 0)
        try data.write(to: directory.appending(path: "Night.xccolortheme"))
        try Data("invalid plist".utf8).write(to: directory.appending(path: "Broken.xccolortheme"))

        let themes = XcodeTextThemes.load(from: application)
        let persistence = InMemoryPersistence()
        let destination = ThemeStoreTests.themes(root)
        let store = ThemeStore(directory: destination, persistence: persistence, additionalPresets: themes)
        try store.installDefaultThemes()

        // 新预设可以选择，缺失与损坏的语法色用正文色，Diff 的底色取自同外观的默认主题。
        let theme = try #require(store.themes.first { $0.name == "Xcode Night" })
        #expect(themes.count == 1)
        #expect(theme.fontSize == 14)
        #expect(theme.colors["selection"] == PaletteColor(hex: "#668099", alpha: 0.75))
        #expect(theme.colors["keyword"] == PaletteColor(hex: "#FF66CC", alpha: 1))
        #expect(theme.colors["number"] == theme.colors["text"])
        #expect(theme.colors["comment"] == theme.colors["text"])
        #expect(theme.colors["added"] == TextTheme.builtin[1].colors["added"])
        #expect(theme.fontStyles["keyword"] == .init(bold: true, italic: true))
        #expect(TextTheme.current(dark: true, in: store) == TextTheme.builtin[1])
        #expect(store.isPreset(theme))

        // 下次启动时同名文件占用预设的位置，当前主题的编辑与浅色外观的默认主题都保留。
        store.select(theme.id, dark: true)
        try store.update(theme.id) { $0.fontSize = 16 }
        let relaunched = ThemeStore(directory: destination, persistence: persistence, additionalPresets: themes)
        try relaunched.installDefaultThemes()

        #expect(TextTheme.current(dark: true, in: relaunched).id == theme.id)
        #expect(TextTheme.current(dark: true, in: relaunched).fontSize == 16)
        #expect(TextTheme.current(dark: false, in: relaunched) == TextTheme.builtin[0])
    }
}
