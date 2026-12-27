import AppKit
import Foundation
import SpookyDomain
import SpookyServices
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Developer Menu Recovery

extension DeveloperMenuTests {
    /// Developer 菜单中 Reset 与 Clear 菜单项分别绑定到对应控制器动作，
    /// 失败提示框准确展示对应标题、说明与 Retry / Cancel 按钮文案。
    @Test("Developer 菜单绑定动作与重置失败提示框文案")
    func resetAndClearMenuBindingsAndFailureDialog() throws {
        let persistence = InMemoryPersistence()
        let controller = SpookyApplicationController(persistence: persistence)
        defer { controller.engine.core.close() }

        let mainMenu = NSMenu()
        controller.configureDeveloperMenu(in: mainMenu)

        let developerMenu = try #require(mainMenu.items.last?.submenu)
        let defaultsItem = try #require(
            developerMenu.items.first { $0.title == AppLocalization.text("developer.userDefaults") }
        )
        let defaultsMenu = try #require(defaultsItem.submenu)

        let resetItem = try #require(
            defaultsMenu.items.first { $0.title == AppLocalization.text("developer.resetUserDefaults") }
        )
        let clearItem = try #require(
            defaultsMenu.items.first { $0.title == AppLocalization.text("developer.clearUserDefaults") }
        )

        #expect(resetItem.action == #selector(SpookyApplicationController.resetUserDefaults))
        #expect(clearItem.action == #selector(SpookyApplicationController.clearUserDefaults))

        for keepingData in [true, false] {
            let allKinds: [PreferencesResetFailureKind] = [
                .transientFailure,
                .partiallyCompleted,
                .conflicted,
                .partiallyCompletedConflicted,
            ]

            for failureKind in allKinds {
                var cancelled = 0
                var retried = 0

                let dialog = SpookyApplicationController.preferencesResetFailureDialog(
                    keepingData: keepingData,
                    failureKind: failureKind,
                    close: { },
                    cancel: { _ in cancelled += 1 },
                    retry: { _ in retried += 1 }
                )

                let titleKey = keepingData
                    ? "developer.resetUserDefaults.failed.title"
                    : "developer.clearUserDefaults.failed.title"
                let messageKey: String
                let submitKey: String

                switch failureKind {
                case .transientFailure:
                    messageKey = keepingData
                        ? "developer.resetUserDefaults.failed.message"
                        : "developer.clearUserDefaults.failed.message"
                    submitKey = "action.retry"

                case .partiallyCompleted:
                    messageKey = keepingData
                        ? "developer.resetUserDefaults.partialFailed.message"
                        : "developer.clearUserDefaults.partialFailed.message"
                    submitKey = "action.retry"

                case .conflicted:
                    messageKey = keepingData
                        ? "developer.resetUserDefaults.conflict.message"
                        : "developer.clearUserDefaults.conflict.message"
                    submitKey = keepingData
                        ? "developer.resetUserDefaults.confirm"
                        : "action.clear"

                case .partiallyCompletedConflicted:
                    messageKey = keepingData
                        ? "developer.resetUserDefaults.partialConflict.message"
                        : "developer.clearUserDefaults.partialConflict.message"
                    submitKey = keepingData
                        ? "developer.resetUserDefaults.confirm"
                        : "action.clear"
                }

                #expect(dialog.title == AppLocalization.text(titleKey))
                #expect(dialog.message == AppLocalization.text(messageKey))
                #expect(dialog.submitTitle == AppLocalization.text(submitKey))
                #expect(dialog.cancelTitle == AppLocalization.text("action.cancel"))

                dialog.cancel(false)
                dialog.submit(false)
                #expect(cancelled == 1)
                #expect(retried == 1)
            }
        }
    }

    /// 场景 A：目录锁阻塞导致 Reset / Clear 初次失败时，`UserDefaults` 与活动归档均不得被提前抹除；
    /// 解除锁后用户在提示框选择 Retry，清理与偏好域同步完成。
    @Test("锁失败保护 UserDefaults，解锁后 Retry 完成 Reset 与 Clear")
    func preferencesResetAndClearRetryAfterLockFailure() async throws {
        for keepingData in [true, false] {
            let env = try makeRecoveryEnvironment()
            defer { env.cleanup() }

            let seed = try seedRecoveryState(in: env)
            try blockPathWithDirectory(env.lockPath)

            var promptCount = 0

            let succeeded = await env.controller.performPreferencesReset(
                keepingData: keepingData,
                in: env.domain,
                of: env.defaults
            ) { failureKind in
                #expect(failureKind == .transientFailure)
                promptCount += 1

                // 初次失败时尚未抹除任何 `UserDefaults` 偏好或持久化归档
                #expect(env.defaults.object(forKey: AppAppearance.key) as? Int == AppAppearance.dark.rawValue)
                #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
                #expect(CustomTerminal.saved(in: env.defaults) == seed.terminal)
                #expect(FileManager.default.fileExists(atPath: seed.activityFile.path))

                try? FileManager.default.removeItem(at: env.lockPath)
                return promptCount == 1
            }

            #expect(succeeded)
            #expect(promptCount == 1)
            #expect(!env.fileStore.hasPendingWrites)

            if keepingData {
                #expect(env.defaults.object(forKey: AppAppearance.key) == nil)
                #expect(env.defaults.object(forKey: DeveloperPreferences.showsMenuKey) == nil)
                #expect(CustomTerminal.saved(in: env.defaults) == seed.terminal)
                #expect(env.controller.engine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
                #expect(env.controller.engine.bookmarks.bookmark(seed.folderID)?.name == "Recovery Folder")
                #expect(FileManager.default.fileExists(atPath: seed.activityFile.path))
            } else {
                #expect(env.defaults.persistentDomain(forName: env.domain)?.isEmpty ?? true)
                #expect(env.controller.engine.bookmarks.items.isEmpty)
                #expect(!FileManager.default.fileExists(atPath: seed.activityFile.path))
            }
        }
    }

    /// 场景 B：失败后选择 Cancel 并解除锁，内存、磁盘与 `UserDefaults` 均完好保留；
    /// 后续执行常规设置写入不会延迟触发已被取消的重置或清空，重启后状态完全一致。
    @Test("失败后选择 Cancel 并重启，保留偏好且后续常规写入不误触发清理")
    func preferencesResetAndClearCancelAndRestartConsistency() async throws {
        for keepingData in [true, false] {
            let env = try makeRecoveryEnvironment()
            defer { env.cleanup() }

            let seed = try seedRecoveryState(in: env)
            try blockPathWithDirectory(env.lockPath)

            let succeeded = await env.controller.performPreferencesReset(
                keepingData: keepingData,
                in: env.domain,
                of: env.defaults
            ) { _ in
                false
            }

            #expect(!succeeded)
            #expect(!env.fileStore.hasPendingWrites)
            #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
            #expect(env.defaults.object(forKey: AppAppearance.key) as? Int == AppAppearance.dark.rawValue)
            #expect(CustomTerminal.saved(in: env.defaults) == seed.terminal)
            #expect(FileManager.default.fileExists(atPath: seed.activityFile.path))

            // 解除锁并执行常规设置写入，核对不会延迟触发已取消的 Reset / Clear
            try FileManager.default.removeItem(at: env.lockPath)
            env.controller.engine.appSettings.historyShowGraph = false

            let reopenedStore = FilePersistenceStore(
                applicationSupportDirectory: env.supportDir,
                cachesDirectory: env.cachesDir
            )
            let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: env.secrets)
            defer { reopenedEngine.core.close() }

            #expect(reopenedEngine.settings.current.historyPageSize == 500)
            #expect(!reopenedEngine.appSettings.historyShowGraph)
            #expect(reopenedEngine.bookmarks.bookmark(seed.folderID)?.name == "Recovery Folder")
            #expect(FileManager.default.fileExists(atPath: seed.activityFile.path))
        }
    }

    /// 场景 C：部分分桶删除中途受阻（`settings.json` 已删，但 `repository-state.json` 或 `bookmarks.json` 被同名目录阻塞）：
    /// Cancel 后立即重启状态明确无损坏且 `UserDefaults` 完好；解除阻塞后 Retry 完成全部剩余清理。
    @Test("部分分桶删除中途受阻时支持安全取消重启与解除阻塞后 Retry 完成清理")
    func partialBucketDeletionFailureRecoveryAndRestart() async throws {
        // 1. Reset 途中 `repository-state.json` 被同名目录阻塞 → 选 Cancel 后立即重启，状态明确且偏好域保留
        do {
            let env = try makeRecoveryEnvironment()
            defer { env.cleanup() }

            let seed = try seedRecoveryState(in: env)
            let repoStatePath = env.supportDir.appending(path: "repository-state.json")
            try blockPathWithDirectory(repoStatePath)

            let succeeded = await env.controller.performPreferencesReset(
                keepingData: true,
                in: env.domain,
                of: env.defaults
            ) { _ in
                false
            }

            #expect(!succeeded)
            #expect(!env.fileStore.hasPendingWrites)
            #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
            #expect(CustomTerminal.saved(in: env.defaults) == seed.terminal)

            try FileManager.default.removeItem(at: repoStatePath)

            let reopenedStore = FilePersistenceStore(
                applicationSupportDirectory: env.supportDir,
                cachesDirectory: env.cachesDir
            )
            let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: env.secrets)
            defer { reopenedEngine.core.close() }

            #expect(reopenedEngine.bookmarks.bookmark(seed.folderID)?.name == "Recovery Folder")
            #expect(reopenedEngine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
        }

        // 2. Clear 途中 `bookmarks.json` 因只读不可变标志删除失败（`settings.json` 先被删除），解除阻塞后选 Retry 完成剩余清理
        do {
            let env = try makeRecoveryEnvironment()
            defer { env.cleanup() }

            let seed = try seedRecoveryState(in: env)
            let bookmarksPath = env.supportDir.appending(path: "bookmarks.json")
            try FileManager.default.setAttributes([.immutable: true], ofItemAtPath: bookmarksPath.path)
            defer { try? FileManager.default.setAttributes([.immutable: false], ofItemAtPath: bookmarksPath.path) }

            var retryPrompts = 0

            let succeeded = await env.controller.performPreferencesReset(
                keepingData: false,
                in: env.domain,
                of: env.defaults
            ) { failureKind in
                #expect(failureKind == .partiallyCompleted)
                retryPrompts += 1
                #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
                try? FileManager.default.setAttributes([.immutable: false], ofItemAtPath: bookmarksPath.path)
                return retryPrompts == 1
            }

            #expect(succeeded)
            #expect(retryPrompts == 1)
            #expect(!env.fileStore.hasPendingWrites)
            #expect(env.defaults.persistentDomain(forName: env.domain)?.isEmpty ?? true)
            #expect(!FileManager.default.fileExists(atPath: seed.activityFile.path))

            let reopenedStore = FilePersistenceStore(
                applicationSupportDirectory: env.supportDir,
                cachesDirectory: env.cachesDir
            )
            let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: env.secrets)
            defer { reopenedEngine.core.close() }

            #expect(reopenedEngine.bookmarks.items.isEmpty)
        }
    }

    /// 场景 D：实例 A 失败挂起期间，实例 B 写入了新设置与新书签；
    /// 实例 A 解锁后点 Retry 触发时间线基准冲突保护并切换到 `.conflicted` 确认态：
    /// 选 Cancel 保留 B 的新数据并立即同步；选重新发起则以最新磁盘基准完成清理，绝不陷入死循环。
    @Test("失败期间并发新写入触发基准冲突态，支持 Cancel 保留新数据或显式重新发起完成清理")
    func concurrentInstanceWriteTriggersBaselineConflictOnRetry() async throws {
        // 1. 冲突态选 Cancel：保留 B 的新数据并同步到实例 A
        for keepingData in [true, false] {
            let env = try makeRecoveryEnvironment()
            defer { env.cleanup() }

            let seed = try seedRecoveryState(in: env)
            try blockPathWithDirectory(env.lockPath)

            var observedKinds: [PreferencesResetFailureKind] = []

            let succeeded = await env.controller.performPreferencesReset(
                keepingData: keepingData,
                in: env.domain,
                of: env.defaults
            ) { failureKind in
                observedKinds.append(failureKind)

                if observedKinds.count == 1 {
                    // 解锁后由另一实例 B 写入新设置与新书签，制造磁盘时间线偏离
                    try? FileManager.default.removeItem(at: env.lockPath)

                    let storeB = FilePersistenceStore(
                        applicationSupportDirectory: env.supportDir,
                        cachesDirectory: env.cachesDir
                    )
                    let engineB = SpookyEngine(persistence: storeB, secrets: env.secrets)
                    defer { engineB.core.close() }

                    engineB.settings.setInteger(1000, forKey: EngineSettingsKey.historyPageSize)
                    _ = try? engineB.bookmarks.addFolder(named: "From Instance B")
                    return true
                }

                // 第一次 Retry 返回 `.conflicted` 后切换到冲突确认态，此时选择 Cancel
                return false
            }

            #expect(!succeeded)
            #expect(observedKinds == [.transientFailure, .conflicted])
            #expect(!env.fileStore.hasPendingWrites)

            // `UserDefaults` 与实例 B 新写入的设置、书签均完好保留
            #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
            #expect(env.defaults.object(forKey: AppAppearance.key) as? Int == AppAppearance.dark.rawValue)
            #expect(CustomTerminal.saved(in: env.defaults) == seed.terminal)

            // 实例 A Cancel 重加载后立即可见 B 的最新数据
            #expect(env.controller.engine.settings.current.historyPageSize == 1000)
            #expect(env.controller.engine.bookmarks.items.contains { $0.name == "From Instance B" })
            #expect(FileManager.default.fileExists(atPath: seed.activityFile.path))
        }

        // 2. 冲突态显式确认重新发起：以最新磁盘基准完成新一轮 Reset / Clear，不再陷入死循环
        for keepingData in [true, false] {
            let env = try makeRecoveryEnvironment()
            defer { env.cleanup() }

            let seed = try seedRecoveryState(in: env)
            try blockPathWithDirectory(env.lockPath)

            var observedKinds: [PreferencesResetFailureKind] = []

            let succeeded = await env.controller.performPreferencesReset(
                keepingData: keepingData,
                in: env.domain,
                of: env.defaults
            ) { failureKind in
                observedKinds.append(failureKind)

                if observedKinds.count == 1 {
                    try? FileManager.default.removeItem(at: env.lockPath)

                    let storeB = FilePersistenceStore(
                        applicationSupportDirectory: env.supportDir,
                        cachesDirectory: env.cachesDir
                    )
                    let engineB = SpookyEngine(persistence: storeB, secrets: env.secrets)
                    defer { engineB.core.close() }

                    engineB.settings.setInteger(1000, forKey: EngineSettingsKey.historyPageSize)
                    _ = try? engineB.bookmarks.addFolder(named: "From Instance B")
                    return true
                }

                // 冲突态下显式点击 Reset / Clear 重新发起清理
                return observedKinds.count == 2
            }

            #expect(succeeded)
            #expect(observedKinds == [.transientFailure, .conflicted])
            #expect(!env.fileStore.hasPendingWrites)
            #expect(env.controller.engine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)

            if keepingData {
                #expect(CustomTerminal.saved(in: env.defaults) == seed.terminal)
                #expect(env.controller.engine.bookmarks.items.contains { $0.name == "From Instance B" })
            } else {
                #expect(env.defaults.persistentDomain(forName: env.domain)?.isEmpty ?? true)
                #expect(env.controller.engine.bookmarks.items.isEmpty)
            }
        }
    }

    /// 场景 E：书签分桶挂起结构化冲突时，Reset User Defaults（`keepingData = true`）因锁阻塞失败后解锁点 Retry，
    /// 必须仅检查非用户数据分桶并返回成功，同步清理 `UserDefaults` 且完整保留书签冲突与数据。
    @Test("书签分桶存在挂起冲突时 Reset User Defaults 重试不受干扰且同步清理 UserDefaults")
    func resetUserDefaultsRetryIgnoresUnrelatedBookmarkConflict() async throws {
        let env = try makeRecoveryEnvironment()
        defer { env.cleanup() }

        let seed = try seedRecoveryState(in: env)

        // 先在 `Bookmarks` 分桶制造离线冲突：锁阻塞下往文件夹加子书签，解锁后实例 B 删除该文件夹
        try blockPathWithDirectory(env.lockPath)
        _ = try env.controller.engine.bookmarks.add(.local(path: "/tmp/conflict-child"), into: seed.folderID)
        try FileManager.default.removeItem(at: env.lockPath)

        let storeB = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let engineB = SpookyEngine(persistence: storeB, secrets: env.secrets)
        defer { engineB.core.close() }

        try engineB.bookmarks.delete([seed.folderID])

        // 触发一次全量 flush 使书签分桶进入挂起冲突状态
        #expect(!env.fileStore.flushPendingWrites())
        #expect(env.fileStore.hasPendingConflict(forKey: RepositoryBookmarks.key))

        // 再次阻塞目录锁令 Reset User Defaults 失败，随后解锁并点 Retry
        try blockPathWithDirectory(env.lockPath)

        var observedKinds: [PreferencesResetFailureKind] = []

        let succeeded = await env.controller.performPreferencesReset(
            keepingData: true,
            in: env.domain,
            of: env.defaults
        ) { failureKind in
            observedKinds.append(failureKind)
            try? FileManager.default.removeItem(at: env.lockPath)
            return observedKinds.count == 1
        }

        #expect(succeeded)
        #expect(observedKinds == [.transientFailure])
        #expect(env.defaults.object(forKey: AppAppearance.key) == nil)
        #expect(env.defaults.object(forKey: DeveloperPreferences.showsMenuKey) == nil)
        #expect(CustomTerminal.saved(in: env.defaults) == seed.terminal)
        #expect(env.controller.engine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
        #expect(env.fileStore.hasPendingConflict(forKey: RepositoryBookmarks.key))
    }
}

