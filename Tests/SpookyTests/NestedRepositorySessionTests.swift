import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - NestedRepositorySessionTests

/// 核对嵌套仓库会话发现边界、侧边栏显隐与收起态持久化、只读详情、打开转发、导航恢复及缺失空状态。
@MainActor
struct NestedRepositorySessionTests {
    /// 同一隔离仓库依次验证：完整刷新发现（含 `.gitignore` 非隐藏嵌套仓）、排除子模块与内部工作树、跳过隐藏目录、
    /// Activity 只读记账、Finder 与悬停提示、三种打开目标透传、切仓回落 `.history`、删除后缺失态及收起态持久化。
    @Test("嵌套仓库会话发现、打开转发、缺失态与收起态持久化")
    func sessionDiscoveryOpenAndLifecycle() async throws {
        let fixture = try await NestedRepositoryFixture.makeWithVariants()
        defer { fixture.cleanup() }

        let session = fixture.session

        // 完整刷新后发现顶层、多级与被 `.gitignore` 忽略的非隐藏嵌套仓，排除子模块、内部工作树与隐藏目录
        session.refresh(full: true)
        await session.waitForRefresh()
        await session.nestedRepositories.waitForRefresh()

        #expect(session.nestedRepositories.isLoaded)
        #expect(session.nestedRepositories.failure == nil)
        #expect(
            session.nestedRepositories.items.map(\.relativePath)
                == ["packages/tool", "subrepo", "vendor/ignored-repo"]
        )

        let subrepo = try #require(session.nestedRepositories.items.first { $0.relativePath == "subrepo" })
        let tool = try #require(session.nestedRepositories.items.first { $0.relativePath == "packages/tool" })

        #expect(subrepo.head != nil)
        #expect(subrepo.branchName == "main")
        #expect(tool.head != nil)
        #expect(tool.branch == nil)

