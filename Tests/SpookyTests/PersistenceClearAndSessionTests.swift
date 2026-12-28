import AppKit
import Foundation
import SpookyDomain
import SpookyServices
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PersistenceClearAndSessionTests

/// 应用层清理待决策防越权、重试后快照同步、写队列相位、SVN 规划与快照重做废纸篓降级测试。
@Suite("持久化清空与会话边界测试", .serialized)
@MainActor
struct PersistenceClearAndSessionTests {
    /// 验证停在确认框等待点期间，退出检查、自动冲刷与普通写入均不得提前执行未确认清空。
    @Test("确认框等待决策期间退出检查、自动冲刷与普通写入不得提前删库")
    func appResetPendingDecisionBlocksTerminationFlushAndOrdinaryWrites() async throws {
        let env = try makeTestEnvironment("app-reset-wait")
        defer { env.cleanup() }

        env.defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)
        env.controller.engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        _ = try env.controller.engine.bookmarks.addFolder(named: "KeepFolder")

        let lockPath = env.supportDir.appending(path: ".storage.lock", directoryHint: .isDirectory)
        try blockWithNonEmptyDirectory(lockPath)

        let gate = AsyncPromptGate()

        let resetTask = Task { @MainActor in
            await env.controller.performPreferencesReset(
                keepingData: false,
                in: env.domain,
                of: env.defaults
            ) { _ in
                await gate.waitForUserDecision()
            }
        }

        // 确定性等待 `performPreferencesReset` 停在确认框等待点。
        await gate.waitUntilEntered()

        // 解除目录锁模拟仍停在确认框等待用户选择：依次触发退出检查、窗口冲刷与普通设置写入。
        try FileManager.default.removeItem(at: lockPath)

        _ = env.controller.pendingPersistenceTerminationDecision()
        env.controller.engine.flushPendingPersistenceIfNeeded()
        env.controller.engine.settings.setBool(false, forKey: EngineSettingsKey.fetchPrune)

        // 用户选择取消。
        gate.decide(retry: false)
        let succeeded = await resetTask.value
        #expect(!succeeded)

