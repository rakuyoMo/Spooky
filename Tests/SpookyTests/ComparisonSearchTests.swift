import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - ComparisonSearchTests

/// 验证版本比较状态、分支整理与 PR/MR 右上角搜索菜单、过滤、补全、稳定摘要与 Tab 联动规则。
@MainActor
struct ComparisonSearchTests {
    /// `RevisionComparisonState` 的提交搜索与变更集搜索互不干扰、`unfilteredCommits` 与已读补丁在提交过滤时保持稳定。
    @Test("比较状态的提交搜索与变更集搜索独立且稳定保留未过滤提交")
    func comparisonStateIndependentSearch() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        let (baseID, targetID) = try await prepareComparisonRepository(in: directory, runner: runner)

        let comparison = RevisionComparisonState()
        defer { comparison.close() }

        let persistence = InMemoryPersistence()
        persistence.set(0, forKey: "historyAutoExpand")
        comparison.persistence = persistence

        comparison.open(
            base: RevisionComparisonState.Side(id: baseID, title: "main"),
            target: RevisionComparisonState.Side(id: targetID, title: "feature"),
            runner: runner
        )
        await until { !comparison.isLoadingCommits && !comparison.isLoadingChanges }

        let allSubjects = comparison.commits.map(\.subject)
        #expect(allSubjects == ["fix: beta UI", "feat: alpha core"])
        #expect(comparison.unfilteredCommits == comparison.commits)

        // 先按文件名过滤变更集并全部展开，提交列表与未过滤缓存保持不变
        comparison.fileSearchKind = .fileName
        comparison.fileSearchText = "UI"
        #expect(comparison.hasActiveFileSearch)
        #expect(comparison.filteredChanges.map(\.path) == ["Sources/UIView.swift"])

        comparison.expandAll(true)
        #expect(comparison.allItemsExpanded)
        await until { comparison.diffs["Sources/UIView.swift"] != nil }

        // 再按提交作者过滤提交，不影响变更集、已读补丁与 fileSearchText
        comparison.setSearchScope(.author)
        comparison.setSearchText("Alice")
        comparison.reloadCommits()
        await until { !comparison.isLoadingCommits }

        #expect(comparison.hasActiveCommitSearch)
        #expect(comparison.commits.map(\.subject) == ["feat: alpha core"])
        #expect(comparison.unfilteredCommits.map(\.subject) == allSubjects)
        #expect(comparison.fileSearchKind == .fileName)
        #expect(comparison.fileSearchText == "UI")
        #expect(comparison.filteredChanges.map(\.path) == ["Sources/UIView.swift"])
        #expect(comparison.diffs["Sources/UIView.swift"] != nil)

        // 校验比较范围内的作者、提交人与变更集文件补全
        let authors = await comparison.searchSuggestions(for: .author, matching: "alice@")
        let committers = await comparison.searchSuggestions(for: .committer, matching: "carol")
        let files = await comparison.searchSuggestions(for: .file, matching: "UIView")
        #expect(authors.map(\.name) == ["Alice"])
        #expect(committers.map(\.name) == ["Carol"])
        #expect(files.map(\.text) == ["Sources/UIView.swift"])

        // 清空提交搜索恢复完整提交列表；关闭后全部状态重置
        comparison.clearSearch()
        await until { !comparison.isLoadingCommits }
        #expect(comparison.commits.map(\.subject) == allSubjects)
        #expect(comparison.fileSearchText == "UI")