        // 手动完整刷新将嵌套仓库扫描记入 Activity，且读取操作标题本地化非空
        let readTitle = OperationLocalizer.title(of: .read(.nestedRepositories))
        #expect(!readTitle.isEmpty)
        #expect(readTitle != "activity.read.nestedRepositories")
        #expect(
            session.activities.items.contains {
                $0.operation == .read(.nestedRepositories) && $0.repository == fixture.location
            }
        )

        // Finder 路径、位置换算与本机 / 远端悬停提示一致
        #expect(session.location(of: subrepo) == .local(path: subrepo.path))
        #expect(session.canShowInFinder(subrepo))
        #expect(
            session.finderURL(of: subrepo)?.standardizedFileURL.path
                == URL(filePath: fixture.repository.path + "/subrepo").standardizedFileURL.path
        )
        #expect(session.finderUnavailableTip(of: subrepo) == nil)

        let localTooltip = RepositorySidebarView.tooltip(of: tool, in: fixture.location)
        #expect(localTooltip.contains("packages/tool"))
        #expect(localTooltip.contains(tool.path))

        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/app")
        let remoteNested = NestedRepository(relativePath: "packages/tool", path: "/srv/app/packages/tool")
        let remoteTooltip = RepositorySidebarView.tooltip(of: remoteNested, in: remoteLocation)
        #expect(
            RepositorySession.location(of: remoteNested, in: remoteLocation)
                == .remote(host: "devbox", path: "/srv/app/packages/tool")
        )
        #expect(remoteTooltip.contains("devbox:/srv/app/packages/tool"))

        // 三种打开目标（当前窗口、新标签页、新窗口）统一透传给 onOpenRepository
        var opened: [(RepositoryLocation, RepositoryOpenTarget)] = []
        session.onOpenRepository = { opened.append(($0, $1)) }

        session.open(tool, in: .currentWindow)
        session.open(tool, in: .newTab)
        session.open(tool, in: .newWindow)

        let expectedLocation = RepositoryLocation.local(path: tool.path)
        #expect(opened.count == 3)
        #expect(opened[0].0 == expectedLocation && opened[0].1 == .currentWindow)
        #expect(opened[1].0 == expectedLocation && opened[1].1 == .newTab)
        #expect(opened[2].0 == expectedLocation && opened[2].1 == .newWindow)

        // 选中嵌套仓库详情后，切仓缓存状态按既定规则回落到 .history
        session.showNestedRepository(tool.relativePath)
        #expect(session.activeView == .nestedRepository)
        #expect(session.nestedRepositories.selectedPath == "packages/tool")
        #expect(session.nestedRepositories.selected == tool)
        #expect(session.captureViewState().activeView == .history)

        // SidebarRefTree 按相对路径匹配过滤，且 SidebarExpansion 持久化收起态并在过滤时强制展开
        let matched = session.nestedRepositories.items.filter {
            SidebarRefTree.matches($0.relativePath, filter: "tool")
        }
        #expect(matched.map(\.relativePath) == ["packages/tool"])

        try Self.expectSidebarExpansionPersistence(for: fixture.location, in: fixture.root)

        // 外部删除已选中的嵌套仓库并刷新后，详情进入缺失空状态
        try FileManager.default.removeItem(at: fixture.repository.appending(path: "packages/tool"))
        session.refresh(full: true)
        await session.waitForRefresh()
        await session.nestedRepositories.waitForRefresh()

        #expect(session.nestedRepositories.isLoaded)
        #expect(session.nestedRepositories.selectedPath == "packages/tool")
        #expect(session.nestedRepositories.selected == nil)
        #expect(session.nestedRepositories.items.map(\.relativePath) == ["subrepo", "vendor/ignored-repo"])
    }

    /// 同一仓库窗口依次验证：无嵌套仓库时侧边栏不显示分组、新增后显示、单击详情与副标题、搜索框禁用、
    /// ⌘⌫ 不触发删除、`ViewReference` / `spooky://` 往返、后退 / 前进与窗口恢复。
    @Test("仓库窗口侧边栏分组显隐、详情副标题与导航恢复")
    func windowSidebarDetailAndNavigation() async throws {
        let fixture = try await NavigationTests.makeWindow(isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let session = controller.session
        let window = try #require(controller.window)
        window.setFrameAutosaveName("")
        window.setContentSize(NSSize(width: 1200, height: 900))

        await untilFinished { session.history.activeTasks }
        await session.waitForRefresh()
        await session.nestedRepositories.waitForRefresh()

        // 仓库无嵌套仓库时不展示 Nested Repositories 分组
        #expect(session.nestedRepositories.items.isEmpty)

        let sidebarView = try #require(controller.sidebarController?.view)
        let outline = try #require(RepositorySidebarViewTests.outline(in: sidebarView))
        window.contentView?.layoutSubtreeIfNeeded()
        let emptyRowCount = outline.numberOfRows

        // 新建两个嵌套仓库并完整刷新后，侧边栏增加 1 行分组标题与 2 行嵌套仓库条目
        try await NestedRepositoryFixture.createCommittedRepo(
            at: fixture.directory.appending(path: "alpha")
        )
        try await NestedRepositoryFixture.createCommittedRepo(
            at: fixture.directory.appending(path: "packages/tool")
        )

        session.refresh(full: true)
        await session.waitForRefresh()
        await session.nestedRepositories.waitForRefresh()
        #expect(session.nestedRepositories.items.map(\.relativePath) == ["alpha", "packages/tool"])

        await until {
            window.contentView?.layoutSubtreeIfNeeded()
            return outline.numberOfRows == emptyRowCount + 3
        }

        // 侧边栏选中嵌套仓库行切换到只读详情，副标题更新、工具栏搜索禁用且 ⌘⌫ 无删除动作
        let sidebar = controller.makeSidebarView()
        sidebar.selection.wrappedValue = [RepositorySidebarView.nestedRepositoryRowPrefix + "packages/tool"]

        #expect(session.activeView == .nestedRepository)
        #expect(sidebar.selectedItems == [RepositorySidebarView.nestedRepositoryRowPrefix + "packages/tool"])
        #expect(sidebar.deleteCommand == nil)
        #expect(!controller.isSearchEnabled)
        #expect(
            controller.repositorySubtitle
                == AppLocalization.text("nestedRepository.subtitle", "packages/tool")
        )

        let expectedReference = ViewReference.repository(
            fixture.location,
            .nestedRepository(path: "packages/tool")
        )
        #expect(controller.currentReference == expectedReference)

        // ViewReference 与 spooky:// 外部链接往返一致
        let parsedReference = try ViewReference.parse(expectedReference.string)
        #expect(parsedReference == expectedReference)

        let openURL = try SpookyURL
            .open(fixture.location, .nestedRepository(path: "packages/tool"))
            .validatedURL()
        let parsedURL = try SpookyURL.parse(openURL)
        #expect(parsedURL == .open(fixture.location, .nestedRepository(path: "packages/tool")))

        // 后退、前进与按视图引用直达均回到目标嵌套仓库详情
        controller.showWorkingCopy()
        #expect(session.activeView == .workingCopy)

        controller.navigateBack()
        #expect(session.activeView == .nestedRepository)
        #expect(session.nestedRepositories.selectedPath == "packages/tool")

        controller.navigateForward()
        #expect(session.activeView == .workingCopy)

        controller.show(expectedReference)
        #expect(session.activeView == .nestedRepository)
        #expect(session.nestedRepositories.selectedPath == "packages/tool")

        // 窗口恢复编码与反序列化后仍落回同一个嵌套仓库详情视图
        try await Self.expectWindowRestoration(
            of: controller,
            directory: fixture.directory,
            coordinator: fixture.coordinator
        )
    }
}

// MARK: - Helpers

