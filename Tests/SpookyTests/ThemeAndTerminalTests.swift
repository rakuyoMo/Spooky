import AppKit
import SpookyMacAdapters
import SwiftUI
import Testing
import TestSupport

@testable import Spooky

// MARK: - ThemeAndTerminalTests

/// 默认主题、命名色和终端参数的产品约定。
struct ThemeAndTerminalTests {
    /// 界面颜色只来自命名色资源与系统语义色：实际 Swift 界面引用的命名色都存在，命名色缺失会在窗口绘制时崩溃；
    /// 源码中没有写死的十六进制或 RGB 数值。
    @Test("界面命名色均存在，源码不写死颜色数值")
    func referencedColors() throws {
        let sources = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appending(path: "Sources/Spooky")

        // 界面源码分在各功能子目录中，逐层列出
        let files = try FileManager.default.subpathsOfDirectory(atPath: sources.path)
            .map { sources.appending(path: $0) }
            .filter { $0.pathExtension == "swift" }

        let reference = try NSRegularExpression(pattern: #"AppPalette\.(?:color|nsColor)\("([^"]+)"\)"#)
        let hardCoded = try NSRegularExpression(
            pattern: [
                ##""#[0-9A-Fa-f]{6}""##,
                #"NSColor\((?:white|srgbRed|red|calibratedRed|deviceRed):"#,
                #"Color\((?:red|white):"#,
            ].joined(separator: "|")
        )

        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            let range = NSRange(text.startIndex..., in: text)

            for match in reference.matches(in: text, range: range) {
                let name = String(text[try #require(Range(match.range(at: 1), in: text))])
                #expect(AppPalette.colors[name] != nil, "缺少界面颜色：\(name)")
            }

            // 命名色的定义文件以外不写颜色数值
            if file.lastPathComponent != "AppPalette.swift" {
                #expect(hardCoded.numberOfMatches(in: text, range: range) == 0, "写死的颜色：\(file.lastPathComponent)")
            }
        }

        // 徽标与提交图的泳道颜色按名称拼接，逐个检查
        for prefix in ["blue", "gray", "yellow", "selected"] {
            #expect(AppPalette.colors[prefix + "_badge_text_color"] != nil)
            #expect(AppPalette.colors[prefix + "_badge_background_color"] != nil)
        }

        for lane in ["gray", "blue", "pink", "green", "yellow", "orange", "indigo", "red", "teal", "purple"] {
            #expect(AppPalette.colors[lane + "_history_graph_line_color"] != nil)
        }
    }

    /// Themes 页的 Diff 预览是一段 Swift 代码的整份文件：改动一行、新增一行，删除与新增两行配对显示行内高亮，
    /// 着色后各行按语法类别显示，改色时看得出每一类的效果。
    /// 主题的每种颜色在 Themes 页都有且只有一处可改：记号类别列表的各行与 Font Color 之后的色块；
    /// 着色器给出的每一种语法类别都有一行可改，列表里也没有着色器用不到的行。
    @Test("Diff 预览的补丁与可改的颜色")
    @MainActor
    func themePreview() async throws {
        let hunk = try #require(ThemesSettingsView.previewHunk())

        #expect(hunk.lines.map(\.prefix) == [32, 32, 32, 32, 45, 43, 32, 43, 32, 32, 32])
        #expect(InlineDiff.ranges(in: hunk).keys.sorted() == [4, 5])

        // 着色后新增的正则与插值各有类别，没有改动的上下文同样着色
        let syntax = try #require(await ThemesSettingsView.previewSyntax())
        let styles = Set(syntax.new.flatMap { $0 }.compactMap(\.style))

        #expect(styles.isSuperset(of: [.keyword, .className, .function, .regexp, .interpolation, .literal, .builtIn]))
        #expect(syntax.spans(for: hunk.lines[0])?.first?.style == .keyword)

        // 记号类别与色块互不重复，合起来正好是主题的全部颜色键
        let tokens = ThemeTokenList.keys
        let wells = ThemesSettingsView.colorWellKeys

        #expect(Set(tokens).count == tokens.count)
        #expect(Set(tokens).isDisjoint(with: wells))

        for theme in TextTheme.builtin {
            #expect(Set(tokens + wells) == Set(theme.colors.keys))
        }

        // 除了正文与不可见字符，每一行都是着色器给出的类别，XML 属性值由着色器按所在的标签另外认出
        let produced = Set(SyntaxStyle.scopes.values.map(\.rawValue)).union([SyntaxStyle.attributeValue.rawValue])
        #expect(produced == Set(tokens).subtracting(ThemeTokenList.unstyledKeys))
    }

    /// Font Color 色块编辑记号类别列表里选中的那种颜色：选中 Keyword 后调色写进 `keyword`，正文色不变。
    @Test("选中的记号类别决定 Font Color 写回的颜色")
    @MainActor
    func tokenSelectionDrivesFontColor() async throws {
        let root = try ThemeStoreTests.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let store = try ThemeStoreTests.store(in: root)
        let theme = try store.create(named: "Paper", dark: false)
        let window = Self.host(ThemesSettingsView(store: store).environment(\.colorScheme, .light))
        let hosting = try #require(window.contentView)

        let tokens = try #require(
            Self.subviews(NSTableView.self, in: hosting).first { $0.delegate is ThemeTokenListCoordinator }
        )

        let fontColor = try #require(
            Self.subviews(NSColorWell.self, in: hosting).first {
                $0.accessibilityLabel() == AppLocalization.text("themes.text")
            }
        )

        // 打开页面时选中 Plain Text，Font Color 是正文色。
        #expect(tokens.selectedRow == 0)
        #expect(PaletteColor(nsColor: fontColor.color, colorSpace: .genericRGB) == theme.colors["text"])

        // 用户选中 Keyword 后，Font Color 换成 keyword 的颜色。
        let keyword = try #require(theme.colors["keyword"])
        let row = try #require(ThemeTokenList.keys.firstIndex(of: "keyword"))
        tokens.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)

