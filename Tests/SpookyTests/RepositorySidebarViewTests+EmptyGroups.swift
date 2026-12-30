import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Empty Groups Visibility & Reselection

extension RepositorySidebarViewTests {
    /// 同一窗口依次验证空仓库三组默认隐藏、已归档与置顶互斥流转、子模块与工作树增删及详情缺失态、
    /// 侧边栏过滤态保留非空标题，以及切换仓库 `A → B → A` 后的隐藏与展开态恢复。
    @Test("空分组默认隐藏、增删显隐、置顶互斥、过滤保留与切仓恢复")
    func emptyGroupsVisibilityLifecycle() async throws {
        try await Self.withIsolatedSidebarExpansion {
            let fixture = try await SidebarEmptyGroupsFixture.make()
            defer { fixture.close() }

            let baseRows = try await expectInitialEmptyGroupsHidden(in: fixture)
            try await expectArchivedAndPinnedLifecycle(in: fixture, baseRows: baseRows)
            try await expectSubmoduleLifecycle(in: fixture, baseRows: baseRows)
            try await expectWorktreeLifecycle(in: fixture, baseRows: baseRows)
            try await expectFilteringAndRepositorySwitch(in: fixture, baseRows: baseRows)
        }
    }

    /// 删除最后一个已归档分支导致 `Archived Branches` 整体消失时，
    /// 下方无可选行则向上接替最后的常规分支，下方存在展开标签且含文件夹时按实际行号精准接替而不错位。
    @Test("最后一个已归档分支消失后侧边栏精准重选紧邻行")
    func reselectsAdjacentRowWhenLastArchivedBranchVanishes() async throws {
        try await Self.withIsolatedSidebarExpansion {
            let fixture = try await NavigationTests.makeWindow(isolatesToolbar: true)
            defer { fixture.close() }

            let controller = fixture.controller
            let window = try #require(controller.window)

            window.setFrameAutosaveName("")
            window.setContentSize(NSSize(width: 1200, height: 900))
            await Self.waitForSidebarRefresh(in: controller.session)

            let sidebarView = try #require(controller.sidebarController?.view)
            let outline = try #require(Self.outline(in: sidebarView))

            try await expectTopLevelArchivedVanish(in: controller, window: window, outline: outline)
            try await expectNestedArchivedVanish(in: controller.session, window: window, outline: outline)
        }
    }
}

// MARK: - Lifecycle Steps

extension RepositorySidebarViewTests {
    /// 验证干净仓库初始状态下只呈现四个常驻分组，且 Worktrees 按 `others` 判空而非 `items`。
    private func expectInitialEmptyGroupsHidden(in fixture: SidebarEmptyGroupsFixture) async throws -> Int {
        let session = fixture.session
        let outline = try fixture.sidebarOutline()

        #expect(session.submodules.items.isEmpty)
        #expect(session.worktrees.items.count == 1)
        #expect(session.worktrees.others.isEmpty)
        #expect(fixture.controller.makeSidebarView().archivedReferences.isEmpty)

        // 四个常驻分组依次为 Workspace(6)、Branches(1)、Tags(收起 = 0)、Remotes(无远端占位 = 1)，共 12 行
        await Self.waitLayout(in: fixture.window) {
            Self.visibleSectionChildCounts(in: outline) == [6, 1, 0, 1]
        }

        #expect(outline.numberOfRows == 12)
        return outline.numberOfRows
    }

    /// 验证已归档分支显隐，以及已置顶且已归档分支归属 `Pinned` 而不重复展示空 `Archived Branches`。
    private func expectArchivedAndPinnedLifecycle(in fixture: SidebarEmptyGroupsFixture, baseRows: Int) async throws {
        let session = fixture.session
        let outline = try fixture.sidebarOutline()

        // 额外保留常规分支 extra，使 Branches(2) 与 Pinned(1) / Archived(1) 的分段位置明确区分
        _ = try await fixture.runnerA.run(["branch", "extra"])
        _ = try await fixture.runnerA.run(["branch", "topic"])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows + 2 && Self.visibleSectionChildCounts(in: outline) == [6, 3, 0, 1]
        }

