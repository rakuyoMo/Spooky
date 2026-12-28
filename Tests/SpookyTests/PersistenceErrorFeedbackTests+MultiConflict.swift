import Foundation
import SpookyDomain
import SpookyServices
import Testing
@testable import Spooky

// MARK: - Multi-Remote Conflict Isolation & Legacy Account Consistency

extension PersistenceErrorFeedbackTests {
    /// 双远端冲突场景下的隔离夹具，封装双实例存储、账号与两条远端冲突上下文。
    @MainActor
    private struct DualRemoteConflictFixture {
        /// 临时环境。
        let env: Environment

        /// 实例 A 持久化存储。
        let storeA: FilePersistenceStore

        /// 实例 B 持久化存储。
        let storeB: FilePersistenceStore

        /// 实例 A 应用控制器（用于验证退出前检查决策）。
        let controllerA: SpookyApplicationController

        /// 实例 B 引擎（用于并发改写并保存内存密钥库账号）。
        let engineB: SpookyEngine

        /// 测试托管账号标识。
        let accountID: UUID

        /// 远端 X 地址、初始基准与对端改写值。
        let remoteX = "git@corp:team/iso-x.git"

        /// 远端 Y 地址、初始基准与对端改写值。
        let remoteY = "git@corp:team/iso-y.git"

        /// 远端 X 初始基准关联。
        let baseX: PullRequestAssociation

        /// 远端 Y 初始基准关联。
        let baseY: PullRequestAssociation

        /// 远端 X 对端落盘关联。
        let peerX: PullRequestAssociation

        /// 远端 Y 对端落盘关联。
        let peerY: PullRequestAssociation

        /// 实例 A 引擎快捷访问。
        var engineA: SpookyEngine { controllerA.engine }

        /// 关闭两端核心引擎并清理临时目录。
        func cleanup() {
            engineA.core.close()
            engineB.core.close()
            env.cleanup()
        }
    }

    /// 单次界面消解冲突的参数快照。
    private struct ConflictResolutionStep {
        /// 本次处理的冲突远端。
        let remoteURL: String

        /// 另一条远端地址。
        let otherRemoteURL: String

        /// 本次表单冻结的原观察基准。
        let expectedBase: PullRequestAssociation

        /// 清理冲突后表单预期同步到的磁盘对端关联。
        let expectedPeerAfterClear: PullRequestAssociation

        /// `true` 走账号选择器入口，`false` 走手动关联对话框入口。
        let useChoicePicker: Bool

        /// 清理本次远端后，另一远端是否仍应保持冲突与全局待写。
        let expectOtherConflictRemaining: Bool
    }

    /// 双远端冲突场景下仅处理首个冲突远端时，分别验证按远端清理、凭据作用域刷新、提示条同步，
    /// 以及账号重载、回前台 / 关窗自动冲刷与退出检查选择取消后，另一远端冲突与全局待写标志全程保留；
    /// 交换 X / Y 处理顺序，并从 `AssociateRemoteDialog` 与 `PullRequestAccountChoice` 两个界面入口完整复测。
    @Test("双远端关联冲突：两入口正反序逐项消解与生命周期冲刷均保留另一远端冲突，直至末项消解归零")
    func dualRemoteConflictIsolationAcrossEntriesOrdersAndLifecycle() throws {
        let cases: [(firstIsX: Bool, useChoicePicker: Bool)] = [
            (firstIsX: true, useChoicePicker: false),
            (firstIsX: false, useChoicePicker: false),
            (firstIsX: true, useChoicePicker: true),
            (firstIsX: false, useChoicePicker: true),
        ]

        for testCase in cases {
            try verifyDualRemoteConflictLifecycle(
                firstIsX: testCase.firstIsX,
                useChoicePicker: testCase.useChoicePicker
            )
        }
    }