        await until {
            hosting.layoutSubtreeIfNeeded()
            return PaletteColor(nsColor: fontColor.color, colorSpace: .genericRGB) == keyword
        }

        // 颜色面板调出的颜色经色块的动作写回主题。
        let picked = PaletteColor(hex: "#123456", alpha: 0.5)
        fontColor.color = picked.calibratedNSColor
        _ = (fontColor.target as? NSObject)?.perform(fontColor.action, with: fontColor)

        let saved = try #require(store.themes.first { $0.id == theme.id })
        #expect(saved.colors["keyword"] == picked)
        #expect(saved.colors["text"] == theme.colors["text"])

        // 切回正文时色块回填正文色，不把刚编辑的关键字色写到其它记号。
        tokens.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)

        await until {
            hosting.layoutSubtreeIfNeeded()
            return PaletteColor(nsColor: fontColor.color, colorSpace: .genericRGB) == theme.colors["text"]
        }
    }

    /// 在终端里打开仓库的命令：路径与主机别名里的引号不能逃出两层转义；服务器不给终端时不要终端再连一次；
    /// Terminal 有两个以上窗口时在最前面的窗口里执行，iTerm 已在运行且有窗口时在第一个窗口里新建标签页；
    /// 命令经转义后才进入脚本。
    @Test("终端命令的双层转义，Terminal 与 iTerm 按已有的窗口决定在哪里执行")
    @MainActor
    func terminalCommands() {
        let local = RepositoryLocation.local(path: "/tmp/仓 库'\"$HOME")
        #expect(local.terminalCommand == "cd -- '/tmp/仓 库'\\''\"$HOME'")

        let remote = RepositoryLocation.remote(host: "alias'quoted", path: "/tmp/repo ' name")
        #expect(remote.terminalCommand.contains("'-t'"))
        #expect(remote.terminalCommand.contains("'ForwardAgent=no'"))
        #expect(remote.terminalCommand.contains("'--' 'alias'\\''quoted'"))
        #expect(remote.localURL == nil)

        // 服务器不给终端时 ssh 以 255 退出，改为不要终端再连一次，登录 shell 加 -i
        let options = "'-a' '-o' 'ForwardAgent=no' '-o' 'StrictHostKeyChecking=yes' '--' 'b' "
        #expect(
            RepositoryLocation.remote(host: "b", path: "/srv/repo").terminalCommand
                == "'/usr/bin/ssh' '-t' " + options + "'cd -- '\\''/srv/repo'\\'' && exec \"$SHELL\" -l'"
                + " || { [ $? -eq 255 ] && '/usr/bin/ssh' '-T' " + options
                + "'cd -- '\\''/srv/repo'\\'' && exec \"$SHELL\" -l -i'; }"
        )
        #expect(TerminalLauncher.appleString("quoted\"\\\n") == "\"quoted\\\"\\\\\\n\"")

        // Terminal 与 iTerm 的脚本
        let command = "cd -- '/tmp/仓 库\"'"
        let quoted = TerminalLauncher.appleString(command)

        let terminal = TerminalLauncher.terminalScript(command)
        #expect(terminal.contains("if (count of windows) > 1 and (exists front window) then"))
        #expect(terminal.contains("do script \(quoted) in front window\n"))
        #expect(terminal.contains("else\n        do script \(quoted)\n"))
        #expect(!terminal.contains(command))

        let iTerm = TerminalLauncher.iTermScript(command)
        #expect(iTerm.hasPrefix("set wasRunning to application id \"com.googlecode.iterm2\" is running\n"))
        #expect(iTerm.contains("if (count of windows) is 0 then\n        create window with default profile"))
        #expect(iTerm.contains("if wasRunning then\n            tell first window to create tab with default profile"))
        #expect(iTerm.contains("delay 1\n    tell current session of first window to write text \(quoted)"))
        #expect(!iTerm.contains(command))
    }
}

// MARK: - Helpers

extension ThemeAndTerminalTests {
    /// 把页面放进不显示的窗口并完成一次布局，原生控件随之建立；窗口由调用方持有到测试结束。
    @MainActor
    private static func host(_ view: some View) -> NSWindow {
        let hosting = NSHostingView(rootView: view)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 900, height: 600),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )

        window.isReleasedWhenClosed = false
        window.contentView = hosting
        hosting.layoutSubtreeIfNeeded()
        return window
    }

    /// 视图层级里给定类型的全部视图，按深度优先的顺序。
    @MainActor
    private static func subviews<Element: NSView>(_: Element.Type, in root: NSView) -> [Element] {
        root.subviews.flatMap { child in
            [child as? Element].compactMap(\.self) + subviews(Element.self, in: child)
        }
    }
}
