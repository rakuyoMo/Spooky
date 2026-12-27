import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - HeadlessEngineTests

/// 纯无头核心引擎行为规范测试：仅依赖 `SpookyDomain` 与 `SpookyServices`，不链接 AppKit、窗口或 macOS 适配器。
@Suite("无头核心引擎契约")
@MainActor
struct HeadlessEngineTests {
    /// 写队列串行化、后台让路、失败级联取消、断线取消与会话关闭隔离。
    @Test("写队列串行化、让路与取消规则")
    func writeQueueSemantics() {
        let queue = WriteQueueEngine()
        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/app")
        let ownerA = UUID()
        let ownerB = UUID()

        var yieldedTo: OperationDescriptor? = nil
        let autoFetch = WriteQueueItem(location: repo, ownerID: ownerA, operation: .sync(.autoFetch), isBackground: true)
        autoFetch.giveWay = { yieldedTo = $0 }

        #expect(queue.begin(autoFetch))
        #expect(!queue.isIdle(repo) && !queue.hasUserWrite(in: repo))

        var endedReasons: [(OperationDescriptor, WriteQueueReason)] = []
        let userPush = WriteQueueItem(
            location: repo,
            ownerID: ownerA,
            operation: .sync(.push),
            onEnd: { endedReasons.append((.sync(.push), $0)) }
        )

        queue.enqueue(userPush)
        #expect(yieldedTo == .sync(.push) && queue.hasUserWrite(in: repo))

        queue.enqueue(
            WriteQueueItem(
                location: repo,
                ownerID: ownerB,
                operation: .workingCopy(.commit),
                onEnd: { endedReasons.append((.workingCopy(.commit), $0)) }
            )
        )

        queue.closed(ownerID: ownerA, in: repo)
        #expect(endedReasons.count == 1 && endedReasons[0].1 == .closed)

        queue.disconnected(repo)
        #expect(endedReasons.count == 2 && endedReasons[1].1 == .disconnected)

        queue.finish(autoFetch)

        let firstUser = WriteQueueItem(location: repo, ownerID: ownerB, operation: .sync(.merge))
        var cascadedReason: WriteQueueReason? = nil
        let secondUser = WriteQueueItem(
            location: repo,
            ownerID: ownerB,
            operation: .sync(.push),
            onEnd: { cascadedReason = $0 }
        )

        #expect(queue.begin(firstUser))
        queue.enqueue(secondUser)
        queue.failed(firstUser)
        #expect(cascadedReason == .failure(.sync(.merge)))

        queue.finish(firstUser)
        #expect(queue.isIdle(repo))
    }

    /// 乐观暂存状态机：排队合并、排队期刷新不撤回、撤回与失败回滚。
    @Test("工作区乐观暂存合并与撤回")
    func optimisticStagingSemantics() {
        let staging = WorkingCopyStagingEngine()
        let fileA = StatusEntry(kind: .tracked, path: "a.swift", staged: nil, unstaged: .modified)
        let fileB = StatusEntry(kind: .tracked, path: "b.swift", staged: nil, unstaged: .modified)
        let idA = StatusRowID(path: "a.swift", kind: .tracked)
        let idB = StatusRowID(path: "b.swift", kind: .tracked)

        #expect(staging.submit([fileA], staged: true, canWrite: true))
        #expect(staging.phase == .waiting && staging.isRowBusy(idA) && staging.displayedStaged(for: fileA))

        // 排队期间刷新不能撤回临时覆盖，新点击合并进队列。
        staging.dropOverridesIfNotWaiting()
        #expect(staging.isRowBusy(idA))
        #expect(!staging.submit([fileB], staged: true, canWrite: true))
        #expect(staging.isRowBusy(idB))

        staging.markStarted()
        #expect(staging.isRunning && staging.dequeueNext()?.entries == [fileB] && staging.dequeueNext() == nil)
        #expect(staging.phase == .idle)

        staging.dropOverridesIfNotWaiting()
        #expect(staging.overrides.isEmpty)

        #expect(staging.submit([fileA], staged: true, canWrite: true))
        staging.withdraw()
        #expect(staging.phase == .idle && staging.overrides.isEmpty && staging.queued.isEmpty)
    }

