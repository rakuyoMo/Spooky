import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Recycling, Focus, Resize & All Hosts

extension ChangesetScrollPerformanceTests {
    /// 滑出 Zone 3 被卸载再滑回（A → B → A），单栏与两栏模式均零重载、零高度跳变、零跨文件状态污染。
    @Test("滑出 Zone 3 再滑回在单栏与两栏模式下均零重载、零高度跳变与零状态污染")
    func scrollOutOfZone3AndReturnZeroReloadZeroJump() async throws {
        for mode in [DiffViewMode.unified, DiffViewMode.sideBySide] {
            let (defaults, defaultsDirectory) = try ReadOnlyDiffCacheTests.makeIsolatedDefaults([
                TextPreferences.syntaxColoringKey: true,
                TextPreferences.diffSyntaxColoringKey: true,
                DiffViewMode.preferenceKey: mode.rawValue,
            ])
            defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

            let files = (0 ..< 22).map { index in
                CommitFileChange(
                    path: String(format: "mod-%02d.swift", index),
                    originalPath: nil,
                    status: "M",
                    additions: 14,
                    deletions: 14
                )
            }

            var diffs: [String: CommitDiff] = [:]
            var counters: [String: ReadOnlyDiffCacheTests.InvocationCounter] = [:]

            for file in files {
                diffs[file.path] = try Self.makeMultiLineCommitDiff(path: file.path, lineCount: 14)
                counters[file.path] = ReadOnlyDiffCacheTests.InvocationCounter()
            }

            let model = DynamicChangesetModel(
                scrollIdentity: "zone3-\(mode.rawValue)",
                files: files,
                expandedPaths: Set(files.map(\.path)),
                diffs: diffs
            )

            let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
            let cache = ReadOnlyDiffCache()
            let helper = DiffHeaderTests()

            let host = NSHostingView(
                rootView: DynamicChangesetHost(model: model, counters: counters)
                    .defaultAppStorage(defaults)
                    .environment(\.appSettings, settings)
                    .environment(\.readOnlyDiffCache, cache)
            )
            let window = Self.makeWindow(hosting: host, size: NSSize(width: 720, height: 480))
            defer { window.close() }
            await helper.settle(host)

            let scrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)
            let document = try #require(scrollView.documentView as? ChangesetDocumentView)

            // 等待顶部文件 mod-00.swift 完成首次语法着色并写入会话缓存。
            let mod0Diff = try #require(diffs["mod-00.swift"])
            let mod0Key = ReadOnlyDiffCacheTests.makeRenderingKey(
                commit: model.scrollIdentity,
                path: "mod-00.swift",
                patchDigest: mod0Diff.contentDigest,
                syntaxEnabled: true,
                warningKilobytes: settings.diffWarningKilobytes
            )

            await until {
                host.layoutSubtreeIfNeeded()
                return (counters["mod-00.swift"]?.calls ?? 0) == 1
                    && (cache.rendering(for: mod0Key)?.hasDetails(for: mode) ?? false)
            }
            await helper.settle(host)

            let initialHost = try #require(document.rowHosts["mod-00.swift"])
            let initialHeight = try #require(document.measuredHeights["mod-00.swift"]?.expandedHeight)
            let initialHostID = ObjectIdentifier(initialHost)
            #expect(initialHeight > 120)

            // 滚动到文档最底部（远离 mod-00.swift 超过 Zone 3 迟滞边界），验证 mod-00.swift 被卸载且高度记忆保留。
            Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
            await helper.settle(host)
            Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
            await helper.settle(host)

            #expect(document.rowHosts["mod-00.swift"] == nil)
            #expect(document.measuredHeights["mod-00.swift"]?.expandedHeight == initialHeight)

            // 滑回顶部：首帧即命中缓存，零二次加载、零高度跳变，且独立新建宿主无跨文件污染。
            Self.scroll(scrollView, toTopOffset: 0)
            await helper.settle(host)

            let returnedHost = try #require(document.rowHosts["mod-00.swift"])
            let returnedHeight = try #require(document.measuredHeights["mod-00.swift"]?.expandedHeight)

            #expect(ObjectIdentifier(returnedHost) != initialHostID)
            #expect(counters["mod-00.swift"]?.calls == 1)
            #expect(abs(returnedHeight - initialHeight) < 1)
            #expect(helper.descendants(RowProbeNSView.self, in: returnedHost).first?.path == "mod-00.swift")
        }
    }

    /// 刷新与异步加载绝不抢夺既有第一响应者；用户主动点击后方向键正常移动选区并滚动；
    /// 包含第一响应者的行滚出 Zone 3 后保持锁定不被卸载。
    @Test("键盘导航、不主动抢占焦点与第一响应者行防卸载锁定")
    func keyboardNavigationFocusPreservationAndResponderLock() async throws {
        let (defaults, defaultsDirectory) = try ReadOnlyDiffCacheTests.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: false,
            TextPreferences.diffSyntaxColoringKey: false,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let files = (0 ..< 22).map { index in
            CommitFileChange(
                path: String(format: "focus-%02d.txt", index),
                originalPath: nil,
                status: "M",
                additions: 12,
                deletions: 12
            )
        }

        var diffs: [String: CommitDiff] = [:]

        for index in 1 ..< files.count {
            let path = files[index].path
            diffs[path] = try Self.makeMultiLineCommitDiff(path: path, lineCount: 12)
        }

        let model = DynamicChangesetModel(
            scrollIdentity: "focus-commit",
            files: files,
            expandedPaths: Set(files.map(\.path)),
            diffs: diffs
        )

        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let cache = ReadOnlyDiffCache()
        let helper = DiffHeaderTests()

        let container = NSView(frame: NSRect(x: 0, y: 0, width: 760, height: 520))
        let externalField = NSTextField(frame: NSRect(x: 0, y: 0, width: 200, height: 24))
        let host = NSHostingView(
            rootView: DynamicChangesetHost(model: model)
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        host.frame = NSRect(x: 0, y: 30, width: 760, height: 490)
        container.addSubview(externalField)
        container.addSubview(host)

        let window = Self.makeWindow(hosting: container, size: NSSize(width: 760, height: 520))
        defer { window.close() }
        await helper.settle(container)

        let scrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)
        let document = try #require(scrollView.documentView as? ChangesetDocumentView)

        // 1. 外部输入框持有第一响应者时，异步补丁到达与程序化更新选区绝不抢占焦点。
        #expect(window.makeFirstResponder(externalField))
        let externalEditor = try #require(externalField.currentEditor())

        model.diffs["focus-00.txt"] = try Self.makeMultiLineCommitDiff(path: "focus-00.txt", lineCount: 12)
        model.selection.click("focus-00.txt", extending: false, toggling: false, order: files.map(\.path))
        await helper.settle(container)

        #expect(window.firstResponder === externalEditor)

        // 2. 用户主动点击文件行后焦点移交文档视图，↓ / ⇧↓ / ↑ 正确移动选区并滚动目标行入视口。
        document.handleUserRowClick(path: "focus-00.txt")
        await helper.settle(container)
        #expect(window.firstResponder === document)
        #expect(model.selection.paths == ["focus-00.txt"])

        try Self.sendArrowKey(code: 125, function: NSDownArrowFunctionKey, shift: false, to: document, in: window)
        await helper.settle(container)
        #expect(model.selection.paths == ["focus-01.txt"])

        try Self.sendArrowKey(code: 125, function: NSDownArrowFunctionKey, shift: true, to: document, in: window)
        await helper.settle(container)
        #expect(model.selection.paths == ["focus-01.txt", "focus-02.txt"])

        try Self.sendArrowKey(code: 126, function: NSUpArrowFunctionKey, shift: false, to: document, in: window)
        await helper.settle(container)
        #expect(model.selection.paths == ["focus-01.txt"])

        // 3. 在 focus-00.txt 行内挂入第一响应者控件后滚到最底（远超 Zone 3），
        // focus-00.txt 必须保持挂载，而相邻未锁定的 focus-01.txt 正常卸载。
        Self.scroll(scrollView, toTopOffset: 0)
        await helper.settle(container)

        let row0Host = try #require(document.rowHosts["focus-00.txt"])
        let inlineInput = NSTextField(frame: NSRect(x: 10, y: 4, width: 120, height: 22))
        row0Host.addSubview(inlineInput)
        #expect(window.makeFirstResponder(inlineInput))

        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(container)
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(container)

        #expect(document.rowHosts["focus-00.txt"] === row0Host)
        #expect(document.rowHosts["focus-01.txt"] == nil)
    }

    /// 窗口宽度改变后自动重测行高并保持锚点稳定；同 `scrollIdentity` 刷新保位，切换 `scrollIdentity` 归零。
    @Test("窗口宽度变化重测保位与滚动身份切换归零")
    func widthResizePreservesAnchorAndScrollIdentitySwitchResets() async throws {
        let (defaults, defaultsDirectory) = try ReadOnlyDiffCacheTests.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: false,
            TextPreferences.diffSyntaxColoringKey: false,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let files = (0 ..< 12).map { index in
            CommitFileChange(
                path: String(format: "wrap-%02d.txt", index),
                originalPath: nil,
                status: "M",
                additions: 6,
                deletions: 6
            )
        }

        var diffs: [String: CommitDiff] = [:]

        for file in files {
            diffs[file.path] = try Self.makeLongLineCommitDiff(path: file.path, lineCount: 6)
        }

        let model = DynamicChangesetModel(
            scrollIdentity: "commit-a",
            files: files,
            expandedPaths: Set(files.map(\.path)),
            diffs: diffs
        )

        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let cache = ReadOnlyDiffCache()
        let helper = DiffHeaderTests()

        let host = NSHostingView(
            rootView: DynamicChangesetHost(model: model)
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        let window = Self.makeWindow(hosting: host, size: NSSize(width: 780, height: 500))
        defer { window.close() }
        await helper.settle(host)

        let scrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)
        let document = try #require(scrollView.documentView as? ChangesetDocumentView)

        // 滚到中段使 wrap-06.txt 成为锚点基准行。
        let targetSlot = try #require(document.slotFrames.first(where: { $0.filePath == "wrap-06.txt" }))
        Self.scroll(scrollView, toTopOffset: max(0, targetSlot.minY - 30))
        await helper.settle(host)

        let beforeProbe = try #require(
            helper.descendants(RowProbeNSView.self, in: host).first(where: { $0.path == "wrap-06.txt" })
        )
        let beforeY = Self.viewportTopY(of: beforeProbe, in: scrollView)
        let wideHeight = try #require(document.measuredHeights["wrap-06.txt"]?.expandedHeight)

        // 缩窄窗口宽度触发折行增高，验证行高重测且基准行屏幕纵坐标不变。
        window.setContentSize(NSSize(width: 360, height: 500))
        host.frame = NSRect(x: 0, y: 0, width: 360, height: 500)
        await helper.settle(host)

        let afterProbe = try #require(
            helper.descendants(RowProbeNSView.self, in: host).first(where: { $0.path == "wrap-06.txt" })
        )
        let afterY = Self.viewportTopY(of: afterProbe, in: scrollView)
        let narrowHeight = try #require(document.measuredHeights["wrap-06.txt"]?.expandedHeight)

        #expect(narrowHeight > wideHeight)
        #expect(abs(afterY - beforeY) < 1)

        // 同 scrollIdentity 的状态刷新保留当前滚动偏移与高度表。
        let offsetBeforeRefresh = Self.currentTopOffset(in: scrollView)
        #expect(offsetBeforeRefresh > 100)
        model.diffs["wrap-00.txt"] = try Self.makeLongLineCommitDiff(path: "wrap-00.txt", lineCount: 6)
        await helper.settle(host)
        #expect(Self.currentTopOffset(in: scrollView) > 100)

        // 切换 scrollIdentity（换提交）清空高度表并把滚动偏移归零。
        model.scrollIdentity = "commit-b"
        await helper.settle(host)
        #expect(Self.currentTopOffset(in: scrollView) < 1)
    }

    /// 核对四类变更集宿主视图（覆盖全部 7 个多文件变更集入口）均已收编至 `ChangesetDocumentView`，
    /// 且目录文件历史在三区挂载下保持 `setVisible` 读取语义。
    @Test("全仓变更集宿主视图统一接入原生滚动锚点容器")
    func allChangesetDetailViewsMountDocumentView() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try FileManager.default.createDirectory(
            at: directory.appending(path: "dir"),
            withIntermediateDirectories: true
        )
        try Data("v1\n".utf8).write(to: directory.appending(path: "dir/a.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "initial"])
        let baseCommit = try await HistoryListTests.commit(at: 0, with: runner)

        try Data("v2\n".utf8).write(to: directory.appending(path: "dir/a.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "second"])
        let latestCommit = try await HistoryListTests.commit(at: 0, with: runner)

        try Data("stash\n".utf8).write(to: directory.appending(path: "dir/a.txt"))
        _ = try await runner.run(["stash", "push", "-m", "work"])

        let session = RepositorySession(
            makeRunner: { _ in runner },
            loadStatus: { _ in try await runner.status() },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.display(location)
        defer { session.close() }

        let helper = DiffHeaderTests()

        // 1. CommitDetailView（历史提交与 Reflog 共用）。
        session.history.show(latestCommit, runner: runner)
        await until { !session.history.isLoadingChanges && !session.history.changes.isEmpty }
        try await expectDocumentView(
            in: CommitDetailView(history: session.history, session: session),
            helper: helper
        )

        // 2. RevisionComparisonView（版本比较、分支整理与 PR/MR 共用）。
        session.comparison.open(
            base: RevisionComparisonState.Side(id: baseCommit.id, title: "base"),
            target: RevisionComparisonState.Side(id: latestCommit.id, title: "head"),
            runner: runner
        )
        session.comparison.showsChangeset = true
        await until { !session.comparison.isLoadingChanges && !session.comparison.changes.isEmpty }
        try await expectDocumentView(
            in: RevisionComparisonView(state: session.comparison, session: session),
            helper: helper
        )

        // 3. StashDetailView（储藏详情）。
        session.stashes.refresh(runner: runner, records: false)
        await until { !session.stashes.isLoading && !session.stashes.isLoadingChanges && session.stashes.commit != nil }
        try await expectDocumentView(
            in: StashDetailView(session: session),
            helper: helper
        )

        // 4. FileHistoryDirectoryView（目录文件历史，且经 onAppear 触发 setVisible 读取补丁）。
        session.fileHistory.directory.open(
            commit: latestCommit,
            files: session.history.changes,
            runner: runner,
            activities: session.activities,
            records: false
        )
        let dirHost = NSHostingView(
            rootView: FileHistoryDirectoryView(session: session, state: session.fileHistory.directory)
        )
        let dirWindow = Self.makeWindow(hosting: dirHost, size: NSSize(width: 720, height: 480))
        defer { dirWindow.close() }
        await helper.settle(dirHost)

        #expect(helper.descendants(ChangesetDocumentView.self, in: dirHost).first != nil)
        await until { session.fileHistory.directory.diffs["dir/a.txt"] != nil }

        await session.shutdown()
    }

    /// 两条储藏共享同一提交哈希（如 `0:<hash>` 与 `2:<hash>`）时，在两者之间切换选区，
    /// `StashDetailView` 必须向滚动容器传入唯一的 `stash.selectionID`，从而将滚动偏移归零并重新上报视口优先级。
    @Test("储藏详情在同哈希不同序号储藏间切换时归零滚动并重报优先级")
    func stashDetailViewResetsScrollAndReportsPriorityBetweenDuplicateHashStashes() async throws {
        let (defaults, defaultsDirectory) = try ReadOnlyDiffCacheTests.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: false,
            TextPreferences.diffSyntaxColoringKey: false,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let fixture = try await Self.makeDuplicateHashStashSession(fileCount: 16)
        defer {
            fixture.session.close()
            try? FileManager.default.removeItem(at: fixture.directory)
        }

        let session = fixture.session
        let entries = session.stashes.entries
        try #require(entries.count == 3)
        #expect(entries[0].id == entries[2].id)
        #expect(entries[0].selectionID != entries[2].selectionID)

        session.stashes.selectedIDs = [entries[0].selectionID]
        await untilFinished { session.stashes.activeTasks }

        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: fixture.persistence))
        let helper = DiffHeaderTests()

        let host = NSHostingView(
            rootView: StashDetailView(session: session)
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
        )
        let window = Self.makeWindow(hosting: host, size: NSSize(width: 720, height: 420))
        defer { window.close() }
        await helper.settle(host)

        let scrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)
        let document = try #require(scrollView.documentView as? ChangesetDocumentView)
        #expect(document.lastScrollIdentity == AnyHashable(entries[0].selectionID))

        // 先滚到底部区域，使视口与已上报可见列表都落在末尾文件。
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)

        #expect(Self.currentTopOffset(in: scrollView) > 100)
        #expect(document.lastReportedVisible.contains("file-15.txt"))

        // 1. 同一 ChangesetDocumentView 原地切换到同哈希不同序号的储藏（2:A）：
        // 必须由 scrollIdentity 差异触发 resetForNewIdentity()，将滚动位置归零并重新上报顶部视口优先级。
        session.stashes.diffScheduler.reset()
        session.stashes.withEngineSync {
            session.stashes.selectedIDs = [entries[2].selectionID]
        }
        await helper.settle(host)

        let updatedDocument = try #require(helper.descendants(ChangesetDocumentView.self, in: host).first)
        #expect(updatedDocument === document)
        #expect(document.lastScrollIdentity == AnyHashable(entries[2].selectionID))
        #expect(Self.currentTopOffset(in: scrollView) < 1)
        #expect(document.lastReportedVisible.contains("file-00.txt"))

        // 2. 经完整 loadChanges() 切回 0:A 后同样收敛至顶部与对应 selectionID。
        session.stashes.selectedIDs = [entries[0].selectionID]
        await untilFinished { session.stashes.activeTasks }
        await helper.settle(host)

        let reloadedScrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)
        let reloadedDocument = try #require(reloadedScrollView.documentView as? ChangesetDocumentView)
        #expect(reloadedDocument.lastScrollIdentity == AnyHashable(entries[0].selectionID))
        #expect(Self.currentTopOffset(in: reloadedScrollView) < 1)
        #expect(reloadedDocument.lastReportedVisible.contains("file-00.txt"))

        await session.shutdown()
    }
}