        let reopenedStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: InMemorySecretStore())
        defer { reopenedEngine.core.close() }

        #expect(
            reopenedEngine.bookmarks.items.map(\.name) == ["KeepFolder"],
            "original bookmark must remain intact after cancelling pending reset"
        )
        #expect(
            reopenedEngine.settings.current.historyPageSize == 500,
            "original historyPageSize must remain intact after cancelling pending reset"
        )
        #expect(
            !reopenedEngine.settings.current.fetchPrune,
            "ordinary setting written while waiting for decision must be preserved"
        )
    }

    /// 验证手动重试返回 `.succeeded` 后，原 `SpookyEngine.bookmarks` 快照立即可见合并后的书签与最新打开时间。
    @Test("手动重试成功后原书签引擎立即同步合并结果与最近打开时间")
    func appRetryPendingPersistenceSyncsBookmarksAndRecents() throws {
        // 场景 1：书签树 A + 锁阻塞 B + 并发实例 C，重试后原引擎立即含 A、B、C 三项。
        do {
            let env = try makeTestEnvironment("retry-sync-folders")
            defer { env.cleanup() }

            let lockPath = env.supportDir.appending(path: ".storage.lock", directoryHint: .isDirectory)
            let engine = env.controller.engine

            _ = try engine.bookmarks.addFolder(named: "A")

            try blockWithNonEmptyDirectory(lockPath)
            _ = try engine.bookmarks.addFolder(named: "B")
            #expect(engine.hasPendingPersistenceWrites)
            try FileManager.default.removeItem(at: lockPath)

            let peerStore = FilePersistenceStore(
                applicationSupportDirectory: env.supportDir,
                cachesDirectory: env.cachesDir
            )
            let peerEngine = SpookyEngine(persistence: peerStore, secrets: InMemorySecretStore())
            defer { peerEngine.core.close() }

            _ = try peerEngine.bookmarks.addFolder(named: "C")

            let outcome = engine.retryPendingPersistenceWrites()
            #expect(outcome == .succeeded)
            #expect(!engine.hasPendingPersistenceWrites)
            #expect(
                Set(engine.bookmarks.items.map(\.name)) == ["A", "B", "C"],
                "original SpookyEngine.bookmarks.items must immediately contain A, B, and C after retry"
            )
        }

        // 场景 2：锁阻塞记录 1700000010，并发实例在 1700000015 清空并在 1700000020 重开，重试后原引擎立即同步为 1700000020。
        do {
            let env = try makeTestEnvironment("retry-sync-recents")
            defer { env.cleanup() }

            let lockPath = env.supportDir.appending(path: ".storage.lock", directoryHint: .isDirectory)
            let repo = RepositoryLocation.local(path: "/tmp/spooky-retry-sync-swift-repo")
            let engine = env.controller.engine

            try blockWithNonEmptyDirectory(lockPath)
            _ = try engine.bookmarks.recordOpened(repo, at: Date(timeIntervalSince1970: 1_700_000_010))
            try FileManager.default.removeItem(at: lockPath)

            let peerStore = FilePersistenceStore(
                applicationSupportDirectory: env.supportDir,
                cachesDirectory: env.cachesDir
            )
            let peerEngine = SpookyEngine(persistence: peerStore, secrets: InMemorySecretStore())
            defer { peerEngine.core.close() }

            _ = peerEngine.bookmarks.clearRecentlyOpened(at: Date(timeIntervalSince1970: 1_700_000_015))
            _ = try peerEngine.bookmarks.recordOpened(repo, at: Date(timeIntervalSince1970: 1_700_000_020))

            let outcome = engine.retryPendingPersistenceWrites()
            #expect(outcome == .succeeded)
            #expect(!engine.hasPendingPersistenceWrites)
            #expect(engine.bookmarks.recentlyOpened.count == 1)
            #expect(
                engine.bookmarks.recentlyOpened.first?.lastOpened?.timeIntervalSince1970 == 1_700_000_020,
                "original SpookyEngine.bookmarks.recentlyOpened must immediately sync to 1700000020"
            )
        }
    }

    /// 验证排队项 `performStart` 同步栈内因无法弹 sheet 立即调用 `queue.resume(item)` 并返回 `false` 时，
    /// 写队列不得永久卡死在 `AskingUser`。
    @Test("写队列 performStart 同步调用 resume 后返回 false 不得永久死锁在 AskingUser")
    func writeQueueAskingUserSyncResumeDoesNotDeadlockQueue() async {
        let queue = WriteQueueEngine()
        let location = RepositoryLocation.local(path: "/tmp/spooky-write-queue-sync-resume")

        let item0 = WriteQueueItem(
            location: location,
            operation: .workingCopy(.commit),
            touchesWorkingCopy: true
        )
        #expect(queue.begin(item0))

        var item1Resumed = false
        var item2Started = false
        var item1EnteredContinuation: CheckedContinuation<Void, Never>? = nil

        let item1 = WriteQueueItem(
            location: location,
            operation: .workingCopy(.commit),
            touchesWorkingCopy: true,
            start: { current in
                // 模拟 `presentStash` 因已有 sheet 无法弹出，立即拒绝自动储藏并同步调用 `resume`。
                let resumed = queue.resume(current)
                item1Resumed = resumed

                if resumed {
                    queue.finish(current)
                }

                item1EnteredContinuation?.resume()
                item1EnteredContinuation = nil
                return false
            }
        )

        let item2 = WriteQueueItem(
            location: location,
            operation: .workingCopy(.commit),
            touchesWorkingCopy: true,
            start: { current in
                item2Started = true
                queue.finish(current)
                return true
            }
        )

        queue.enqueue(item1)
        queue.enqueue(item2)

        await withCheckedContinuation { continuation in
            item1EnteredContinuation = continuation
            queue.finish(item0)
        }

        // 让出一次主线程以完成 `driveAdvance` 收尾及后续推进。
        await Task.yield()
        await Task.yield()

        #expect(item1Resumed, "synchronous resume inside start must succeed instead of failing on phase mismatch")
        #expect(item2Started, "queued item2 must run instead of deadlocking behind AskingUser")
        #expect(queue.isIdle(location), "write queue must return to idle instead of sticking in AskingUser")
    }

    /// 验证 `RepositoryCommand.svn(.publish, ...)` 必须锁定工作区并附带推送活动目标。
    @Test("SVN publish 命令规划必须锁定工作区并设置推送活动目标")
    func svnPublishCommandPlanLocksWorkingCopyAndSetsActivityTarget() {
        let command = RepositoryCommand.svn(.publish, remote: "origin", plan: nil)

        #expect(
            command.executionMeta.touchesWorkingCopy,
            "SVN publish command must mark touchesWorkingCopy"
        )
        #expect(
            command.activityTarget != nil,
            "SVN publish command must provide a push ActivityTarget"
        )
    }

    /// 验证 `.snapshot` 重做产生含 `location == nil` 的 `TrashLog` 条目时，撤销栈必须降级为不可撤销。
    @Test("快照重做遇到未知废纸篓位置时必须降级为不可撤销")
    func snapshotRedoWithUnknownTrashLocationDegradesToIrreversible() {
        let history = RepositoryUndoHistory()
        let before = makeSampleRepositoryState(indexTree: "1111111111111111111111111111111111111111")
        let after = makeSampleRepositoryState(indexTree: "2222222222222222222222222222222222222222")
        let originalTrashed = [TrashedItem(path: "/tmp/repo/a.txt", location: "/tmp/trash/a.txt")]

        let entry = RepositoryUndoEntry(
            operation: .files(.trash),
            change: .snapshot(before: before, after: after, trashed: originalTrashed)
        )

        history.record(entry)
        history.finishUndo(entry)
        #expect(history.redoEntries.count == 1)

        // 重做重新移进废纸篓时未能获得废纸篓路径（`location == nil`）。
        let unknownLocationTrashed = [TrashedItem(path: "/tmp/repo/a.txt", location: nil)]
        history.finishRedo(
            entry,
            change: .snapshot(before: before, after: after, trashed: unknownLocationTrashed)
        )

        #expect(
            history.undoEntries.isEmpty,
            "snapshot redo with unknown trash location must not push an un-undoable entry onto undoEntries"
        )
        #expect(
            history.irreversibleOperation == .files(.trash),
            "snapshot redo with unknown trash location must degrade undo history to irreversible"
        )
    }
}

