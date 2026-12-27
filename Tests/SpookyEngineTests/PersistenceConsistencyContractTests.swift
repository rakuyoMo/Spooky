import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - PersistenceConsistencyContractTests

/// 纯无头引擎层的持久化处置状态、错误传播、冲突清理与挂起清空回退契约测试（不链接 AppKit 与窗口）。
@MainActor
struct PersistenceConsistencyContractTests {
    /// 书签、身份档案、自定义按钮与 PR 关联在锁阻塞期间入队返回 `.queuedPending`，
    /// 解锁并冲刷后真实落盘；遇到并发冲突时可通过 `hasPendingConflict` 与 `clearPending` 显式核对与放弃。
    @Test("无头集合引擎处置状态与挂起冲突查询清理契约")
    func collectionDispositionAndConflictClearContract() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-engine-contract-\(UUID().uuidString)", directoryHint: .isDirectory)
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let lockPath = supportDir.appending(path: ".storage.lock")
        let storeA = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engineA = CoreEngine(persistence: storeA, secrets: InMemorySecretStore())
        defer { engineA.close() }

        let folderA = try engineA.bookmarks.addFolder(named: "A")
        let folderB = try engineA.bookmarks.addFolder(named: "B")
        #expect(folderA.disposition == .persisted)
        #expect(folderB.disposition == .persisted)

        // 锁阻塞期间入队返回 `.queuedPending`
        try? FileManager.default.removeItem(at: lockPath)
        try FileManager.default.createDirectory(at: lockPath, withIntermediateDirectories: true)
        let queuedMove = try engineA.bookmarks.move([folderA.id], into: folderB.id, at: nil)
        #expect(queuedMove == .queuedPending)
        try FileManager.default.removeItem(at: lockPath)

        // 实例 B 并发将 B 移入 A，制造循环移动冲突
        let storeB = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engineB = CoreEngine(persistence: storeB, secrets: InMemorySecretStore())
        defer { engineB.close() }
        let committedMove = try engineB.bookmarks.move([folderB.id], into: folderA.id, at: nil)
        #expect(committedMove == .persisted)

        #expect(!storeA.flushPendingWrites())
        #expect(storeA.hasPendingConflict(forKey: BookmarkEngine.key))

        // 放弃该键挂起冲突并重载后恢复与磁盘一致
        storeA.clearPending(forKey: BookmarkEngine.key)
        #expect(!storeA.hasPendingConflict(forKey: BookmarkEngine.key))
        engineA.bookmarks.reload()
        #expect(engineA.bookmarks.parent(of: folderB.id) == folderA.id)
    }

    /// `FilePersistenceStore.cancelPendingClears()` 取消失败的 `resetSettings()` / `clearAll()` 后，
    /// 立即恢复磁盘快照，且后续常规写入绝不会延迟触发已被取消的清理。
    @Test("FilePersistenceStore.cancelPendingClears 撤销挂起清空并防延迟误删")
    func cancelPendingClearsPreventsDeferredWipe() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-engine-cancel-clear-\(UUID().uuidString)", directoryHint: .isDirectory)
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let lockPath = supportDir.appending(path: ".storage.lock")
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = CoreEngine(persistence: store, secrets: InMemorySecretStore())
        defer { engine.close() }

        engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        let savedProfile = try engine.userProfiles.save(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com")
        )
        #expect(savedProfile.disposition == .persisted)

        try? FileManager.default.removeItem(at: lockPath)
        try FileManager.default.createDirectory(at: lockPath, withIntermediateDirectories: true)
        #expect(!store.clearAll())
        #expect(store.hasPendingWrites)
        try FileManager.default.removeItem(at: lockPath)

        store.cancelPendingClears()
        #expect(!store.hasPendingWrites)

        // 取消后执行常规写入，不得触发先前失败的 `clearAll()`
        engine.settings.setBool(false, forKey: EngineSettingsKey.autoReloadRepository)

        let reopenedStore = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let reopenedEngine = CoreEngine(persistence: reopenedStore, secrets: InMemorySecretStore())
        defer { reopenedEngine.close() }

        #expect(reopenedEngine.settings.current.historyPageSize == 500)
        #expect(!reopenedEngine.settings.current.autoReloadsRepository)
        #expect(reopenedEngine.userProfiles.profiles == [savedProfile.profile])
    }
}
