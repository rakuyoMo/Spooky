import Foundation
import SpookyDomain
import SpookyMacAdapters
import Testing
import TestSupport

@testable import Spooky

// MARK: - HostAliasRecordsTests

/// 主机别名改名在 macOS 适配器上的集成：同步迁移 `RepositoryBookmarks`、`SecurityKeychain` 临时钥匙串与纯 UI 侧边栏展开态。
/// 全部六项强类型字典与 Windows 盘符隔离由 Rust `crates/spooky-core/src/engine/tests.rs` 承担。
@MainActor
struct HostAliasRecordsTests {
    /// 改名后 `RepositoryBookmarks`、`SecurityKeychain` 与 `SidebarExpansion` 均切到新别名，且本机仓库保持不变。
    @Test("macOS 钥匙串、书签与侧边栏展开态随主机别名迁移")
    func renameMacAdapters() throws {
        let temporary = try TemporaryKeychain()
        defer { temporary.remove() }

        let keychain = SecurityKeychain(keychain: temporary.path)
        let defaults = MemoryDefaults()
        let bookmarks = RepositoryBookmarks(defaults: defaults)

        let app = RepositoryLocation.remote(host: "b", path: "/srv/应用 app")
        let local = RepositoryLocation.local(path: "/tmp/b:repo")
        let renamedApp = RepositoryLocation.remote(host: "new", path: "/srv/应用 app")

        try bookmarks.add(app)
        try bookmarks.add(local)
        bookmarks.markMissing(app)

        for repository in [app, local] {
            let expansion = SidebarExpansion()
            expansion.load(repository, defaults: defaults)
            expansion.expand(groups: [.tags], nodes: [])
        }

        let oldService = RemoteCallbackPresenter.keychainService(for: "b")
        let newService = RemoteCallbackPresenter.keychainService(for: "new")
        try keychain.setPassword("secret", service: oldService, account: "password")

        HostAliasRecords.rename("b", to: "new", bookmarks: bookmarks, defaults: defaults, keychain: keychain)

        #expect(bookmarks.repositories.compactMap(\.location) == [renamedApp, local])
        #expect(!bookmarks.isMissing(renamedApp))
        #expect(keychain.password(service: newService, account: "password") == "secret")
        #expect(keychain.password(service: oldService, account: "password") == nil)

        let migratedExpansion = SidebarExpansion()
        migratedExpansion.load(renamedApp, defaults: defaults)
        #expect(migratedExpansion.binding(for: .tags, filtering: false).wrappedValue)
    }