        // 归档 topic 后，Branches(2) 后新增 Archived Branches(1)
        let topic = try #require(session.history.branches.first { $0.id == "refs/heads/topic" })
        session.setArchived(true, branches: [topic])
        await Self.settleWrite(in: session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows + 3 && Self.visibleSectionChildCounts(in: outline) == [6, 2, 1, 0, 1]
        }

        // 同时置顶已归档的 topic：Pinned(1) 出现在 Branches(2) 之前，Archived Branches 隐藏
        session.setPinned(true, branches: [topic])
        await Self.settleWrite(in: session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows + 3 && Self.visibleSectionChildCounts(in: outline) == [6, 1, 2, 0, 1]
        }

        let pinnedSidebar = fixture.controller.makeSidebarView()
        #expect(pinnedSidebar.archivedReferences.isEmpty)
        #expect(pinnedSidebar.pinnedReferences.map(\.name) == ["topic"])

        // 取消置顶后：Pinned 隐藏，Archived Branches(1) 回到 Branches(2) 之后
        session.setPinned(false, branches: [topic])
        await Self.settleWrite(in: session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows + 3 && Self.visibleSectionChildCounts(in: outline) == [6, 2, 1, 0, 1]
        }

        // 取消归档并清理临时分支后恢复四个常驻分组
        session.setArchived(false, branches: [topic])
        await Self.settleWrite(in: session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows + 2 && Self.visibleSectionChildCounts(in: outline) == [6, 3, 0, 1]
        }

