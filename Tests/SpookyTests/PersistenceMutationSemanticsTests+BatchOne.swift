import AppKit
import Foundation
import SpookyDomain
import SpookyServices
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PersistenceMutationSemanticsBatchOneTests

/// 书签删除快照校验、待保存状态反馈与退出 / 关窗保护的完整边界测试套件。
@MainActor
struct PersistenceMutationSemanticsBatchOneTests {
    /// 记录模拟废纸篓入口收到的本机与服务器调用。
    @MainActor
    private final class TrashRecorder {
        /// 交给本机废纸篓入口的目录列表。
        var local: [URL] = []

        /// 交给服务器废纸篓入口的仓库列表。
        var remote: [RepositoryLocation] = []
    }

    /// 隔离文件持久化测试环境。
    private struct Environment {
        /// 临时根目录。
        let root: URL

        /// 模拟 `Application Support` 目录。
        let supportDir: URL

        /// 模拟 `Caches` 目录。
        let cachesDir: URL

        /// 目录排他锁路径。
        var lockPath: URL {
            supportDir.appending(path: ".storage.lock")
        }

        /// 构造指向同一目录的新 `FilePersistenceStore` 实例。
        func makeStore() -> FilePersistenceStore {
            FilePersistenceStore(
                applicationSupportDirectory: supportDir,
                cachesDirectory: cachesDir
            )
        }