// MARK: - Recovery Fixtures

extension DeveloperMenuTests {
    /// 隔离控制器、文件持久化与 `UserDefaults` 恢复测试环境。
    private struct RecoveryEnvironment {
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

        /// 隔离内存密钥库。
        let secrets: InMemorySecretStore

        /// 跨平台文件持久化存储。
        let fileStore: FilePersistenceStore

        /// 绑定到隔离存储的真实应用控制器。
        let controller: SpookyApplicationController

        /// 目录排他锁路径。
        var lockPath: URL {
            supportDir.appending(path: ".storage.lock")
        }

        /// 释放引擎并清理临时目录与偏好域。
        @MainActor
        func cleanup() {
            controller.engine.core.close()
            defaults.removePersistentDomain(forName: domain)
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 预置的恢复测试种子数据。
    private struct RecoverySeed {
        /// 书签文件夹标识。
        let folderID: Bookmark.ID

        /// 预置自定义终端配置。
        let terminal: CustomTerminal

        /// 预置活动归档文件路径。
        let activityFile: URL
    }

    /// 创建隔离的文件持久化、偏好域与应用控制器。
    private func makeRecoveryEnvironment() throws -> RecoveryEnvironment {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.developer.recovery.\(UUID().uuidString)", directoryHint: .isDirectory)

        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)

        let domain = root.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: domain))
        let secrets = InMemorySecretStore()
        let fileStore = FilePersistenceStore(
            applicationSupportDirectory: supportDir,
            cachesDirectory: cachesDir
        )
        let controller = SpookyApplicationController(persistence: fileStore)

