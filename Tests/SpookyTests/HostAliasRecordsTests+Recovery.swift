import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import Synchronization
import Testing
import TestSupport

@testable import Spooky

// MARK: - Recovery & Lifecycle Tests

extension HostAliasRecordsTests {
    /// 可按次注入 `removePasswordIfMatching` 失败的内存凭据测试桩。
    private final class FailRemoveSecretStore: SecretStorePort, Sendable {
        /// 底层内存存储。
        private let inner = InMemorySecretStore()

        /// 是否令下一次删除失败。
        private let failNextRemove = Mutex<Bool>(false)

        /// 设置下一次条件删除抛出退出码错误。
        func armFailNextRemove() {
            failNextRemove.withLock { $0 = true }
        }

        /// 读取凭据。
        func password(service: String, account: String) -> String? {
            inner.password(service: service, account: account)
        }

        /// 读取凭据（区分缺失与失败）。
        func readPassword(service: String, account: String) throws -> String? {
            try inner.readPassword(service: service, account: account)
        }

        /// 写入凭据。
        func setPassword(_ password: String, service: String, account: String) throws {
            try inner.setPassword(password, service: service, account: account)
        }

        /// 非覆盖写入凭据。
        func setPasswordIfAbsent(_ password: String, service: String, account: String) throws -> Bool {
            try inner.setPasswordIfAbsent(password, service: service, account: account)
        }

        /// 删除凭据。
        func removePassword(service: String, account: String) {
            inner.removePassword(service: service, account: account)
        }

        /// 删除凭据（可抛错）。
        func tryRemovePassword(service: String, account: String) throws {
            let shouldFail = failNextRemove.withLock { flag -> Bool in
                let current = flag
                flag = false
                return current
            }

            if shouldFail {
                throw KeychainError.exit(52)
            }

            try inner.tryRemovePassword(service: service, account: account)
        }

        /// 条件删除凭据（按次触发故障注入）。
        func removePasswordIfMatching(
            _ expectedPassword: String,
            service: String,
            account: String
        ) throws -> Bool {
            let shouldFail = failNextRemove.withLock { flag -> Bool in
                let current = flag
                flag = false
                return current
            }

            if shouldFail {
                throw KeychainError.exit(52)
            }

            return try inner.removePasswordIfMatching(
                expectedPassword,
                service: service,
                account: account
            )
        }

        /// 列举账户。
        func listAccounts(service: String) throws -> [String] {
            try inner.listAccounts(service: service)
        }

        /// 迁移条目。
        func moveItems(fromService source: String, toService destination: String) {
            inner.moveItems(fromService: source, toService: destination)
        }
    }

    /// 验证 `SecurityKeychain` 的非覆盖写入与条件删除：目标已存在时绝不覆盖并返回 `false`，
    /// 条件删除仅在当前值匹配时删除并返回 `true`。
    @Test("系统钥匙串非覆盖写入与条件删除行为")
    func keychainSetIfAbsentAndRemoveIfMatching() throws {
        let temporary = try TemporaryKeychain()
        defer { temporary.remove() }

        let keychain = SecurityKeychain(keychain: temporary.path)
        let service = RemoteCallbackPresenter.keychainService(for: "atomic-host")

        #expect(try keychain.setPasswordIfAbsent("first-secret", service: service, account: "git"))
        #expect(keychain.password(service: service, account: "git") == "first-secret")

        // 目标已存在时绝不覆盖且返回 `false`。
        #expect(try !keychain.setPasswordIfAbsent("second-secret", service: service, account: "git"))
        #expect(keychain.password(service: service, account: "git") == "first-secret")

        // 期望值不匹配时不删除且返回 `false`。
        #expect(try !keychain.removePasswordIfMatching("wrong-secret", service: service, account: "git"))
        #expect(keychain.password(service: service, account: "git") == "first-secret")

        // 期望值匹配时删除并返回 `true`；再次条件删除返回 `false`。
        #expect(try keychain.removePasswordIfMatching("first-secret", service: service, account: "git"))
        #expect(keychain.password(service: service, account: "git") == nil)
        #expect(try !keychain.removePasswordIfMatching("first-secret", service: service, account: "git"))
    }

