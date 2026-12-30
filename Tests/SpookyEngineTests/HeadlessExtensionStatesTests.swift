import Foundation
import SpookyDomain
import SpookyServices
import Testing
import TestSupport

// MARK: - HeadlessExtensionStatesTests

/// 验证扩展视图状态机（储藏、引用日志、子模块、工作树、嵌套仓库）经 UniFFI 桥接至 Swift 的契约与 5 类增量标量事件（零墙钟等待）。
@Suite("无头扩展视图状态机契约")
@MainActor
struct HeadlessExtensionStatesTests {
    /// 验证 `RepositoryEngineHandle` 挂载全部 5 个扩展子引擎后发布对应增量事件。
    @Test("句柄扩展子引擎发布全部 5 类扩展增量事件")
    func repositoryHandleEmitsExtensionEvents() async {
        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        let location = RepositoryLocation.local(path: "/tmp/extension-events")
        handle.open(location)

        let stream = handle.events()

        _ = handle.stashes.beginRefresh()
        _ = handle.reflog.showReference("refs/heads/main")
        _ = handle.submodules.beginRefresh()
        _ = handle.worktrees.beginRefresh()
        _ = handle.nestedRepositories.beginRefresh()
        _ = handle.nestedRepositories.setSelectedPath("packages/tool")

        handle.suspendReadsForWriting()
        handle.close()

        var sawStashesUpdated = false
        var sawReflogUpdated = false
        var sawSubmodulesUpdated = false
        var sawWorktreesUpdated = false
        var sawNestedRepositoriesUpdated = false

        for await event in stream {
            switch event {
            case .stashesUpdated(_, let count):
                #expect(count == 0)
                sawStashesUpdated = true

            case .reflogUpdated(_, let entryCount):
                #expect(entryCount == 0)
                sawReflogUpdated = true

            case .submodulesUpdated(_, let count):
                #expect(count == 0)
                sawSubmodulesUpdated = true

            case .worktreesUpdated(_, let count):
                #expect(count == 0)
                sawWorktreesUpdated = true

            case .nestedRepositoriesUpdated(_, let count):
                #expect(count == 0)
                sawNestedRepositoriesUpdated = true

            default:
                break
            }
        }

        #expect(sawStashesUpdated)
        #expect(sawReflogUpdated)
        #expect(sawSubmodulesUpdated)
        #expect(sawWorktreesUpdated)
        #expect(sawNestedRepositoriesUpdated)
        #expect(handle.nestedRepositories.items.isEmpty)
        #expect(handle.nestedRepositories.snapshot.selectedPath == nil)
    }

    /// 验证储藏重复哈希迁移契约。
    @Test("储藏重复哈希选择迁移")
    func stashSelectionAfterRefreshContract() {
        let prev = [
            StashEntry(
                index: 0,
                id: "A",
                parents: ["base"],
                date: Date(timeIntervalSince1970: 1_700_000_000),
                subject: "On main: A"
            ),
            StashEntry(
                index: 1,
                id: "B",
                parents: ["base"],
                date: Date(timeIntervalSince1970: 1_700_000_000),
                subject: "On main: B"
            ),
            StashEntry(
                index: 2,
                id: "A",
                parents: ["base"],
                date: Date(timeIntervalSince1970: 1_700_000_000),
                subject: "On main: A"
            ),
        ]

        let curr = [
            StashEntry(
                index: 0,
                id: "C",
                parents: ["base"],
                date: Date(timeIntervalSince1970: 1_700_000_000),
                subject: "On main: C"
            ),
            StashEntry(
                index: 1,
                id: "A",
                parents: ["base"],
                date: Date(timeIntervalSince1970: 1_700_000_000),
                subject: "On main: A"
            ),
            StashEntry(
                index: 2,
                id: "B",
                parents: ["base"],
                date: Date(timeIntervalSince1970: 1_700_000_000),
                subject: "On main: B"
            ),
            StashEntry(
                index: 3,
                id: "A",
                parents: ["base"],
                date: Date(timeIntervalSince1970: 1_700_000_000),
                subject: "On main: A"
            ),
        ]

        let migrated = HeadlessStashStateEngine.selectionAfterRefresh(
            selected: [StashEntry.SelectionID(index: 2, id: "A")],
            previous: prev,
            current: curr
        )
        #expect(migrated == [StashEntry.SelectionID(index: 3, id: "A")])
    }