    /// 当有效托管账号仅存在于尚未迁移且允许回退的旧源时，
    /// 锁阻塞入队的关联在显式冲刷与同分桶顺带重放后均成功落盘，并与在线写入在重开引擎后解析和凭据作用域一致；
    /// 另一实例屏蔽旧源账号或分桶文件损坏时必须拒绝，绝不借回退绕过校验。
    @Test("未迁移旧源账号下离线关联冲刷、顺带重放与在线保存一致，屏蔽与损坏时严格拒绝")
    func legacyFallbackAccountAssociationFlushPiggybackOnlineAndGuards() throws {
        try verifyLegacyFallbackAccountSuccessPaths()
        try verifyLegacyFallbackAccountSuppressedAndCorruptedGuards()
    }

    /// 构造双远端冲突现场并按指定入口和先后顺序完成全生命周期断言。
    private func verifyDualRemoteConflictLifecycle(
        firstIsX: Bool,
        useChoicePicker: Bool
    ) throws {
        let fixture = try makeDualRemoteConflictFixture()
        defer { fixture.cleanup() }

        let firstRemote = firstIsX ? fixture.remoteX : fixture.remoteY
        let secondRemote = firstIsX ? fixture.remoteY : fixture.remoteX
        let firstBase = firstIsX ? fixture.baseX : fixture.baseY
        let secondBase = firstIsX ? fixture.baseY : fixture.baseX
        let firstPeer = firstIsX ? fixture.peerX : fixture.peerY
        let secondPeer = firstIsX ? fixture.peerY : fixture.peerX

        // 第一阶段：仅处理第一个冲突远端，在清理、刷新凭据与同步提示条三个节点后分别断言另一远端冲突完整保留。
        resolveOneRemoteConflictViaUI(
            fixture: fixture,
            step: ConflictResolutionStep(
                remoteURL: firstRemote,
                otherRemoteURL: secondRemote,
                expectedBase: firstBase,
                expectedPeerAfterClear: firstPeer,
                useChoicePicker: useChoicePicker,
                expectOtherConflictRemaining: true
            )
        )

        // 第二阶段：另一远端仍未处理期间，依次触发账号重载、回前台 / 关窗自动冲刷与退出检查后用户取消退出。
        fixture.engineA.accounts.reload()
        assertRemainingConflictIntact(remoteURL: secondRemote, fixture: fixture)

        fixture.engineA.flushPendingPersistenceIfNeeded()
        assertRemainingConflictIntact(remoteURL: secondRemote, fixture: fixture)

        var observedQuitPrompt: (PersistenceFlushOutcome, Bool)? = nil
        let shouldQuit = fixture.controllerA.shouldProceedWithTerminationForPendingPersistence { outcome, hasRemaining in
            observedQuitPrompt = (outcome, hasRemaining)
            return PendingPersistenceTerminationChoice.cancel
        }

        let quitPrompt = try #require(observedQuitPrompt)
        #expect(!shouldQuit)
        #expect(quitPrompt.0 == .conflicted)
        #expect(!quitPrompt.1)
        assertRemainingConflictIntact(remoteURL: secondRemote, fixture: fixture)

        // 第三阶段：明确处理剩下的最后一个冲突远端后，所有冲突标志与全局待写标志归零。
        resolveOneRemoteConflictViaUI(
            fixture: fixture,
            step: ConflictResolutionStep(
                remoteURL: secondRemote,
                otherRemoteURL: firstRemote,
                expectedBase: secondBase,
                expectedPeerAfterClear: secondPeer,
                useChoicePicker: useChoicePicker,
                expectOtherConflictRemaining: false
            )
        )

        #expect(!fixture.storeA.hasPendingAssociationConflict(forRemote: firstRemote))
        #expect(!fixture.storeA.hasPendingAssociationConflict(forRemote: secondRemote))
        #expect(!fixture.storeA.hasPendingConflict(forKey: PullRequestAssociations.key))
        #expect(!fixture.engineA.hasPendingPersistenceWrites)
    }