        _ = try await fixture.runnerA.run(["branch", "-q", "-D", "topic"])
        _ = try await fixture.runnerA.run(["branch", "-q", "-D", "extra"])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows && Self.visibleSectionChildCounts(in: outline) == [6, 1, 0, 1]
        }
    }

    /// 验证子模块新增展示、删除隐藏，以及详情页停留在最后一个子模块时的缺失空状态与删除命令禁用。
    private func expectSubmoduleLifecycle(in fixture: SidebarEmptyGroupsFixture, baseRows: Int) async throws {
        let session = fixture.session
        let outline = try fixture.sidebarOutline()

        _ = try await fixture.runnerA.run([
            "-c", "protocol.file.allow=always", "submodule", "add", "-q", fixture.submoduleSource.path, "deps/lib",
        ])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows + 2 && Self.visibleSectionChildCounts(in: outline) == [6, 1, 0, 1, 1]
        }

        session.showSubmodule("deps/lib")
        #expect(session.activeView == .submodule && session.submodules.selected?.path == "deps/lib")
        #expect(fixture.controller.makeSidebarView().deleteCommand != nil)

        // 移除唯一子模块后分组隐藏，详情页保留路径进入缺失状态且 ⌘⌫ 删除不可用
        _ = try await fixture.runnerA.run(["submodule", "deinit", "-f", "deps/lib"])
        _ = try await fixture.runnerA.run(["rm", "-f", "deps/lib"])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: fixture.window) {
            session.submodules.items.isEmpty
                && outline.numberOfRows == baseRows
                && Self.visibleSectionChildCounts(in: outline) == [6, 1, 0, 1]
        }

        #expect(session.activeView == .submodule && session.submodules.isLoaded && session.submodules.selected == nil)
        #expect(fixture.controller.makeSidebarView().deleteCommand == nil)

        fixture.controller.showWorkingCopy()
    }

    /// 验证工作树新增展示、删除隐藏，以及详情页停留在最后一个工作树时的缺失空状态与删除命令禁用。
    private func expectWorktreeLifecycle(in fixture: SidebarEmptyGroupsFixture, baseRows: Int) async throws {
        let session = fixture.session
        let outline = try fixture.sidebarOutline()
        let worktreePath = fixture.root.appending(path: "wt-side").path

        _ = try await fixture.runnerA.run(["branch", "wt-side"])
        _ = try await fixture.runnerA.run(["worktree", "add", "-q", worktreePath, "wt-side"])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: fixture.window) {
            session.worktrees.others.count == 1
                && outline.numberOfRows == baseRows + 3
                && Self.visibleSectionChildCounts(in: outline) == [6, 2, 0, 1, 1]
        }

        let worktree = try #require(session.worktrees.others.first)
        session.showWorktree(worktree.path)
        #expect(session.activeView == .worktree && session.worktrees.selected == worktree)
        #expect(fixture.controller.makeSidebarView().deleteCommand == nil)

        // 移除唯一其他工作树后 Worktrees 隐藏，本地分支仍留在 Branches
        _ = try await fixture.runnerA.run(["worktree", "remove", "--force", worktreePath])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: fixture.window) {
            session.worktrees.others.isEmpty
                && outline.numberOfRows == baseRows + 1
                && Self.visibleSectionChildCounts(in: outline) == [6, 2, 0, 1]
        }

        #expect(session.activeView == .worktree && session.worktrees.isLoaded && session.worktrees.selected == nil)
        #expect(fixture.controller.makeSidebarView().deleteCommand == nil)

        _ = try await fixture.runnerA.run(["branch", "-q", "-D", "wt-side"])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: fixture.window) {
            outline.numberOfRows == baseRows && Self.visibleSectionChildCounts(in: outline) == [6, 1, 0, 1]
        }

        fixture.controller.showWorkingCopy()
    }

    /// 验证三组同时存在时的过滤态标题保留、清空过滤恢复，以及切仓 `A → B → A` 的隐藏与折叠态恢复。
    private func expectFilteringAndRepositorySwitch(in fixture: SidebarEmptyGroupsFixture, baseRows: Int) async throws {
        let session = fixture.session
        let outlineA = try fixture.sidebarOutline()
        let worktreePath = fixture.root.appending(path: "wt-other").path

        // 为仓库 A 同时准备已归档分支、子模块与其他工作树，共 7 个分组：[6, 2, 1, 0, 1, 1, 1]
        _ = try await fixture.runnerA.run(["branch", "archived-item"])
        _ = try await fixture.runnerA.run([
            "-c", "protocol.file.allow=always", "submodule", "add", "-q", fixture.submoduleSource.path, "deps/pkg",
        ])
        _ = try await fixture.runnerA.run(["branch", "wt-other"])
        _ = try await fixture.runnerA.run(["worktree", "add", "-q", worktreePath, "wt-other"])
        await Self.fullRefresh(session)

        let archivedBranch = try #require(session.history.branches.first { $0.id == "refs/heads/archived-item" })
        session.setArchived(true, branches: [archivedBranch])
        await Self.settleWrite(in: session)

        let populatedRows = baseRows + 7
        await Self.waitLayout(in: fixture.window) {
            outlineA.numberOfRows == populatedRows
                && Self.visibleSectionChildCounts(in: outlineA) == [6, 2, 1, 0, 1, 1, 1]
        }

        // 过滤无命中时三组底集非空、过滤后条目为空且 `displayedRows` 保留三组标题；清空过滤后全部条目恢复
        try Self.expectFilteringBehavior(in: fixture, expectedPopulatedRows: populatedRows)

        // 记录仓库 A 的 Worktrees 折叠态，切换到空仓库 B 再切回 A 验证显隐与展开态沿用
        let expansion = SidebarExpansion()
        expansion.load(fixture.locationA, defaults: .standard)
        expansion.binding(for: .worktrees, filtering: false).wrappedValue = false

        fixture.controller.display(fixture.locationB)
        await Self.waitForSidebarRefresh(in: session)

        let outlineB = try fixture.sidebarOutline()
        await Self.waitLayout(in: fixture.window) {
            outlineB.numberOfRows == baseRows && Self.visibleSectionChildCounts(in: outlineB) == [6, 1, 0, 1]
        }

        // 空仓库在过滤态下仍保持只有四个常驻分组，不出现空三组标题
        session.activeView = .history
        session.history.selectedReferences = ["refs/heads/main"]
        let emptyFiltered = fixture.makeSidebarView(filterText: "zzz-no-match")
        #expect(emptyFiltered.isFiltering && emptyFiltered.selectionState.rows.count == 11)
        #expect(emptyFiltered.archivedReferences.isEmpty && emptyFiltered.filteredSubmodules.isEmpty)
        #expect(emptyFiltered.filteredWorktrees.isEmpty)

        // 切回仓库 A 后三组重新出现，并沿用已保存的 Worktrees 折叠态（最后一组收起，可见子项为 0）
        fixture.controller.display(fixture.locationA)
        await Self.waitForSidebarRefresh(in: session)

        let outlineReturnedA = try fixture.sidebarOutline()
        await Self.waitLayout(in: fixture.window) {
            outlineReturnedA.numberOfRows == populatedRows - 1
                && Self.visibleSectionChildCounts(in: outlineReturnedA) == [6, 2, 1, 0, 1, 1, 0]
        }
    }

    /// 场景一：仅剩一个顶层已归档分支且下方无可选行，删除后隐藏分组并向上接替最后的常规分支。
    private func expectTopLevelArchivedVanish(
        in controller: RepositoryWindowController,
        window: NSWindow,
        outline: NSOutlineView
    ) async throws {
        let session = controller.session
        let runner = try #require(session.runner)

        _ = try await runner.run(["branch", "beta"])
        _ = try await runner.run(["branch", "old"])
        await Self.fullRefresh(session)

        let oldBranch = try #require(session.history.branches.first { $0.id == "refs/heads/old" })
        session.setArchived(true, branches: [oldBranch])
        await Self.settleWrite(in: session)

        let previous = outline.selectedRowIndexes
        session.activeView = .history
        session.history.selectedReferences = ["refs/heads/old"]

        await Self.waitLayout(in: window) {
            outline.selectedRowIndexes != previous && Self.visibleSectionChildCounts(in: outline) == [6, 2, 1, 0, 1]
        }

        #expect(controller.makeSidebarView().selectionState.rows.count == outline.numberOfRows)

        _ = try await runner.run(["branch", "-q", "-D", "old"])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: window) {
            session.history.selectedReferences == ["refs/heads/beta"]
                && Self.visibleSectionChildCounts(in: outline) == [6, 2, 0, 1]
        }
    }

    /// 场景二：文件夹内唯一已归档分支位于展开的 `Tags` 分组上方，删除后精准落到第二枚标签 `v2`。
    private func expectNestedArchivedVanish(
        in session: RepositorySession,
        window: NSWindow,
        outline: NSOutlineView
    ) async throws {
        let runner = try #require(session.runner)

        _ = try await runner.run(["tag", "v1"])
        _ = try await runner.run(["tag", "v2"])
        _ = try await runner.run(["branch", "archive/old"])
        await Self.fullRefresh(session)

        let nestedOld = try #require(session.history.branches.first { $0.id == "refs/heads/archive/old" })
        session.setArchived(true, branches: [nestedOld])
        await Self.settleWrite(in: session)

        // 先定位到标签 v1 以在实时侧边栏中展开 Tags 分组，再定位到文件夹内的归档分支
        session.activeView = .history
        session.history.reveal(["refs/tags/v1"])

        await Self.waitLayout(in: window) {
            Self.visibleSectionChildCounts(in: outline) == [6, 2, 1, 2, 1]
        }

        let previous = outline.selectedRowIndexes
        session.activeView = .history
        session.history.reveal(["refs/heads/archive/old"])

        await Self.waitLayout(in: window) {
            outline.selectedRowIndexes != previous && outline.numberOfRows == 18
        }

        let beforeRows = outline.numberOfRows

        _ = try await runner.run(["branch", "-q", "-D", "archive/old"])
        await Self.fullRefresh(session)

        await Self.waitLayout(in: window) {
            session.history.selectedReferences == ["refs/tags/v2"]
                && outline.numberOfRows == beforeRows - 3
                && Self.visibleSectionChildCounts(in: outline) == [6, 2, 2, 1]
        }
    }
}

