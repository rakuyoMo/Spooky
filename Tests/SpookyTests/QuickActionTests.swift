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

    /// 像哈希的输入只找那一个提交，其余按提交信息搜索；HEAD 树里的文件不含目录；
    /// 当前分支排在分支的最前面，它的动作沿用分支菜单的规则，不能检出自己、不能合并进自己。
    @Test("提交与文件的查询，对象与动作的可用性")
    func catalogQueriesAndActions() async throws {
        let fixture = try await UndoSessionTests.Fixture()

        defer { fixture.remove() }

        let session = fixture.session
        let catalog = QuickActionCatalog(session: session)
        let head = try #require(session.status?.branch.oid)

        let byHash = try await catalog.commits(matching: String(head.prefix(7)))
        let byMessage = try await catalog.commits(matching: "root")
        let none = try await catalog.commits(matching: "nothing like this")

        #expect(byHash.map(\.title).count == 1)
        #expect(byMessage.count == 1)
        #expect(none.isEmpty)

        let files = try #require(try await catalog.headFiles())

        #expect(files.head == head)
        #expect(files.paths == ["a b.txt"])

        // 新建分支、标签与远端分支后完整刷新；引用快照在历史读取里另行更新，等这些读取都结束
        _ = try await session.runner?.run(["branch", "topic"])
        _ = try await session.runner?.run(["tag", "v1.0"])
        _ = try await session.runner?.run(["remote", "add", "origin", "https://example.com/r.git"])
        _ = try await session.runner?.run(["update-ref", "refs/remotes/origin/side", "HEAD"])

        session.refresh(full: true)
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }

        let objects = catalog.immediateObjects()

        let branches = objects.compactMap { object -> RepositoryReference? in
            guard case .branch(let reference) = object else { return nil }

            return reference
        }

        let destinations = QuickActionDestination.allCases.map(\.title)

        #expect(objects.prefix(destinations.count).map(\.title) == destinations)
        #expect(branches.map(\.name) == ["main", "topic"])

        let headBranch = try #require(branches.first)
        let topic = try #require(branches.last)
        let headActions = catalog.actions(for: .branch(headBranch))
        let topicActions = catalog.actions(for: .branch(topic))

        #expect(headActions.first == catalog.defaultAction(for: .branch(headBranch)))
        #expect(!headActions.contains(.checkout))
        #expect(!headActions.contains(.mergeIntoHead))
        #expect(topicActions.contains(.checkout))
        #expect(topicActions.contains(.mergeIntoHead))

        // 本机仓库的工作区可以在 Finder 中显示
        #expect(catalog.actions(for: .navigation(.workingCopy)).contains(.revealInFinder))

        // 本机仓库的工作树同样可以复制路径，排在终端之前
        let worktree = Worktree(path: "/tmp/linked 工作树", head: head, branch: "refs/heads/topic", isMain: false)

        #expect(catalog.actions(for: .worktree(worktree)).suffix(2) == [.copyPath, .openInTerminal])

        try expectEmptyQuery(of: catalog)
    }

    /// 没有输入时不列远端分支与标签，外观三项写明是外观；输入 `v1`、`side` 后列出匹配的标签与远端分支。
    private func expectEmptyQuery(of catalog: QuickActionCatalog) throws {
        let quick = QuickActionController(catalog: catalog)
        defer { quick.stop() }

        let hidden = { (object: QuickActionObject) in
            switch object {
            case .remoteBranch, .tag: true
            default: false
            }
        }

        quick.start()
        #expect(!quick.items.contains { hidden($0.object) })

        let appearances = quick.items.filter {
            guard case .appearance = $0.object else { return false }
            return true
        }

        #expect(appearances.map(\.title) == [
            AppLocalization.text("quickActions.appearance.system"),
            AppLocalization.text("quickActions.appearance.light"),
            AppLocalization.text("quickActions.appearance.dark"),
        ])

        let tag = try #require(catalog.session.tags.first)

        quick.setQuery("v1")
        #expect(quick.items.first?.object == .tag(tag))

        quick.setQuery("side")
        #expect(quick.items.first?.title == "origin/side")
        #expect(try hidden(#require(quick.items.first).object))
    }

    /// 动作经窗口执行，走菜单的同一个入口：导航切换主视图，文件动作打开文件历史。
    @Test("经窗口执行动作")
    func performActions() async throws {
        let fixture = try await NavigationTests.makeWindow()

        defer { fixture.close() }

        let controller = fixture.controller

        controller.performQuickAction(.show, on: .navigation(.history))

        #expect(controller.session.activeView == .history)

        controller.performQuickAction(.showFileHistory, on: .file("a.txt"))

        #expect(controller.session.activeView == .fileHistory)
        #expect(controller.session.fileHistory.path == "a.txt")

        // 仓库设置同样是导航对象，当前视图引用随之换成它
        controller.performQuickAction(.show, on: .navigation(.settings))

        #expect(controller.session.activeView == .settings)
        #expect(controller.currentReference == .repository(fixture.location, .settings))
    }
}