    /// 构造实例 A 离线修改 X、Y 与实例 B 并发改写 X、Y 落盘后的双远端冲突初始现场。
    private func makeDualRemoteConflictFixture() throws -> DualRemoteConflictFixture {
        let env = try makeEnvironment()
        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let sharedSecrets = InMemorySecretStore()
        let storeA = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let storeB = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let controllerA = SpookyApplicationController(
            persistence: storeA,
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        let engineB = SpookyEngine(persistence: storeB, secrets: sharedSecrets)

        // 通过带内存密钥库的实例 B 保存账号元数据，避免触碰宿主机钥匙串。
        let alice = try engineB.accounts.save(
            HostingUser(username: "alice", name: "Alice"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_multi_conflict_lifecycle_token"
        )
        controllerA.engine.accounts.reload()

        let fixture = DualRemoteConflictFixture(
            env: env,
            storeA: storeA,
            storeB: storeB,
            controllerA: controllerA,
            engineB: engineB,
            accountID: alice.id,
            baseX: PullRequestAssociation(account: alice.id, project: "team/base-x"),
            baseY: PullRequestAssociation(account: alice.id, project: "team/base-y"),
            peerX: PullRequestAssociation(account: alice.id, project: "team/peer-x"),
            peerY: PullRequestAssociation(account: alice.id, project: "team/peer-y")
        )

        let offlineX = PullRequestAssociation(account: alice.id, project: "team/offline-x")
        let offlineY = PullRequestAssociation(account: alice.id, project: "team/offline-y")

        try PullRequestAssociations.set(fixture.baseX, basedOn: nil, for: fixture.remoteX, in: storeA)
        try PullRequestAssociations.set(fixture.baseY, basedOn: nil, for: fixture.remoteY, in: storeA)

        try blockLockPath(lockPath)
        defer { try? FileManager.default.removeItem(at: lockPath) }

        #expect(
            try PullRequestAssociations.set(offlineX, basedOn: fixture.baseX, for: fixture.remoteX, in: storeA)
                == .queuedPending
        )
        #expect(
            try PullRequestAssociations.set(offlineY, basedOn: fixture.baseY, for: fixture.remoteY, in: storeA)
                == .queuedPending
        )
        try FileManager.default.removeItem(at: lockPath)

        try PullRequestAssociations.set(fixture.peerX, basedOn: fixture.baseX, for: fixture.remoteX, in: storeB)
        try PullRequestAssociations.set(fixture.peerY, basedOn: fixture.baseY, for: fixture.remoteY, in: storeB)

        #expect(storeA.flushPendingWritesOutcome() == .conflicted)
        controllerA.engine.refreshPendingPersistenceState()
        #expect(storeA.hasPendingAssociationConflict(forRemote: fixture.remoteX))
        #expect(storeA.hasPendingAssociationConflict(forRemote: fixture.remoteY))
        #expect(controllerA.engine.hasPendingPersistenceWrites)

        return fixture
    }

