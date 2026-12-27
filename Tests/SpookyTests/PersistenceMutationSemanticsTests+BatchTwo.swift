import Foundation
import SpookyDomain
import SpookyServices
import Synchronization
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PersistenceMutationSemanticsBatchTwoTests

/// 第二批持久化与部分失败系统性修复的 App 层验收测试：
/// 托管账号待清理凭据提示与重试闭环、显式新增/编辑基准防复活与防静默覆盖、主题删除防复活及打开时间单调性。
@MainActor
struct PersistenceMutationSemanticsBatchTwoTests {
    /// 可控注入删除失败的共享内存密钥库，用于验证跨重启待清理凭据闭环。
    private final class FaultySecretStore: SecretStorePort, Sendable {
        /// 受互斥锁保护的内部存储状态。
        private struct State {
            /// 已保存的 `(service, account) -> password` 映射。
            var entries: [String: String] = [:]

            /// 剩余需要强制抛错的 `tryRemovePassword` 次数。
            var remainingRemoveFailures = 0
        }

        /// 线程安全状态存储。
        private let state = Mutex(State())

        /// 构造模拟密钥库。
        init() { }

        /// 武装后续 `count` 次删除返回失败。
        func armRemoveFailures(_ count: Int) {
            state.withLock { $0.remainingRemoveFailures = count }
        }

        /// 查询当前仍留在密钥库中的全部凭据键集合。
        func allKeys() -> Set<String> {
            state.withLock { Set($0.entries.keys) }
        }

        /// 读取密码。
        func password(service: String, account: String) -> String? {
            state.withLock { $0.entries[Self.compoundKey(service: service, account: account)] }
        }

        /// 写入密码。
        func setPassword(_ password: String, service: String, account: String) throws {
            state.withLock {
                $0.entries[Self.compoundKey(service: service, account: account)] = password
            }
        }

        /// 尽力移除密码。
        func removePassword(service: String, account: String) {
            try? tryRemovePassword(service: service, account: account)
        }

        /// 带错误反馈地移除密码。
        func tryRemovePassword(service: String, account: String) throws {
            try state.withLock { store in
                if store.remainingRemoveFailures > 0 {
                    store.remainingRemoveFailures -= 1
                    throw KeychainError.exit(55)
                }

                store.entries.removeValue(forKey: Self.compoundKey(service: service, account: account))
            }
        }

        /// 迁移前缀下的条目。
        func moveItems(fromService _: String, toService _: String) { }

        /// 组合服务名与账号名作为内部映射键。
        private static func compoundKey(service: String, account: String) -> String {
            "\(service)::\(account)"
        }
    }

    /// 托管账号删除遇到钥匙串清理失败时，准确返回 `credentialCleanupFailed` 并本地化提示，
    /// 持久化待清理墓碑以在重启后展示重试提示条并支持一键清理，且已移除账号立即丧失认证能力。
    @Test("托管账号钥匙串清理失败准确本地化并支持跨重启重试清理")
    func hostingAccountCredentialCleanupFailureLocalizesPersistsAndRetriesAcrossRestart() async throws {
        let env = try makeEnvironment("account-cleanup-ui")
        defer { env.cleanup() }

        let secrets = FaultySecretStore()
        let engine1 = SpookyEngine(persistence: env.makeStore(), secrets: secrets)
        defer { engine1.core.close() }

        let user = HostingUser(username: "octocat", name: "Octo Cat")
        let saved = try engine1.accounts.save(
            user,
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_old_token"
        )

        // 连续两次删除失败：首次移除元数据并落盘墓碑，第二次重试仍保留墓碑。
        secrets.armRemoveFailures(2)

        do {
            try engine1.accounts.remove(saved)
            Issue.record("expected credentialCleanupFailed on first removal")
        } catch let error as HostingAccountStoreError {
            #expect(error == .credentialCleanupFailed(.exit(55)))

            let failure = AppFailure(error: error, opening: false, location: nil, writing: true)
            #expect(failure.title == AppLocalization.text("storage.error.credentialCleanupFailed"))
            #expect(failure.message == AppLocalization.text("storage.error.credentialCleanupFailed.help"))
        }

        #expect(engine1.accounts.items.isEmpty)
        #expect(engine1.accounts.pendingCredentialRemovals.count == 1)
        #expect(engine1.accounts.pendingCredentialRemovals[0].id == saved.id)
        #expect(
            AccountsSettingsView.pendingCleanupSummary(engine1.accounts.pendingCredentialRemovals)
                == "octocat (\(HostingInstance.github.displayName))"
        )