    /// 验证工作树过滤与自然排序契约。
    @Test("工作树过滤与自然排序")
    func worktreeOthersFilteringAndOrderingContract() {
        let worktrees = [
            Worktree(
                path: "/repo/main",
                head: "1111",
                branch: "refs/heads/main",
                isMain: true,
                isCurrent: true,
                isBare: false
            ),
            Worktree(path: "/repo/bare", head: nil, branch: nil, isMain: false, isCurrent: false, isBare: true),
            Worktree(
                path: "/repo/wt-10",
                head: "2222",
                branch: "refs/heads/feat",
                isMain: false,
                isCurrent: false,
                isBare: false
            ),
            Worktree(
                path: "/repo/wt-2",
                head: "3333",
                branch: "refs/heads/feat",
                isMain: false,
                isCurrent: false,
                isBare: false
            ),
        ]
        let others = HeadlessWorktreeStateEngine.others(of: worktrees)
        #expect(others.map(\.path) == ["/repo/wt-2", "/repo/wt-10"])
    }

    /// 验证扩展子引擎单飞守卫、引用日志详情与提交选择器基础契约。
    @Test("扩展子引擎单飞守卫、引用日志详情与提交选择器")
    func extensionSingleFlightReflogAndSelectorContracts() {
        let stashes = HeadlessStashStateEngine()
        #expect(stashes.beginRefresh() != nil)
        #expect(stashes.beginRefresh() == nil)
        stashes.suspend()
        #expect(stashes.beginRefresh() != nil)

        let submodules = HeadlessSubmoduleStateEngine()
        #expect(submodules.beginRefresh() != nil)
        #expect(submodules.beginRefresh() == nil)
        submodules.suspend()
        #expect(submodules.beginRefresh() != nil)

        let worktreesEngine = HeadlessWorktreeStateEngine()
        #expect(worktreesEngine.beginRefresh() != nil)
        #expect(worktreesEngine.beginRefresh() == nil)
        worktreesEngine.suspend()
        #expect(worktreesEngine.beginRefresh() != nil)

        // 验证嵌套仓库无头状态机的单飞守卫、代次推进、失败收口与选区重置。
        let nestedRepositories = HeadlessNestedRepositoryStateEngine()
        let firstNestedTicket = nestedRepositories.beginRefresh()
        #expect(firstNestedTicket != nil)
        #expect(nestedRepositories.beginRefresh() == nil)
        nestedRepositories.suspend()

        if let firstNestedTicket {
            #expect(!nestedRepositories.isGenerationCurrent(firstNestedTicket.generation))
        }

        let secondNestedTicket = nestedRepositories.beginRefresh()
        #expect(secondNestedTicket != nil)

        if let secondNestedTicket {
            #expect(nestedRepositories.isGenerationCurrent(secondNestedTicket.generation))
            #expect(nestedRepositories.failRefreshRead(ticket: secondNestedTicket, cancelled: false))
            #expect(nestedRepositories.snapshot.isLoaded)
        }

        #expect(nestedRepositories.setSelectedPath("packages/tool"))
        #expect(!nestedRepositories.setSelectedPath("packages/tool"))
        #expect(nestedRepositories.snapshot.selectedPath == "packages/tool")
        nestedRepositories.close()
        #expect(nestedRepositories.snapshot.selectedPath == nil)
        #expect(!nestedRepositories.snapshot.isLoaded)
        #expect(nestedRepositories.items.isEmpty)

        let reflog = HeadlessReflogStateEngine()
        let ticket = reflog.openOrReload(location: .local(path: "/tmp/reflog-contract"))
        #expect(ticket.limit == HeadlessReflogStateEngine.pageSize)
        #expect(reflog.detail.snapshot.selectedIDs.isEmpty)
        reflog.close()
        #expect(reflog.snapshot.reference == "HEAD")

        let selector = HeadlessCommitSelectorEngine()
        selector.open(head: String(repeating: "a", count: 40))
        _ = selector.beginFirstPage()
        selector.prepareReload()
        #expect(selector.snapshot.commitCount == 0)
    }
}

// MARK: - NestedRepository Contracts

extension HeadlessExtensionStatesTests {
    /// 验证嵌套仓库两段式刷新、过期代次拦截与关闭清理的端到端无头契约。
    @Test("嵌套仓库两段式刷新与代次隔离")
    func nestedRepositoryTwoPhaseRefreshContract() async throws {
        let rootDirectory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-headless-nested-\(UUID().uuidString)", directoryHint: .isDirectory)
        let nestedDirectory = rootDirectory
            .appending(path: "packages/tool", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: nestedDirectory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: rootDirectory) }

