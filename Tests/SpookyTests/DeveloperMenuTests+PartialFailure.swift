import AppKit
import Foundation
import SpookyDomain
import SpookyServices
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Partial Clear Failure Feedback

extension DeveloperMenuTests {
    /// 中间分桶 `toolbar-buttons.json` 被非空目录阻塞导致部分清理失败并取消时：
    /// 失败类型必须为 `.partiallyCompleted`，提示文案不得再声称 “现有偏好尚未改动” 或
    /// “Your existing preferences haven’t been changed”，且取消后内存与磁盘状态一致、`UserDefaults` 保留。
    @Test("部分分桶清理失败时准确反馈部分完成状态并在取消后同步真实磁盘状态")
    func partialClearFailureUpdatesFeedbackAndRetainsUntouchedBuckets() async throws {
        let env = try makePartialFailureEnvironment("midway-bucket")
        defer { env.cleanup() }

        // 预置 `UserDefaults`、书签分桶与设置分桶。
        env.defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)
        env.controller.engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        _ = try env.controller.engine.bookmarks.addFolder(named: "Partial Failure Folder")

        // 将中间分桶 `toolbar-buttons.json` 建为非空目录以触发单个分桶删除失败。
        let toolbarPath = env.supportDir.appending(path: "toolbar-buttons.json", directoryHint: .isDirectory)
        try blockWithNonEmptyDirectory(toolbarPath)

        var observedKind: PreferencesResetFailureKind? = nil
        var observedDialogMessage: String? = nil

        let succeeded = await env.controller.performPreferencesReset(
            keepingData: false,
            in: env.domain,
            of: env.defaults
        ) { failureKind in
            observedKind = failureKind

            let dialog = SpookyApplicationController.preferencesResetFailureDialog(
                keepingData: false,
                failureKind: failureKind,
                close: { },
                cancel: { _ in },
                retry: { _ in }
            )
            observedDialogMessage = dialog.message
            return false
        }

        #expect(!succeeded)
        #expect(observedKind == .partiallyCompleted)

        let message = try #require(observedDialogMessage)
        #expect(message == AppLocalization.text("developer.clearUserDefaults.partialFailed.message"))
        #expect(!message.contains("现有偏好尚未改动"))
        #expect(!message.contains("Your existing preferences haven’t been changed"))

        // 取消后内存状态已同步为真实磁盘状态，且 `UserDefaults` 与受阻目录保持未清。
        #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
        #expect(env.controller.engine.bookmarks.items.isEmpty)
        #expect(env.controller.engine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
        #expect(FileManager.default.fileExists(atPath: toolbarPath.path))

        // 清理占位目录并重开：磁盘真实状态与取消后内存视图完全一致。
        try FileManager.default.removeItem(at: toolbarPath)

