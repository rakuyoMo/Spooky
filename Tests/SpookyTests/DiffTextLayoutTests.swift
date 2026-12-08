import AppKit
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - DiffTextLayoutTests

/// 每块一个 TextKit 栈，行号、文字选择与写补丁身份共用同一份显示映射。
@MainActor
struct DiffTextLayoutTests {
    /// 固定 Menlo 11 的默认显示设置。
    static var style: TextStyle {
        TextStyle(theme: TextTheme.builtin[0], tabWidth: 4, showsInvisibles: false)
    }

    /// 字体测量先建立 AppKit 应用环境，定向运行不依赖其它套件的初始化顺序。
    init() {
        _ = NSApplication.shared
    }

    /// 从生产解析器得到一块供显示测试使用的补丁。
    static func hunk(_ body: String) throws -> DiffHunk {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n" + body
        return try #require(RepositoryDiff(patch: Data(patch.utf8)).files.first?.hunks.first)
    }

    /// 直接构造生产使用的容器，不挂载窗口。
    static func view(_ body: String) throws -> DiffHunkTextContainer {
        let view = DiffHunkTextContainer()
        view.show(hunk: try hunk(body), style: style, syntax: nil, highlights: [:])
        return view
    }

}