        // 使用隔离仓库模板建出父仓库与嵌套仓库，避免额外 `git init` 开销。
        try await RepositoryTemplate.create(at: rootDirectory)
        try await RepositoryTemplate.create(at: nestedDirectory)

        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let location = RepositoryLocation.local(path: rootDirectory.path)
        let handle = engine.openRepositoryHandle()
        handle.open(location)

        let events = handle.events()
        let environment = ProcessEnvironment.inherit.updating([
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
        ])
        let runner = GitRunner(location: location, environment: environment)

        // 第一轮两段式刷新应发现嵌套仓库并发布非零条数事件。
        let ticket = try #require(handle.nestedRepositories.beginRefresh())
        let prepared = try await prepareNestedRefresh(on: handle.nestedRepositories, runner: runner, ticket: ticket)
        let outcome = handle.nestedRepositories.commitRefreshRead(ticket: ticket, prepared: prepared, cancelled: false)

        #expect(outcome.applied)
        #expect(outcome.items.map(\.relativePath) == ["packages/tool"])
        #expect(outcome.items.first?.name == "packages/tool")
        #expect(outcome.items.first?.branchName == "main")
        #expect(handle.nestedRepositories.snapshot.isLoaded)
        #expect(handle.nestedRepositories.setSelectedPath("packages/tool"))
        #expect(handle.nestedRepositories.selected?.relativePath == "packages/tool")

        // 发起第二轮准备后触发写入前挂起，过期票据提交必须被代次守卫拒绝。
        let staleTicket = try #require(handle.nestedRepositories.beginRefresh())
        let stalePrepared = try await prepareNestedRefresh(
            on: handle.nestedRepositories,
            runner: runner,
            ticket: staleTicket
        )
        handle.suspendReadsForWriting()
        let staleOutcome = handle.nestedRepositories.commitRefreshRead(
            ticket: staleTicket,
            prepared: stalePrepared,
            cancelled: false
        )

        #expect(!staleOutcome.applied)
        #expect(!handle.nestedRepositories.isGenerationCurrent(staleTicket.generation))

        handle.close()

        var counts: [Int] = []

        for await event in events {
            if case .nestedRepositoriesUpdated(_, let count) = event {
                counts.append(count)
            }
        }

        #expect(counts.contains(1))
        #expect(counts.last == 0)
        #expect(handle.nestedRepositories.items.isEmpty)
        #expect(handle.nestedRepositories.snapshot.selectedPath == nil)
    }

    /// 验证嵌套仓库导航目标往返、视图搜索禁用与只读活动描述符跨 FFI 往返契约。
    @Test("嵌套仓库导航引用、视图规则与活动只读描述符往返")
    func nestedRepositoryNavigationAndActivityContracts() {
        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let location = RepositoryLocation.local(path: "/tmp/nested-nav")
        let destination = RepositoryDestination.nestedRepository(path: "packages/tool")
        let reference = ViewReference.repository(location, destination)
        #expect(ViewReference(string: reference.string) == reference)

        let url = SpookyURL.open(location, destination)
        #expect(SpookyURL(string: url.string) == url)
        #expect(!RepositoryView.nestedRepository.supportsSearch)

        let customRef = NestedRepository(
            relativePath: "sub/repo",
            path: "/tmp/sub/repo",
            head: nil,
            branch: "refs/custom/topic"
        )
        #expect(customRef.branchName == "refs/custom/topic")

        let readEntry = HeadlessActivityEntry(
            kind: .repository,
            repository: location,
            operation: .read(.nestedRepositories),
            started: Date(timeIntervalSince1970: 1_700_000_000),
            status: .running
        )
        engine.activities.insert(readEntry)
        #expect(engine.activities.items().first?.operation == .read(.nestedRepositories))
    }

    /// 经隔离执行器调用无头状态机第一阶段后台读取。
    private func prepareNestedRefresh(
        on nestedEngine: HeadlessNestedRepositoryStateEngine,
        runner: GitRunner,
        ticket: HeadlessNestedRepositoryRefreshTicket
    ) async throws -> HeadlessPreparedNestedRepositoryRefresh {
        try await runner.withHistoryFFI { ffiRunner, token in
            try await nestedEngine.prepareRefreshRead(
                runner: ffiRunner,
                ticket: ticket,
                cancelToken: token
            )
        }
    }
}