        return RecoveryEnvironment(
            root: root,
            supportDir: supportDir,
            cachesDir: cachesDir,
            domain: domain,
            defaults: defaults,
            secrets: secrets,
            fileStore: fileStore,
            controller: controller
        )
    }

    /// 写入可供验证的设置、书签、活动归档与 `UserDefaults` 键值。
    private func seedRecoveryState(in env: RecoveryEnvironment) throws -> RecoverySeed {
        let terminal = CustomTerminal(
            application: "/Applications/Ghostty.app",
            program: "/Applications/Ghostty.app/Contents/MacOS/ghostty",
            local: CustomTerminal.Launch(method: .openDirectory, arguments: ""),
            remote: CustomTerminal.Launch(method: .runProgram, arguments: "-e {command}")
        )
        terminal.save(in: env.defaults)
        env.defaults.set(AppAppearance.dark.rawValue, forKey: AppAppearance.key)
        env.defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)

        let repo = RepositoryLocation.remote(host: "srv-recovery", path: "/srv/recovery-app")
        env.controller.engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        env.controller.engine.appSettings.historyShowGraph = true

        let folderID = try env.controller.engine.bookmarks.addFolder(named: "Recovery Folder")
        let repoBookmarkID = try env.controller.engine.bookmarks.add(repo, into: folderID)
        env.controller.engine.core.worktrees.setExpanded(repoBookmarkID, true)
        BranchArchiving.recordCheck(for: repo, persistence: env.fileStore, now: Date(timeIntervalSince1970: 1_700_000_000))

        let activityDir = env.supportDir.appending(path: "Activity", directoryHint: .isDirectory)
        let activityID = UUID()
        let record = ActivityRecord(
            id: activityID,
            kind: .remote,
            target: .fetch("origin"),
            repository: repo,
            operation: .sync(.quickFetch),
            legacyTitle: nil,
            started: Date(timeIntervalSince1970: 1_700_000_000),
            status: .finished,
            stdout: Data(),
            stderr: Data()
        )
        ActivityArchive(directory: activityDir).save(record)
        env.controller.engine.core.activities.setArchiveDirectory(activityDir)
        _ = env.controller.engine.core.activities.restoreFromArchive(now: Date(timeIntervalSince1970: 1_700_000_000))

        return RecoverySeed(
            folderID: folderID,
            terminal: terminal,
            activityFile: activityDir.appending(path: "\(activityID).json")
        )
    }

    /// 用同名目录替换或占用指定文件路径，以确定性制造文件删除或目录锁阻塞。
    private func blockPathWithDirectory(_ path: URL) throws {
        try? FileManager.default.removeItem(at: path)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true)
    }
}
