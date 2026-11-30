import AppKit
import Testing

@testable import Spooky

// MARK: - AppSymbolTests

/// 内置图标在当前系统上能加载，直接使用的系统符号也必须覆盖最低支持的 macOS 15。
@MainActor
struct AppSymbolTests {
    /// 检查直接传入的名称与通过属性、元组和分支传递的内置名称，避免只有新版系统才看得见的空白图标进入界面。
    @Test("内置符号可绘制，直接使用的系统符号支持 macOS 15")
    func builtInSymbols() throws {
        let sources = URL(filePath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appending(path: "Sources/Spooky")

        let glyphs = try #require(Bundle(path: "/System/Library/CoreServices/CoreGlyphs.bundle"))
        let availability = try #require(glyphs.url(forResource: "name_availability", withExtension: "plist"))

        let catalog = try #require(
            try PropertyListSerialization.propertyList(from: Data(contentsOf: availability), format: nil) as? [String: Any]
        )
        let versions = try #require(catalog["symbols"] as? [String: String])
        let releases = try #require(catalog["year_to_release"] as? [String: [String: String]])

        let finderReferences = ["Components/AppSymbol.swift", "RepositoryWindow/RepositoryWindowController+Toolbar.swift"]

        let files = try FileManager.default.subpathsOfDirectory(atPath: sources.path)
            .filter { $0.hasSuffix(".swift") }
            .sorted()

        for file in files {
            let source = try String(contentsOf: sources.appending(path: file), encoding: .utf8)

            // 直接传给取图入口的字面量也检查，拼错或当前符号库里没有的名字仍会报错。
            let symbolArgument = #/
            (?: \b(?:systemName|systemSymbolName|systemImage|symbol):
              | \bAppSymbol\.image\(
              | \bAppSymbolImage\(\s*name:
              | \.symbol\(
            )
            \s*"([a-zA-Z0-9.-]+)"
            /#
            let arguments = source.matches(of: symbolArgument)
            let direct = Set(arguments.map { String($0.1) })

            // 与符号库对照，从字符串字面量中同时找出经变量传入的系统符号和自绘符号。
            let literals = source.matches(of: #/"([a-zA-Z0-9.-]+)"/#).map { String($0.1) }
            let indirect = literals.filter { versions[$0] != nil || (AppSymbol.isDrawn($0) && $0 != "spooky.") }

            for name in direct.union(indirect).sorted() {
                // AppSymbol 按系统版本选取 Finder 图标，工具栏标识里的同名字符串只用于保存排布。
                if name == "finder", !direct.contains(name), finderReferences.contains(file) {
                    continue
                }

                if let version = versions[name] {
                    let minimum = try #require(releases[version]?["macOS"], "符号库没有记录 \(name) 的 macOS 版本")
                    #expect(minimum.compare("15.0", options: .numeric) != .orderedDescending, "\(file) 的 \(name) 需要回退图标")
                }

                let image = AppSymbol.image(name, side: 18, accessibilityDescription: nil)
                #expect(image?.isValid ?? false, "\(file) 的 \(name) 无法加载")

                if AppSymbol.isDrawn(name) {
                    let square = CGRect(x: 0, y: 0, width: 18, height: 18)
                    let outline = try #require(AppSymbol.outline(name, in: square), "\(file) 的 \(name) 没有轮廓")
                    #expect(!outline.isEmpty, "\(file) 的 \(name) 没有绘制内容")
                }
            }
        }
    }
}
