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

        // 后台写操作执行时，用户写操作入队触发让路回调
        var yieldedTo: OperationDescriptor? = nil
        let autoFetch = WriteQueueItem(
            location: repo,
            ownerID: ownerA,
            operation: .sync(.autoFetch),
            isBackground: true
        )
        autoFetch.giveWay = { yieldedTo = $0 }

        #expect(queue.begin(autoFetch))
        #expect(!queue.isIdle(repo))
        #expect(!queue.hasUserWrite(in: repo))

        var endedReasons: [(OperationDescriptor, WriteQueueReason)] = []
        let userPush = WriteQueueItem(
            location: repo,
            ownerID: ownerA,
            operation: .sync(.push),
            onEnd: { endedReasons.append((.sync(.push), $0)) }
        )

        queue.enqueue(userPush)
        #expect(yieldedTo == .sync(.push))
        #expect(queue.hasUserWrite(in: repo))

        // 同一仓库下另一个会话的写操作不受会话 A 关闭影响
        let otherOwnerWrite = WriteQueueItem(
            location: repo,
            ownerID: ownerB,
            operation: .workingCopy(.commit),
            onEnd: { endedReasons.append((.workingCopy(.commit), $0)) }
        )
        queue.enqueue(otherOwnerWrite)

        queue.closed(ownerID: ownerA, in: repo)
        #expect(endedReasons.count == 1)
        #expect(endedReasons[0].0 == .sync(.push))
        #expect(endedReasons[0].1 == .closed)

        // 断线取消剩余排队写操作
        queue.disconnected(repo)
        #expect(endedReasons.count == 2)
        #expect(endedReasons[1].0 == .workingCopy(.commit))
        #expect(endedReasons[1].1 == .disconnected)

        // 用户写操作失败级联取消后续排队项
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

        // 首次提交进入等待态并要求发起写操作
        #expect(staging.submit([fileA], staged: true, canWrite: true))
        #expect(staging.phase == .waiting)
        #expect(staging.isRowBusy(idA))
        #expect(staging.displayedStaged(for: fileA))

        // 排队期间刷新不能撤回临时覆盖
        staging.dropOverridesIfNotWaiting()
        #expect(staging.isRowBusy(idA))

        // 排队期间新点击合并进队列，不重复发起写操作
        #expect(!staging.submit([fileB], staged: true, canWrite: true))
        #expect(staging.isRowBusy(idB))

        // 开始执行后依次取出合并请求
        staging.markStarted()
        #expect(staging.isRunning)
        #expect(staging.dequeueNext()?.entries == [fileB])
        #expect(staging.dequeueNext() == nil)
        #expect(staging.phase == .idle)

        // 空闲后刷新撤回覆盖
        staging.dropOverridesIfNotWaiting()
        #expect(staging.overrides.isEmpty)

        // 排队被取消时整批撤回
        #expect(staging.submit([fileA], staged: true, canWrite: true))
        #expect(!staging.submit([fileB], staged: true, canWrite: true))
        staging.withdraw()
        #expect(staging.phase == .idle)
        #expect(staging.overrides.isEmpty)
        #expect(staging.queued.isEmpty)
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
        #expect(history.undoEntries.isEmpty)
        #expect(history.redoEntries.isEmpty)
        #expect(
            history.menuState(redo: false, blockedReason: { _ in nil })
                == .irreversible(.branch(.deleteRemote))
        )
    }

    /// 补丁行选区按块原文字节指纹复用、改动块退役与作用域切换隔离。
    @Test("补丁行选区按块原文字节指纹复用")
    func diffSelectionFingerprintReuse() throws {
        let store = DiffSelectionStoreCore()
        let row = StatusRowID(path: "main.swift", kind: .tracked)
        store.setScope(row, side: .unstaged)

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
        let diff1 = try RepositoryDiff(patch: Data(patch1.utf8))
        store.reconcile(diff1)

        let model1 = store.selection(file: 0, hunk: 0)
        model1?.activate(at: 0)
        #expect(model1?.publishedCount == 1)
        #expect(model1?.selected == [0])

        // 重载后前方多出一块导致块序号后移，但第二块原文字节完全相同，复用同一选区模型且保留选区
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
        let diff2 = try RepositoryDiff(patch: Data(patch2.utf8))
        store.reconcile(diff2)

        let model2 = store.selection(file: 0, hunk: 1)
        #expect(model2 === model1)
        #expect(model2?.selected == [0])

        // 切侧后旧模型退役且不再接受交互
        store.setScope(row, side: .staged)
        let retired = try #require(model1)
        #expect(!retired.isActive)
        retired.activate(at: 0)
        #expect(retired.selected.isEmpty)
    }

    /// 书签引擎增删改移与主机别名重命名跨存储迁移。
    @Test("书签树管理与主机别名改名迁移")
    func bookmarksAndHostAliasMigration() throws {
        let persistence = InMemoryPersistence()
        let secrets = InMemorySecretStore()
        let bookmarks = BookmarkEngine(persistence: persistence)

        let oldRepo = RepositoryLocation.remote(host: "old-box", path: "/srv/app")
        let newRepo = RepositoryLocation.remote(host: "new-box", path: "/srv/app")

        let folderID = bookmarks.addFolder(named: "Work")
        let repoID = bookmarks.add(oldRepo, into: folderID)
        #expect(bookmarks.parent(of: repoID) == folderID)
        #expect(bookmarks.bookmark(for: oldRepo)?.name == "app")

        // 写入各类按仓库与主机键控的持久化记录和凭据
        WorkingCopyListMode.store(.tree, for: oldRepo, persistence: persistence)
        RemoteFetchTimes.record("origin", in: oldRepo, at: Date(timeIntervalSince1970: 1_700_000_000), persistence: persistence)
        PullRequestServices.store(.gitlab, for: oldRepo, persistence: persistence)
        try secrets.setPassword("secret-pass", service: HostAliasRecordsEngine.remoteKeychainPrefix + "old-box", account: "git")

        HostAliasRecordsEngine.rename(
            "old-box",
            to: "new-box",
            bookmarks: bookmarks,
            persistence: persistence,
            secrets: secrets
        )

        #expect(bookmarks.bookmark(for: oldRepo) == nil)
        #expect(bookmarks.bookmark(for: newRepo)?.id == repoID)
        #expect(WorkingCopyListMode.stored(for: newRepo, persistence: persistence) == .tree)
        #expect(
            RemoteFetchTimes
                .lastFetch(of: "origin", in: newRepo, persistence: persistence) == Date(timeIntervalSince1970: 1_700_000_000)
        )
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

        // Tab 展开为 4 格并在第 0 格打标记，CR 在末尾生成不可见标记
        #expect(layout.markers[0] == TextLineLayout.tabMarker)
        #expect(layout.mapping.sourceLength == 4)
        #expect(layout.mapping.displayLength == 7)
        #expect(layout.segments.contains { $0.style == .syntax(.keyword) && $0.isHighlighted && $0.text == "a" })

        // 选中展开后 Tab 的部分空格仍映射回原始单个 Tab 字符
        let mapped = layout.mapping.sourceRange(for: UTF16Range(location: 1, length: 2))
        #expect(mapped == UTF16Range(location: 0, length: 1))

        // 纯 RGB 暗色判断与偏移量计算
        let dark = PaletteColor(hex: "#1E1E1E", alpha: 0.8)
        #expect(dark.isValid)
        #expect(dark.isDark)
        #expect(dark.offset(by: 0.2) == PaletteColor(hex: "#515151", alpha: 0.8))
    }

    /// 无头语法协调器经 Rust FFI 识别语言并解码紧凑平面缓冲区为 `[SyntaxSpan]`。
    @Test("无头语法协调器薄桥接与平面缓冲区解码")
    func headlessSyntaxCoordinatorRoundTrip() async throws {
        let engine = CoreEngine()
        defer { engine.close() }

        let code = "let count = 42 // 注释"
        let language = try #require(engine.syntax.language(forPath: "Sample.swift", content: code))
        let lines = await engine.syntax.highlight(code, as: language)
        let firstLine = try #require(lines.first)

        #expect(lines.count == 1)
        #expect(firstLine.reduce(0) { $0 + $1.length } == code.utf16.count)
        #expect(firstLine.first == SyntaxSpan(length: 3, style: .keyword))
        #expect(firstLine.contains { $0.style == .number })
        #expect(firstLine.contains { $0.style == .comment })
    }
}

