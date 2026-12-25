import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - HeadlessExtensionStatesTests

/// 验证扩展视图状态机（储藏、引用日志、子模块、工作树）经 UniFFI 桥接至 Swift 的契约与 4 类增量标量事件（零墙钟等待）。
@Suite("无头扩展视图状态机契约")
@MainActor
struct HeadlessExtensionStatesTests {
    /// 验证 `RepositoryEngineHandle` 挂载 `stashes`、`reflog`、`submodules`、`worktrees` 后发布全部 4 类增量事件。
    @Test("句柄扩展子引擎发布 stashesUpdated / reflogUpdated / submodulesUpdated / worktreesUpdated 事件")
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

        handle.suspendReadsForWriting()
        handle.close()

        var sawStashesUpdated = false
        var sawReflogUpdated = false
        var sawSubmodulesUpdated = false
        var sawWorktreesUpdated = false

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

            default:
                break
            }
        }

        #expect(sawStashesUpdated)
        #expect(sawReflogUpdated)
        #expect(sawSubmodulesUpdated)
        #expect(sawWorktreesUpdated)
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