// MARK: - Reset Guard & Stale Account Removal

extension PersistenceClearAndSessionTests {
    /// 验证 Reset User Defaults 在弹出首个确认框之前即置位 `isPreferencesResetInProgress` 阻断重入，
    /// 取消时释放守卫，确认时顺利进入执行闭环且不被自身守卫误拦。
    @Test("重置偏好首个确认框等待期间即置位重入守卫且取消与确认均正确收敛")
    func resetUserDefaultsGuardsReentryDuringInitialConfirmationPrompt() async throws {
        let env = try makeTestEnvironment("reset-initial-confirm-guard")
        defer { env.cleanup() }

        env.defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)
        env.controller.engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)

        let confirmGate = AsyncPromptGate()

        // 1. 发起 Reset 后同步检查：尚未等待确认框返回，`isPreferencesResetInProgress` 即已置位。
        let firstTaskHandle = env.controller.beginResetUserDefaults(
            in: env.domain,
            of: env.defaults,
            confirm: {
                await confirmGate.waitForUserDecision()
            },
            shouldRetry: { _ in false }
        )
        let firstTask = try #require(firstTaskHandle)
        #expect(
            env.controller.isPreferencesResetInProgress,
            "isPreferencesResetInProgress must be set synchronously before initial confirmation prompt"
        )

        await confirmGate.waitUntilEntered()

        // 2. 首个确认框等待期间，再次发起 Reset、Clear 或直接调用 performPreferencesReset 均应被拦截。
        let reentrantReset = env.controller.beginResetUserDefaults(
            in: env.domain,
            of: env.defaults,
            confirm: { true },
            shouldRetry: { _ in false }
        )
        let reentrantClear = env.controller.beginClearUserDefaults(
            in: env.domain,
            of: env.defaults,
            shouldRetry: { _ in false }
        )
        let reentrantDirect = await env.controller.performPreferencesReset(
            keepingData: true,
            in: env.domain,
            of: env.defaults,
            shouldRetry: { _ in false }
        )
        #expect(reentrantReset == nil)
        #expect(reentrantClear == nil)
        #expect(!reentrantDirect)

        // 3. 在首个确认框选择取消：守卫应恢复为 false，且既有设置保持不变。
        confirmGate.decide(retry: false)
        let cancelledResult = await firstTask.value
        #expect(!cancelledResult)
        #expect(!env.controller.isPreferencesResetInProgress)
        #expect(env.controller.engine.settings.current.historyPageSize == 500)

        // 4. 重新发起并在首个确认框确认：不得被自身守卫误拦截，完成后重置生效并释放守卫。
        let secondTaskHandle = env.controller.beginResetUserDefaults(
            in: env.domain,
            of: env.defaults,
            confirm: { true },
            shouldRetry: { _ in false }
        )
        let secondTask = try #require(secondTaskHandle)
        let confirmedResult = await secondTask.value
        #expect(confirmedResult)
        #expect(!env.controller.isPreferencesResetInProgress)
        #expect(env.controller.engine.settings.current.historyPageSize == 100)
    }

    /// 两个实例共享同一持久化目录与同一内存密钥库时，实例 A 持有旧账号快照期间实例 B 用同一实例和用户名重新登录更新了显示名与新令牌；
    /// 实例 A 按旧快照调用 `remove(oldSnapshot)` 必须报错拒绝，且账号与新令牌均保持完整。
    @Test("旧的账号删除确认不得误删并发重新登录后的账号与新凭据")
    func staleHostingAccountRemovalRejectsConcurrentlyReloggedAccountAndPreservesNewToken() throws {
        let env = try makeTestEnvironment("stale-hosting-account-remove")
        defer { env.cleanup() }

        let sharedSecrets = InMemorySecretStore()

        let storeA = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let storeB = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let engineA = SpookyEngine(persistence: storeA, secrets: sharedSecrets)
        let engineB = SpookyEngine(persistence: storeB, secrets: sharedSecrets)
        defer {
            engineA.core.close()
            engineB.core.close()
        }

        // 实例 A 登录并保留此时的账号快照。
        let oldSnapshot = try engineA.accounts.save(
            HostingUser(username: "octocat", name: "Old Display Name"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_old_token_value"
        )

        // 实例 B 以同一托管实例和同一用户名重新登录，更新显示名与新令牌（账号 ID 保持一致）。
        engineB.accounts.reload()
        let relogged = try engineB.accounts.save(
            HostingUser(username: "octocat", name: "New Display Name"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_new_token_value"
        )
        #expect(relogged.id == oldSnapshot.id)

        let service = "com.rakuyo.spooky.hosting." + relogged.instance.webURL.absoluteString
        #expect(
            sharedSecrets.password(service: service, account: relogged.id.uuidString)
                == "ghp_new_token_value"
        )

        // 实例 A 使用过期快照调用删除：必须失败并抛出 `HostingAccountStoreError.conflict`，不得误删已更新账号及新令牌。
        #expect(throws: HostingAccountStoreError.conflict) {
            try engineA.accounts.remove(oldSnapshot)
        }

        // 重载后账号必须仍在列表中且携带新显示名，密钥库中仍保留实例 B 的新令牌。
        let reopenedStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: sharedSecrets)
        defer { reopenedEngine.core.close() }

        let persisted = reopenedEngine.accounts.items.first { $0.id == relogged.id }
        #expect(
            persisted?.name == "New Display Name",
            "re-logged hosting account must remain persisted after stale removal attempt"
        )
        #expect(
            sharedSecrets.password(service: service, account: relogged.id.uuidString)
                == "ghp_new_token_value",
            "new token written by concurrent re-login must remain intact in secret store"
        )
    }
}