    /// 撤销与重做栈：可撤销记录、不可撤销清空、阻塞菜单状态与重做写回。
    @Test("无头撤销与重做栈规则")
    func undoHistorySemantics() {
        let history = UndoHistoryEngine<String>()
        let first = UndoStackRecord(operation: .workingCopy(.commit), payload: "snap-1")
        history.record(first)

        #expect(history.menuState(redo: false, blockedReason: { _ in nil }) == .available(.workingCopy(.commit)))
        #expect(history.menuState(redo: false, blockedReason: { _ in .busy }) == .blocked(.workingCopy(.commit), reason: .busy))

        history.finishUndo(id: first.id)
        #expect(history.menuState(redo: false, blockedReason: { _ in nil }) == .empty)
        #expect(history.menuState(redo: true, blockedReason: { _ in nil }) == .available(.workingCopy(.commit)))

        history.finishRedo(id: first.id, payload: "snap-1-redone")
        #expect(history.undoEntries.last?.payload == "snap-1-redone")

        history.recordIrreversible(.branch(.deleteRemote))
        #expect(history.undoEntries.isEmpty && history.redoEntries.isEmpty)
        #expect(history.menuState(redo: false, blockedReason: { _ in nil }) == .irreversible(.branch(.deleteRemote)))
    }

    /// 补丁行选区按块原文字节指纹复用、改动块退役与作用域切换隔离。
    @Test("补丁行选区按块原文字节指纹复用")
    func diffSelectionFingerprintReuse() throws {
        let store = DiffSelectionStoreCore()
        store.setScope(StatusRowID(path: "main.swift", kind: .tracked), side: .unstaged)

        let patch1 = """
            diff --git a/main.swift b/main.swift
            index 1111111..2222222 100644
            --- a/main.swift
            +++ b/main.swift
            @@ -10,2 +10,2 @@
            -old
            +new
             keep

            """
        store.reconcile(try RepositoryDiff(patch: Data(patch1.utf8)))

        let model1 = store.selection(file: 0, hunk: 0)
        model1?.activate(at: 0)
        #expect(model1?.selected == [0])

        let patch2 = """
            diff --git a/main.swift b/main.swift
            index 1111111..3333333 100644
            --- a/main.swift
            +++ b/main.swift
            @@ -1,1 +1,1 @@
            -header
            +HEADER
            @@ -10,2 +10,2 @@
            -old
            +new
             keep

            """
        store.reconcile(try RepositoryDiff(patch: Data(patch2.utf8)))

        let model2 = store.selection(file: 0, hunk: 1)
        #expect(model2 === model1 && model2?.selected == [0])

        store.setScope(StatusRowID(path: "main.swift", kind: .tracked), side: .staged)

        let retired = try #require(model1)
        #expect(!retired.isActive)
        retired.activate(at: 0)
        #expect(retired.selected.isEmpty)
    }