        // 删除中的账号绝不能继续用于认证。
        let tokenAfterRemoval = try await engine1.accounts.token(for: saved)
        #expect(tokenAfterRemoval == nil)

        // 同进程连续重试失败仍保留墓碑。
        #expect(throws: HostingAccountStoreError.credentialCleanupFailed(.exit(55))) {
            try engine1.accounts.retryPendingCredentialRemovals()
        }
        #expect(engine1.accounts.pendingCredentialRemovals.count == 1)

        // 重启后新引擎依然可见待清理提示条目，一键重试清理彻底成功并清空钥匙串残留。
        let engine2 = SpookyEngine(persistence: env.makeStore(), secrets: secrets)
        defer { engine2.core.close() }

        #expect(engine2.accounts.items.isEmpty)
        #expect(engine2.accounts.pendingCredentialRemovals.count == 1)

        let cleaned = try engine2.accounts.retryPendingCredentialRemovals()
        #expect(cleaned == 1)
        #expect(engine2.accounts.pendingCredentialRemovals.isEmpty)
        #expect(secrets.allKeys().isEmpty)
    }

    /// 编辑既有身份档案与工具栏按钮时携带打开时的基准快照：
    /// 即使实例 A 期间经历并发删除、并发修改或 `reload()`，连续提交均报错不关闭、保留用户输入且绝不复活或覆盖。
    @Test("身份档案与工具栏按钮显式编辑携带基准，连续提交亦绝不复活已删记录或覆盖他人更新")
    func explicitProfileAndToolbarUpdatesRejectStaleResurrectionAndConcurrentOverwrite() throws {
        let env = try makeEnvironment("explicit-update-base")
        defer { env.cleanup() }

        let conflictHelp = AppLocalization.text("storage.error.conflict.help")

        // 1. 身份档案：编辑框冻结打开基准；并发删除后连续点击提交 2 次均报错不关闭且磁盘为空。
        let profilesA = UserProfilesStore(persistence: env.makeStore())
        let profilesB = UserProfilesStore(persistence: env.makeStore())

        let seededProfile = try profilesA.create(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com")
        )
        let profileForm = UserProfileEditor.FormState(
            profile: seededProfile,
            profiles: profilesA,
            originalProfile: seededProfile
        )
        profileForm.profile.title = "Work Edited"

        profilesB.reload()
        try profilesB.delete(seededProfile.id)

        var profileClosed = 0

        for _ in 0 ..< 2 {
            profileForm.submit(
                signingKey: seededProfile.signingKey,
                onSave: { _ = try profilesA.update(basedOn: seededProfile, $0) },
                close: { profileClosed += 1 }
            )
            #expect(profileClosed == 0)
            #expect(profileForm.errorMessage == conflictHelp)
            #expect(profileForm.profile.title == "Work Edited")
        }

        #expect(UserProfilesStore(persistence: env.makeStore()).items.isEmpty)

        // 2. 身份档案：并发修改后提交过期编辑必须报冲突，绝不静默覆盖实例 B 的更新。
        let seededTwo = try profilesA.create(
            UserProfile(title: "Team", name: "Bob", email: "bob@example.com")
        )
        profilesB.reload()

        var bUpdated = seededTwo
        bUpdated.name = "Bob From B"
        _ = try profilesB.update(basedOn: seededTwo, bUpdated)

        var aEdited = seededTwo
        aEdited.name = "Bob From A"

        #expect(throws: UserProfileSaveError.conflict) {
            try profilesA.update(basedOn: seededTwo, aEdited)
        }
        #expect(UserProfilesStore(persistence: env.makeStore()).items.first?.name == "Bob From B")

        // 3. 工具栏按钮：显式 `update(basedOn:)` 面对并发删除与并发更新均拒绝复活/覆盖。
        let buttonsA = CustomToolbarButtonStore(persistence: env.makeStore())
        let buttonsB = CustomToolbarButtonStore(persistence: env.makeStore())

        let seededBtn = CustomToolbarButton(symbol: "play", name: "Run", script: "echo 1")
        try buttonsA.create(seededBtn)
        buttonsB.reload()

        var bBtn = seededBtn
        bBtn.script = "echo from-b"
        try buttonsB.update(basedOn: seededBtn, bBtn)

        var aBtn = seededBtn
        aBtn.script = "echo from-a"

        #expect(throws: StorageCollectionError.conflict) {
            try buttonsA.update(basedOn: seededBtn, aBtn)
        }
        #expect(CustomToolbarButtonStore(persistence: env.makeStore()).button(seededBtn.id)?.script == "echo from-b")

        // 删除后连续提交两次编辑框，均保留输入、不关闭且不复活。
        try buttonsB.remove(seededBtn.id)

        let buttonForm = CustomToolbarButtonDialog.FormState(button: aBtn, originalButton: seededBtn)
        var buttonClosed = 0

        for _ in 0 ..< 2 {
            buttonForm.submit(
                onSave: { try buttonsA.update(basedOn: seededBtn, $0) },
                close: { buttonClosed += 1 }
            )
            #expect(buttonClosed == 0)
            #expect(buttonForm.saveError == conflictHelp)
            #expect(buttonForm.button.script == "echo from-a")
        }

        #expect(CustomToolbarButtonStore(persistence: env.makeStore()).buttons.isEmpty)
    }

    /// 自定义主题文件已被外部删除后，对旧内存句柄执行 `update` 或 `rename` 必须失败并刷新列表，绝不复活磁盘文件。
    @Test("外部删除自定义主题文件后修改或重命名绝不复活已删主题")
    func deletedCustomThemeCannotBeResurrectedByUpdateOrRename() throws {
        let env = try makeEnvironment("theme-no-resurrect")
        defer { env.cleanup() }

        let engine = SpookyEngine(persistence: env.makeStore(), secrets: InMemorySecretStore())
        defer { engine.core.close() }

        let themes = engine.themes
        let created = try themes.create(named: "Custom Midnight", dark: true)
        let themePath = try #require(themes.fileURL(for: created.id))
        #expect(FileManager.default.fileExists(atPath: themePath.path))

        // 模拟外部进程或另一实例删除该自定义主题文件。
        try FileManager.default.removeItem(at: themePath)

        #expect(throws: (any Error).self) {
            try themes.update(created.id) { theme in
                theme.fontSize = 18
            }
        }
        #expect(!FileManager.default.fileExists(atPath: themePath.path))
        #expect(!themes.themes.contains { $0.id == created.id })

        // 再建一个自定义主题验证 `rename` 对已被外部删除的文件同样拒绝复活。
        let second = try themes.create(named: "Custom Dawn", dark: false)
        let secondPath = try #require(themes.fileURL(for: second.id))
        try FileManager.default.removeItem(at: secondPath)

        #expect(throws: (any Error).self) {
            try themes.rename(second.id, to: "Custom Dawn Renamed")
        }
        #expect(!FileManager.default.fileExists(atPath: secondPath.path))
        #expect(!themes.themes.contains { $0.id == second.id })
    }
}

// MARK: - Helpers

extension PersistenceMutationSemanticsBatchTwoTests {
    /// 隔离文件持久化测试环境。
    private struct Environment {
        /// 临时根目录。
        let root: URL

        /// 模拟 `Application Support` 目录。
        let supportDir: URL

        /// 模拟 `Caches` 目录。
        let cachesDir: URL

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
}
