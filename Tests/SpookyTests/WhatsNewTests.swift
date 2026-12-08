import Foundation
import Testing

@testable import Spooky

// MARK: - WhatsNewTests

/// What's New：打包的各版本说明按版本号从新到旧列出并按语言挑选；已读记录决定蓝点，新功能卡片只在新版本第一次启动时出现。
@MainActor
struct WhatsNewTests {
    /// 版本号按数值比较，`0.12.0` 排在 `0.10.0` 与 `0.9.0` 前面，不按字符串排；
    /// 同一个 X.Y.Z 的稳定版排在它的公测版与内测版前面，公测版排在内测版前面，序号同样按数值比较；
    /// 每个版本各自挑语言：有用户的语言就用它，没有时用英文；一份支持语言的说明都没有的版本不列。
    @Test("条目按版本号从新到旧，按用户的语言挑选说明")
    func entryOrderAndLanguage() throws {
        let directory = try Self.notesDirectory([
            "0.12.0": ["en": "twelve", "ja": "十二"],
            "0.12.0-beta.2": ["en": "beta two"],
            "0.12.0-beta.10": ["en": "beta ten"],
            "0.12.0-alpha.1": ["en": "alpha one"],
            "0.10.0": ["en": "ten"],
            "0.9.0": ["en": "nine", "zh-Hans": "九"],
            "0.8.0": ["notes": "没有语言"],
        ])

        defer { try? FileManager.default.removeItem(at: directory) }

        let entries = WhatsNewEntry.entries(in: directory, preferences: ["ja"])

        #expect(
            entries == [
                WhatsNewEntry(version: "0.12.0", notes: "十二"),
                WhatsNewEntry(version: "0.12.0-beta.10", notes: "beta ten"),
                WhatsNewEntry(version: "0.12.0-beta.2", notes: "beta two"),
                WhatsNewEntry(version: "0.12.0-alpha.1", notes: "alpha one"),
                WhatsNewEntry(version: "0.10.0", notes: "ten"),
                WhatsNewEntry(version: "0.9.0", notes: "nine"),
            ]
        )

        // 没有说明目录时没有条目
        #expect(WhatsNewEntry.entries(in: nil).isEmpty)
        #expect(WhatsNewEntry.entries(in: directory.appending(path: "missing")).isEmpty)
    }

}

// MARK: - Helpers

extension WhatsNewTests {
    /// 三个版本的条目，新的在前。
    private static let entries = [
        WhatsNewEntry(version: "0.12.0", notes: "twelve"),
        WhatsNewEntry(version: "0.10.0", notes: "ten"),
        WhatsNewEntry(version: "0.9.0", notes: "nine"),
    ]

    /// 在临时目录里按 “版本 → 语言 → 内容” 写出说明，每份是 `<版本>/<语言>.md`。
    private static func notesDirectory(_ notes: [String: [String: String]]) throws -> URL {
        let directory = FileManager.default.temporaryDirectory.appending(path: "spooky-notes-" + UUID().uuidString)

        for (version, files) in notes {
            let folder = directory.appending(path: version)

            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)

            for (language, content) in files {
                try Data(content.utf8).write(to: folder.appending(path: language + ".md"))
            }
        }

        return directory
    }
}
