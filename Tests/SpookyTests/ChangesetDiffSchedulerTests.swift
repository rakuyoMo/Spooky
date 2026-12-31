import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - ChangesetDiffSchedulerTests

/// 变更集补丁调度器的有界并发、视口优先抢占、折叠取消、重置隔离与无头全量排空测试。
@MainActor
struct ChangesetDiffSchedulerTests {
    /// 批量展开后快速滚到底部（交换操作顺序）：空闲槽位优先派发视口可见与预载文件，
    /// 再按距视口中心由近及远派发其余文件；单点高优插队、折叠取消与重置隔离均确定性生效。
    @Test("视口优先抢占、单点插队、折叠取消与重置代际隔离")
    func priorityPreemptionImmediateInsertCollapseCancelAndReset() {
        var launched: [(path: String, token: UInt64)] = []
        let scheduler = ChangesetDiffScheduler(maxConcurrent: 2) { path, token in
            launched.append((path, token))
            return true
        }

        let order = (0 ..< 10).map { String(format: "f-%02d.swift", $0) }

        // 1. 尚未上报视口时按原始顺序填满 2 个并发槽位。
        scheduler.enqueue(order, immediate: false)
        #expect(launched.map(\.path) == ["f-00.swift", "f-01.swift"])
        #expect(scheduler.inFlightPaths == ["f-00.swift", "f-01.swift"])
        #expect(scheduler.pendingPaths.count == 8)

        // 2. 模拟用户快速滚到底部：上报 f-08/f-09 为视口可见，f-07 为预载区。
        scheduler.updatePriority(
            visible: ["f-08.swift", "f-09.swift"],
            overscan: ["f-07.swift"],
            fileOrder: order
        )

        // 折叠尚未开始的 f-07.swift：直接移出等待队列，后续绝不派发。
        scheduler.cancelPending("f-07.swift")
        #expect(!scheduler.pendingPaths.contains("f-07.swift"))

        // 3. 归还前两个槽位：先派发视口可见的 f-08、f-09。
        scheduler.finish("f-00.swift", token: launched[0].token)
        scheduler.finish("f-01.swift", token: launched[1].token)
        #expect(launched.map(\.path) == ["f-00.swift", "f-01.swift", "f-08.swift", "f-09.swift"])

        // 4. 用户单点展开 f-03.swift（immediate: true），在下一空槽中抢先于更近的离屏文件。
        scheduler.enqueue(["f-03.swift"], immediate: true)
        scheduler.finish("f-08.swift", token: launched[2].token)
        #expect(launched.last?.path == "f-03.swift")

        // 5. 继续归还槽位：按距视口中心（index 8.5）由近及远，先派发 f-06，再派发 f-05。
        scheduler.finish("f-09.swift", token: launched[3].token)
        #expect(launched.last?.path == "f-06.swift")

        scheduler.finish("f-03.swift", token: launched[4].token)
        #expect(launched.last?.path == "f-05.swift")

        // 6. 调用 reset() 后，旧任务的迟到 finish 回调必须被代际令牌忽略，不泄漏派发。
        let staleToken = launched[5].token
        let countBeforeReset = launched.count
        scheduler.reset()
        #expect(scheduler.pendingPaths.isEmpty)
        #expect(scheduler.inFlightPaths.isEmpty)

        scheduler.enqueue(["f-02.swift"], immediate: false)
        #expect(launched.count == countBeforeReset + 1)

        scheduler.finish("f-06.swift", token: staleToken)
        #expect(launched.count == countBeforeReset + 1)
    }