        comparison.close()
        #expect(comparison.unfilteredCommits.isEmpty)
        #expect(comparison.searchConditions.isEmpty)
        #expect(comparison.fileSearchKind == nil)
        #expect(comparison.fileSearchText.isEmpty)
    }

    /// 分支整理搜索菜单为 “分支 + 提交 + 变更集”，默认按分支名过滤列表且始终可用；单选时可换到提交或变更集范围，
    /// 之后输入自动切 Tab，空搜索切 Tab 同步默认范围且不覆写菜单主动选择；选区不再是单选或重新进入视图时回到分支名范围。
    @Test("分支整理的分支名搜索、搜索菜单、启用条件与 Tab 联动")
    func branchesReviewToolbarSearchAndTabSync() async throws {
        let fixture = try await NavigationTests.makeWindow(isolatesToolbar: true)
        defer { fixture.close() }

        let controller = fixture.controller
        let session = controller.session
        let runner = try #require(session.runner)
        try await prepareComparisonBranches(in: fixture.directory, runner: runner)

        // 再造一个 `origin` 远端分支，核对分支名搜索同时命中本地与远端分支
        let featureSHA = try await RepositoryReferences(runner: runner).resolve("refs/heads/feature")
        _ = try await runner.run(["update-ref", "refs/remotes/origin/fast-track", featureSHA])

        session.refresh(full: true)
        await session.waitForRefresh()
        await untilFinished { session.history.activeTasks }

        controller.showBranchesReview()
        let review = session.branchesReview
        await session.updateBranchesReview(review)
        await until { !review.isComparing }

        let item = try #require(
            WindowChromeTests.item(RepositoryToolbar.search, in: controller) as? NSSearchToolbarItem
        )
        let searchField = item.searchField

        try await verifyBranchNameSearch(controller: controller, searchField: searchField)
        try await verifyBranchesTabAndMenuInteraction(review: review, searchField: searchField)
        try await verifyBranchNameScopeFallback(controller: controller, searchField: searchField)
    }

    /// PR/MR 搜索菜单为 “提交 + 变更集”，无选中或待获取时禁用，在 `.conversation` 下搜索自动切 `.commits`/`.changeset`。
    @Test("PR/MR 搜索启用条件、菜单与 Tab 自动切换")
    func pullRequestsToolbarSearchAndTabSync() async throws {
        let context = try await makePullRequestWindowFixture()
        defer { context.close() }

        let controller = context.window.controller
        let session = controller.session
        controller.showPullRequests()
        await until { session.pullRequests.isLoaded }

        let item = try #require(
            WindowChromeTests.item(RepositoryToolbar.search, in: controller) as? NSSearchToolbarItem
        )
        let searchField = item.searchField

        // 未选中 PR 时禁用，菜单仍保持 “提交 + 变更集”
        await until {
            !searchField.isEnabled
                && sectionTitles(of: searchField) == [
                    AppLocalization.text("compare.commits"),
                    AppLocalization.text("history.changeset"),
                ]
        }
        #expect(!searchField.isEnabled)
        #expect(sectionTitles(of: searchField) == [
            AppLocalization.text("compare.commits"),
            AppLocalization.text("history.changeset"),
        ])

        // 选中源分支不在仓库里的 PR 时禁用
        session.selectPullRequest(context.needsFetchID)
        await until { session.pullRequests.detail?.id == context.needsFetchID && session.pullRequests.needsFetch }
        #expect(!searchField.isEnabled)

        // 选中本地已有源分支的 PR 后启用，并在 `.conversation` 下搜提交/变更集自动切 Tab
        session.selectPullRequest(context.readyID)
        await until {
            session.pullRequests.detail?.id == context.readyID
                && !session.pullRequests.needsFetch
                && session.pullRequests.comparison.isActive
                && !session.pullRequests.comparison.isLoadingCommits
                && !session.pullRequests.comparison.isLoadingChanges
        }

        try await verifyPullRequestTabSwitching(session: session, searchField: searchField)
    }
}

// MARK: - Helpers