// MARK: - Interaction Helpers

extension ChangesetScrollPerformanceTests {
    /// 构造包含 `0:A`、`1:B`、`2:A`（0 与 2 共享同一多文件提交哈希）的储藏会话夹具。
    private static func makeDuplicateHashStashSession(
        fileCount: Int
    ) async throws -> (directory: URL, session: RepositorySession, persistence: InMemoryPersistence) {
        let directory = try FileViewsTests.temporaryDirectory()
        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        let paths = (0 ..< fileCount).map { String(format: "file-%02d.txt", $0) }

        for path in paths {
            try Data("base \(path)\n".utf8).write(to: directory.appending(path: path))
        }

        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "base"])

        let lines = (1 ... 12).map { "line \($0)" }.joined(separator: "\n") + "\n"

        for path in paths {
            try Data(lines.utf8).write(to: directory.appending(path: path))
        }

        _ = try await runner.run(["stash", "push", "-q", "-m", "Stash A"])
        let hashA = String(
            decoding: try await runner.run(["rev-parse", "stash@{0}"]),
            as: UTF8.self
        )
        .trimmingCharacters(in: .whitespacesAndNewlines)

        try Data("other\n".utf8).write(to: directory.appending(path: "file-00.txt"))
        _ = try await runner.run(["stash", "push", "-q", "-m", "Stash B"])

        // 将储藏 A 再次存入栈顶，形成 0:A、1:B、2:A 三条储藏（0 与 2 共享同一哈希）。
        _ = try await runner.run(["stash", "store", "-q", "-m", "Stash A", hashA])

        let persistence = InMemoryPersistence()
        persistence.set(fileCount + 4, forKey: "historyAutoExpand")

        let session = RepositorySession(
            makeRunner: { _ in runner },
            loadStatus: { _ in try await runner.status() },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.stashes.persistence = persistence
        session.display(location)
        session.stashes.refresh(runner: runner, records: false)
        await untilFinished { session.stashes.activeTasks }

        return (directory, session, persistence)
    }

    /// 生成包含较长文本行的真实 `CommitDiff`，确保缩窄窗口宽度时必然触发折行增高。
    private static func makeLongLineCommitDiff(path: String, lineCount: Int) throws -> CommitDiff {
        let padding = String(repeating: "segment ", count: 14)
        let deletions = (1 ... lineCount).map { "-old \($0) \(padding)\(path)" }.joined(separator: "\n")
        let additions = (1 ... lineCount).map { "+new \($0) \(padding)\(path)" }.joined(separator: "\n")
        let patch = Data("""
            diff --git a/\(path) b/\(path)
            --- a/\(path)
            +++ b/\(path)
            @@ -1,\(lineCount) +1,\(lineCount) @@
            \(deletions)
            \(additions)

            """.utf8)

        let diff = try RepositoryDiff(patch: patch)
        return CommitDiff(byteCount: patch.count, diff: diff, onlyWhitespaceChanges: false)
    }

    /// 向指定文档视图投递方向键事件。
    private static func sendArrowKey(
        code: UInt16,
        function: Int,
        shift: Bool,
        to document: ChangesetDocumentView,
        in window: NSWindow
    ) throws {
        let characters = String(Character(try #require(UnicodeScalar(function))))
        let event = try #require(
            NSEvent.keyEvent(
                with: .keyDown,
                location: .zero,
                modifierFlags: shift ? .shift : [],
                timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber,
                context: nil,
                characters: characters,
                charactersIgnoringModifiers: characters,
                isARepeat: false,
                keyCode: code
            )
        )

        document.keyDown(with: event)
    }

    /// 挂载给定变更集视图并断言其底层已使用 `ChangesetDocumentView`。
    private func expectDocumentView(
        in view: some View,
        helper: DiffHeaderTests
    ) async throws {
        let host = NSHostingView(rootView: view)
        let window = Self.makeWindow(hosting: host, size: NSSize(width: 760, height: 500))
        defer { window.close() }
        await helper.settle(host)

        #expect(helper.descendants(ChangesetDocumentView.self, in: host).first != nil)
    }
}