    /// 调度器内聚待排请求载荷：在途路径重复入队不写入待排表，排队项重复入队按合并策略更新载荷，
    /// 取消排队与重置均同步清空待排载荷。
    @Test("调度器内聚请求载荷合并、在途跳过不残留与取消清空")
    func requestPayloadMergingAndInFlightIsolation() {
        struct Request: Equatable {
            let showLarge: Bool
            let refreshing: Bool
        }

        var launched: [(path: String, request: Request, token: UInt64)] = []
        let scheduler = ChangesetDiffScheduler<Request>(
            maxConcurrent: 1,
            merge: { existing, incoming in
                Request(
                    showLarge: existing.showLarge || incoming.showLarge,
                    refreshing: existing.refreshing && incoming.refreshing
                )
            }
        ) { path, request, token in
            launched.append((path, request, token))
            return true
        }

        // 1. a.swift 进入在途后再次以不同载荷重复入队，调度器直接跳过且不残留任何待排载荷。
        scheduler.enqueue(
            [(path: "a.swift", request: Request(showLarge: false, refreshing: false))],
            immediate: false
        )
        #expect(launched.count == 1)

        scheduler.enqueue(
            [(path: "a.swift", request: Request(showLarge: false, refreshing: false))],
            immediate: true
        )
        #expect(scheduler.pendingRequest(for: "a.swift") == nil)

        // 2. b.swift 处于等待队列期间先后合并后台刷新与放行大补丁请求，保留 showLarge 且前景覆盖 refreshing。
        scheduler.enqueue(
            [(path: "b.swift", request: Request(showLarge: false, refreshing: true))],
            immediate: false
        )
        scheduler.enqueue(
            [(path: "b.swift", request: Request(showLarge: true, refreshing: false))],
            immediate: true
        )
        #expect(scheduler.pendingRequest(for: "b.swift") == Request(showLarge: true, refreshing: false))

        // 3. c.swift 取消排队后，其待排载荷一并清空。
        scheduler.enqueue(
            [(path: "c.swift", request: Request(showLarge: true, refreshing: true))],
            immediate: false
        )
        scheduler.cancelPending("c.swift")
        #expect(scheduler.pendingRequest(for: "c.swift") == nil)

        // 4. a.swift 完成后以纯刷新载荷重新入队，绝不被之前的在途重复入队毒化为非刷新请求。
        scheduler.finish("a.swift", token: launched[0].token)
        #expect(launched.count == 2)
        #expect(launched[1].path == "b.swift")
        #expect(launched[1].request == Request(showLarge: true, refreshing: false))

        scheduler.enqueue(
            [(path: "a.swift", request: Request(showLarge: false, refreshing: true))],
            immediate: false
        )
        scheduler.finish("b.swift", token: launched[1].token)
        #expect(launched.count == 3)
        #expect(launched[2].path == "a.swift")
        #expect(launched[2].request == Request(showLarge: false, refreshing: true))
    }

    /// 切换变更集身份调用 `reset()` 时必须清空上一变更集的视口与文件顺序优先级，
    /// 避免新变更集在首次布局上报前被旧视口底部同名路径抢占并发槽位。
    @Test("身份切换重置清空上一变更集视口优先级")
    func resetClearsPreviousViewportPriority() {
        var launched: [String] = []
        let scheduler = ChangesetDiffScheduler(maxConcurrent: 2) { path, _ in
            launched.append(path)
            return true
        }

        // 先上报上一变更集底部视口优先级，再以默认身份切换方式重置。
        scheduler.updatePriority(
            visible: ["z.swift", "y.swift"],
            overscan: [],
            fileOrder: ["a.swift", "b.swift", "y.swift", "z.swift"]
        )
        scheduler.reset()

        scheduler.enqueue(["a.swift", "b.swift", "y.swift", "z.swift"], immediate: false)
        #expect(launched == ["a.swift", "b.swift"])

        // 同一变更集因 Diff 选项变化调用 `reset(preservingPriority: true)` 时保留当前视口优先级。
        launched.removeAll()
        scheduler.updatePriority(
            visible: ["z.swift", "y.swift"],
            overscan: [],
            fileOrder: ["a.swift", "b.swift", "y.swift", "z.swift"]
        )
        scheduler.reset(preservingPriority: true)

        scheduler.enqueue(["a.swift", "b.swift", "y.swift", "z.swift"], immediate: false)
        #expect(launched == ["z.swift", "y.swift"])
    }

