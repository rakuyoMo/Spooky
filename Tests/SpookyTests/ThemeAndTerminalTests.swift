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