// MARK: - Helpers

extension RepositorySidebarViewTests {
    /// 在 `StandardPreferences` 锁保护下执行测试，退出时先还原侧边栏展开态偏好再释放锁。
    private static func withIsolatedSidebarExpansion(_ body: () async throws -> Void) async throws {
        await StandardPreferences.acquire()
        let savedExpansion = UserDefaults.standard.object(forKey: SidebarExpansion.storageKey)

        defer {
            UserDefaults.standard.set(savedExpansion, forKey: SidebarExpansion.storageKey)
            StandardPreferences.release()
        }

        try await body()
    }

    /// 等待工作区、历史、子模块、工作树与嵌套仓库全部读取完成。
    static func waitForSidebarRefresh(in session: RepositorySession) async {
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }
        await untilFinished { session.submodules.activeTasks }
        await session.worktrees.waitForRefresh()
        await session.nestedRepositories.waitForRefresh()
    }

    /// 发起完整刷新并等待侧边栏依赖的快照全部就绪。
    private static func fullRefresh(_ session: RepositorySession) async {
        session.refresh(full: true)
        await waitForSidebarRefresh(in: session)
    }

    /// 等待当前写操作及随后的完整刷新与引用快照全部完成。
    private static func settleWrite(in session: RepositorySession) async {
        await session.writeTask?.value
        await waitForSidebarRefresh(in: session)
    }

    /// 每次轮询前驱动窗口完成一次子树排版，直到条件成立。
    private static func waitLayout(in window: NSWindow, until condition: @escaping () -> Bool) async {
        await until {
            window.contentView?.layoutSubtreeIfNeeded()
            return condition()
        }
    }

    /// 按顺序列出侧边栏每个顶层分组当前可见的直接子行数；收起的分组记为 0。
    private static func visibleSectionChildCounts(in outline: NSOutlineView) -> [Int] {
        let count = outline.numberOfChildren(ofItem: nil)

        return (0 ..< count).map { index in
            let section = outline.child(index, ofItem: nil)

            guard outline.isItemExpanded(section) else {
                return 0
            }

            return outline.numberOfChildren(ofItem: section)
        }
    }

    /// 核对包含三类内容的仓库在无命中过滤、单项命中过滤与清空过滤三种状态下的分组保留与条目过滤规则。
    private static func expectFilteringBehavior(
        in fixture: SidebarEmptyGroupsFixture,
        expectedPopulatedRows: Int
    ) throws {
        let session = fixture.session
        session.activeView = .history
        session.history.selectedReferences = ["refs/heads/main"]

        // 无命中过滤：底集均非空、过滤结果为空，但 `displayedRows` 保留 7 个分组标题（共 14 行，含 Workspace 6 项与无远端占位）
        let unmatched = fixture.makeSidebarView(filterText: "zzz-no-match")
        #expect(unmatched.isFiltering && unmatched.selectionState.rows.count == 14)
        #expect(unmatched.archivedReferences.map(\.name) == ["archived-item"])
        #expect(unmatched.branchNodes(unmatched.archivedReferences, scope: "archived").isEmpty)
        #expect(session.submodules.items.map(\.path) == ["deps/pkg"] && unmatched.filteredSubmodules.isEmpty)
        #expect(session.worktrees.others.count == 1 && unmatched.filteredWorktrees.isEmpty)

        // 命中归档分支：仅归档分支匹配，子模块与工作树过滤结果为空
        let matched = fixture.makeSidebarView(filterText: "archived-item")
        #expect(matched.branchNodes(matched.archivedReferences, scope: "archived").map(\.name) == ["archived-item"])
        #expect(matched.filteredSubmodules.isEmpty && matched.filteredWorktrees.isEmpty)

        // 清空过滤后：全部条目恢复，行号映射与大纲总行数一致
        let cleared = fixture.makeSidebarView(filterText: "")
        #expect(!cleared.isFiltering)
        #expect(cleared.branchNodes(cleared.archivedReferences, scope: "archived").map(\.name) == ["archived-item"])
        #expect(cleared.filteredSubmodules.map(\.path) == ["deps/pkg"] && cleared.filteredWorktrees.count == 1)
        #expect(cleared.selectionState.rows.count == expectedPopulatedRows)

        fixture.controller.showWorkingCopy()
    }
}