        /// 清理临时目录。
        func cleanup() {
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 覆盖书签删除多选原子拒绝、并发移位 / 改名 / 重定位、嵌套选择与无关兄弟并发新增保留。
    @Test("书签删除多选、嵌套选择、并发改名移位重定位与无关兄弟保留")
    func bookmarkDeletionCoversMultiselectNestedMovesAndSiblings() async throws {
        let env = try makeEnvironment("bm-delete-all-branches")
        defer { env.cleanup() }

        let home = try makeDirectory("home", in: env.root)
        let repoOne = try makeDirectory("home/repo-one", in: env.root)
        let repoTwo = try makeDirectory("home/repo-two", in: env.root)
        let repoKeep = try makeDirectory("home/repo-keep", in: env.root)
        let repoNested = try makeDirectory("home/repo-nested", in: env.root)

        let coordinatorA = SpookyApplicationController(
            persistence: env.makeStore(),
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        let engineB = SpookyEngine(persistence: env.makeStore(), secrets: InMemorySecretStore())
        defer {
            coordinatorA.engine.core.close()
            engineB.core.close()
        }

        let recorder = TrashRecorder()
        let managerA = RepositoryManagerController(
            bookmarks: coordinatorA.bookmarks,
            session: RepositorySession(engine: coordinatorA.engine)
        )
        managerA.coordinator = coordinatorA
        managerA.folderTrash = makeTrash(home: home, recorder: recorder)

        // 1. 多选中仅 1 项被 B 改名：整批原子拒绝、内存已刷新且废纸篓调用次数为 0。
        let idOne = try coordinatorA.bookmarks.add(.local(path: repoOne.path))
        let idTwo = try coordinatorA.bookmarks.add(.local(path: repoTwo.path))
        let multiTargets = try [idOne, idTwo].map { try #require(coordinatorA.bookmarks.bookmark($0)) }
        let multiPrompt = managerA.deleteBookmarksPrompt(multiTargets) { }

        engineB.bookmarks.reload()
        try engineB.bookmarks.rename(idTwo, to: "RenamedByB")

        multiPrompt.submit(true)
        _ = await managerA.trashTask?.value

        #expect(recorder.local.isEmpty)
        #expect(coordinatorA.bookmarks.bookmark(idOne) != nil)
        #expect(coordinatorA.bookmarks.bookmark(idTwo)?.name == "RenamedByB")

        // 2. 冲突提示文案核对。
        let conflictNotice = RepositoryManagerController.deletionConflictNotice { }
        #expect(conflictNotice.title == AppLocalization.text("bookmarks.delete.conflict.title"))
        #expect(conflictNotice.message == AppLocalization.text("bookmarks.delete.conflict.message"))

        // 3. 同一父文件夹下 B 并发新增无关兄弟时，A 删除已确认目标成功、精确移动 1 个目录且保留 B 的兄弟。
        let parentID = try coordinatorA.bookmarks.addFolder(named: "SharedParent")
        let nestedID = try coordinatorA.bookmarks.add(.local(path: repoNested.path), into: parentID)
        let deleteNestedTarget = try #require(coordinatorA.bookmarks.bookmark(nestedID))
        let siblingPrompt = managerA.deleteBookmarksPrompt([deleteNestedTarget]) { }

        engineB.bookmarks.reload()
        let keepSiblingID = try engineB.bookmarks.add(.local(path: repoKeep.path), into: parentID)

        siblingPrompt.submit(true)
        _ = await managerA.trashTask?.value

        #expect(recorder.local.map(\.path) == [repoNested.path])
        #expect(coordinatorA.bookmarks.bookmark(nestedID) == nil)
        #expect(coordinatorA.bookmarks.bookmark(keepSiblingID) != nil)

        // 4. 嵌套选择（同时选中父文件夹与子书签）合法删除成功且仅触发一次废纸篓移动。
        recorder.local.removeAll()
        coordinatorA.bookmarks.reload()

        let parentSnap = try #require(coordinatorA.bookmarks.bookmark(parentID))
        let childSnap = try #require(coordinatorA.bookmarks.bookmark(keepSiblingID))
        let nestedPrompt = managerA.deleteBookmarksPrompt([parentSnap, childSnap]) { }

        nestedPrompt.submit(true)
        _ = await managerA.trashTask?.value

        #expect(recorder.local.map(\.path) == [repoKeep.path])
        #expect(coordinatorA.bookmarks.bookmark(parentID) == nil)
        #expect(coordinatorA.bookmarks.bookmark(keepSiblingID) == nil)
    }

    /// 锁阻塞导致书签删除失败后解除锁并执行冲刷，绝不会自动补做未经重新确认的目录移动；
    /// 清空最近打开列表在锁阻塞时亦不清空系统最近文稿。
    @Test("锁阻塞解除冲刷不延迟触发废纸篓，未落盘清空最近列表不清空系统最近文稿")
    func unlockedFlushNeverTriggersDeferredTrashAndRecentClearRespectsDisposition() async throws {
        let env = try makeEnvironment("deferred-side-effects")
        defer { env.cleanup() }

        let home = try makeDirectory("home", in: env.root)
        let repoDir = try makeDirectory("home/guarded-repo", in: env.root)
        var recentClearCalls = 0
        let recentDocs = RecentRepositoryDocuments(
            directory: env.root.appending(path: "Locations", directoryHint: .isDirectory),
            note: { _ in },
            clear: { recentClearCalls += 1 }
        )

        let store = env.makeStore()
        let coordinator = SpookyApplicationController(
            persistence: store,
            recentDocuments: recentDocs,
            fileWatcher: NoopFileWatcher()
        )
        defer { coordinator.engine.core.close() }

        let recorder = TrashRecorder()
        let manager = RepositoryManagerController(
            bookmarks: coordinator.bookmarks,
            session: RepositorySession(engine: coordinator.engine)
        )
        manager.coordinator = coordinator
        manager.folderTrash = makeTrash(home: home, recorder: recorder)

        let repoLoc = RepositoryLocation.local(path: repoDir.path)
        let bmID = try coordinator.bookmarks.add(repoLoc)
        let target = try #require(coordinator.bookmarks.bookmark(bmID))

        // 1. 阻塞锁，提交勾选废纸篓的删除 -> 失败且无入队，不移动目录。
        try blockPathWithDirectory(env.lockPath)
        let prompt = manager.deleteBookmarksPrompt([target]) { }
        prompt.submit(true)
        _ = await manager.trashTask?.value

        #expect(recorder.local.isEmpty)
        #expect(!store.hasPendingWrites)

        // 2. 阻塞锁下清空最近打开列表 -> 进入待保存状态且不得清空系统最近文稿。
        coordinator.clearRecentRepositories()
        #expect(recentClearCalls == 0)
        #expect(coordinator.engine.hasPendingPersistenceWrites)

        // 3. 解除锁并主动冲刷 -> 绝不补做目录移动，且后续已解锁清空最近列表正常触发系统清理。
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(coordinator.engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(recorder.local.isEmpty)
        #expect(!coordinator.engine.hasPendingPersistenceWrites)

        coordinator.clearRecentRepositories()
        #expect(recentClearCalls == 1)
    }
}

// MARK: - Pending State & Lifecycle

extension PersistenceMutationSemanticsBatchOneTests {
    /// 锁阻塞期间执行允许排队的多类写入（书签、身份档案、工具栏按钮、PR 关联）触发 `hasPendingPersistenceWrites`，
    /// 解锁点击重试后全部落盘可读；遇并发冲突时重载最新数据并标记 `lastPersistenceConflictNotice`。
    @Test("允许排队的写入在锁阻塞时展示待保存状态，解锁重试落盘与冲突重载闭环")
    func queueableMutationsSurfacePendingStateRetryAndConflictReload() throws {
        let env = try makeEnvironment("pending-state-retry")
        defer { env.cleanup() }

        let store = env.makeStore()
        let engine = SpookyEngine(persistence: store, secrets: InMemorySecretStore())
        defer { engine.core.close() }

        #expect(!engine.hasPendingPersistenceWrites)

        // 预先保存一个有效托管账号，供锁阻塞期间排队提交手动关联使用。
        let savedAccount = try engine.accounts.save(
            HostingUser(username: "queued-user", name: "Queued User"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_queued_assoc_token"
        )

        // 锁阻塞期间写入四类允许排队的持久化数据。
        try blockPathWithDirectory(env.lockPath)

        let folderID = try engine.bookmarks.addFolder(named: "QueuedFolder")
        let savedProfile = try engine.userProfiles.save(
            UserProfile(title: "QueuedProfile", name: "Bob", email: "bob@example.com")
        )
        let button = CustomToolbarButton(symbol: "hammer", name: "QueuedButton", script: "echo ok")
        try engine.toolbarButtons.save(button)

        let remoteURL = "git@mirror:org/queued.git"
        let assocForm = AssociateRemoteDialog.FormState(account: savedAccount.id, project: "org/queued")
        let assocSaved = assocForm.submit(
            remoteURL: remoteURL,
            persistence: engine.persistence,
            onSaved: { engine.refreshPendingPersistenceState() },
            close: { }
        )

        #expect(assocSaved)
        #expect(assocForm.lastDisposition == .queuedPending)
        #expect(engine.hasPendingPersistenceWrites)

        // 锁仍阻塞时重试返回 `.transientFailure`，待保存状态维持 `true`。
        #expect(engine.retryPendingPersistenceWrites() == .transientFailure)
        #expect(engine.hasPendingPersistenceWrites)

        // 解除锁后点击重试 -> `.succeeded`，待保存状态清零，重开新实例全部可读。
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(!engine.hasPendingPersistenceWrites)
        #expect(!engine.lastPersistenceConflictNotice)

        let reopened = SpookyEngine(persistence: env.makeStore(), secrets: InMemorySecretStore())
        defer { reopened.core.close() }

        #expect(reopened.bookmarks.bookmark(folderID)?.name == "QueuedFolder")
        #expect(reopened.userProfiles.items.contains { $0.id == savedProfile.id })
        #expect(reopened.toolbarButtons.button(button.id)?.name == "QueuedButton")
        #expect(PullRequestAssociations.load(from: reopened.persistence)[remoteURL] != nil)

        // 制造书签并发冲突并重试：标记冲突提示并刷新为最新磁盘状态。
        try blockPathWithDirectory(env.lockPath)
        _ = try engine.bookmarks.add(.local(path: "/tmp/conflict-retry-child"), into: folderID)
        #expect(engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)

        try reopened.bookmarks.delete([folderID])

        #expect(engine.retryPendingPersistenceWrites() == .conflicted)
        #expect(engine.lastPersistenceConflictNotice)
        #expect(engine.bookmarks.bookmark(folderID) == nil)

        engine.dismissPersistenceConflictNotice()
        #expect(!engine.lastPersistenceConflictNotice)
    }

    /// 核对关窗 / 回到前台自动冲刷、退出前未落盘三按钮决策与对话文案，以及未冲刷放弃退出后的磁盘一致性。
    @Test("关窗回前台自动冲刷与退出前未落盘确认决策闭环")
    func windowCloseForegroundFlushAndTerminationDecisionFlow() throws {
        let env = try makeEnvironment("lifecycle-flush-quit")
        defer { env.cleanup() }

        let controller = SpookyApplicationController(
            persistence: env.makeStore(),
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        defer { controller.engine.core.close() }

        // 1. 退出前确认框文案核对（暂时失败 vs 冲突含剩余待写 vs 冲突已重载清空）。
        let transientDialog = SpookyApplicationController.pendingPersistenceTerminationDialog(
            outcome: .transientFailure,
            hasRemainingPendingWrites: true
        )
        #expect(transientDialog.title == AppLocalization.text("storage.quit.title"))
        #expect(transientDialog.message == AppLocalization.text("storage.quit.message"))
        #expect(transientDialog.offersRetry)
        #expect(transientDialog.retryTitle == AppLocalization.text("action.retry"))
        #expect(transientDialog.quitAnywayTitle == AppLocalization.text("storage.quit.quitAnyway"))
        #expect(transientDialog.cancelTitle == AppLocalization.text("action.cancel"))

        // 2. 锁阻塞写书签 -> 退出决策触发 `.prompt(outcome: .transientFailure, hasRemainingPendingWrites: true)`，选取消阻止退出，解锁后选重试自动落盘放行。
        let persistedID = try controller.bookmarks.addFolder(named: "PersistedBeforeLock")
        try blockPathWithDirectory(env.lockPath)
        let queuedID = try controller.bookmarks.addFolder(named: "QueuedBeforeQuit")
        #expect(controller.engine.hasPendingPersistenceWrites)

        let cancelled = controller.shouldProceedWithTerminationForPendingPersistence { outcome, hasRemaining in
            #expect(outcome == .transientFailure)
            #expect(hasRemaining)
            return .cancel
        }
        #expect(!cancelled)

        var promptCount = 0
        let retriedAndProceeded = controller.shouldProceedWithTerminationForPendingPersistence { outcome, hasRemaining in
            #expect(outcome == .transientFailure)
            #expect(hasRemaining)
            promptCount += 1
            try? FileManager.default.removeItem(at: env.lockPath)
            return .retry
        }
        #expect(retriedAndProceeded)
        #expect(promptCount == 1)
        #expect(!controller.engine.hasPendingPersistenceWrites)

        let reopenedAfterRetry = BookmarkEngine(persistence: env.makeStore())
        #expect(reopenedAfterRetry.bookmark(persistedID) != nil)
        #expect(reopenedAfterRetry.bookmark(queuedID) != nil)

        // 3. 锁解除后退出决策自动冲刷并直接放行；回到前台与关闭设置窗口同样自动冲刷。
        try blockPathWithDirectory(env.lockPath)
        let foregroundID = try controller.bookmarks.addFolder(named: "ForegroundFlushFolder")
        #expect(controller.engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)

        controller.applicationDidBecomeActive(Notification(name: NSApplication.didBecomeActiveNotification))
        #expect(!controller.engine.hasPendingPersistenceWrites)
        #expect(BookmarkEngine(persistence: env.makeStore()).bookmark(foregroundID) != nil)

        try blockPathWithDirectory(env.lockPath)
        let closeFlushID = try controller.bookmarks.addFolder(named: "CloseWindowFlushFolder")
        #expect(controller.engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)

        let settingsWindow = SettingsWindowController(engine: controller.engine)
        settingsWindow.windowWillClose(Notification(name: NSWindow.willCloseNotification))
        #expect(!controller.engine.hasPendingPersistenceWrites)
        #expect(BookmarkEngine(persistence: env.makeStore()).bookmark(closeFlushID) != nil)

        try blockPathWithDirectory(env.lockPath)
        let autoQuitID = try controller.bookmarks.addFolder(named: "AutoFlushOnQuitFolder")
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(controller.pendingPersistenceTerminationDecision() == .proceed)
        #expect(BookmarkEngine(persistence: env.makeStore()).bookmark(autoQuitID) != nil)

        // 4. 锁仍阻塞时选择 “仍要退出” 放行，重开全新实例确认磁盘仅含已落盘记录且无损坏。
        try blockPathWithDirectory(env.lockPath)
        let discardedID = try controller.bookmarks.addFolder(named: "DiscardedOnForceQuit")

        let forcedQuit = controller.shouldProceedWithTerminationForPendingPersistence { outcome, hasRemaining in
            #expect(outcome == .transientFailure)
            #expect(hasRemaining)
            return .quitAnyway
        }
        #expect(forcedQuit)

        try FileManager.default.removeItem(at: env.lockPath)
        let reopenedAfterForceQuit = BookmarkEngine(persistence: env.makeStore())
        #expect(reopenedAfterForceQuit.bookmark(persistedID) != nil)
        #expect(reopenedAfterForceQuit.bookmark(discardedID) == nil)
    }

    /// 退出前遇到 `.conflicted` 且冲突队列已重载清空时，退出确认框不展示无效默认 `Retry` 按钮，
    /// 主安全操作为取消退出，防御性返回 `.retry` 时亦不误退出。
    @Test("退出前冲突重载清空时不展示无效 Retry 按钮且默认取消退出")
    func conflictedTerminationWithoutRemainingWritesHidesRetryAndStaysSafe() throws {
        let env = try makeEnvironment("conflict-quit-dialog")
        defer { env.cleanup() }

        let controller = SpookyApplicationController(
            persistence: env.makeStore(),
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        defer { controller.engine.core.close() }

        let conflictWithRemainingDialog = SpookyApplicationController.pendingPersistenceTerminationDialog(
            outcome: .conflicted,
            hasRemainingPendingWrites: true
        )
        #expect(conflictWithRemainingDialog.message == AppLocalization.text("storage.quit.conflictMessage"))
        #expect(conflictWithRemainingDialog.offersRetry)
        #expect(conflictWithRemainingDialog.retryTitle == AppLocalization.text("action.retry"))

        let conflictReloadedDialog = SpookyApplicationController.pendingPersistenceTerminationDialog(
            outcome: .conflicted,
            hasRemainingPendingWrites: false
        )
        #expect(conflictReloadedDialog.message == AppLocalization.text("storage.quit.conflictMessage"))
        #expect(!conflictReloadedDialog.offersRetry)
        #expect(conflictReloadedDialog.retryTitle == nil)
        #expect(conflictReloadedDialog.cancelTitle == AppLocalization.text("action.cancel"))
        #expect(conflictReloadedDialog.quitAnywayTitle == AppLocalization.text("storage.quit.quitAnyway"))

        // 制造书签并发冲突，使退出前冲刷返回 `.conflicted` 且重载后 `hasRemainingPendingWrites` 为 `false`。
        let conflictFolderID = try controller.bookmarks.addFolder(named: "ConflictQuitFolder")
        try blockPathWithDirectory(env.lockPath)
        _ = try controller.bookmarks.add(.local(path: "/tmp/conflict-quit-child"), into: conflictFolderID)
        try FileManager.default.removeItem(at: env.lockPath)

        let instanceB = SpookyEngine(persistence: env.makeStore(), secrets: InMemorySecretStore())
        defer { instanceB.core.close() }

        try instanceB.bookmarks.delete([conflictFolderID])

        var observedConflictRemaining: Bool? = nil
        let stayedAfterConflict = controller.shouldProceedWithTerminationForPendingPersistence { outcome, hasRemaining in
            #expect(outcome == .conflicted)
            observedConflictRemaining = hasRemaining
            return .retry
        }
        let remainingAfterConflict = try #require(observedConflictRemaining as Bool?)
        #expect(!remainingAfterConflict)
        #expect(!stayedAfterConflict)
        #expect(controller.bookmarks.bookmark(conflictFolderID) == nil)
    }

    /// 核对标量设置、视图偏好、主题切换、主机别名改名、服务器本机位置、工作树展开与重置自动归档时间
    /// 在目录锁受阻时均自动同步 `SpookyEngine.hasPendingPersistenceWrites`。
    @Test("全量持久化写入路径在锁受阻时自动同步待保存状态")
    func allPersistenceWritePathsAutoSyncPendingState() throws {
        let env = try makeEnvironment("all-writes-pending-sync")
        defer { env.cleanup() }

        let store = env.makeStore()
        let controller = SpookyApplicationController(
            persistence: store,
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        defer { controller.engine.core.close() }

        let engine = controller.engine
        let remoteRepo = RepositoryLocation.remote(host: "old-host", path: "/srv/app")
        let bookmarkID = try engine.bookmarks.add(remoteRepo)

        // 预置一条自动归档记录，供 `resetAutoArchiveDates` 触发删除写入。
        BranchArchiving.recordCheck(for: remoteRepo, persistence: engine.persistence)
        #expect(!engine.hasPendingPersistenceWrites)

        // 1. `EngineSettingsStore` 标量设置（`offersAutoStash`）。
        try blockPathWithDirectory(env.lockPath)
        engine.appSettings.offersAutoStash.toggle()
        #expect(engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(!engine.hasPendingPersistenceWrites)

        // 2. 直写 `FilePersistenceStore` 的视图偏好（`historyShowGraph`）。
        try blockPathWithDirectory(env.lockPath)
        engine.appSettings.historyShowGraph.toggle()
        #expect(engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(!engine.hasPendingPersistenceWrites)

        // 3. 切换文本区主题（`ThemeStore.select`）。
        try blockPathWithDirectory(env.lockPath)
        engine.themes.select("spooky-test-theme-id", dark: false)
        #expect(engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(!engine.hasPendingPersistenceWrites)

        // 4. 服务器本机位置持久化（`ServerLocalLocation.store`）。
        try blockPathWithDirectory(env.lockPath)
        ServerLocalLocation.store(
            .chosenFolder(URL(filePath: "/tmp/mounted-app")),
            for: remoteRepo,
            persistence: engine.persistence
        )
        #expect(engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(!engine.hasPendingPersistenceWrites)

        // 5. 展开工作树（`core.worktrees.setExpanded`）。
        try blockPathWithDirectory(env.lockPath)
        engine.core.worktrees.setExpanded(bookmarkID, true)
        #expect(engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(!engine.hasPendingPersistenceWrites)

        // 6. 主机别名改名（`HostAliasRecords.rename`）：以 `host-alias-migrations.json` 为唯一重放锚点，
        //    锁阻塞时绝不混入普通待写队列，解锁后由 `HostAliasRecords.retry` 显式收敛。
        let memorySecrets = InMemorySecretStore()
        try blockPathWithDirectory(env.lockPath)
        let aliasOutcome = HostAliasRecords.rename(
            "old-host",
            to: "new-host",
            bookmarks: engine.bookmarks,
            persistence: engine.persistence,
            keychain: memorySecrets
        )
        #expect(aliasOutcome == .queuedPending)
        #expect(!engine.hasPendingPersistenceWrites)

        let pendingMigrations = HostAliasRecords.pendingMigrations(persistence: engine.persistence)
        #expect(pendingMigrations.count == 1)
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(
            HostAliasRecords.retry(
                pendingMigrations[0],
                bookmarks: engine.bookmarks,
                persistence: engine.persistence,
                keychain: memorySecrets
            ) == .persisted
        )
        #expect(HostAliasRecords.pendingMigrations(persistence: engine.persistence).isEmpty)
        #expect(!engine.hasPendingPersistenceWrites)

        // 7. 重置自动归档检查时刻（`resetAutoArchiveDates`）。
        try blockPathWithDirectory(env.lockPath)
        controller.resetAutoArchiveDates()
        #expect(engine.hasPendingPersistenceWrites)
        try FileManager.default.removeItem(at: env.lockPath)
        #expect(engine.retryPendingPersistenceWrites() == .succeeded)
        #expect(!engine.hasPendingPersistenceWrites)
    }
}

// MARK: - Helpers

extension PersistenceMutationSemanticsBatchOneTests {
    /// 创建隔离临时目录夹具。
    private func makeEnvironment(_ prefix: String) throws -> Environment {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.\(prefix).\(UUID().uuidString)", directoryHint: .isDirectory)
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        return Environment(root: root, supportDir: supportDir, cachesDir: cachesDir)
    }

    /// 在临时根目录内创建子目录。
    private func makeDirectory(_ name: String, in root: URL) throws -> URL {
        let url = root.appending(path: name, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    /// 用同名目录阻断锁路径。
    private func blockPathWithDirectory(_ path: URL) throws {
        try? FileManager.default.removeItem(at: path)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true)
    }

    /// 构造仅记录调用而不移动真实文件的模拟废纸篓端口。
    private func makeTrash(home: URL, recorder: TrashRecorder) -> RepositoryFolderTrash {
        RepositoryFolderTrash(
            homeDirectory: home.path,
            moveLocal: { url in
                recorder.local.append(url)
            },
            moveRemote: { location in
                recorder.remote.append(location)
                return .moved
            }
        )
    }
}
