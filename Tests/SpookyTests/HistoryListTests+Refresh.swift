import AppKit
import Foundation
import Observation
import SwiftUI
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Refresh

extension HistoryListTests {
    /// 刷新从头重读列表时读回已加载的条数，选中的提交、展开与选中的文件、文件行的选区和已读的补丁都不被改写；
    /// 选中的提交在刷新后不在历史里时，选择与详情一起清空。
    @Test("刷新时保持历史的选择、展开与已读的补丁")
    func refreshKeepsDetails() async throws {
        let fixture = try await Self.makeSession(commits: (0 ..< 150).map { "commit \($0)" })
        defer { fixture.close() }

        let session = fixture.session
        let history = session.history

        // 续载第二页，选中排在第一页之后的提交，展开并选中它改动的文件
        history.loadNextPage()
        await untilFinished { history.activeTasks }

        let target = try await Self.commit(at: 120, with: fixture.runner)
        history.selectedIDs = [target.id]
        await untilFinished { history.activeTasks }

        history.expandedPaths = ["file.txt"]
        history.selectedPath = "file.txt"
        history.fileSelection.click("file.txt", extending: false, toggling: false, order: ["file.txt"])
        await untilFinished { history.activeTasks }

        #expect(history.commits.count == 150)
        #expect(history.changes.map(\.path) == ["file.txt"])
        #expect(history.diffs["file.txt"]?.diff != nil)

        // 改动工作区后刷新：列表与详情在后台重读，变更集、展开、选中的文件、文件行的选区、补丁与读取状态都不被改写
        let rewritten = Mutex(false)

        withObservationTracking {
            _ = history.changes
            _ = history.expandedPaths
            _ = history.selectedPath
            _ = history.fileSelection
            _ = history.diffs
            _ = history.isLoadingChanges
        } onChange: {
            rewritten.withLock { $0 = true }
        }

        try Data("changed\n".utf8).write(to: fixture.directory.appending(path: "file.txt"))
        session.refresh()
        await session.waitForRefresh()
        await untilFinished { history.activeTasks }

        #expect(!rewritten.withLock { $0 })
        #expect(history.commits.count == 150)
        #expect(history.selectedCommit == target)

        // 回退到选中的提交之前，它不在历史里了
        _ = try await fixture.runner.run(["reset", "-q", "--hard", "HEAD~125"])
        session.refresh()
        await session.waitForRefresh()
        await untilFinished { history.activeTasks }

        #expect(history.selectedIDs.isEmpty)
        #expect(history.changes.isEmpty)
        #expect(history.expandedPaths.isEmpty)
        #expect(history.diffs.isEmpty)
    }

    /// 首次展开读取尚未完成时触发保留同一提交的 `reloadChanges()`，不得取消并丢失首次补丁请求，
    /// 放行后补丁必须正常落地且双侧 `loadingPaths` 清零。
    @Test("后台刷新不丢失在途首次补丁读取且加载集合同步清零")
    func reloadChangesPreservesInFlightInitialDiffAndClearsLoadingPaths() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        let tools = try FileViewsTests.temporaryDirectory()
        defer {
            try? FileManager.default.removeItem(at: directory)
            try? FileManager.default.removeItem(at: tools)
        }

        let location = RepositoryLocation.local(path: directory.path)
        let baseRunner = try await FileViewsTests.initializeRepository(at: location)

        try Data("let value = 1\n".utf8).write(to: directory.appending(path: "foo.swift"))
        _ = try await baseRunner.run(["add", "--all"])
        _ = try await baseRunner.run(["commit", "-qm", "commit A"])
        let commitA = try await Self.commit(at: 0, with: baseRunner)

        let gate = try ProcessGate(in: tools, name: "history-initial-diff")
        defer { gate.release() }

        let gatedRunner = try Self.makeDiffGatedRunner(location: location, tools: tools, gate: gate)
        let persistence = InMemoryPersistence()
        persistence.set(0, forKey: "historyAutoExpand")

        let history = RepositoryHistoryState()
        history.persistence = persistence
        defer { history.close() }

        history.show(commitA, runner: gatedRunner)
        await until { !history.isLoadingChanges && history.changes.map(\.path) == ["foo.swift"] }

        // 拦住 `foo.swift` 的首次补丁读取，确认其处于在途加载且尚无缓存补丁。
        try gate.arm()
        history.expandedPaths = ["foo.swift"]
        history.loadDiff("foo.swift")
        await gate.arrival()

        #expect(history.loadingPaths.contains("foo.swift"))
        #expect(history.diffs["foo.swift"] == nil)

        // 触发保留同一提交的 `reloadChanges()`，待变更集重读完成后再放行补丁读取。
        history.reloadChanges()
        await until { history.changeTask == nil }

        gate.release()
        await untilFinished { history.activeTasks }

        #expect(history.diffs["foo.swift"]?.diff != nil)
        #expect(history.loadingPaths.isEmpty)
        #expect(history.core.snapshot.loadingPaths.isEmpty)