extension ComparisonSearchTests {
    /// 构建包含两次提交的 `main` → `feature` 比较仓库，返回 `(base, target)` 哈希。
    private func prepareComparisonRepository(in directory: URL, runner: GitRunner) async throws -> (String, String) {
        try Data("base\n".utf8).write(to: directory.appending(path: "README.md"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])
        let baseID = try await RepositoryReferences(runner: runner).resolve("HEAD")

        _ = try await runner.run(["switch", "-q", "-c", "feature"])
        try FileManager.default.createDirectory(
            at: directory.appending(path: "Sources"),
            withIntermediateDirectories: true
        )
        try Data("core\n".utf8).write(to: directory.appending(path: "Sources/Core.swift"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run([
            "commit",
            "-q",
            "-m",
            "feat: alpha core",
            "--author=Alice <alice@example.invalid>",
        ])

        try Data("ui\n".utf8).write(to: directory.appending(path: "Sources/UIView.swift"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run([
            "-c",
            "user.name=Carol",
            "-c",
            "user.email=carol@example.invalid",
            "commit",
            "-q",
            "-m",
            "fix: beta UI",
            "--author=Bob <bob@example.invalid>",
        ])

        let targetID = try await RepositoryReferences(runner: runner).resolve("HEAD")
        return (baseID, targetID)
    }

    /// 准备含 `feature` 与 `other` 两个分支的仓库现场用于分支整理测试。
    private func prepareComparisonBranches(in directory: URL, runner: GitRunner) async throws {
        _ = try await runner.run(["switch", "-q", "-c", "feature"])
        try Data("alpha\n".utf8).write(to: directory.appending(path: "Alpha.swift"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "feat: alpha"])

        try Data("beta\n".utf8).write(to: directory.appending(path: "Beta.swift"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "fix: beta"])

        _ = try await runner.run(["switch", "-q", "-c", "other", "main"])
        try Data("other\n".utf8).write(to: directory.appending(path: "Other.swift"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "chore: other"])
        _ = try await runner.run(["switch", "-q", "main"])
    }

    /// 核对 PR/MR 详情在 `.conversation` 下搜索提交/变更集自动切 Tab，以及空搜索切 Tab 默认范围联动。
    private func verifyPullRequestTabSwitching(
        session: RepositorySession,
        searchField: NSSearchField
    ) async throws {
        let prs = session.pullRequests
        await until { prs.comparison.isActive && searchField.isEnabled }
        #expect(searchField.isEnabled)
        #expect(prs.page == .conversation)

        // `.conversation` 下输入提交搜索自动切 `.commits` 并实际过滤
        searchField.stringValue = "alpha"
        searchField.sendAction(searchField.action, to: searchField.target)
        #expect(prs.page == .commits)
        #expect(!prs.comparison.showsChangeset)
        await until { !prs.comparison.isLoadingCommits && prs.comparison.commits.count == 1 }
        #expect(prs.comparison.commits.map(\.subject) == ["feat: alpha"])

        // 清空提交搜索并切回 `.conversation`，选择 File Name 后输入非空文本自动切 `.changeset`
        searchField.stringValue = ""
        searchField.sendAction(searchField.action, to: searchField.target)
        await until { !prs.comparison.isLoadingCommits && prs.comparison.commits.count == 2 }
        prs.page = .conversation
        prs.comparison.showsChangeset = false
        await until {
            prs.comparison.fileSearchKind == nil
                && sectionTitles(of: searchField) == [
                    AppLocalization.text("compare.commits"),
                    AppLocalization.text("history.changeset"),
                ]
        }

        try selectMenuItem(titled: HistoryFileSearchKind.fileName.title, in: searchField)
        searchField.stringValue = "Beta"
        searchField.sendAction(searchField.action, to: searchField.target)
        #expect(prs.page == .changeset)
        #expect(prs.comparison.showsChangeset)
        #expect(prs.comparison.filteredChanges.map(\.path) == ["Beta.swift"])

        // 清空变更集搜索后手动切 `.commits` / `.changeset` 自动切换默认范围
        searchField.stringValue = ""
        searchField.sendAction(searchField.action, to: searchField.target)
        prs.page = .commits
        prs.comparison.showsChangeset = false
        await until { prs.comparison.fileSearchKind == nil }
        #expect(prs.comparison.fileSearchKind == nil)

        prs.page = .changeset
        prs.comparison.showsChangeset = true
        await until { prs.comparison.fileSearchKind == .fileName }
        #expect(prs.comparison.fileSearchKind == .fileName)
    }

    /// 构造带本地源分支 PR 与待获取 PR 的窗口现场。
    private func makePullRequestWindowFixture() async throws -> (
        window: NavigationTests.WindowFixture,
        readyID: PullRequestID,
        needsFetchID: PullRequestID,
        close: () -> Void
    ) {
        let host = UUID().uuidString.lowercased() + RequestServer.domain
        let instance = try #require(HostingInstance.gitlab(address: "https://" + host))
        let window = try await NavigationTests.makeWindow(isolatesToolbar: true)
        let runner = try #require(window.controller.session.runner)

        let mainSHA = try await RepositoryReferences(runner: runner).resolve("refs/heads/main")
        try await prepareComparisonBranches(in: window.directory, runner: runner)
        let featureSHA = try await RepositoryReferences(runner: runner).resolve("refs/heads/feature")
        _ = try await runner.run(["remote", "add", "origin", "https://" + host + "/group/project.git"])
        _ = try await runner.run(["update-ref", "refs/remotes/origin/main", mainSHA])

        var ready = RequestServer.Entry(
            iid: 1,
            state: "opened",
            branch: "feature",
            character: "a",
            pipeline: nil
        )
        ready.sha = featureSHA
        let needsFetch = RequestServer.Entry(
            iid: 2,
            state: "opened",
            branch: "missing",
            character: "b",
            pipeline: nil
        )
        RequestServer.install(host, entries: [ready, needsFetch])

        let accounts = HostingAccounts(
            defaults: window.defaults,
            credentials: MemoryCredentials(),
            session: RequestServer.session()
        )
        try accounts.save(
            HostingUser(username: "me", name: nil),
            on: instance,
            authentication: .personalAccessToken,
            token: "t"
        )

        let prs = window.controller.session.pullRequests
        prs.accounts = accounts
        prs.persistence = UserDefaultsPersistence(defaults: window.defaults)

        window.controller.session.refresh(full: true)
        await window.controller.session.waitForRefresh()

        let readyID = PullRequestID(instance: instance, project: "group/project", number: 1)
        let needsFetchID = PullRequestID(instance: instance, project: "group/project", number: 2)

        return (
            window: window,
            readyID: readyID,
            needsFetchID: needsFetchID,
            close: {
                window.close()
                RequestServer.remove(host)
            }
        )
    }

    /// 读取工具栏搜索菜单里的全部节标题。
    private func sectionTitles(of searchField: NSSearchField) -> [String] {
        (searchField.searchMenuTemplate?.items ?? [])
            .filter(\.isSectionHeader)
            .map(\.title)
    }

    /// 触发搜索框菜单中指定标题的菜单项。
    private func selectMenuItem(titled title: String, in searchField: NSSearchField) throws {
        let item = try #require(searchField.searchMenuTemplate?.items.first { $0.title == title })
        let sent = NSApp.sendAction(try #require(item.action), to: item.target, from: item)
        #expect(sent)
    }
}

// MARK: - Branches Review Helpers

extension ComparisonSearchTests {
    /// 核对进入分支整理后的分支名搜索：三节菜单、默认范围与占位、不依赖选区的可用性，
    /// 以及按顺序包含输入字符、不区分大小写地同时过滤本地与远端分支。
    private func verifyBranchNameSearch(
        controller: RepositoryWindowController,
        searchField: NSSearchField
    ) async throws {
        let review = controller.session.branchesReview
        let branchName = AppLocalization.text("review.search.branchName")

        // 进入视图：菜单是 “分支 + 提交 + 变更集” 三节，默认分支名范围，只勾选 “分支名”
        await until {
            searchField.isEnabled
                && sectionTitles(of: searchField) == [
                    AppLocalization.text("branch.group"),
                    AppLocalization.text("compare.commits"),
                    AppLocalization.text("history.changeset"),
                ]
        }

        #expect(review.searchesBranchNames)
        #expect(searchField.placeholderString == branchName)
        #expect(checkedTitles(of: searchField) == [branchName])

        // 没有选区、多选时搜索框仍可用，范围保持分支名
        review.selectedIDs = []
        #expect(controller.isSearchEnabled)

        review.selectedIDs = ["refs/heads/feature", "refs/heads/other"]
        #expect(controller.isSearchEnabled)
        #expect(review.searchesBranchNames)

        // 输入不连续、大小写混合的字符：本地 `feature` 与远端 `origin/fast-track` 都命中，`other` 被滤掉
        review.selectedIDs = ["refs/heads/other"]
        searchField.stringValue = "FAtr"
        searchField.sendAction(searchField.action, to: searchField.target)

        let matched: Set = ["refs/heads/feature", "refs/remotes/origin/fast-track"]
        #expect(review.branchSearchText == "FAtr")
        #expect(visibleBranchIDs(of: review) == matched)

        // 选中的行被滤掉后列表改选第一行，范围仍是分支名
        await until { !review.selectedIDs.isEmpty && review.selectedIDs.isSubset(of: matched) }
        #expect(review.searchesBranchNames)
        #expect(searchField.stringValue == "FAtr")

        // 清空后列表恢复全部分支
        searchField.stringValue = ""
        searchField.sendAction(searchField.action, to: searchField.target)

        #expect(review.branchSearchText.isEmpty)
        #expect(visibleBranchIDs(of: review) == matched.union(["refs/heads/other"]))
    }

    /// 核对单选后从分支名切到提交或变更集范围：文字不带过去、列表过滤保留、切回 “分支名” 显示原文本；
    /// 切走之后菜单主动切范围不覆写、输入自动切 Tab、空搜索切 Tab 恢复默认范围。
    private func verifyBranchesTabAndMenuInteraction(
        review: BranchesReviewState,
        searchField: NSSearchField
    ) async throws {
        // 单选并等比较就绪：选区与比较目标的变化不改变分支名范围
        review.selectedIDs = ["refs/heads/feature"]
        await until {
            review.comparison.isActive
                && !review.comparison.isLoadingCommits
                && !review.comparison.isLoadingChanges
        }

        #expect(review.searchesBranchNames)
        #expect(review.comparison.showsChangeset)

        // 按分支名过滤后，在变更集 Tab 下主动点菜单切换为 Message：搜索框换成提交搜索的文字，列表仍按分支名过滤
        searchField.stringValue = "feat"
        searchField.sendAction(searchField.action, to: searchField.target)
        try selectMenuItem(titled: HistorySearchCondition.Kind.message.title, in: searchField)

        #expect(!review.searchesBranchNames)
        #expect(searchField.stringValue.isEmpty)
        #expect(review.branchSearchText == "feat")
        #expect(visibleBranchIDs(of: review) == ["refs/heads/feature"])
        #expect(checkedTitles(of: searchField) == [HistorySearchCondition.Kind.message.title])

        // 主动选的 Message 不切 Tab，也不被覆写为 .fileName
        await until { review.comparison.primarySearchKind == .message && review.comparison.fileSearchKind == nil }
        #expect(review.comparison.showsChangeset)
        #expect(review.comparison.fileSearchKind == nil)

        // 输入非空提交关键字：自动切到提交 Tab 并过滤提交，同时保留完整 unfilteredCommits
        searchField.stringValue = "alpha"
        searchField.sendAction(searchField.action, to: searchField.target)
        #expect(!review.comparison.showsChangeset)

        await until { !review.comparison.isLoadingCommits && review.comparison.commits.count == 1 }
        #expect(review.comparison.commits.map(\.subject) == ["feat: alpha"])
        #expect(review.comparison.unfilteredCommits.count == 2)

        // 清空提交搜索后手动切到变更集 Tab：自动同步为 .fileName
        searchField.stringValue = ""
        searchField.sendAction(searchField.action, to: searchField.target)
        await until { !review.comparison.isLoadingCommits && review.comparison.commits.count == 2 }

        review.comparison.showsChangeset = true
        await until { review.comparison.fileSearchKind == .fileName }
        #expect(review.comparison.fileSearchKind == .fileName)

        // 在提交 Tab 选 File Name 并输入非空文件名：自动切回变更集 Tab 并过滤变更集
        review.comparison.showsChangeset = false
        await until { review.comparison.fileSearchKind == nil }
        #expect(review.comparison.fileSearchKind == nil)

        try selectMenuItem(titled: HistoryFileSearchKind.fileName.title, in: searchField)
        searchField.stringValue = "Beta"
        searchField.sendAction(searchField.action, to: searchField.target)
        #expect(review.comparison.showsChangeset)
        #expect(review.comparison.filteredChanges.map(\.path) == ["Beta.swift"])

        // 清空搜索后手动切到提交 Tab：自动同步为 nil
        searchField.stringValue = ""
        searchField.sendAction(searchField.action, to: searchField.target)
        review.comparison.showsChangeset = false
        await until { review.comparison.fileSearchKind == nil }
        #expect(review.comparison.fileSearchKind == nil)

        // 切回 “分支名”：搜索框显示保留着的分支名搜索文本
        try selectMenuItem(titled: AppLocalization.text("review.search.branchName"), in: searchField)
        #expect(review.searchesBranchNames)
        #expect(searchField.stringValue == "feat")
        #expect(searchField.placeholderString == AppLocalization.text("review.search.branchName"))
    }

    /// 核对选区不再是单选时回到分支名范围、非单选时点提交范围不生效，以及离开视图再回来时搜索复位。
    private func verifyBranchNameScopeFallback(
        controller: RepositoryWindowController,
        searchField: NSSearchField
    ) async throws {
        let review = controller.session.branchesReview

        // 处在提交范围时多选：回到分支名范围，搜索框保持可用并显示分支名搜索文本
        try selectMenuItem(titled: HistorySearchCondition.Kind.message.title, in: searchField)
        #expect(!review.searchesBranchNames)

        review.selectedIDs = ["refs/heads/feature", "refs/heads/other"]
        #expect(review.searchesBranchNames)
        #expect(controller.isSearchEnabled)
        await until { searchField.stringValue == "feat" }

        // 多选时点提交范围不生效
        try selectMenuItem(titled: HistorySearchCondition.Kind.author.title, in: searchField)
        #expect(review.searchesBranchNames)
        #expect(review.comparison.primarySearchKind == .message)

        // 离开视图再回来：分支名搜索文本清空，范围回到分支名
        controller.showHistory()
        controller.showBranchesReview()

        #expect(review.searchesBranchNames)
        #expect(review.branchSearchText.isEmpty)

        let item = try #require(
            WindowChromeTests.item(RepositoryToolbar.search, in: controller) as? NSSearchToolbarItem
        )
        await until {
            item.searchField.stringValue.isEmpty
                && item.searchField.placeholderString == AppLocalization.text("review.search.branchName")
        }
    }

    /// 表头不筛选时，分支整理列表按当前分支名搜索留下的各行引用名。
    private func visibleBranchIDs(of review: BranchesReviewState) -> Set<String> {
        Set(review.items(conditions: [:], order: BranchesReviewOrder(), staleMonths: 3).map(\.id))
    }

    /// 读取工具栏搜索菜单里勾选着的菜单项标题。
    private func checkedTitles(of searchField: NSSearchField) -> [String] {
        (searchField.searchMenuTemplate?.items ?? [])
            .filter { $0.state == .on }
            .map(\.title)
    }
}