    /// 无视口上报的无头场景按原序全量排空；派发回调返回 `false` 时立即归还槽位继续推进。
    @Test("无头场景按原序全量排空且跳过无效项不阻塞槽位")
    func headlessDrainAndSkippedLaunchFallback() {
        var executed: [String] = []
        var active: [(String, UInt64)] = []

        let scheduler = ChangesetDiffScheduler(maxConcurrent: 2) { path, token in
            if path == "skip.swift" {
                return false
            }

            executed.append(path)
            active.append((path, token))
            return true
        }

        scheduler.enqueue(["a.swift", "skip.swift", "b.swift", "c.swift"], immediate: false)

        // skip.swift 返回 false 后立即释放槽位，b.swift 当场补位，不空转阻塞。
        #expect(executed == ["a.swift", "b.swift"])
        #expect(scheduler.inFlightPaths == ["a.swift", "b.swift"])

        let first = active.removeFirst()
        scheduler.finish(first.0, token: first.1)
        #expect(executed == ["a.swift", "b.swift", "c.swift"])

        for item in active {
            scheduler.finish(item.0, token: item.1)
        }

        #expect(scheduler.inFlightPaths.isEmpty)
        #expect(scheduler.pendingPaths.isEmpty)
    }

    /// 在真实仓库状态机（History / Comparison / Stash）上验证批量展开经调度器全量排空、
    /// 折叠未开始项取消排队，以及 `reloadDiffs` / `close` 重置无残留。
    @Test("历史、版本比较与储藏状态机接入调度器全量排空与重置收敛")
    func stateMachinesDrainAndResetThroughScheduler() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try Data("seed\n".utf8).write(to: directory.appending(path: "seed.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "seed"])
        let baseID = String(decoding: try await runner.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)

        // 一次提交修改 6 个文件（超过 maxConcurrent = 4），验证跨两批完整接力排空。
        let paths = (1 ... 6).map { String(format: "item-%02d.txt", $0) }

        for path in paths {
            try Data("content \(path)\n".utf8).write(to: directory.appending(path: path))
        }

        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "six files"])
        let targetCommit = try await HistoryListTests.commit(at: 0, with: runner)

        // 1. RepositoryHistoryState：禁用自动展开后手动 expandAll(true)，验证 6 文件全部读完且无残留任务。
        let persistence = InMemoryPersistence()
        persistence.set(0, forKey: "historyAutoExpand")

        let history = RepositoryHistoryState()
        history.persistence = persistence
        defer { history.close() }

        history.show(targetCommit, runner: runner)
        await until { !history.isLoadingChanges && history.changes.count == 6 }

        history.updateDiffPriority(visible: ["item-06.txt", "item-05.txt"], overscan: ["item-04.txt"])
        history.expandAll(true)
        await untilFinished { history.activeTasks }

        #expect(Set(history.diffs.keys) == Set(paths))
        #expect(history.diffScheduler.pendingPaths.isEmpty)
        #expect(history.diffScheduler.inFlightPaths.isEmpty)

        // reloadDiffs 与 close 均干净重置调度器。
        history.reloadDiffs()
        history.close()
        #expect(history.diffScheduler.pendingPaths.isEmpty)
        #expect(history.diffScheduler.inFlightPaths.isEmpty)

        // 2. RevisionComparisonState：同构接入调度器并完整排空 6 个文件。
        let comparison = RevisionComparisonState()
        comparison.persistence = persistence
        defer { comparison.close() }

        comparison.open(
            base: RevisionComparisonState.Side(id: baseID, title: "base"),
            target: RevisionComparisonState.Side(id: targetCommit.id, title: "target"),
            runner: runner
        )
        await until { !comparison.isLoadingChanges && comparison.changes.count == 6 }

        comparison.updateDiffPriority(visible: ["item-06.txt"], overscan: ["item-05.txt"])
        comparison.expandAll(true)
        await untilFinished { comparison.activeTasks }

        #expect(Set(comparison.diffs.keys) == Set(paths))
        #expect(comparison.diffScheduler.pendingPaths.isEmpty)
        #expect(comparison.diffScheduler.inFlightPaths.isEmpty)

        // 3. RepositoryStashState：创建含 6 文件的储藏并验证同构排空。
        for path in paths {
            try Data("stashed \(path)\n".utf8).write(to: directory.appending(path: path))
        }

        _ = try await runner.run(["stash", "push", "-m", "six files stash"])