        let reopenedStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: InMemorySecretStore())
        defer { reopenedEngine.core.close() }

        #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
        #expect(reopenedEngine.bookmarks.items.isEmpty)
        #expect(reopenedEngine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
    }

    /// 中间分桶受阻后另一实例并发写入新归档与新设置，解除阻塞后点 Retry 完成剩余分桶清理时，
    /// `SpookyEngine.reloadAfterPreferencesReset(keepingData: false)` 绝不得误删并发新增的活动归档。
    @Test("部分清理重试成功时保留并发新写入的活动归档与新设置")
    func partialClearRetryPreservesConcurrentActivityArchiveAndNewSettings() async throws {
        let env = try makePartialFailureEnvironment("retry-concurrent-archive")
        defer { env.cleanup() }

        env.defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)
        env.controller.engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        _ = try env.controller.engine.bookmarks.addFolder(named: "Old Folder")
        try env.controller.engine.toolbarButtons.create(
            CustomToolbarButton(symbol: "play", name: "Build", script: "echo build")
        )

        let activityDir = env.supportDir.appending(path: "Activity", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: activityDir, withIntermediateDirectories: true)
        let oldArchive = activityDir.appending(path: "old-activity.json")
        try Data("{\"old\":true}".utf8).write(to: oldArchive)

        // 锁定 `toolbar-buttons.json` 为不可变，使首轮清掉书签、设置与旧归档后停在 `.partiallyCompleted`。
        let toolbarPath = env.supportDir.appending(path: "toolbar-buttons.json")
        try FileManager.default.setAttributes([.immutable: true], ofItemAtPath: toolbarPath.path)
        defer { try? FileManager.default.setAttributes([.immutable: false], ofItemAtPath: toolbarPath.path) }

        let concurrentArchive = activityDir.appending(path: "concurrent-b-activity.json")
        var observedKinds: [PreferencesResetFailureKind] = []

        let succeeded = await env.controller.performPreferencesReset(
            keepingData: false,
            in: env.domain,
            of: env.defaults
        ) { failureKind in
            observedKinds.append(failureKind)

            // 另一实例 B 并发写入新归档、新设置与新书签。
            try? Data("{\"from\":\"B\"}".utf8).write(to: concurrentArchive)

            let storeB = FilePersistenceStore(
                applicationSupportDirectory: env.supportDir,
                cachesDirectory: env.cachesDir
            )
            let engineB = SpookyEngine(persistence: storeB, secrets: InMemorySecretStore())
            defer { engineB.core.close() }

            engineB.settings.setInteger(1000, forKey: EngineSettingsKey.historyPageSize)
            _ = try? engineB.bookmarks.addFolder(named: "From B After Partial")

            // 解除 `toolbar-buttons.json` 不可变标志后继续重试剩余受阻分桶。
            try? FileManager.default.setAttributes([.immutable: false], ofItemAtPath: toolbarPath.path)
            return observedKinds.count == 1
        }

        #expect(succeeded)
        #expect(observedKinds == [.partiallyCompleted])
        #expect(!FileManager.default.fileExists(atPath: oldArchive.path))
        #expect(!FileManager.default.fileExists(atPath: toolbarPath.path))

        // 实例 B 后写入的活动归档、设置与书签全部完好保留，绝不被 Swift 侧二次清空。
        #expect(FileManager.default.fileExists(atPath: concurrentArchive.path))
        #expect(env.controller.engine.settings.current.historyPageSize == 1000)
        #expect(env.controller.engine.bookmarks.items.map(\.name) == ["From B After Partial"])
    }

    /// 分别在归档文件（`Activity/*.json` 不可变）与迁移标记（未迁移态 `migration.json` 被目录阻塞）注入故障，
    /// 验证 `.partiallyCompleted` 反馈、并发归档触发 `.partiallyCompletedConflicted` 以及取消与重启后状态一致。
    @Test("归档与迁移标记两处故障均准确反馈部分完成并处理并发归档冲突")
    func archiveAndMigrationMarkerPartialFailuresReportAccurateFeedback() async throws {
        // 1. 归档目录中 1 个文件可删、1 个文件不可变 → `.partiallyCompleted`，并发新增归档后重试切到 `.partiallyCompletedConflicted`。
        do {
            let env = try makePartialFailureEnvironment("archive-fault")
            defer { env.cleanup() }

            env.defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)

            let activityDir = env.supportDir.appending(path: "Activity", directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: activityDir, withIntermediateDirectories: true)

            let removableArchive = activityDir.appending(path: "a-removable.json")
            let blockedArchive = activityDir.appending(path: "b-blocked.json")
            let concurrentArchive = activityDir.appending(path: "c-concurrent.json")
            try Data("{\"a\":1}".utf8).write(to: removableArchive)
            try Data("{\"b\":2}".utf8).write(to: blockedArchive)
            try FileManager.default.setAttributes([.immutable: true], ofItemAtPath: blockedArchive.path)
            defer { try? FileManager.default.setAttributes([.immutable: false], ofItemAtPath: blockedArchive.path) }

            var observedKinds: [PreferencesResetFailureKind] = []

            let succeeded = await env.controller.performPreferencesReset(
                keepingData: false,
                in: env.domain,
                of: env.defaults
            ) { failureKind in
                observedKinds.append(failureKind)

                if observedKinds.count == 1 {
                    try? FileManager.default.setAttributes([.immutable: false], ofItemAtPath: blockedArchive.path)
                    try? Data("{\"c\":3}".utf8).write(to: concurrentArchive)
                    return true
                }

                return false
            }

            #expect(!succeeded)
            #expect(observedKinds == [.partiallyCompleted, .partiallyCompletedConflicted])
            #expect(!FileManager.default.fileExists(atPath: removableArchive.path))
            #expect(FileManager.default.fileExists(atPath: blockedArchive.path))
            #expect(FileManager.default.fileExists(atPath: concurrentArchive.path))
            #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
        }

        // 2. 未迁移态下 `migration.json` 路径被非空目录阻塞：前序分桶已删但迁移标记落盘失败，准确报告 `.partiallyCompleted`。
        do {
            let root = FileManager.default.temporaryDirectory
                .appending(path: "com.rakuyo.spooky.tests.developer.marker.\(UUID().uuidString)", directoryHint: .isDirectory)
            let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
            let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
            try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)

            let domain = root.appending(path: "defaults").path
            let defaults = try #require(UserDefaults(suiteName: domain))
            let legacy = InMemoryPersistence()
            legacy.set(777, forKey: EngineSettingsKey.historyPageSize)

            let fileStore = FilePersistenceStore(
                applicationSupportDirectory: supportDir,
                cachesDirectory: cachesDir,
                legacyFallback: legacy,
                migrateImmediately: false
            )
            let controller = SpookyApplicationController(persistence: fileStore)
            defer {
                controller.engine.core.close()
                defaults.removePersistentDomain(forName: domain)
                try? FileManager.default.removeItem(at: root)
            }

            defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)
            controller.engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)

            let markerPath = supportDir.appending(path: "migration.json", directoryHint: .isDirectory)
            try blockWithNonEmptyDirectory(markerPath)

            var observedKinds: [PreferencesResetFailureKind] = []

            let succeeded = await controller.performPreferencesReset(
                keepingData: false,
                in: domain,
                of: defaults
            ) { failureKind in
                observedKinds.append(failureKind)
                try? FileManager.default.removeItem(at: markerPath)
                return observedKinds.count == 1
            }

            #expect(succeeded)
            #expect(observedKinds == [.partiallyCompleted])
            #expect(FileManager.default.fileExists(atPath: markerPath.path))
            #expect(defaults.persistentDomain(forName: domain)?.isEmpty ?? true)
        }
    }

    /// 偏好重置 / 清空失败确认弹窗等待用户决策期间，即使锁被解除并触发切回前台或关闭设置窗口，
    /// 也不得在后台偷偷自动执行挂起清理；用户点 Cancel 后全部磁盘分桶与偏好完整保留。
    @Test("重置或清空确认弹窗激活期间阻断切回前台与关窗偷偷执行挂起清理")
    func preferencesResetPromptBlocksBackgroundAutoFlushUntilDecision() async throws {
        let env = try makePartialFailureEnvironment("prompt-blocks-autoflush")
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let bookmarksPath = env.supportDir.appending(path: "bookmarks.json")
        let settingsPath = env.supportDir.appending(path: "settings.json")

        env.defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)
        env.controller.engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        let folderID = try env.controller.engine.bookmarks.addFolder(named: "ProtectedDuringPrompt")

        // 阻塞目录锁使 `clearAll` 进入失败确认弹窗循环。
        try blockWithNonEmptyDirectory(lockPath)
        #expect(!env.controller.engine.isPreferencesResetPromptActive)

        var sawPromptActive = false

        let succeeded = await env.controller.performPreferencesReset(
            keepingData: false,
            in: env.domain,
            of: env.defaults
        ) { failureKind in
            #expect(failureKind == .transientFailure)
            sawPromptActive = env.controller.engine.isPreferencesResetPromptActive

            // 模拟用户切换到终端解除锁后再切回 Spooky 或关闭设置窗口。
            try? FileManager.default.removeItem(at: lockPath)
            env.controller.applicationDidBecomeActive(Notification(name: NSApplication.didBecomeActiveNotification))

            let settingsWindow = SettingsWindowController(engine: env.controller.engine)
            settingsWindow.windowWillClose(Notification(name: NSWindow.willCloseNotification))

            // 弹窗尚未决策前，磁盘上的分桶绝不得被后台自动冲刷偷偷删光。
            #expect(FileManager.default.fileExists(atPath: bookmarksPath.path))
            #expect(FileManager.default.fileExists(atPath: settingsPath.path))
            return false
        }

        #expect(!succeeded)
        #expect(sawPromptActive)
        #expect(!env.controller.engine.isPreferencesResetPromptActive)
        #expect(FileManager.default.fileExists(atPath: bookmarksPath.path))
        #expect(FileManager.default.fileExists(atPath: settingsPath.path))
        #expect(env.defaults.bool(forKey: DeveloperPreferences.showsMenuKey))
        #expect(env.controller.engine.bookmarks.bookmark(folderID)?.name == "ProtectedDuringPrompt")
        #expect(env.controller.engine.settings.current.historyPageSize == 500)
    }

    /// 取消失败的清空后，若恢复出的清理前待写书签队列与另一实例并发删除产生冲突，
    /// 必须立即刷新受影响存储并点亮冲突提示，避免界面停留在无提示的陈旧书签树上。
    @Test("取消失败清空后若恢复出的旧待写存在并发冲突，立即同步最新磁盘并点亮冲突提示")
    func cancelledClearReconcilesRestoredBookmarkConflictAndShowsNotice() async throws {
        let env = try makePartialFailureEnvironment("cancel-reconciles-conflict")
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let folderID = try env.controller.engine.bookmarks.addFolder(named: "SoonDeletedFolder")

        // 实例 A 在锁阻塞期间往文件夹下排队新增子书签。
        try blockWithNonEmptyDirectory(lockPath)
        _ = try env.controller.engine.bookmarks.add(.local(path: "/tmp/orphan-child"), into: folderID)
        try FileManager.default.removeItem(at: lockPath)

        // 实例 B 并发删除整个文件夹并落盘。
        let storeB = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let engineB = SpookyEngine(persistence: storeB, secrets: InMemorySecretStore())
        defer { engineB.core.close() }

        try engineB.bookmarks.delete([folderID])

        // 再次阻塞锁，使实例 A 发起 Clear All 失败并点击 Cancel。
        try blockWithNonEmptyDirectory(lockPath)

        let succeeded = await env.controller.performPreferencesReset(
            keepingData: false,
            in: env.domain,
            of: env.defaults
        ) { _ in
            false
        }

        try FileManager.default.removeItem(at: lockPath)

        #expect(!succeeded)
        #expect(env.controller.engine.bookmarks.bookmark(folderID) == nil)
        #expect(env.controller.engine.lastPersistenceConflictNotice)
    }
}

// MARK: - Partial Failure Helpers

extension DeveloperMenuTests {
    /// 部分清理故障测试隔离环境。
    private struct PartialFailureEnvironment {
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

        /// 绑定到隔离目录的真实应用控制器。
        let controller: SpookyApplicationController

        /// 清理临时资源。
        @MainActor
        func cleanup() {
            controller.engine.core.close()
            defaults.removePersistentDomain(forName: domain)
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 创建隔离的控制器与文件持久化环境。
    private func makePartialFailureEnvironment(_ name: String) throws -> PartialFailureEnvironment {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.developer.\(name).\(UUID().uuidString)", directoryHint: .isDirectory)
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

        return PartialFailureEnvironment(
            root: root,
            supportDir: supportDir,
            cachesDir: cachesDir,
            domain: domain,
            defaults: defaults,
            controller: controller
        )
    }

    /// 在指定路径创建非空目录以阻塞文件删除或写入。
    private func blockWithNonEmptyDirectory(_ path: URL) throws {
        try? FileManager.default.removeItem(at: path)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true)
        try Data("blocked".utf8).write(to: path.appending(path: "blocker"))
    }
}