    /// 书签引擎增删改移、内存读索引同步与主机别名重命名跨存储迁移。
    @Test("书签树管理、读索引同步与主机别名改名迁移")
    func bookmarksAndHostAliasMigration() throws {
        let persistence = InMemoryPersistence()
        let secrets = InMemorySecretStore()
        let bookmarks = BookmarkEngine(persistence: persistence)

        let oldRepo = RepositoryLocation.remote(host: "old-box", path: "/srv/app")
        let newRepo = RepositoryLocation.remote(host: "new-box", path: "/srv/app")

        let folderID = try bookmarks.addFolder(named: "Work").id
        let repoID = try bookmarks.add(oldRepo, into: folderID).id

        #expect(bookmarks.parent(of: repoID) == folderID && bookmarks.bookmark(for: oldRepo)?.name == "app")

        try bookmarks.recordOpened(oldRepo, at: Date(timeIntervalSince1970: 1_700_000_000))
        #expect(bookmarks.recentlyOpened.map(\.id) == [repoID])

        bookmarks.markMissing(oldRepo, directoryGone: true)
        #expect(bookmarks.isMissing(oldRepo) && bookmarks.isDirectoryGone(oldRepo))

        WorkingCopyListMode.store(.tree, for: oldRepo, persistence: persistence)
        RemoteFetchTimes.record("origin", in: oldRepo, at: Date(timeIntervalSince1970: 1_700_000_000), persistence: persistence)
        PullRequestServices.store(.gitlab, for: oldRepo, persistence: persistence)
        try secrets.setPassword("secret-pass", service: HostAliasRecordsEngine.remoteKeychainPrefix + "old-box", account: "git")

        HostAliasRecordsEngine.rename("old-box", to: "new-box", bookmarks: bookmarks, persistence: persistence, secrets: secrets)

        #expect(bookmarks.bookmark(for: oldRepo) == nil && bookmarks.bookmark(for: newRepo)?.id == repoID)
        #expect(WorkingCopyListMode.stored(for: newRepo, persistence: persistence) == .tree)
        #expect(PullRequestServices.stored(for: newRepo, persistence: persistence) == .gitlab)
        #expect(secrets.password(service: HostAliasRecordsEngine.remoteKeychainPrefix + "old-box", account: "git") == nil)
        #expect(
            secrets
                .password(service: HostAliasRecordsEngine.remoteKeychainPrefix + "new-box", account: "git") == "secret-pass"
        )
    }

    /// 纯值文本行排版与纯 RGB 颜色偏移计算，不依赖 SwiftUI 或 AppKit。
    @Test("纯值行排版、源范围映射与调色板偏移")
    func pureTextLayoutAndColorMath() {
        let layout = TextLineLayout.layout(
            "\tab\r",
            spans: [SyntaxSpan(length: 1, style: nil), SyntaxSpan(length: 2, style: .keyword)],
            highlights: [1 ..< 2],
            tabWidth: 4,
            showsInvisibles: true
        )

        #expect(layout.markers[0] == TextLineLayout.tabMarker)
        #expect(layout.mapping.sourceLength == 4 && layout.mapping.displayLength == 7)
        #expect(layout.segments.contains { $0.style == .syntax(.keyword) && $0.isHighlighted && $0.text == "a" })
        #expect(layout.mapping.sourceRange(for: UTF16Range(location: 1, length: 2)) == UTF16Range(location: 0, length: 1))

        let dark = PaletteColor(hex: "#1E1E1E", alpha: 0.8)

        #expect(dark.isValid && dark.isDark && dark.offset(by: 0.2) == PaletteColor(hex: "#515151", alpha: 0.8))
    }

    /// 无头语法协调器经 Rust FFI 识别语言并解码紧凑平面缓冲区为 `[SyntaxSpan]`。
    @Test("无头语法协调器薄桥接与平面缓冲区解码")
    func headlessSyntaxCoordinatorRoundTrip() async throws {
        let engine = CoreEngine()
        defer { engine.close() }

        let code = "let count = 42 // 注释"
        let language = try #require(engine.syntax.language(forPath: "Sample.swift", content: code))
        let firstLine = try #require(await engine.syntax.highlight(code, as: language).first)

        #expect(firstLine.reduce(0) { $0 + $1.length } == code.utf16.count)
        #expect(firstLine.first == SyntaxSpan(length: 3, style: .keyword))
        #expect(firstLine.contains { $0.style == .number } && firstLine.contains { $0.style == .comment })
    }
}

// MARK: - Archives & Lifecycle