// MARK: - Helpers

extension PersistenceClearAndSessionTests {
    /// 隔离的应用控制器与文件持久化环境。
    private struct IsolatedAppEnv {
        /// 临时根目录。
        let root: URL

        /// 模拟 `Application Support` 目录。
        let supportDir: URL

        /// 模拟 `Caches` 目录。
        let cachesDir: URL

        /// 隔离偏好域名。
        let domain: String

        /// 隔离 `UserDefaults` 实例。
        let defaults: UserDefaults

        /// 应用控制器。
        let controller: SpookyApplicationController

        /// 清理临时目录与偏好域。
        @MainActor
        func cleanup() {
            controller.engine.core.close()
            defaults.removePersistentDomain(forName: domain)
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 确定性挂起确认框回调的无延时异步门闩。
    @MainActor
    private final class AsyncPromptGate {
        /// 回调是否已进入等待点。
        private var entered = false

        /// 等待进入的续体。
        private var enteredContinuation: CheckedContinuation<Void, Never>? = nil

        /// 等待用户决策结果的续体。
        private var decisionContinuation: CheckedContinuation<Bool, Never>? = nil

        /// 预先送达的决策值（若早于进入）。
        private var pendingDecision: Bool? = nil

        /// 等待 `shouldRetry` 进入挂起点。
        func waitUntilEntered() async {
            if entered {
                return
            }

            await withCheckedContinuation { continuation in
                enteredContinuation = continuation
            }
        }

        /// 在 `shouldRetry` 内调用：宣告已进入并挂起等待测试注入决策。
        func waitForUserDecision() async -> Bool {
            entered = true
            enteredContinuation?.resume()
            enteredContinuation = nil

            if let decision = pendingDecision {
                pendingDecision = nil
                return decision
            }

            return await withCheckedContinuation { continuation in
                decisionContinuation = continuation
            }
        }

        /// 注入用户决策（重试或取消）。
        func decide(retry: Bool) {
            if let continuation = decisionContinuation {
                decisionContinuation = nil
                continuation.resume(returning: retry)
            } else {
                pendingDecision = retry
            }
        }
    }

    /// 构造隔离的控制器与文件持久化环境。
    private func makeTestEnvironment(_ name: String) throws -> IsolatedAppEnv {
        let root = FileManager.default.temporaryDirectory
            .appending(
                path: "com.rakuyo.spooky.tests.persistence.\(name).\(UUID().uuidString)",
                directoryHint: .isDirectory
            )
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)

        let domain = root.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: domain))
        let fileStore = FilePersistenceStore(
            applicationSupportDirectory: supportDir,
            cachesDirectory: cachesDir
        )
        let controller = SpookyApplicationController(persistence: fileStore)

        return IsolatedAppEnv(
            root: root,
            supportDir: supportDir,
            cachesDir: cachesDir,
            domain: domain,
            defaults: defaults,
            controller: controller
        )
    }

    /// 创建非空占位目录阻塞锁文件。
    private func blockWithNonEmptyDirectory(_ path: URL) throws {
        try? FileManager.default.removeItem(at: path)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true)
        try Data("blocked".utf8).write(to: path.appending(path: "blocker"))
    }

    /// 构造最小可用的 `RepositoryState` 快照。
    private func makeSampleRepositoryState(indexTree: String) -> RepositoryState {
        RepositoryState(
            headBranch: "refs/heads/main",
            head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            references: ["refs/heads/main": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"],
            peeledReferences: ["refs/heads/main": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"],
            branchSettings: [],
            stashes: [],
            index: indexTree,
            worktree: indexTree,
            entries: []
        )
    }
}