        let stashes = RepositoryStashState()
        stashes.persistence = persistence
        defer { stashes.close() }

        stashes.refresh(runner: runner, records: false)
        await until { !stashes.isLoading && !stashes.isLoadingChanges && stashes.changes.count == 6 }

        stashes.updateDiffPriority(visible: ["item-06.txt"], overscan: ["item-05.txt"])
        stashes.expandAll(true)
        await untilFinished { stashes.activeTasks }

        #expect(Set(stashes.diffs.keys) == Set(paths))
        #expect(stashes.diffScheduler.pendingPaths.isEmpty)
        #expect(stashes.diffScheduler.inFlightPaths.isEmpty)
    }
}

// MARK: - Order Index, Suspend & Close Priority

extension ChangesetDiffSchedulerTests {
    /// 重复路径按首次出现下标参与距视口中心距离计算；顺序变更与按模式重置后，
    /// 排空派发顺序精确反映最新顺序或退回原始入队顺序。
    @Test("路径顺序下标查找表正确处理重复路径、顺序更新与按模式重置")
    func fileOrderIndexHandlesDuplicatesOrderUpdatesAndResets() throws {
        var launched: [(path: String, token: UInt64)] = []
        let scheduler = ChangesetDiffScheduler(maxConcurrent: 1) { path, token in
            launched.append((path, token))
            return true
        }

        // 包含重复路径 "b.swift"（下标 1 与 3），按首次出现下标 1 参与距离计算。
        let orderWithDuplicate = ["a.swift", "b.swift", "c.swift", "b.swift", "d.swift", "e.swift"]
        scheduler.updatePriority(visible: ["a.swift"], overscan: [], fileOrder: orderWithDuplicate)

        // 先占满唯一并发槽，再排队多个离屏路径并依次归还槽位排空。
        scheduler.enqueue(["a.swift", "e.swift", "c.swift", "d.swift", "b.swift"], immediate: false)
        #expect(launched.map(\.path) == ["a.swift"])

        for _ in 0 ..< 4 {
            let active = try #require(launched.last)
            scheduler.finish(active.path, token: active.token)
        }

        // 视口在下标 0，按首次出现下标距离排空顺序必为 b(1) → c(2) → d(4) → e(5)。
        #expect(launched.map(\.path) == ["a.swift", "b.swift", "c.swift", "d.swift", "e.swift"])

        // 仅更新视口位置并执行 `reset(preservingPriority: true)`：沿用保留的顺序按距新视口由近及远派发。
        scheduler.updatePriority(visible: ["e.swift"], overscan: ["d.swift"], fileOrder: orderWithDuplicate)
        scheduler.reset(preservingPriority: true)
        launched.removeAll()
        scheduler.enqueue(["e.swift", "a.swift", "c.swift"], immediate: false)

        for _ in 0 ..< 2 {
            let active = try #require(launched.last)
            scheduler.finish(active.path, token: active.token)
        }

        #expect(launched.map(\.path) == ["e.swift", "c.swift", "a.swift"])

        // `fileOrder` 实际变化时按新顺序距离派发。
        let reversedOrder = ["e.swift", "d.swift", "c.swift", "b.swift", "a.swift"]
        scheduler.reset(preservingPriority: false)
        launched.removeAll()
        scheduler.updatePriority(visible: ["e.swift"], overscan: [], fileOrder: reversedOrder)
        scheduler.enqueue(["e.swift", "a.swift", "d.swift", "b.swift"], immediate: false)

        for _ in 0 ..< 3 {
            let active = try #require(launched.last)
            scheduler.finish(active.path, token: active.token)
        }

        #expect(launched.map(\.path) == ["e.swift", "d.swift", "b.swift", "a.swift"])

        // `reset(preservingPriority: false)` 清空顺序记忆后退回原始入队顺序；重新上报后再次按距离派发。
        scheduler.reset(preservingPriority: false)
        launched.removeAll()
        scheduler.enqueue(["a.swift", "d.swift", "b.swift"], immediate: false)

        for _ in 0 ..< 2 {
            let active = try #require(launched.last)
            scheduler.finish(active.path, token: active.token)
        }

        #expect(launched.map(\.path) == ["a.swift", "d.swift", "b.swift"])

        scheduler.reset(preservingPriority: false)
        launched.removeAll()
        scheduler.updatePriority(visible: ["e.swift"], overscan: [], fileOrder: reversedOrder)
        scheduler.enqueue(["e.swift", "a.swift", "d.swift"], immediate: false)

        for _ in 0 ..< 2 {
            let active = try #require(launched.last)
            scheduler.finish(active.path, token: active.token)
        }

        #expect(launched.map(\.path) == ["e.swift", "d.swift", "a.swift"])
    }

