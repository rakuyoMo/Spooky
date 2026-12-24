import Foundation
import SpookyDomain
import Testing

@testable import Spooky

// MARK: - ThemeStoreTests + DefaultThemes

/// 旧版主题缺少新颜色与字形时，App 渲染 `TextStyle` 按旧版规则回退取色且行内高亮改用命名色。
extension ThemeStoreTests {
    /// 旧版主题缺少后来加入的颜色与字形时，`TextStyle` 按旧语法归类取色、行内高亮使用命名色。
    @Test("旧主题在 TextStyle 渲染时的语法与命名色回退")
    func legacyThemeTextStyleFallbacks() throws {
        let root = try Self.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let versions = try #require(ThemeStore.legacyDefaults["dark"])
        var night = versions[1]
        night.id = UUID().uuidString
        night.colors["keyword"] = PaletteColor(hex: "#123456", alpha: 1)

        try FileManager.default.createDirectory(at: Self.themes(root), withIntermediateDirectories: true)
        try night.encoded().write(to: Self.themes(root).appending(path: TextTheme.fileName(for: night.name)))

        let store = try Self.store(in: root)
        try store.installDefaultThemes()

        let kept = try #require(store.themes.first { $0.id == night.id })
        #expect(TextTheme.current(dark: true, in: store) == kept)

        let style = TextStyle(theme: kept, tabWidth: 4, showsInvisibles: false)
        #expect(style.color("type") == style.color("keyword"))
        #expect(style.color("className") == style.color("identifier"))
        #expect(style.color("regexp") == style.color("text"))
        #expect(kept.fontStyle("heading") == .regular)
        #expect(style.inlineHighlightColor(added: true) != .clear)
    }
}