extension HeadlessEngineTests {
    /// 活动归档与摘要基准存储（由 Rust SHA-256 摘要驱动），以及 `CoreEngine` 内存隔离与显式落盘恢复。
    @Test("CoreEngine 活动与基准内存隔离、显式落盘与恢复")
    func coreEngineActivityDiskIsolationAndRestore() async {
        let tempRoot = FileManager.default.temporaryDirectory
            .appending(path: "spooky-activity-isolation-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: tempRoot) }

        let supportDir = tempRoot.appending(path: "Support", directoryHint: .isDirectory)
        let persistence = InMemoryPersistence(
            applicationSupportDirectory: supportDir,
            cachesDirectory: tempRoot.appending(path: "Caches", directoryHint: .isDirectory)
        )
        let engine = CoreEngine(persistence: persistence)
        defer { engine.close() }

        #expect(engine.activities.archiveDirectory == nil && engine.activities.baselineDirectory == nil)

        let repo = RepositoryLocation.local(path: "/tmp/isolated-repo")
        let memEntry = HeadlessActivityEntry(
            kind: .remote,
            target: .fetch("origin"),
            repository: repo,
            operation: .sync(.quickFetch),
            started: Date(timeIntervalSince1970: 1_700_000_000)
        )

        engine.activities.insert(memEntry)
        engine.activities.finish(memEntry.id, status: .finished)
        #expect(!FileManager.default.fileExists(atPath: supportDir.appending(path: "Activity").path))

        let activityDir = tempRoot.appending(path: "CustomActivity", directoryHint: .isDirectory)
        let baselinesDir = tempRoot.appending(path: "CustomBaselines", directoryHint: .isDirectory)
        let now = Date(timeIntervalSince1970: 1_700_000_100)

        engine.activities.setArchiveDirectory(activityDir)
        engine.activities.setBaselineDirectory(baselinesDir)

        let diskEntry = HeadlessActivityEntry(
            kind: .remote,
            target: .fetch("origin"),
            repository: repo,
            operation: .sync(.quickFetch),
            started: now
        )

        engine.activities.insert(diskEntry)
        engine.activities.finish(diskEntry.id, status: .finished, ended: now)
        _ = engine.activities.changes(of: .branches, items: ["refs/heads/main": "b2"], in: repo)

        #expect(FileManager.default.fileExists(atPath: activityDir.appending(path: "\(diskEntry.id.uuidString).json").path))
        #expect(!ActivityBaselineArchive(directory: baselinesDir).load(repo).isEmpty)

        let restoredEngine = HeadlessActivityEngine()
        let restored = await restoredEngine.restore(from: activityDir, now: now)

        #expect(restored.map(\.id) == [diskEntry.id] && restoredEngine.archiveDirectory == activityDir)
    }

    /// `CoreEngine` 全部无头子引擎通过 FFI 往返协作与 `coreEvents()` 增量事件流广播。
    @Test("CoreEngine 应用级子引擎与增量事件流契约")
    func coreEngineSubEnginesAndEventsRoundTrip() async throws {
        let tempRoot = FileManager.default.temporaryDirectory
            .appending(path: "spooky-core-engine-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: tempRoot) }

        let persistence = InMemoryPersistence(
            applicationSupportDirectory: tempRoot.appending(path: "Support", directoryHint: .isDirectory),
            cachesDirectory: tempRoot.appending(path: "Caches", directoryHint: .isDirectory)
        )
        let secrets = InMemorySecretStore()
        let repo = RepositoryLocation.remote(host: "srv-a", path: "/srv/app")

        let engine = CoreEngine(
            persistence: persistence,
            secrets: secrets,
            worktreeReader: { location, _ in
                [Worktree(path: location.path, head: "abc", branch: "refs/heads/main", isMain: false, isCurrent: true)]
            }
        )
        let stream = engine.coreEvents()
        let collector = Task<[CoreEngineDeltaEvent], Never> {
            var events: [CoreEngineDeltaEvent] = []

            for await event in stream {
                events.append(event)
            }

            return events
        }

        engine.settings.setAutoFetchInterval(300)

        let bookmarkID = try engine.bookmarks.add(repo).id
        engine.worktrees.setExpanded(bookmarkID, true)
        _ = try engine.userProfiles.save(UserProfile(title: "Work", name: "Alice", email: "alice@example.com"))
        try engine.themes.installDefaultThemes()
        _ = try engine.themes.create(named: "Headless", dark: true)
        try engine.toolbarButtons.save(CustomToolbarButton(name: "Deploy", script: "echo ok"))

        let account = try engine.hostingAccounts.saveToken(
            HostingUser(username: "rakuyo", name: nil),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_headless"
        )

        #expect(engine.credentials.account(for: "https://github.com/o/r.git")?.id == account.id)

        let (loadedStream, loadedSignal) = AsyncStream<RepositoryLocation>.makeStream()
        engine.worktrees.onLoad = { loadedSignal.yield($0) }
        engine.worktrees.load([repo])

        for await loadedLocation in loadedStream {
            #expect(loadedLocation == repo)
            break
        }

        engine.close()

        let received = await collector.value

        #expect(received.contains(.settingsChanged(engine.settings.current)))
        #expect(received.contains(.userProfilesChanged))
        #expect(received.contains(.themesChanged))
        #expect(received.contains(.toolbarButtonsChanged))
        #expect(received.contains(.hostingAccountsChanged))
        #expect(received.contains(.credentialScopesChanged(["https://github.com"])))
        #expect(received.contains(.worktreeExpansionChanged))
        #expect(received.contains(.worktreesUpdated(location: repo)))
    }

    /// 无头引擎句柄：打开、增量事件流、文件监听释放与显式关闭生命周期。
    @Test("无头仓库句柄增量事件流与显式关闭")
    func repositoryEngineHandleLifecycle() async {
        let watcher = SpyFileWatcher()
        let engine = CoreEngine(fileWatcher: watcher)
        let handle = engine.openRepositoryHandle()
        let stream = handle.events()

        let collector = Task<[RepositoryEngineEvent], Never> {
            var collected: [RepositoryEngineEvent] = []

            for await event in stream {
                collected.append(event)
            }

            return collected
        }

        let repoA = RepositoryLocation.local(path: "/tmp/repo-a")
        let repoB = RepositoryLocation.local(path: "/tmp/repo-b")

        handle.open(repoA, onLocalFileChange: { })
        handle.recordWorkingCopySnapshot(entryCount: 12)
        handle.updateConnectionState(.connected)
        handle.open(repoB, onLocalFileChange: { })
        handle.close()

        let events = await collector.value

        #expect(watcher.watchedPaths == ["/tmp/repo-a", "/tmp/repo-b"])
        #expect(watcher.stoppedPaths == ["/tmp/repo-a", "/tmp/repo-b"])
        #expect(events.contains(.opened(location: repoA, generation: 1)))
        #expect(events.contains(.workingCopyUpdated(revision: 1, entryCount: 12)))
        #expect(events.contains(.connectionStateChanged(.connected)))
        #expect(events.contains(.opened(location: repoB, generation: 2)))
        #expect(events.last == .closed(generation: 3))
    }
}

// MARK: - Write Queue & Diff Selection

extension HeadlessEngineTests {
    /// 显式指定自定义 UUID 的排队条目在取消时，`events()` 流必须无损还原该 UUID。
    @Test("写队列显式 UUID 事件流无损还原")
    func writeQueueExplicitUUIDEvents() async {
        let queue = WriteQueueEngine()
        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/app")
        let ownerA = UUID()
        var streamIterator = queue.events().makeAsyncIterator()
        let customID = UUID()
        let blocker = WriteQueueItem(location: repo, ownerID: ownerA, operation: .sync(.fetch))
        let explicitItem = WriteQueueItem(id: customID, location: repo, ownerID: ownerA, operation: .sync(.push))

        #expect(explicitItem.hasExplicitID && queue.begin(blocker))
        queue.enqueue(explicitItem)
        queue.cancel(explicitItem)
        queue.finish(blocker)

        var endedID: UUID? = nil

        while let event = await streamIterator.next() {
            if case .itemEnded(let id, _, .sync(.push), .user) = event {
                endedID = id
                break
            }
        }

        #expect(endedID == customID)
    }

    /// 两栏视图与单栏视图选行范围经 UniFFI 桥接计算。
    @Test("两栏与单栏选行范围桥接")
    func sideBySideSelectionRanges() throws {
        let patch = """
            diff --git a/main.swift b/main.swift
            index 1111111..2222222 100644
            --- a/main.swift
            +++ b/main.swift
            @@ -1,5 +1,6 @@
             a
            -b1
            -b2
            +B1
            +B2
            +B3
             c
            -d
            +D

            """

        let hunk = try #require(try RepositoryDiff(patch: Data(patch.utf8)).files.first?.hunks.first)
        let core = DiffLineSelectionCore()
        core.bind(hunk)

        // 同栏拖动仅选中当前栏；跨栏 ⇧ 点选按补丁顺序合并区间；单栏取连续显示行。
        core.activate(at: 4)
        core.begin(at: 2, extending: false, side: .old)
        core.drag(to: 7)
        core.end()
        #expect(core.selected == [2, 4, 7])

        core.clear()
        core.activate(at: 2)
        core.begin(at: 5, extending: true, side: .new)
        core.end()
        #expect(core.selected == [2, 3, 4, 5])

        core.clear()
        core.begin(at: 2, extending: false)
        core.drag(to: 7)
        core.end()
        #expect(core.selected == [2, 3, 4, 5, 7])
    }
}

// MARK: HeadlessEngineTests.SpyFileWatcher

extension HeadlessEngineTests {
    /// 记录文件监听创建与停止次数的内存桩。
    @MainActor
    private final class SpyFileWatcher: FileWatcherPort {
        /// 记录每个监听令牌的停止状态。
        @MainActor
        private final class Token: FileWatcherToken {
            /// 所属桩。
            weak var watcher: SpyFileWatcher?

            /// 路径。
            let path: String

            /// 是否已停止。
            var stopped = false

            /// 创建监听令牌。
            init(watcher: SpyFileWatcher, path: String) {
                self.watcher = watcher
                self.path = path
            }

            /// 标记已停止并计数。
            func stop() {
                guard !stopped else { return }
                stopped = true
                watcher?.stoppedPaths.append(path)
            }
        }

        /// 已启动监听的路径记录。
        var watchedPaths: [String] = []

        /// 已停止监听的路径记录。
        var stoppedPaths: [String] = []

        /// 登记监听路径并返回可追踪令牌。
        func watch(path: String, onChange _: @escaping @MainActor @Sendable () -> Void) -> any FileWatcherToken {
            watchedPaths.append(path)
            return Token(watcher: self, path: path)
        }
    }
}