// MARK: - Archives & Lifecycle

extension HeadlessEngineTests {
    /// 活动归档（结构化 + 旧版兼容）及基准归档往返（由 Rust SHA-256 摘要驱动）。
    @Test("活动归档与摘要基准存储")
    func activityArchivesWithoutCryptoKit() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appending(path: "spooky-engine-tests-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let repo = RepositoryLocation.local(path: "/tmp/demo")
        let baselineArchive = ActivityBaselineArchive(directory: tempDir)

        let stashes = [
            StashEntry(
                index: 0,
                id: String(repeating: "a", count: 40),
                parents: [String(repeating: "b", count: 40)],
                date: Date(),
                subject: "wip"
            ),
        ]
        let inventory = ActivityInventory.stashes(stashes)
        baselineArchive.save([.stashes: inventory], of: repo)

        let restored = baselineArchive.load(repo)
        #expect(restored[.stashes] == inventory)
    }

    /// 默认 `CoreEngine` 不配置活动与基准归档目录（纯内存隔离）；显式设置后由 Rust 落盘并可恢复。
    @Test("CoreEngine 活动与基准默认内存隔离及显式落盘恢复")
    func coreEngineActivityDiskIsolationAndExplicitDirectories() async {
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

        #expect(engine.activities.archiveDirectory == nil)
        #expect(engine.activities.baselineDirectory == nil)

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
        _ = engine.activities.changes(of: .branches, items: ["refs/heads/main": "a1"], in: repo)

        #expect(!FileManager.default.fileExists(atPath: supportDir.appending(path: "Activity").path))
        #expect(!FileManager.default.fileExists(atPath: supportDir.appending(path: "Baselines").path))

        // 显式指定目录后，写入与恢复全部走 Rust ActivityEngine
        let activityDir = tempRoot.appending(path: "CustomActivity", directoryHint: .isDirectory)
        let baselinesDir = tempRoot.appending(path: "CustomBaselines", directoryHint: .isDirectory)

        engine.activities.setArchiveDirectory(activityDir)
        engine.activities.setBaselineDirectory(baselinesDir)
        #expect(engine.activities.archiveDirectory == activityDir)
        #expect(engine.activities.baselineDirectory == baselinesDir)

        let now = Date(timeIntervalSince1970: 1_700_000_100)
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

        // 另一独立实例从同一目录恢复，应读回未过期记录
        let restoredEngine = HeadlessActivityEngine()
        let restored = await restoredEngine.restore(from: activityDir, now: now)
        #expect(restored.map(\.id) == [diskEntry.id])
        #expect(restoredEngine.archiveDirectory == activityDir)
    }

