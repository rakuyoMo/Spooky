import AppKit
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - HistoryFileSearchTests

/// 验证历史详情中文件名与父目录的独立匹配规则，以及历史列表与整页详情下的工具栏搜索行为。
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

    /// 历史列表态菜单为 “历史 + 变更集”；进入整页详情仅保留 “变更集” 且输入只过滤文件，退出后空文件搜索自动恢复完整菜单。
    @Test("历史列表态与整页提交详情态工具栏搜索菜单及输入隔离")
    @MainActor
    func historyAndCommitPageToolbarSearch() async throws {
        let fixture = try await NavigationTests.makeWindow(isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let session = controller.session
        let runner = try #require(session.runner)
        try await prepareTwoDirectoryCommit(in: fixture.directory, runner: runner)

        session.refresh(full: true)
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }

        controller.showHistory()
        await until { !session.history.commits.isEmpty && !session.history.isLoadingChanges }

        let item = try #require(
            WindowChromeTests.item(RepositoryToolbar.search, in: controller) as? NSSearchToolbarItem
        )
        let searchField = item.searchField

        // 1. 历史列表态菜单为 “历史 + 变更集”
        #expect(sectionTitles(of: searchField) == [
            AppLocalization.text("history.title"),
            AppLocalization.text("history.changeset"),
        ])

        searchField.stringValue = "feat"
        searchField.sendAction(searchField.action, to: searchField.target)
        #expect(session.history.primarySearchText == "feat")

        let commit = try #require(session.history.commits.first { $0.subject == "feat: add app and tests" })
        let savedConditions = session.history.searchConditions
        session.history.selectedIDs = [commit.id]
        await until { session.history.changes.count == 2 }

        // 2. 进入整页提交详情：菜单仅有 “变更集”，关闭补全，输入仅过滤文件且不改提交条件
        controller.showCommitPage()
        await until {
            sectionTitles(of: searchField) == [AppLocalization.text("history.changeset")]
                && searchField.delegate == nil
                && searchField.stringValue.isEmpty
        }

        let pageMenuItems = searchField.searchMenuTemplate?.items ?? []
        #expect(sectionTitles(of: searchField) == [AppLocalization.text("history.changeset")])
        #expect(pageMenuItems.filter { !$0.isSectionHeader }.map(\.title) == [
            HistoryFileSearchKind.fileName.title,
            HistoryFileSearchKind.path.title,
        ])
        #expect(searchField.delegate == nil)
        #expect(searchField.stringValue.isEmpty)

        // 菜单切换为 Path 并输入目录关键字
        let pathMenuItem = try #require(pageMenuItems.first { $0.title == HistoryFileSearchKind.path.title })
        NSApp.sendAction(try #require(pathMenuItem.action), to: pathMenuItem.target, from: pathMenuItem)
        #expect(session.history.fileSearchKind == .path)

        searchField.stringValue = "Tests/"
        searchField.sendAction(searchField.action, to: searchField.target)
        #expect(session.history.filteredChanges.map(\.path) == ["Tests/AppTests.swift"])
        #expect(session.history.searchConditions == savedConditions)

        // 清空文件搜索后退出整页详情，重置 fileSearchKind 并恢复完整菜单与提交搜索词
        searchField.stringValue = ""
        searchField.sendAction(searchField.action, to: searchField.target)
        session.history.showsCommitPage = false
        controller.configureRepositoryView()
        await until {
            session.history.fileSearchKind == nil
                && sectionTitles(of: searchField) == [
                    AppLocalization.text("history.title"),
                    AppLocalization.text("history.changeset"),
                ]
                && searchField.stringValue == "feat"
        }

        #expect(session.history.fileSearchKind == nil)
        #expect(sectionTitles(of: searchField) == [
            AppLocalization.text("history.title"),
            AppLocalization.text("history.changeset"),
        ])
        #expect(searchField.stringValue == "feat")
    }
}

// MARK: - Helpers

extension HistoryFileSearchTests {
    /// 读取工具栏搜索菜单里的全部节标题。
    @MainActor
    private func sectionTitles(of searchField: NSSearchField) -> [String] {
        (searchField.searchMenuTemplate?.items ?? [])
            .filter(\.isSectionHeader)
            .map(\.title)
    }

    /// 在仓库中写入同时修改 `Sources/` 与 `Tests/` 的提交。
    private func prepareTwoDirectoryCommit(in directory: URL, runner: GitRunner) async throws {
        try FileManager.default.createDirectory(
            at: directory.appending(path: "Sources"),
            withIntermediateDirectories: true
        )
        try FileManager.default.createDirectory(
            at: directory.appending(path: "Tests"),
            withIntermediateDirectories: true
        )
        try Data("app\n".utf8).write(to: directory.appending(path: "Sources/App.swift"))
        try Data("test\n".utf8).write(to: directory.appending(path: "Tests/AppTests.swift"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "feat: add app and tests"])
    }
}