        // 确定性验证：`prepareDiffRead` 返回后、进入 `commitDiffRead` 前任务已取消时，双侧 `loadingPaths` 同步清零。
        let cancelTicket = try #require(
            history.core.prepareLoadDiff(path: "foo.swift", showLarge: true, refreshing: false)
        )
        history.loadingPaths.insert("foo.swift")

        let prepared = try await baseRunner.withHistoryFFI { ffiRunner, token in
            try await history.core.prepareDiffRead(
                runner: ffiRunner,
                ticket: cancelTicket,
                cancelToken: token
            )
        }

        let cancelledApply = Task { @MainActor in
            withUnsafeCurrentTask { $0?.cancel() }

            try history.applyPreparedDiffRead(
                path: "foo.swift",
                refreshing: false,
                runner: baseRunner,
                ticket: cancelTicket,
                prepared: prepared
            )
        }

        try await cancelledApply.value
        #expect(history.loadingPaths.isEmpty)
        #expect(history.core.snapshot.loadingPaths.isEmpty)
    }

    /// 首次补丁读取仍在途时再次触发 `expandAll(true)` 或 `loadDiff`，不得留下孤立的待排请求
    /// 毒化后续 `reloadChanges()` 的后台刷新语义：瞬时刷新失败须静默保留既有补丁，
    /// 超阈值大补丁的后台刷新也不得被误判为前景请求丢弃。
    @Test("在途补丁重复入队不毒化后续后台刷新")
    func inFlightDuplicateEnqueueDoesNotPoisonSubsequentBackgroundRefresh() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        let tools = try FileViewsTests.temporaryDirectory()
        defer {
            try? FileManager.default.removeItem(at: directory)
            try? FileManager.default.removeItem(at: tools)
        }

        let location = RepositoryLocation.local(path: directory.path)
        let baseRunner = try await FileViewsTests.initializeRepository(at: location)

        try Data("let value = 1\n".utf8).write(to: directory.appending(path: "foo.swift"))
        let largePayload = (1 ... 120)
            .map { "line \($0): " + String(repeating: "x", count: 40) }
            .joined(separator: "\n") + "\n"
        try Data(largePayload.utf8).write(to: directory.appending(path: "large.txt"))
        _ = try await baseRunner.run(["add", "--all"])
        _ = try await baseRunner.run(["commit", "-qm", "commit with normal and large file"])
        let commitA = try await Self.commit(at: 0, with: baseRunner)

        let gate = try ProcessGate(in: tools, name: "history-inflight-poison")
        defer { gate.release() }

        let failFlagURL = tools.appending(path: "fail-diff")
        let gatedRunner = try Self.makeDiffGatedRunner(
            location: location,
            tools: tools,
            gate: gate,
            failFlagURL: failFlagURL
        )

        let persistence = InMemoryPersistence()
        persistence.set(0, forKey: "historyAutoExpand")
        persistence.set(1, forKey: "diffWarningKilobytes")

        let history = RepositoryHistoryState()
        history.persistence = persistence
        defer { history.close() }

        history.show(commitA, runner: gatedRunner)
        await until { !history.isLoadingChanges && history.changes.count == 2 }

        // 1. 拦住 foo.swift 的首次补丁读取，在途期间重复触发 expandAll(true) 与 loadDiff("foo.swift")。
        try gate.arm()
        history.expandedPaths = ["foo.swift"]
        history.loadDiff("foo.swift")
        await gate.arrival()

        history.expandAll(true)
        history.loadDiff("foo.swift")

        gate.release()
        await untilFinished { history.activeTasks }

        let originalFooDiff = try #require(history.diffs["foo.swift"])
        #expect(originalFooDiff.diff != nil)
        #expect(history.diffs["large.txt"]?.diff == nil)
        #expect(history.diffFailures.isEmpty)

        // 2. 刷新期间模拟单文件补丁瞬时失败：后台刷新须静默保留已有正常补丁且不写入 diffFailures。
        try Data().write(to: failFlagURL)
        history.reloadChanges()
        await until { history.changeTask == nil }
        await untilFinished { history.activeTasks }

        #expect(history.diffs["foo.swift"] == originalFooDiff)
        #expect(history.diffFailures["foo.swift"] == nil)
        #expect(history.loadingPaths.isEmpty)

        // 3. 调高大补丁阈值并取消故障注入，验证先前在途重复入队未毒化大补丁警告项的后台刷新。
        try FileManager.default.removeItem(at: failFlagURL)
        persistence.set(1024, forKey: "diffWarningKilobytes")

        history.reloadChanges()
        await until { history.changeTask == nil }
        await untilFinished { history.activeTasks }

        #expect(history.diffs["large.txt"]?.diff != nil)
    }

}

// MARK: - Helpers

extension HistoryListTests {
    /// 构造仅拦截带 `--full-index` 单文件补丁 `show` 命令的闸门执行器，放行 `--raw --numstat` 变更集重读。
    static func makeDiffGatedRunner(
        location: RepositoryLocation,
        tools: URL,
        gate: ProcessGate,
        failFlagURL: URL? = nil
    ) throws -> GitRunner {
        let scriptURL = tools.appending(path: "gated-diff-git-" + UUID().uuidString)
        let failCheck =
            if let failFlagURL {
                """
                        if [ -e \(GitRunner.shellQuoted(failFlagURL.path)) ]; then
                            echo 'transient diff failure' >&2
                            exit 17
                        fi
                """
            } else {
                ""
            }

        let script = """
            #!/bin/sh
            case "$*" in
                *show*--full-index*)
            \(failCheck)
                    if \(gate.armed); then
                        if \(gate.claim); then
                            \(gate.hold)
                        fi
                    fi
                    ;;
            esac
            exec /usr/bin/git "$@"

            """

        try Data(script.utf8).write(to: scriptURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)

        return GitRunner(
            location: location,
            executablePath: scriptURL.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
            ])
        )
    }

    /// 视图层级里的历史提交表格。
    static func commitTable(in view: NSView) -> NSTableView? {
        if let table = view as? HistoryCommitTable.CommitTableView {
            return table
        }

        return view.subviews.lazy.compactMap { commitTable(in: $0) }.first
    }
}
