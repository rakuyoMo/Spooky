import SpookyDomain
import Testing

@testable import Spooky

// MARK: - HistoryFileSearchTests

/// 验证历史详情中文件名与父目录的独立匹配规则。
struct HistoryFileSearchTests {
    /// 文件名包含完整末段，路径只匹配父目录，新旧路径均可命中。
    @Test("提交变更文件搜索按文件名与父目录匹配")
    func matchesFileNameAndParentPath() {
        #expect(HistoryFileSearchKind.fileName.matches(path: "Sources/Toolbar.sql", originalPath: nil, query: ".SQL"))
        #expect(HistoryFileSearchKind.fileName.matches(path: "Sources/Toolbar.sql", originalPath: nil, query: "toolbar"))
        #expect(!HistoryFileSearchKind.fileName.matches(path: "Sources/Toolbar.sql", originalPath: nil, query: "Sources"))

        #expect(HistoryFileSearchKind.path.matches(path: "Tests/Unit/Test.swift", originalPath: nil, query: "Tests"))
        #expect(HistoryFileSearchKind.path.matches(path: "Tests/Unit/Test.swift", originalPath: nil, query: "Tests/"))
        #expect(!HistoryFileSearchKind.path.matches(path: "Tests/Unit/Test.swift", originalPath: nil, query: "/Tests"))
        #expect(!HistoryFileSearchKind.path.matches(path: "Tests/Unit/Test.swift", originalPath: nil, query: "Test.swift"))
        #expect(HistoryFileSearchKind.path.matches(path: "New/Name.swift", originalPath: "Old/Name.swift", query: "Old/"))
        #expect(HistoryFileSearchKind.fileName.matches(
            path: "New/Name.swift",
            originalPath: "Old/OldName.swift",
            query: "OldName"
        ))
    }

    /// 当前提交文件搜索只过滤变更集，不改动正在使用的历史提交条件。
    @Test("文件搜索不改变历史提交查询")
    @MainActor
    func fileSearchDoesNotChangeHistoryConditions() {
        let history = RepositoryHistoryState()
        let condition = HistorySearchCondition(kind: .message, text: "release")
        history.searchConditions = [condition]
        history.changes = [
            CommitFileChange(path: "Sources/App.swift", originalPath: nil, status: "M", additions: nil, deletions: nil),
            CommitFileChange(path: "Tests/AppTests.swift", originalPath: nil, status: "M", additions: nil, deletions: nil),
        ]

        history.fileSearchKind = .path
        history.fileSearchText = "Tests/"

        #expect(history.filteredChanges.map(\.path) == ["Tests/AppTests.swift"])
        #expect(history.searchConditions == [condition])

        history.changes = [
            CommitFileChange(path: "Sources/New.swift", originalPath: nil, status: "M", additions: nil, deletions: nil),
            CommitFileChange(path: "Tests/NewTests.swift", originalPath: nil, status: "M", additions: nil, deletions: nil),
        ]

        #expect(history.filteredChanges.map(\.path) == ["Tests/NewTests.swift"])

        history.fileSearchText = ""

        #expect(history.filteredChanges.map(\.path) == ["Sources/New.swift", "Tests/NewTests.swift"])
    }
}