    /// 验证 `SSHHostsSettingsView.migrationStatusText` 精确区分局部完成冲突与取消清理未完成状态。
    @Test("SSH Hosts 待恢复提示区分局部完成冲突与取消清理中状态")
    func migrationStatusTextDistinguishesPartialConflictAndCancelling() {
        let partialConflict = PendingHostAliasMigrationSummary(
            id: "partial-conflict",
            oldAlias: "old-host",
            newAlias: "new-host",
            partiallyCompleted: true,
            hasConflict: true,
            bookmarksCompleted: true
        )

        let cancelling = PendingHostAliasMigrationSummary(
            id: "cancelling",
            oldAlias: "old-host",
            newAlias: "new-host",
            partiallyCompleted: true,
            hasConflict: false,
            isCancelling: true
        )

        #expect(
            SSHHostsSettingsView.migrationStatusText(for: partialConflict)
                == AppLocalization.text("sshHosts.migration.conflictAfterPartial", "old-host", "new-host")
        )
        #expect(
            SSHHostsSettingsView.migrationStatusText(for: cancelling)
                == AppLocalization.text("sshHosts.migration.cancelIncomplete", "old-host", "new-host")
        )
    }

    /// 验证 `HostAliasRecords.cancel` 在删除目标凭据副本失败时返回 `.cleanupIncomplete` 并保留 `isCancelling`，
    /// 恢复端口后再次取消收敛为 `.cancelled`，重复取消返回 `.notFound`。
    @Test("取消主机别名迁移清理目标凭据失败可跨重启恢复")
    func hostAliasCancelCleanupIncompleteRecoveryAcrossReopen() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(
                path: "com.rakuyo.spooky.tests.cancel-recovery.\(UUID().uuidString)",
                directoryHint: .isDirectory
            )
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let secrets = FailRemoveSecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: secrets)
        defer { engine.core.close() }

        let oldService = RemoteCallbackPresenter.keychainService(for: "old-cancel")
        let newService = RemoteCallbackPresenter.keychainService(for: "new-cancel")
        try secrets.setPassword("cancel-secret", service: oldService, account: "git")

        // 首次迁移删源失败停在部分完成，随后取消时删目标也失败。
        secrets.armFailNextRemove()
        let renameOutcome = HostAliasRecords.rename(
            "old-cancel",
            to: "new-cancel",
            bookmarks: engine.bookmarks,
            persistence: store,
            keychain: secrets
        )
        #expect(renameOutcome == .partiallyCompleted)

        let pendingID = try #require(HostAliasRecords.pendingMigrations(persistence: store).first?.id)

        secrets.armFailNextRemove()
        let firstCancel = HostAliasRecords.cancel(
            pendingID,
            bookmarks: engine.bookmarks,
            persistence: store,
            keychain: secrets
        )
        #expect(firstCancel == .cleanupIncomplete)

        // 重开存储与引擎，确认待清理项仍可见且处于取消清理中状态，恢复后再次取消收敛。
        let reopenedStore = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: secrets)
        defer { reopenedEngine.core.close() }

        let reopenedPending = HostAliasRecords.pendingMigrations(persistence: reopenedStore)
        #expect(reopenedPending.count == 1)
        #expect(reopenedPending[0].isCancelling)

        let secondCancel = HostAliasRecords.cancel(
            pendingID,
            bookmarks: reopenedEngine.bookmarks,
            persistence: reopenedStore,
            keychain: secrets
        )
        #expect(secondCancel == .cancelled)
        #expect(secrets.password(service: oldService, account: "git") == "cancel-secret")
        #expect(secrets.password(service: newService, account: "git") == nil)

        let repeatCancel = HostAliasRecords.cancel(
            pendingID,
            bookmarks: reopenedEngine.bookmarks,
            persistence: reopenedStore,
            keychain: secrets
        )
        #expect(repeatCancel == .notFound)
    }

    /// 验证侧边栏展开态正常迁移，且目标已有 `new:/occupied` 偏好时绝不覆盖。
    @Test("侧边栏展开态正常迁移且目标已有偏好不覆盖")
    func sidebarExpansionNormalAndOccupiedDestination() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(
                path: "com.rakuyo.spooky.tests.sidebar-normal.\(UUID().uuidString)",
                directoryHint: .isDirectory
            )
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let defaults = MemoryDefaults()
        let secrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: secrets)
        defer { engine.core.close() }

        defaults.set(
            [
                "old-sb:/app": ["tags"],
                "old-sb:/occupied": ["stashes"],
                "new-sb:/occupied": ["remotes"],
            ],
            forKey: SidebarExpansion.storageKey
        )

        let renameOutcome = HostAliasRecords.rename(
            "old-sb",
            to: "new-sb",
            bookmarks: engine.bookmarks,
            persistence: store,
            defaults: defaults,
            keychain: secrets
        )
        #expect(renameOutcome == .persisted)
        #expect(HostAliasRecords.pendingMigrations(persistence: store).isEmpty)

        let afterNormal = try #require(defaults.dictionary(forKey: SidebarExpansion.storageKey))
        #expect(afterNormal["new-sb:/app"] as? [String] == ["tags"])
        #expect(afterNormal["old-sb:/app"] == nil)
        #expect(afterNormal["new-sb:/occupied"] as? [String] == ["remotes"])
        #expect(afterNormal["old-sb:/occupied"] as? [String] == ["stashes"])
    }

    /// 验证 `defaults` 已写入但 `completeSidebarMigration` 落盘被锁阻塞时返回 `.partiallyCompleted`，
    /// 解锁并跨重启后经 `retry` 幂等完成并清空锚点。
    @Test("侧边栏收尾写盘受阻后解锁重启可幂等完成")
    func sidebarExpansionCompleteLockRecoveryAfterRestart() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(
                path: "com.rakuyo.spooky.tests.sidebar-lock.\(UUID().uuidString)",
                directoryHint: .isDirectory
            )
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let defaults = MemoryDefaults()
        let secrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: secrets)
        defer { engine.core.close() }

        defaults.set(["old-lock:/app": ["branches"]], forKey: SidebarExpansion.storageKey)

        let renameResult = HostAliasRecordsEngine.renameWithSidebarKeys(
            "old-lock",
            to: "new-lock",
            sidebarSourceKeys: ["old-lock:/app"],
            bookmarks: engine.bookmarks.core,
            persistence: store,
            secrets: secrets
        )
        #expect(renameResult.outcome == .persisted)

        let migrationID = try #require(renameResult.migrationID)
        let claim = HostAliasRecordsEngine.pendingSidebarMigration(
            migrationID,
            expectsSidebar: true,
            persistence: store
        )

        guard case .ready(let plan) = claim else {
            Issue.record("expected ready sidebar migration plan, got \(claim)")
            return
        }
        #expect(plan.sourceKeys == ["old-lock:/app"])

        // 模拟宿主已将偏好改写为 `new-lock:/app`，随后收尾落盘被 `.host-alias-migrations.lock` 阻塞。
        defaults.set(["new-lock:/app": ["branches"]], forKey: SidebarExpansion.storageKey)

        let migrationLock = supportDir.appending(path: ".host-alias-migrations.lock", directoryHint: .isDirectory)
        try? FileManager.default.removeItem(at: migrationLock)
        try FileManager.default.createDirectory(at: migrationLock, withIntermediateDirectories: true)
        try Data("blocked".utf8).write(to: migrationLock.appending(path: "blocker"))

        let blockedComplete = HostAliasRecordsEngine.completeSidebarMigration(
            migrationID,
            persistence: store
        )
        #expect(blockedComplete == .partiallyCompleted)

        // 解锁并跨重启重建引擎，经 `HostAliasRecords.retry` 幂等完成并清空锚点。
        try FileManager.default.removeItem(at: migrationLock)

        let reopenedStore = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: secrets)
        defer { reopenedEngine.core.close() }

        let pending = HostAliasRecords.pendingMigrations(persistence: reopenedStore)
        #expect(pending.count == 1)

        let retryOutcome = HostAliasRecords.retry(
            pending[0],
            bookmarks: reopenedEngine.bookmarks,
            persistence: reopenedStore,
            defaults: defaults,
            keychain: secrets
        )
        #expect(retryOutcome == .persisted)
        #expect(HostAliasRecords.pendingMigrations(persistence: reopenedStore).isEmpty)

        let finalRecords = try #require(defaults.dictionary(forKey: SidebarExpansion.storageKey))
        #expect(finalRecords["new-lock:/app"] as? [String] == ["branches"])
        #expect(finalRecords["old-lock:/app"] == nil)
    }

    /// 挂起的主机别名迁移已被取消后，用先前持有的旧摘要调用 `HostAliasRecords.retry` 时，
    /// 绝不得把隔离 `UserDefaults` 中的 `sidebarExpansion` 静默搬到新别名。
    @Test("取消后用陈旧摘要重试主机别名迁移不得迁移侧边栏展开态")
    func retryingStaleSummaryAfterCancelDoesNotMigrateSidebarExpansion() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(
                path: "com.rakuyo.spooky.tests.stale-retry-sidebar.\(UUID().uuidString)",
                directoryHint: .isDirectory
            )
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let defaults = MemoryDefaults()
        let memorySecrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: memorySecrets)
        defer { engine.core.close() }

        let oldRepo = RepositoryLocation.remote(host: "old-stale", path: "/app")
        try engine.bookmarks.add(oldRepo)

        // 在隔离 `UserDefaults` 中写入 `sidebarExpansion["old-stale:/app"]`。
        let expansion = SidebarExpansion()
        expansion.load(oldRepo, defaults: defaults)
        expansion.expand(groups: [.tags], nodes: [])

        let seededRecords = try #require(defaults.dictionary(forKey: SidebarExpansion.storageKey))
        #expect(seededRecords["old-stale:/app"] != nil)

        // 阻塞 `.storage.lock` 使改名暂停，并取出一份待恢复摘要。
        let lockPath = supportDir.appending(path: ".storage.lock", directoryHint: .isDirectory)
        try? FileManager.default.removeItem(at: lockPath)
        try FileManager.default.createDirectory(at: lockPath, withIntermediateDirectories: true)
        try Data("blocked".utf8).write(to: lockPath.appending(path: "blocker"))

        let renameOutcome = HostAliasRecords.rename(
            "old-stale",
            to: "new-stale",
            bookmarks: engine.bookmarks,
            persistence: store,
            defaults: defaults,
            keychain: memorySecrets
        )
        #expect(renameOutcome == .queuedPending)

        let staleSummary = try #require(HostAliasRecords.pendingMigrations(persistence: store).first)

        // 解除锁并取消迁移记录，再用先前保留的旧摘要调用 `retry`。
        try FileManager.default.removeItem(at: lockPath)

        let cancelled = HostAliasRecords.cancel(
            staleSummary.id,
            bookmarks: engine.bookmarks,
            persistence: store,
            defaults: defaults,
            keychain: memorySecrets
        )
        #expect(cancelled == .cancelled)
        #expect(HostAliasRecords.pendingMigrations(persistence: store).isEmpty)

        let retryOutcome = HostAliasRecords.retry(
            staleSummary,
            bookmarks: engine.bookmarks,
            persistence: store,
            defaults: defaults,
            keychain: memorySecrets
        )
        #expect(retryOutcome == .notFound)

        let finalRecords = try #require(defaults.dictionary(forKey: SidebarExpansion.storageKey))

        #expect(
            finalRecords["old-stale:/app"] != nil,
            "sidebarExpansion must preserve old-stale:/app when retrying a stale cancelled summary"
        )
        #expect(
            finalRecords["new-stale:/app"] == nil,
            "sidebarExpansion must not migrate to new-stale:/app when retrying a stale cancelled summary"
        )
    }

    /// 侧边栏领取阶段遭遇 `.host-alias-migrations.lock` 阻塞或并发取消时，
    /// `finalizeSidebarMigrationIfNeeded` 绝不得折叠为 `.persisted`：
    /// 锁阻塞返回 `.partiallyCompleted` 且保留锚点待解锁后 `retry` 收尾；并发取消返回 `.conflict` 且绝不改写 `sidebarExpansion`。
    @Test("侧边栏领取遇锁阻塞或并发取消时精确穿透状态且不误报已落盘")
    func sidebarClaimLockFailureAndConcurrentCancelNeverReportPersisted() throws {
        try verifySidebarClaimLockFailureRecovery()
        try verifySidebarClaimConcurrentCancelReturnsConflict()
    }

    /// 验证领取阶段 `.host-alias-migrations.lock` 阻塞时返回 `.partiallyCompleted`、不改写偏好且解锁后 `retry` 收敛。
    private func verifySidebarClaimLockFailureRecovery() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(
                path: "com.rakuyo.spooky.tests.sidebar-claim-lock.\(UUID().uuidString)",
                directoryHint: .isDirectory
            )
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let defaults = MemoryDefaults()
        let secrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: secrets)
        defer { engine.core.close() }

        defaults.set(["old-claim:/app": ["tags"]], forKey: SidebarExpansion.storageKey)

        let renameResult = HostAliasRecordsEngine.renameWithSidebarKeys(
            "old-claim",
            to: "new-claim",
            sidebarSourceKeys: ["old-claim:/app"],
            bookmarks: engine.bookmarks.core,
            persistence: store,
            secrets: secrets
        )
        #expect(renameResult.outcome == .persisted)
        let migrationID = try #require(renameResult.migrationID)

        // 阻塞 `.host-alias-migrations.lock`，模拟领取计划阶段遇锁失败。
        let migrationLock = supportDir.appending(
            path: ".host-alias-migrations.lock",
            directoryHint: .isDirectory
        )
        try? FileManager.default.removeItem(at: migrationLock)
        try FileManager.default.createDirectory(at: migrationLock, withIntermediateDirectories: true)
        try Data("blocked".utf8).write(to: migrationLock.appending(path: "blocker"))

        let blockedOutcome = HostAliasRecords.finalizeSidebarMigrationIfNeeded(
            migrationID: migrationID,
            expectsSidebar: true,
            persistence: store,
            defaults: defaults
        )
        #expect(blockedOutcome == .partiallyCompleted)

        let duringLockRecords = try #require(defaults.dictionary(forKey: SidebarExpansion.storageKey))
        #expect(duringLockRecords["old-claim:/app"] as? [String] == ["tags"])
        #expect(duringLockRecords["new-claim:/app"] == nil)

        // 解锁后经 `retry` 完成侧边栏迁移并移除锚点。
        try FileManager.default.removeItem(at: migrationLock)

        let pending = HostAliasRecords.pendingMigrations(persistence: store)
        #expect(pending.count == 1)
        #expect(pending[0].partiallyCompleted)
        #expect(pending[0].sidebarPending)

        let retryOutcome = HostAliasRecords.retry(
            pending[0],
            bookmarks: engine.bookmarks,
            persistence: store,
            defaults: defaults,
            keychain: secrets
        )
        #expect(retryOutcome == .persisted)
        #expect(HostAliasRecords.pendingMigrations(persistence: store).isEmpty)

        let finalRecords = try #require(defaults.dictionary(forKey: SidebarExpansion.storageKey))
        #expect(finalRecords["new-claim:/app"] as? [String] == ["tags"])
        #expect(finalRecords["old-claim:/app"] == nil)
    }

    /// 验证领取阶段前被另一实例并发取消移除锚点时返回 `.conflict` 且绝不改写 `sidebarExpansion`。
    private func verifySidebarClaimConcurrentCancelReturnsConflict() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(
                path: "com.rakuyo.spooky.tests.sidebar-claim-cancel.\(UUID().uuidString)",
                directoryHint: .isDirectory
            )
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let defaults = MemoryDefaults()
        let secrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: secrets)
        defer { engine.core.close() }

        defaults.set(["old-cc:/app": ["stashes"]], forKey: SidebarExpansion.storageKey)

        let renameResult = HostAliasRecordsEngine.renameWithSidebarKeys(
            "old-cc",
            to: "new-cc",
            sidebarSourceKeys: ["old-cc:/app"],
            bookmarks: engine.bookmarks.core,
            persistence: store,
            secrets: secrets
        )
        #expect(renameResult.outcome == .persisted)
        let migrationID = try #require(renameResult.migrationID)

        // 模拟在宿主领取侧边栏计划前一瞬间另一实例取消迁移并移除锚点。
        let cancelOutcome = HostAliasRecords.cancel(
            migrationID,
            bookmarks: engine.bookmarks,
            persistence: store,
            defaults: defaults,
            keychain: secrets
        )
        #expect(cancelOutcome == .cancelled)

        let claimOutcome = HostAliasRecords.finalizeSidebarMigrationIfNeeded(
            migrationID: migrationID,
            expectsSidebar: true,
            persistence: store,
            defaults: defaults
        )
        #expect(claimOutcome == .conflict)

        let untouchedRecords = try #require(defaults.dictionary(forKey: SidebarExpansion.storageKey))
        #expect(untouchedRecords["old-cc:/app"] as? [String] == ["stashes"])
        #expect(untouchedRecords["new-cc:/app"] == nil)
    }
}