    /// 书签内存 O(1) 读索引与快照同步在嵌套移动、最近打开、失效标记与目录不存在场景下保持一致。
    @Test("BookmarkEngine 单次快照同步与内存读索引一致性")
    func bookmarkEngineSnapshotAndReadIndices() {
        let persistence = InMemoryPersistence()
        let bookmarks = BookmarkEngine(persistence: persistence)

        let folderID = bookmarks.addFolder(named: "Group")
        let nestedID = bookmarks.addFolder(named: "Sub", into: folderID)
        let repoA = RepositoryLocation.local(path: "/tmp/repo-a")
        let repoB = RepositoryLocation.remote(host: "box", path: "/srv/repo-b")
        let idA = bookmarks.add(repoA, into: nestedID)
        let idB = bookmarks.add(repoB)

        #expect(bookmarks.repositories.map(\.id) == [idA, idB])
        #expect(bookmarks.bookmark(idA)?.location == repoA)
        #expect(bookmarks.bookmark(folderID)?.isFolder ?? false)
        #expect(bookmarks.bookmark(for: repoB)?.id == idB)
        #expect(bookmarks.parent(of: idA) == nestedID)
        #expect(bookmarks.parent(of: nestedID) == folderID)
        #expect(bookmarks.parent(of: idB) == nil)
        #expect(bookmarks.parent(of: UUID()) == nil)

        // 最近打开时间、清空时间与失效集合同步更新
        let t1 = Date(timeIntervalSince1970: 1_700_000_000)
        let t2 = Date(timeIntervalSince1970: 1_700_000_100)
        bookmarks.recordOpened(repoA, at: t1)
        bookmarks.recordOpened(repoB, at: t2)
        #expect(bookmarks.recentlyOpened.map(\.id) == [idB, idA])

        bookmarks.clearRecentlyOpened(at: t1)
        #expect(bookmarks.recentlyOpened.map(\.id) == [idB])

        bookmarks.markMissing(repoB, directoryGone: true)
        #expect(bookmarks.isMissing(repoB))
        #expect(bookmarks.isDirectoryGone(repoB))
        #expect(!bookmarks.isMissing(repoA))

        // 重定向位置与移动节点后索引同步刷新
        let repoARelocated = RepositoryLocation.local(path: "/tmp/repo-a-real")
        bookmarks.relocate(repoA, to: repoARelocated)
        #expect(bookmarks.bookmark(for: repoA) == nil)
        #expect(bookmarks.bookmark(for: repoARelocated)?.id == idA)

        bookmarks.move([idA], into: nil, at: 0)
        #expect(bookmarks.parent(of: idA) == nil)
        #expect(bookmarks.repositories.map(\.id) == [idA, idB])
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

        // 1. 设置、书签、工作树、身份档案、主题与自定义按钮子引擎经 FFI 同步更新
        engine.settings.setAutoFetchInterval(300)
        #expect(engine.settings.current.autoFetchInterval == 300)

        let bookmarkID = engine.bookmarks.add(repo)
        engine.worktrees.setExpanded(bookmarkID, true)
        #expect(engine.worktrees.isExpanded(bookmarkID))

        let savedProfile = try engine.userProfiles.save(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com")
        )
        #expect(engine.userProfiles.profiles == [savedProfile])

        try engine.themes.installDefaultThemes()
        let customTheme = try engine.themes.create(named: "Headless", dark: true)
        #expect(engine.themes.current(dark: true) == customTheme)

        engine.toolbarButtons.save(CustomToolbarButton(name: "Deploy", script: "echo ok"))
        #expect(engine.toolbarButtons.buttons.map(\.name) == ["Deploy"])

        // 2. 活动引擎、托管账号与凭据引擎、主机别名迁移联动
        let entry = HeadlessActivityEntry(kind: .repository, repository: repo, operation: .sync(.quickFetch))
        engine.activities.insert(entry)
        engine.activities.finish(entry.id, status: .finished)

        let account = try engine.hostingAccounts.saveToken(
            HostingUser(username: "rakuyo", name: nil),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_headless"
        )
        #expect(engine.credentials.scopes() == ["https://github.com"])
        #expect(engine.credentials.account(for: "https://github.com/o/r.git")?.id == account.id)

        try secrets.setPassword("pw", service: HostAliasRecordsEngine.remoteKeychainPrefix + "srv-a", account: "user")
        engine.renameHostAlias("srv-a", to: "srv-b")
        let renamedRepo = RepositoryLocation.remote(host: "srv-b", path: "/srv/app")
        #expect(engine.bookmarks.bookmark(for: renamedRepo)?.id == bookmarkID)
        #expect(secrets.password(service: HostAliasRecordsEngine.remoteKeychainPrefix + "srv-b", account: "user") == "pw")

        // 3. 异步工作树读取经事件信号完成并触发 `.worktreesUpdated`
        let (loadedStream, loadedSignal) = AsyncStream<RepositoryLocation>.makeStream()
        engine.worktrees.onLoad = { location in loadedSignal.yield(location) }
        engine.worktrees.load([renamedRepo])

        for await loadedLocation in loadedStream {
            #expect(loadedLocation == renamedRepo)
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
        #expect(received.contains(.activitiesChanged))
        #expect(received.contains(.worktreeExpansionChanged))
        #expect(received.contains(.worktreesUpdated(location: renamedRepo)))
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

// MARK: - Write Queue

extension HeadlessEngineTests {
    /// 显式指定自定义 UUID 的排队条目在取消时，events() 流必须无损还原该 UUID。
    @Test("写队列显式 UUID 事件流无损还原")
    func writeQueueExplicitUUIDEvents() async {
        let queue = WriteQueueEngine()
        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/app")
        let ownerA = UUID()
        var streamIterator = queue.events().makeAsyncIterator()
        let customID = UUID()
        let blocker = WriteQueueItem(location: repo, ownerID: ownerA, operation: .sync(.fetch))
        let explicitItem = WriteQueueItem(
            id: customID,
            location: repo,
            ownerID: ownerA,
            operation: .sync(.push)
        )

        #expect(explicitItem.hasExplicitID)
        #expect(queue.begin(blocker))
        queue.enqueue(explicitItem)
        queue.cancel(explicitItem)
        queue.finish(blocker)

        var endedID: UUID? = nil

        while let event = await streamIterator.next() {
            if
                case .itemEnded(let id, _, let operation, let reason) = event,
                operation == .sync(.push),
                reason == .user
            {
                endedID = id
                break
            }
        }

        #expect(endedID == customID)
    }
}

// MARK: - Side-by-Side Selection

extension HeadlessEngineTests {
    /// 两栏视图里选行的范围跟着屏幕上的栏走：拖动留在按下的一栏，⇧ 点选只在起点位于另一栏时才按补丁的顺序跨栏；
    /// 不给出栏时是单栏，范围仍是连续的显示行。
    @Test("两栏的选行范围按栏计算，单栏仍取连续的显示行")
    func sideBySideSelectionRanges() throws {
        // 左栏：a，b1，b2，c，d；右栏：a，B1，B2，B3，c，D；显示行序号与补丁行标识按补丁顺序都是 0–8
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

        // 右栏先选中 B2，再在左栏从 b2 拖到另一段改动的 d：只选中左栏两者之间的删除行，
        // 补丁顺序上夹在中间的 B1、B3 没有被带上
        core.activate(at: 4)
        core.begin(at: 2, extending: false, side: .old)
        core.drag(to: 7)
        core.end()

        #expect(core.selected == [2, 4, 7])

        // 从已选的 d 起拖是取消，一直拖回 b1：左栏经过的行取消选中，右栏原有的 B2 不变
        core.begin(at: 7, extending: false, side: .old)
        core.drag(to: 1)
        core.end()

        #expect(core.selected == [4])

        // ⇧ 点选的起点 B1 与点到的 D 同在右栏：只取右栏两者之间的新增行，左栏的 d 不在其中
        core.clear()
        core.activate(at: 3)
        core.begin(at: 8, extending: true, side: .new)
        core.end()

        #expect(core.selected == [3, 4, 5, 8])

        // 起点 b2 在左栏、点到的 B3 在右栏：按补丁的顺序取两者之间的全部改动行，b1 在起点之前，不在其中
        core.clear()
        core.activate(at: 2)
        core.begin(at: 5, extending: true, side: .new)
        core.end()

        #expect(core.selected == [2, 3, 4, 5])

        // 没有起点时从块首的上下文行起；上下文行两栏都有，范围留在点到的一栏
        core.clear()
        core.begin(at: 5, extending: true, side: .new)
        core.end()

        #expect(core.selected == [3, 4, 5] && core.anchor == 0)

        // 单栏不给出栏：同样的拖动与 ⇧ 点选取连续的显示行，删除行与新增行都在范围里
        core.clear()
        core.begin(at: 2, extending: false)
        core.drag(to: 7)
        core.end()

        #expect(core.selected == [2, 3, 4, 5, 7])

        core.clear()
        core.activate(at: 2)
        core.begin(at: 5, extending: true)
        core.end()

        #expect(core.selected == [2, 3, 4, 5])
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
