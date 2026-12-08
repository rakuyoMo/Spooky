import AppKit
import Foundation
import SpookyMacAdapters
import Testing
import TestSupport

@testable import Spooky

// MARK: - QuickActionTests

/// 快捷操作：模糊匹配的档次与排序、对象与动作的可用性、提交与文件的查询，以及经窗口执行动作。
@MainActor
struct QuickActionTests {
    /// 完全相同 > 前缀 > 从词首开始的子串 > 其它子串 > 按序散落；不区分大小写与变音符号，空查询匹配一切。
    /// 对象先按种类排，同一种类按得分；文件名匹配的文件排在只有路径匹配的前面，同分按路径的自然顺序。
    @Test("匹配的五个档次，对象与文件的排序")
    func matcher() throws {
        let exact = try #require(QuickActionMatcher.score("main", query: "MAIN"))
        let prefix = try #require(QuickActionMatcher.score("mainline", query: "main"))
        let wordStart = try #require(QuickActionMatcher.score("feature/main-fix", query: "main"))
        let substring = try #require(QuickActionMatcher.score("domains", query: "main"))
        let scattered = try #require(QuickActionMatcher.score("my-awesome-inline", query: "main"))

        #expect(exact > prefix)
        #expect(prefix > wordStart)
        #expect(wordStart > substring)
        #expect(substring > scattered)

        #expect(QuickActionMatcher.score("Résumé", query: "resume") == 4000)
        #expect(QuickActionMatcher.score("main", query: "mian") == nil)
        #expect(QuickActionMatcher.score("anything", query: "") == 0)

        // 对象与文件的排序
        let objects: [QuickActionObject] = [
            .remote("main-mirror"),
            .navigation(.history),
            .remote("main"),
            .remote("origin"),
        ]

        #expect(QuickActionMatcher.rank(objects, query: "mai").map(\.title) == ["main", "main-mirror"])

        let files = QuickActionMatcher.rankFiles(
            ["docs/readme.md", "src/readme 10.txt", "src/readme 9.txt", "readme/notes.txt"],
            query: "readme"
        )

        #expect(files == ["docs/readme.md", "src/readme 9.txt", "src/readme 10.txt", "readme/notes.txt"])
    }

}