extension NestedRepositorySessionTests {
    /// 核对 `SidebarExpansion` 持久化 `.nestedRepositories` 分组收起态，并在过滤时保持展开。
    private static func expectSidebarExpansionPersistence(
        for location: RepositoryLocation,
        in root: URL
    ) throws {
        let suitePath = root.appending(path: "sidebar-expansion-defaults").path
        let defaults = try #require(UserDefaults(suiteName: suitePath))

        let expansion = SidebarExpansion()
        expansion.load(location, defaults: defaults)

        #expect(expansion.binding(for: .nestedRepositories, filtering: false).wrappedValue)

        // 收起后过滤态仍强制展开，非过滤态保持收起
        expansion.binding(for: .nestedRepositories, filtering: false).wrappedValue = false
        #expect(!expansion.binding(for: .nestedRepositories, filtering: false).wrappedValue)
        #expect(expansion.binding(for: .nestedRepositories, filtering: true).wrappedValue)

        // 重新载入同一仓库偏好后收起态继续保留
        let reloaded = SidebarExpansion()
        reloaded.load(location, defaults: defaults)
        #expect(!reloaded.binding(for: .nestedRepositories, filtering: false).wrappedValue)
        #expect(reloaded.binding(for: .nestedRepositories, filtering: true).wrappedValue)
    }

    /// 核对窗口恢复编码与反序列化回到嵌套仓库详情视图。
    private static func expectWindowRestoration(
        of controller: RepositoryWindowController,
        directory: URL,
        coordinator: SpookyApplicationController
    ) async throws {
        let archiver = NSKeyedArchiver(requiringSecureCoding: true)
        try controller.window(#require(controller.window), willEncodeRestorableState: archiver)
        archiver.finishEncoding()

        let state = try NSKeyedUnarchiver(forReadingFrom: archiver.encodedData)
        let restoredWindow = try #require(coordinator.restoreWindow(from: state))
        let restoredController = try #require(restoredWindow.windowController as? RepositoryWindowController)

        await until { restoredController.openingRequest == nil }

        let resolved = try #require(realpath(directory.path, nil))
        defer { free(resolved) }

        let canonicalLocation = RepositoryLocation.local(path: String(cString: resolved))
        #expect(
            restoredController.currentReference
                == .repository(canonicalLocation, .nestedRepository(path: "packages/tool"))
        )
    }
}

// MARK: - NestedRepositoryFixture

/// 构造包含普通嵌套仓、忽略嵌套仓、隐藏目录仓、子模块与内部工作树的隔离测试仓库。
@MainActor
private struct NestedRepositoryFixture {
    /// 临时测试根目录。
    let root: URL

    /// 宿主仓库目录。
    let repository: URL

    /// 宿主仓库位置。
    let location: RepositoryLocation

    /// 宿主仓库会话。
    let session: RepositorySession

    /// 构建包含全部正反例边界的测试仓库并打开会话。
    static func makeWithVariants() async throws -> Self {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        let repository = root.appending(path: "host-repo")
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: false)

        let location = RepositoryLocation.local(path: repository.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        // 写入 `.gitignore` 忽略 `vendor/`，验证被忽略的非隐藏嵌套仓仍会被发现
        try Data("vendor/\n".utf8).write(to: repository.appending(path: ".gitignore"))
        _ = try await runner.run(["add", ".gitignore"])
        _ = try await runner.run(["commit", "-q", "-m", "initial"])

        // 1. 顶层普通嵌套仓库（带 main 分支提交）
        try await createCommittedRepo(at: repository.appending(path: "subrepo"))

        // 2. 多级目录嵌套仓库（分离 HEAD）
        let toolDir = repository.appending(path: "packages/tool")
        let toolRunner = try await createCommittedRepo(at: toolDir)
        _ = try await toolRunner.run(["checkout", "--detach", "-q", "HEAD"])

        // 3. 被 `.gitignore` 忽略的非隐藏嵌套仓库
        try await createCommittedRepo(at: repository.appending(path: "vendor/ignored-repo"))

        // 4. 隐藏目录内的仓库（必须跳过）
        try await createCommittedRepo(at: repository.appending(path: ".hidden/secret-repo"))

        // 5. 已登记子模块（必须排除）
        let submoduleSource = root.appending(path: "submodule-origin")
        try await createCommittedRepo(at: submoduleSource)
        _ = try await runner.run([
            "-c", "protocol.file.allow=always",
            "submodule", "add", "-q",
            submoduleSource.path,
            "deps/lib",
        ])

        // 6. 位于宿主仓库内部的链接工作树（必须排除）
        _ = try await runner.run(["branch", "wt-branch"])
        _ = try await runner.run([
            "worktree", "add", "-q",
            repository.appending(path: "wt-inside").path,
            "wt-branch",
        ])

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.display(location)

        return Self(root: root, repository: repository, location: location, session: session)
    }

    /// 在指定目录初始化带一次初始提交的隔离仓库。
    @discardableResult
    static func createCommittedRepo(at directory: URL) async throws -> GitRunner {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        try Data("seed\n".utf8).write(to: directory.appending(path: "README.md"))
        _ = try await runner.run(["add", "README.md"])
        _ = try await runner.run(["commit", "-q", "-m", "seed"])
        return runner
    }

    /// 关闭会话并清理临时目录。
    func cleanup() {
        session.close()
        try? FileManager.default.removeItem(at: root)
    }
}