    /// 验证 `SecurityKeychain.listAccounts` 与防覆盖 `moveItems`（依赖临时系统钥匙串）。
    @Test("系统钥匙串列举账户与防覆盖迁移")
    func keychainListAccountsAndNoOverwrite() throws {
        let temporary = try TemporaryKeychain()
        defer { temporary.remove() }

        let keychain = SecurityKeychain(keychain: temporary.path)
        let sourceService = RemoteCallbackPresenter.keychainService(for: "old-host")
        let destinationService = RemoteCallbackPresenter.keychainService(for: "new-host")

        try keychain.setPassword("src-pass", service: sourceService, account: "alice")
        try keychain.setPassword("src-bob", service: sourceService, account: "bob")
        try keychain.setPassword("keep-dest-bob", service: destinationService, account: "bob")

        #expect(try keychain.listAccounts(service: sourceService) == ["alice", "bob"])

        keychain.moveItems(fromService: sourceService, toService: destinationService)

        #expect(keychain.password(service: destinationService, account: "alice") == "src-pass")
        #expect(keychain.password(service: sourceService, account: "alice") == nil)
        #expect(
            keychain.password(service: destinationService, account: "bob") == "keep-dest-bob",
            "SecurityKeychain.moveItems must never overwrite an existing destination account"
        )
        #expect(
            keychain.password(service: sourceService, account: "bob") == "src-bob",
            "SecurityKeychain.moveItems must preserve source account when destination is occupied"
        )
    }

    /// 验证 `InMemorySecretStore` 账户列举与防覆盖迁移，以及 `SSHHostsSettingsView` 待恢复迁移提示文案。
    @Test("内存凭据列举防覆盖与 SSH Hosts 待恢复迁移提示状态")
    func inMemorySecretsNoOverwriteAndBanner() throws {
        let sourceService = RemoteCallbackPresenter.keychainService(for: "old-host")
        let destinationService = RemoteCallbackPresenter.keychainService(for: "new-host")

        let memorySecrets = InMemorySecretStore()
        try memorySecrets.setPassword("mem-src-alice", service: sourceService, account: "alice")
        try memorySecrets.setPassword("mem-src-bob", service: sourceService, account: "bob")
        try memorySecrets.setPassword("mem-keep-bob", service: destinationService, account: "bob")

        #expect(try memorySecrets.listAccounts(service: sourceService) == ["alice", "bob"])
        memorySecrets.moveItems(fromService: sourceService, toService: destinationService)
        #expect(memorySecrets.password(service: destinationService, account: "alice") == "mem-src-alice")
        #expect(memorySecrets.password(service: destinationService, account: "bob") == "mem-keep-bob")
        #expect(memorySecrets.password(service: sourceService, account: "bob") == "mem-src-bob")

        // 核对 `SSHHostsSettingsView` 三种待恢复迁移状态文案。
        let queued = PendingHostAliasMigrationSummary(
            id: "1",
            oldAlias: "old-host",
            newAlias: "new-host",
            partiallyCompleted: false,
            hasConflict: false
        )
        let partial = PendingHostAliasMigrationSummary(
            id: "2",
            oldAlias: "old-host",
            newAlias: "new-host",
            partiallyCompleted: true,
            hasConflict: false
        )
        let conflict = PendingHostAliasMigrationSummary(
            id: "3",
            oldAlias: "old-host",
            newAlias: "new-host",
            partiallyCompleted: true,
            hasConflict: true
        )
        let cancelling = PendingHostAliasMigrationSummary(
            id: "4",
            oldAlias: "old-host",
            newAlias: "new-host",
            partiallyCompleted: true,
            hasConflict: false,
            isCancelling: true
        )

        #expect(
            SSHHostsSettingsView.migrationStatusText(for: queued)
                == AppLocalization.text("sshHosts.migration.queued", "old-host", "new-host")
        )
        #expect(
            SSHHostsSettingsView.migrationStatusText(for: partial)
                == AppLocalization.text("sshHosts.migration.partial", "old-host", "new-host")
        )
        #expect(
            SSHHostsSettingsView.migrationStatusText(for: conflict)
                == AppLocalization.text("sshHosts.migration.conflict", "old-host", "new-host")
        )
        #expect(
            SSHHostsSettingsView.migrationStatusText(for: cancelling)
                == AppLocalization.text("sshHosts.migration.cancelIncomplete", "old-host", "new-host")
        )
        #expect(SSHHostsSettingsView.showsRetryAction(for: queued))
        #expect(SSHHostsSettingsView.showsRetryAction(for: partial))
        #expect(SSHHostsSettingsView.showsRetryAction(for: conflict))
        #expect(!SSHHostsSettingsView.showsRetryAction(for: cancelling))
    }

    /// 验证 `HostAliasRecords` 在目录锁阻塞时返回 `.queuedPending`、列出待恢复摘要并在解锁后经 `retry` 收敛。
    @Test("主机别名迁移在锁阻塞时排队不碰凭据并支持解锁后显式重试收敛")
    func hostAliasPendingRetryAndCancel() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.host-alias.\(UUID().uuidString)", directoryHint: .isDirectory)
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let memorySecrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: memorySecrets)
        defer { engine.core.close() }

        let oldRepo = RepositoryLocation.remote(host: "old-ui", path: "/srv/app")
        let newRepo = RepositoryLocation.remote(host: "new-ui", path: "/srv/app")
        try engine.bookmarks.add(oldRepo)

        let lockPath = supportDir.appending(path: ".storage.lock", directoryHint: .isDirectory)
        try? FileManager.default.removeItem(at: lockPath)
        try FileManager.default.createDirectory(at: lockPath, withIntermediateDirectories: true)
        try Data("blocked".utf8).write(to: lockPath.appending(path: "blocker"))

        let oldUIService = RemoteCallbackPresenter.keychainService(for: "old-ui")
        let newUIService = RemoteCallbackPresenter.keychainService(for: "new-ui")
        try memorySecrets.setPassword("ui-secret", service: oldUIService, account: "git")

        let outcome = HostAliasRecords.rename(
            "old-ui",
            to: "new-ui",
            bookmarks: engine.bookmarks,
            persistence: store,
            keychain: memorySecrets
        )
        #expect(outcome == .queuedPending)
        #expect(memorySecrets.password(service: oldUIService, account: "git") == "ui-secret")
        #expect(memorySecrets.password(service: newUIService, account: "git") == nil)

        let pending = HostAliasRecords.pendingMigrations(persistence: store)
        #expect(pending.count == 1)
        #expect(pending[0].oldAlias == "old-ui")
        #expect(pending[0].newAlias == "new-ui")
        #expect(!pending[0].partiallyCompleted)
        #expect(!pending[0].hasConflict)

        try FileManager.default.removeItem(at: lockPath)
        let retryOutcome = HostAliasRecords.retry(
            pending[0],
            bookmarks: engine.bookmarks,
            persistence: store,
            keychain: memorySecrets
        )
        #expect(retryOutcome == .persisted)
        #expect(engine.bookmarks.repositories.compactMap(\.location) == [newRepo])
        #expect(memorySecrets.password(service: newUIService, account: "git") == "ui-secret")
        #expect(memorySecrets.password(service: oldUIService, account: "git") == nil)
        #expect(HostAliasRecords.pendingMigrations(persistence: store).isEmpty)
    }

    /// 验证 `SSHHostsSettingsView.saveRenamedAlias` 在 `beginWithSSHConfig` 预置锚点失败时不静默丢弃编辑：
    /// 不改写 `~/.ssh/config`，并向 `SSHHostsModel.failure` 写入明确错误说明；解锁后重试可正常保存并完成迁移。
    @Test("SSH Hosts 改名预置锚点失败时明确设置写入失败错误且不改写配置")
    func sshHostsSettingsViewReportsWriteFailureWhenBeginAnchorFails() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.ssh-hosts-begin-fail.\(UUID().uuidString)", directoryHint: .isDirectory)
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let configURL = root.appending(path: "ssh_config")
        let originalConfig = "Host old-srv\n  HostName 10.0.1.2\n  User deploy\n"
        try originalConfig.write(to: configURL, atomically: true, encoding: .utf8)

        let memorySecrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: supportDir, cachesDirectory: cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: memorySecrets)
        defer { engine.core.close() }

        let oldRepo = RepositoryLocation.remote(host: "old-srv", path: "/srv/app")
        let newRepo = RepositoryLocation.remote(host: "new-srv", path: "/srv/app")
        try engine.bookmarks.add(oldRepo)

        let oldService = RemoteCallbackPresenter.keychainService(for: "old-srv")
        let newService = RemoteCallbackPresenter.keychainService(for: "new-srv")
        try memorySecrets.setPassword("srv-secret", service: oldService, account: "deploy")

        let model = SSHHostsModel(url: configURL)
        model.reload()
        #expect(model.file.aliases.count == 1)

        let listed = model.file
        let edited = SSHHostAlias(
            alias: "new-srv",
            hostName: "10.0.1.2",
            user: "deploy",
            port: "",
            identityFile: ""
        )

        // 阻塞 `.host-alias-migrations.lock` 使 `beginWithSSHConfig` 返回 `.earlyOutcome(.queuedPending)`。
        let migrationLock = supportDir.appending(path: ".host-alias-migrations.lock", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: migrationLock, withIntermediateDirectories: true)
        try Data("blocked".utf8).write(to: migrationLock.appending(path: "blocker"))

        let renameRequest = SSHHostsSettingsView.RenameRequest(
            alias: edited,
            rowIndex: 0,
            previousAlias: "old-srv",
            listed: listed
        )

        SSHHostsSettingsView.saveRenamedAlias(
            renameRequest,
            model: model,
            bookmarks: engine.bookmarks,
            persistence: store,
            keychain: memorySecrets
        )

        #expect(
            model.failure == .write(AppLocalization.text("storage.error.writeFailed.help")),
            "failed beginWithSSHConfig must surface an explicit write failure on SSHHostsModel"
        )
        #expect(
            try String(contentsOf: configURL, encoding: .utf8) == originalConfig,
            "SSH config must remain untouched when beginWithSSHConfig fails"
        )
        #expect(engine.bookmarks.repositories.compactMap(\.location) == [oldRepo])
        #expect(memorySecrets.password(service: oldService, account: "deploy") == "srv-secret")

        // 解除锚点锁后重新保存：配置更新、失败提示清零且书签与凭据同步迁移到新别名。
        try FileManager.default.removeItem(at: migrationLock)
        SSHHostsSettingsView.saveRenamedAlias(
            renameRequest,
            model: model,
            bookmarks: engine.bookmarks,
            persistence: store,
            keychain: memorySecrets
        )

        #expect(model.failure == nil)
        #expect(model.file.aliases.first?.alias == "new-srv")
        #expect(engine.bookmarks.repositories.compactMap(\.location) == [newRepo])
        #expect(memorySecrets.password(service: newService, account: "deploy") == "srv-secret")
        #expect(memorySecrets.password(service: oldService, account: "deploy") == nil)
    }
}