    /// 写入或后台自动获取调用 `suspend()` 时应保留当前视口优先级，使恢复后仍优先派发可见区文件；
    /// 而调用 `close()` 时必须清空视口优先级，避免关闭重开后沿用旧视口顺序。
    @Test("挂起保留当前视口优先级而关闭清空优先级")
    func suspendPreservesViewportPriorityWhileCloseClearsIt() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        let paths = (1 ... 6).map { String(format: "item-%02d.txt", $0) }

        for path in paths {
            try Data("commit \(path)\n".utf8).write(to: directory.appending(path: path))
        }

        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "six files"])
        let targetCommit = try await HistoryListTests.commit(at: 0, with: runner)

        for path in paths {
            try Data("stash \(path)\n".utf8).write(to: directory.appending(path: path))
        }

        _ = try await runner.run(["stash", "push", "-m", "six files stash"])

        let persistence = InMemoryPersistence()
        persistence.set(0, forKey: "historyAutoExpand")

        // 1. RepositoryHistoryState：suspend() 保留底部视口优先级，close() 清空视口优先级。
        let history = RepositoryHistoryState()
        history.persistence = persistence
        defer { history.close() }

        history.show(targetCommit, runner: runner)
        await until { !history.isLoadingChanges && history.changes.count == 6 }

        history.updateDiffPriority(visible: ["item-06.txt", "item-05.txt"], overscan: ["item-04.txt"])
        history.suspend()

        history.expandAll(true)
        let historyInFlightAfterSuspend = history.diffScheduler.inFlightPaths
        #expect(historyInFlightAfterSuspend.contains("item-06.txt"))
        #expect(historyInFlightAfterSuspend.contains("item-05.txt"))
        await untilFinished { history.activeTasks }

        history.close()
        history.show(targetCommit, runner: runner)
        await until { !history.isLoadingChanges && history.changes.count == 6 }

        history.expandAll(true)
        let historyInFlightAfterClose = history.diffScheduler.inFlightPaths
        #expect(historyInFlightAfterClose == ["item-01.txt", "item-02.txt", "item-03.txt", "item-04.txt"])
        await untilFinished { history.activeTasks }

        // 2. RepositoryStashState：suspend() 保留底部视口优先级，close() 清空视口优先级。
        let stashes = RepositoryStashState()
        stashes.persistence = persistence
        defer { stashes.close() }

        stashes.refresh(runner: runner, records: false)
        await until { !stashes.isLoading && !stashes.isLoadingChanges && stashes.changes.count == 6 }

        stashes.updateDiffPriority(visible: ["item-06.txt", "item-05.txt"], overscan: ["item-04.txt"])
        stashes.suspend()

        stashes.expandAll(true)
        let stashInFlightAfterSuspend = stashes.diffScheduler.inFlightPaths
        #expect(stashInFlightAfterSuspend.contains("item-06.txt"))
        #expect(stashInFlightAfterSuspend.contains("item-05.txt"))
        await untilFinished { stashes.activeTasks }

        stashes.close()
        stashes.refresh(runner: runner, records: false)
        await until { !stashes.isLoading && !stashes.isLoadingChanges && stashes.changes.count == 6 }

        stashes.expandAll(true)
        let stashInFlightAfterClose = stashes.diffScheduler.inFlightPaths
        #expect(stashInFlightAfterClose == ["item-01.txt", "item-02.txt", "item-03.txt", "item-04.txt"])
        await untilFinished { stashes.activeTasks }
    }
}