// MARK: - SidebarEmptyGroupsFixture

/// 为侧边栏空分组测试提供双仓库切换环境（`repoA`、`repoB`）与子模块源仓库。
@MainActor
private struct SidebarEmptyGroupsFixture {
    /// 隔离临时根目录。
    let root: URL

    /// 仓库 A 的位置与执行器、空仓库 B 的位置，以及子模块源仓库目录。
    let locationA: RepositoryLocation
    let runnerA: GitRunner
    let locationB: RepositoryLocation
    let submoduleSource: URL

    /// 窗口协调者、控制器与窗口实例。
    let coordinator: SpookyApplicationController
    let controller: RepositoryWindowController
    let window: NSWindow

    /// 本窗口独有的偏好域与工具栏标识。
    let defaults: UserDefaults
    let toolbarIdentifier: String

    /// 当前窗口会话。
    var session: RepositorySession { controller.session }

    /// 构造含双仓库与子模块源仓的隔离窗口并打开仓库 A。
    static func make() async throws -> Self {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        let identifier = "spooky-sidebar-empty-groups-" + UUID().uuidString
        var coordinator: SpookyApplicationController? = nil
        var controller: RepositoryWindowController? = nil
        var handedOff = false

        defer {
            if !handedOff {
                cleanUp(root: root, toolbarIdentifier: identifier, coordinator: coordinator, controller: controller)
            }
        }

        let repoA = root.appending(path: "repo-a", directoryHint: .isDirectory)
        let repoB = root.appending(path: "repo-b", directoryHint: .isDirectory)
        let submoduleSource = root.appending(path: "submodule-source", directoryHint: .isDirectory)

        let runnerA = try await createCommittedRepo(at: repoA, file: "a.txt")
        let runnerB = try await createCommittedRepo(at: repoB, file: "b.txt")
        _ = try await createCommittedRepo(at: submoduleSource, file: "lib.txt")

        let locationA = RepositoryLocation.local(path: repoA.path)
        let locationB = RepositoryLocation.local(path: repoB.path)
        let runners = [locationA: runnerA, locationB: runnerB]

        let defaults = try #require(UserDefaults(suiteName: root.appending(path: "defaults").path))
        let appCoordinator = SpookyApplicationController(
            bookmarks: RepositoryBookmarks(defaults: defaults),
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        coordinator = appCoordinator

        let windowController = RepositoryWindowController(
            coordinator: appCoordinator,
            session: RepositorySession(
                makeRunner: { runners[$0] ?? runnerA },
                engine: SpookyEngine(fileWatcher: NoopFileWatcher())
            ),
            toolbarIdentifier: NSToolbar.Identifier(identifier),
            toolbarButtons: appCoordinator.engine.toolbarButtons,
            sidebarDefaults: defaults
        )
        controller = windowController

        let window = try #require(windowController.window)
        window.setFrameAutosaveName("")
        window.setContentSize(NSSize(width: 1200, height: 900))

        windowController.display(locationA)
        await RepositorySidebarViewTests.waitForSidebarRefresh(in: windowController.session)

        handedOff = true

        return Self(
            root: root,
            locationA: locationA,
            runnerA: runnerA,
            locationB: locationB,
            submoduleSource: submoduleSource,
            coordinator: appCoordinator,
            controller: windowController,
            window: window,
            defaults: defaults,
            toolbarIdentifier: identifier
        )
    }

    /// 在指定目录初始化含单个提交的隔离仓库。
    private static func createCommittedRepo(at directory: URL, file: String) async throws -> GitRunner {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        try Data("seed\n".utf8).write(to: directory.appending(path: file))
        _ = try await runner.run(["add", file])
        _ = try await runner.run(["commit", "-q", "-m", "initial"])

        return runner
    }

    /// 关闭已有窗口并清理临时目录与工具栏偏好。
    private static func cleanUp(
        root: URL,
        toolbarIdentifier: String,
        coordinator: SpookyApplicationController?,
        controller: RepositoryWindowController?
    ) {
        for openWindow in (coordinator?.windows ?? []) + (controller.map { [$0] } ?? []) {
            openWindow.session.close()
            openWindow.window?.close()
        }

        try? FileManager.default.removeItem(at: root)
        UserDefaults.standard.removeObject(forKey: "NSToolbar Configuration " + toolbarIdentifier)
    }

    /// 构造带指定初始过滤词的侧边栏视图快照，供验证过滤态下的列表与行映射行为。
    func makeSidebarView(filterText: String) -> RepositorySidebarView {
        RepositorySidebarView(
            session: session,
            selectionChanged: { },
            openTerminal: { },
            revealFinder: { },
            copyPath: { },
            request: { _ in },
            showActivity: { },
            defaults: defaults,
            filterText: filterText
        )
    }

    /// 取出当前窗口侧边栏对应的大纲视图。
    func sidebarOutline() throws -> NSOutlineView {
        let view = try #require(controller.sidebarController?.view)
        return try #require(RepositorySidebarViewTests.outline(in: view))
    }

    /// 关闭窗口并清理临时目录与工具栏偏好。
    func close() {
        Self.cleanUp(root: root, toolbarIdentifier: toolbarIdentifier, coordinator: coordinator, controller: controller)
    }
}