    /// 经指定界面入口触发单个远端的 `.replayConflict` 清理，并在每步回调节点核对另一远端冲突与全局待写状态。
    private func resolveOneRemoteConflictViaUI(
        fixture: DualRemoteConflictFixture,
        step: ConflictResolutionStep
    ) {
        let store = fixture.storeA
        let engine = fixture.engineA

        if step.useChoicePicker {
            var state = PullRequestAccountChoice.SelectionSaveState(
                selection: fixture.accountID,
                expectedBase: step.expectedBase
            )
            let submitted = PullRequestAccountChoice.performSaveSelection(
                state: &state,
                remoteURL: step.remoteURL,
                accounts: engine.accounts.items,
                persistence: store,
                handlers: PullRequestAccountChoice.SelectionSaveHandlers(
                    reloadAccounts: { },
                    refreshPendingState: {
                        engine.refreshPendingPersistenceState()
                        #expect(
                            store.hasPendingAssociationConflict(forRemote: step.otherRemoteURL)
                                == step.expectOtherConflictRemaining
                        )
                        #expect(engine.hasPendingPersistenceWrites == step.expectOtherConflictRemaining)
                    },
                    reloadCredentials: {
                        #expect(
                            store.hasPendingAssociationConflict(forRemote: step.otherRemoteURL)
                                == step.expectOtherConflictRemaining
                        )
                        engine.credentials.reloadScopes()
                        #expect(
                            store.hasPendingAssociationConflict(forRemote: step.otherRemoteURL)
                                == step.expectOtherConflictRemaining
                        )
                    },
                    reloadPullRequests: { }
                )
            )

            #expect(!submitted)
            #expect(state.expectedBase == step.expectedPeerAfterClear)
            return
        }

        let form = AssociateRemoteDialog.FormState(
            account: fixture.accountID,
            project: "team/retry-submit",
            expectedBase: step.expectedBase
        )
        let submitted = form.submit(
            remoteURL: step.remoteURL,
            accounts: engine.accounts.items,
            persistence: store,
            onSaved: { },
            onReplayConflictCleared: {
                #expect(
                    store.hasPendingAssociationConflict(forRemote: step.otherRemoteURL)
                        == step.expectOtherConflictRemaining
                )
                engine.credentials.reloadScopes()
                #expect(
                    store.hasPendingAssociationConflict(forRemote: step.otherRemoteURL)
                        == step.expectOtherConflictRemaining
                )
                engine.refreshPendingPersistenceState()
                #expect(engine.hasPendingPersistenceWrites == step.expectOtherConflictRemaining)
            },
            close: { }
        )

        #expect(!submitted)
        #expect(form.expectedBase == step.expectedPeerAfterClear)
    }

    /// 断言指定远端冲突、键级冲突标志与全局待写状态均保持为真。
    private func assertRemainingConflictIntact(
        remoteURL: String,
        fixture: DualRemoteConflictFixture
    ) {
        #expect(fixture.storeA.hasPendingAssociationConflict(forRemote: remoteURL))
        #expect(fixture.storeA.hasPendingConflict(forKey: PullRequestAssociations.key))
        #expect(fixture.engineA.hasPendingPersistenceWrites)
    }

    /// 验证未迁移旧源账号下显式冲刷、同分桶顺带重放、直接在线写入与重开引擎解析 / 凭据作用域完全一致。
    private func verifyLegacyFallbackAccountSuccessPaths() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let sharedSecrets = InMemorySecretStore()
        let legacy = InMemoryPersistence(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )

        let legacyAccounts = HostingAccounts(
            persistence: legacy,
            credentials: KeychainHostingCredentials(secrets: sharedSecrets)
        )
        let account = try legacyAccounts.save(
            HostingUser(username: "legacy-swift", name: "Legacy Swift"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_legacy_swift_assoc_token"
        )

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: false
        )

        let remoteX = "https://git.corp.example/team/swift-flush-x.git"
        let remotePiggyback = "https://git.corp.example/team/swift-piggyback.git"
        let remoteY = "https://git.corp.example/team/swift-online-y.git"
        let assocX = PullRequestAssociation(account: account.id, project: "team/swift-flush-x")
        let assocPiggyback = PullRequestAssociation(account: account.id, project: "team/swift-piggyback")
        let assocY = PullRequestAssociation(account: account.id, project: "team/swift-online-y")

        // 1. 阻塞锁入队 X 后解锁显式冲刷，再阻塞锁入队另一远端由同分桶普通写入顺带重放。
        try blockLockPath(lockPath)
        defer { try? FileManager.default.removeItem(at: lockPath) }

        #expect(try PullRequestAssociations.set(assocX, basedOn: nil, for: remoteX, in: store) == .queuedPending)
        try FileManager.default.removeItem(at: lockPath)
        #expect(store.flushPendingWritesOutcome() == .succeeded)

        try blockLockPath(lockPath)
        #expect(
            try PullRequestAssociations.set(assocPiggyback, basedOn: nil, for: remotePiggyback, in: store)
                == .queuedPending
        )
        try FileManager.default.removeItem(at: lockPath)
        store.set(Data("[]".utf8), forKey: "hostingPendingCredentialRemovals")
        #expect(!store.hasPendingWrites)

        // 2. 同一旧源账号直接在线保存 Y，重开全新 `SpookyEngine` 验证关联、目标解析与凭据作用域一致。
        #expect(try PullRequestAssociations.set(assocY, basedOn: nil, for: remoteY, in: store) == .persisted)

        let reopenedStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: false
        )
        let reopenedEngine = SpookyEngine(persistence: reopenedStore, secrets: sharedSecrets)
        defer { reopenedEngine.core.close() }

        let persisted = PullRequestAssociations.load(from: reopenedStore)
        let scopes = reopenedEngine.credentials.scopes()

        for (remote, expectedProject, expectedAssoc) in [
            (remoteX, "team/swift-flush-x", assocX),
            (remotePiggyback, "team/swift-piggyback", assocPiggyback),
            (remoteY, "team/swift-online-y", assocY),
        ] {
            #expect(persisted[remote] == expectedAssoc)
            #expect(
                PullRequestTarget.resolve(
                    remoteURL: remote,
                    accounts: reopenedEngine.accounts.items,
                    associations: persisted
                ) == .resolved(account: account, project: expectedProject)
            )
            #expect(scopes.contains(remote))
        }
    }

    /// 验证另一实例屏蔽旧源账号及磁盘 `hosting-accounts.json` 损坏时，冲刷与直接写入均拒绝且不绕过校验。
    private func verifyLegacyFallbackAccountSuppressedAndCorruptedGuards() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let sharedSecrets = InMemorySecretStore()
        let legacy = InMemoryPersistence(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )

        let legacyAccounts = HostingAccounts(
            persistence: legacy,
            credentials: KeychainHostingCredentials(secrets: sharedSecrets)
        )
        let account = try legacyAccounts.save(
            HostingUser(username: "legacy-guard", name: "Legacy Guard"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_legacy_guard_token"
        )

        let storeA = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: false
        )
        let storeB = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: false
        )

        let remoteX = "git@corp:team/guard-x.git"
        let remoteY = "git@corp:team/guard-y.git"
        let assocX = PullRequestAssociation(account: account.id, project: "team/guard-x")
        let assocY = PullRequestAssociation(account: account.id, project: "team/guard-y")

        // 1. 阻塞锁入队 X 后，另一实例删除并屏蔽旧源 `hostingAccounts`，冲刷与直接写入必须拒绝。
        try blockLockPath(lockPath)
        defer { try? FileManager.default.removeItem(at: lockPath) }

        #expect(try PullRequestAssociations.set(assocX, basedOn: nil, for: remoteX, in: storeA) == .queuedPending)
        try FileManager.default.removeItem(at: lockPath)

        storeB.removeObject(forKey: "hostingAccounts")
        #expect(storeA.flushPendingWritesOutcome() == .conflicted)
        #expect(storeA.hasPendingAssociationConflict(forRemote: remoteX))
        #expect(throws: PullRequestAssociationError.invalidAccount) {
            _ = try PullRequestAssociations.set(assocY, basedOn: nil, for: remoteY, in: storeA)
        }

        // 2. 分桶文件 `hosting-accounts.json` 损坏时，直接写入必须返回 `.corruptedData`，绝不回退旧源。
        let bucketPath = env.supportDir.appending(path: "hosting-accounts.json")
        try Data("{corrupted".utf8).write(to: bucketPath)

        let storeCorrupted = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: false
        )

        #expect(throws: PullRequestAssociationError.corruptedData) {
            _ = try PullRequestAssociations.set(assocY, basedOn: nil, for: remoteY, in: storeCorrupted)
        }
    }
}
