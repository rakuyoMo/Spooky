import Foundation
import SpookyDomain
import SpookyServices
import Testing
@testable import Spooky

// MARK: - Associations Lifecycle & Per-Remote Conflict

extension PersistenceErrorFeedbackTests {
    /// 远端 X 的过期关联表单提交命中冲突时，不得清空同分桶中另一远端 Y 的待写关联；
    /// 解锁并冲刷后，远端 X 与远端 Y 的关联都必须完整保留在磁盘上。
    @Test("过期远端关联表单冲突不得清掉另一远端的待写关联")
    func staleRemoteAssociationConflictPreservesOtherRemotePendingWrite() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let storeA = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let storeB = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let accounts = HostingAccounts(
            persistence: storeA,
            credentials: KeychainHostingCredentials(secrets: InMemorySecretStore())
        )

        // 先保存一个有效托管账号，并为远端 X 准备初始观察基准为 nil 的旧表单。
        let savedAccount = try accounts.save(
            HostingUser(username: "alice", name: "Alice"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_assoc_conflict_test_token"
        )

        let remoteX = "git@mirror:team/repo-x.git"
        let remoteY = "git@mirror:team/repo-y.git"
        let peerAssociationX = PullRequestAssociation(account: savedAccount.id, project: "team/peer-x")
        let localAssociationY = PullRequestAssociation(account: savedAccount.id, project: "team/local-y")

        let staleFormX = AssociateRemoteDialog.FormState()
        staleFormX.prepare(accounts: accounts.items, remoteURL: remoteX, currentAssociation: nil)
        staleFormX.project = "team/stale-x"
        #expect(staleFormX.expectedBase == nil)

        // 另一窗口先为远端 X 保存关联并落盘，随后当前实例读取到最新磁盘状态（旧表单仍冻结着打开时的 nil 基准）。
        try PullRequestAssociations.set(peerAssociationX, for: remoteX, in: storeB)
        #expect(PullRequestAssociations.load(from: storeA)[remoteX] == peerAssociationX)

        // 阻塞目录锁后，当前实例为另一远端 Y 保存关联，确认进入待写队列。
        try blockLockPath(lockPath)
        defer { try? FileManager.default.removeItem(at: lockPath) }

        let dispositionY = try PullRequestAssociations.set(localAssociationY, for: remoteY, in: storeA)
        #expect(dispositionY == .queuedPending)
        #expect(storeA.hasPendingWrites)

        // 提交远端 X 的旧表单：命中冲突返回 false，同时远端 Y 的待写关联绝不得被清空。
        var closed = 0
        var saved = 0
        let submitted = staleFormX.submit(
            remoteURL: remoteX,
            persistence: storeA,
            onSaved: { saved += 1 },
            close: { closed += 1 }
        )

        #expect(!submitted)
        #expect(closed == 0)
        #expect(saved == 0)
        #expect(
            storeA.hasPendingWrites,
            "stale form conflict for remote X must not discard pending association write for remote Y"
        )

        // 移除目录锁并冲刷待写队列，重开新持久化存储验证远端 X 与远端 Y 均完整保留。
        try FileManager.default.removeItem(at: lockPath)
        #expect(storeA.flushPendingWritesOutcome() == .succeeded)

        let reopened = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let persisted = PullRequestAssociations.load(from: reopened)
        #expect(persisted[remoteX] == peerAssociationX)
        #expect(
            persisted[remoteY] == localAssociationY,
            "remote Y pending association must survive remote X stale form conflict and persist after flush"
        )
    }

    /// 原先手动关联所指向的唯一托管账号被移除后，打开手动关联表单不得继续预选已移除账号，
    /// 也不得在输入合法项目路径后允许提交。
    @Test("手动关联表单不得预选或提交已被移除的托管账号")
    func associateRemoteFormDoesNotPreselectOrAllowSubmittingRemovedAccount() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let store = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let accounts = HostingAccounts(
            persistence: store,
            credentials: KeychainHostingCredentials(secrets: InMemorySecretStore())
        )

        // 先保存唯一账号并为别名远端写入手动关联。
        let onlyAccount = try accounts.save(
            HostingUser(username: "solo", name: "Solo"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_solo_account_token"
        )
        let remoteURL = "git@corp-alias:group/project.git"
        let currentAssociation = PullRequestAssociation(account: onlyAccount.id, project: "group/project")
        try PullRequestAssociations.set(currentAssociation, for: remoteURL, in: store)

        // 移除该唯一账号，使当前可用账号列表为空。
        try accounts.remove(onlyAccount)
        #expect(accounts.items.isEmpty)

        // 用空账号列表与旧关联预填表单：不得预选已移除账号，且输入合法路径后仍不可提交。
        let form = AssociateRemoteDialog.FormState()
        form.prepare(accounts: accounts.items, remoteURL: remoteURL, currentAssociation: currentAssociation)
        form.project = "group/project"

        #expect(
            form.account == nil,
            "prepare must not preselect an account ID that is no longer present in accounts"
        )
        #expect(
            !form.canSubmit(canWrite: true),
            "form must not allow submission when the previously associated account was removed"
        )
    }

    /// 远端 X 离线重放冲突下，`retryPendingPersistenceWrites` 仅清理冲突远端并保留无关远端 Y。
    @Test("远端关联重放冲突冲刷时保留无关远端并独立落盘")
    func associateRemoteReplayConflictPreservesUnrelatedRemoteOnFlush() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let sharedSecrets = InMemorySecretStore()
        let storeA = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let storeB = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let engineA = SpookyEngine(persistence: storeA, secrets: sharedSecrets)
        let engineB = SpookyEngine(persistence: storeB, secrets: sharedSecrets)
        defer {
            engineA.core.close()
            engineB.core.close()
        }

        let alice = try engineA.accounts.save(
            HostingUser(username: "alice", name: "Alice"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_alice_replay_token"
        )
        engineB.accounts.reload()

        let remoteX = "git@corp:team/repo-x.git"
        let remoteY = "git@corp:team/repo-y.git"
        let baseX = PullRequestAssociation(account: alice.id, project: "team/base-x")
        let offlineX = PullRequestAssociation(account: alice.id, project: "team/offline-x")
        let peerX = PullRequestAssociation(account: alice.id, project: "team/peer-x")
        let localY = PullRequestAssociation(account: alice.id, project: "team/local-y")

        try PullRequestAssociations.set(baseX, basedOn: nil, for: remoteX, in: storeA)

        try blockLockPath(lockPath)
        defer { try? FileManager.default.removeItem(at: lockPath) }

        #expect(try PullRequestAssociations.set(offlineX, basedOn: baseX, for: remoteX, in: storeA) == .queuedPending)
        #expect(try PullRequestAssociations.set(localY, basedOn: nil, for: remoteY, in: storeA) == .queuedPending)
        try FileManager.default.removeItem(at: lockPath)

        try PullRequestAssociations.set(peerX, basedOn: baseX, for: remoteX, in: storeB)
        #expect(engineA.retryPendingPersistenceWrites() == .conflicted)
        #expect(!storeA.hasPendingConflict(forKey: PullRequestAssociations.key))

        let reopened = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let persisted = PullRequestAssociations.load(from: reopened)
        #expect(persisted[remoteX] == peerX)
        #expect(persisted[remoteY] == localY)
    }

    /// 表单输入期间账号被移除时保留项目路径并禁用提交；解除失效关联正常成功；新建有效账号保存后正确解析与同步作用域。
    @Test("输入期删账号保留项目路径并阻断提交，解除失效关联与有效账号重开解析正常")
    func associateRemoteActiveAccountValidationAndStaleRemovalLifecycle() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let sharedSecrets = InMemorySecretStore()
        let store = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let engine = SpookyEngine(persistence: store, secrets: sharedSecrets)
        defer { engine.core.close() }

        let alice = try engine.accounts.save(
            HostingUser(username: "alice", name: "Alice"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_alice_validation_token"
        )
        let remoteX = "git@corp:team/repo-x.git"
        let currentAssoc = PullRequestAssociation(account: alice.id, project: "team/repo-x")
        try PullRequestAssociations.set(currentAssoc, basedOn: nil, for: remoteX, in: store)

        // 1. 表单打开并输入项目路径期间移除唯一账号：保留输入、禁用提交、`submit` 拦截。
        let form = AssociateRemoteDialog.FormState()
        form.prepare(accounts: engine.accounts.items, remoteURL: remoteX, currentAssociation: currentAssoc)
        form.project = "team/custom-draft"
        #expect(form.canSubmit(accounts: engine.accounts.items, canWrite: true))

        try engine.accounts.remove(alice)
        form.syncAccounts(engine.accounts.items)
        #expect(form.account == nil)
        #expect(form.project == "team/custom-draft")
        #expect(!form.canSubmit(accounts: engine.accounts.items, canWrite: true))
        #expect(
            form.errorMessage(accounts: engine.accounts.items, canWrite: true)
                == AppLocalization.text("pullRequests.associate.noAccounts")
        )

        var closed = 0
        var saved = 0
        let blocked = form.submit(
            remoteURL: remoteX,
            accounts: engine.accounts.items,
            persistence: store,
            onSaved: { saved += 1 },
            close: { closed += 1 }
        )
        #expect(!blocked && closed == 0 && saved == 0 && form.project == "team/custom-draft")

        // 2. 解除指向已删账号的存量关联必须允许成功。
        #expect(try PullRequestAssociations.set(nil, basedOn: currentAssoc, for: remoteX, in: store) == .persisted)
        #expect(PullRequestAssociations.load(from: store)[remoteX] == nil)

        // 3. 添加有效账号保存手动关联，重开验证 `PullRequestTarget.resolve` 与 `AccountGitCredentials.scopes()`。
        let bob = try engine.accounts.save(
            HostingUser(username: "bob", name: "Bob"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_bob_validation_token"
        )
        let httpsRemote = "https://git.corp.example/org/service.git"
        let validForm = AssociateRemoteDialog.FormState()
        validForm.prepare(accounts: engine.accounts.items, remoteURL: httpsRemote, currentAssociation: nil)
        validForm.project = "org/service"

        #expect(
            validForm.submit(
                remoteURL: httpsRemote,
                accounts: engine.accounts.items,
                persistence: store,
                onSaved: { saved += 1 },
                close: { closed += 1 }
            )
        )
        #expect(saved == 1 && closed == 1)

        let reopened = SpookyEngine(
            persistence: FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir),
            secrets: sharedSecrets
        )
        defer { reopened.core.close() }

        let target = PullRequestTarget.resolve(
            remoteURL: httpsRemote,
            accounts: reopened.accounts.items,
            associations: PullRequestAssociations.load(from: reopened.persistence)
        )
        #expect(target == .resolved(account: bob, project: "org/service"))
        #expect(reopened.credentials.scopes().contains(httpsRemote))
    }

    /// 两个 PR 关联 UI 入口在捕获 `.invalidAccount` 时必须立即刷新账号列表与凭据作用域。
    @Test("手动关联对话框与账号选择器在失效账号分支均重载账号与凭据")
    func associationUIEntryPointsReloadAccountsOnInvalidAccount() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let sharedSecrets = InMemorySecretStore()
        let storeA = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let storeB = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let engineA = SpookyEngine(persistence: storeA, secrets: sharedSecrets)
        let engineB = SpookyEngine(persistence: storeB, secrets: sharedSecrets)
        defer {
            engineA.core.close()
            engineB.core.close()
        }

        let alice = try engineA.accounts.save(
            HostingUser(username: "alice", name: "Alice"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_alice_ui_refresh_token"
        )
        engineB.accounts.reload()

        // 实例 B 并发删除 `alice`，实例 A 尚未刷新本地账号列表。
        let staleAccountsSnapshot = engineA.accounts.items
        try engineB.accounts.remove(alice)

        let dialogForm = AssociateRemoteDialog.FormState()
        dialogForm.prepare(accounts: staleAccountsSnapshot, remoteURL: "git@corp:team/a.git", currentAssociation: nil)
        dialogForm.account = alice.id
        dialogForm.project = "team/a"

        var invalidAccountCallbackCount = 0
        var credentialsReloadCount = 0
        let dialogInvalidResult = dialogForm.submit(
            remoteURL: "git@corp:team/a.git",
            accounts: staleAccountsSnapshot,
            persistence: storeA,
            onSaved: { },
            onInvalidAccount: {
                invalidAccountCallbackCount += 1
                engineA.accounts.reload()
                engineA.credentials.reloadScopes()
                credentialsReloadCount += 1
            },
            close: { }
        )

        #expect(!dialogInvalidResult)
        #expect(dialogForm.account == nil)
        #expect(invalidAccountCallbackCount == 1)
        #expect(credentialsReloadCount == 1)
        #expect(
            !engineA.accounts.items.contains { $0.id == alice.id },
            "invalidAccount branch must reload accounts so deleted account disappears immediately"
        )

        // `PullRequestAccountChoice.performSaveSelection` 命中 `.invalidAccount` 同样重载账号与凭据。
        var pickerState = PullRequestAccountChoice.SelectionSaveState(
            selection: alice.id,
            expectedBase: nil,
            saveError: nil
        )
        var pickerReloadedAccounts = 0

        let pickerInvalidResult = PullRequestAccountChoice.performSaveSelection(
            state: &pickerState,
            remoteURL: "git@corp:team/b.git",
            accounts: staleAccountsSnapshot,
            persistence: storeA,
            handlers: PullRequestAccountChoice.SelectionSaveHandlers(
                reloadAccounts: {
                    pickerReloadedAccounts += 1
                    engineA.accounts.reload()
                    engineA.credentials.reloadScopes()
                },
                refreshPendingState: { },
                reloadCredentials: { },
                reloadPullRequests: { }
            )
        )

        #expect(!pickerInvalidResult)
        #expect(pickerState.selection == nil)
        #expect(pickerReloadedAccounts == 1)
        #expect(pickerState.saveError != nil)
    }

    /// 两个 PR 关联 UI 入口在捕获 `.replayConflict` 并清理当前远端冲突后，必须刷新待写状态与凭据作用域。
    @Test("手动关联对话框与账号选择器在重放冲突分支均刷新待写持久化状态与凭据")
    func associationUIEntryPointsRefreshPendingStateOnReplayConflict() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let sharedSecrets = InMemorySecretStore()
        let storeA = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let storeB = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let engineA = SpookyEngine(persistence: storeA, secrets: sharedSecrets)
        let engineB = SpookyEngine(persistence: storeB, secrets: sharedSecrets)
        defer {
            engineA.core.close()
            engineB.core.close()
        }

        let bob = try engineA.accounts.save(
            HostingUser(username: "bob", name: "Bob"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_bob_ui_refresh_token"
        )
        engineB.accounts.reload()

        let baseX = PullRequestAssociation(account: bob.id, project: "team/base")
        let offlineX = PullRequestAssociation(account: bob.id, project: "team/offline")
        let peerX = PullRequestAssociation(account: bob.id, project: "team/peer")

        let makeReplayConflict: (String) throws -> Void = { remote in
            try PullRequestAssociations.set(baseX, basedOn: nil, for: remote, in: storeA)
            try blockLockPath(lockPath)
            #expect(try PullRequestAssociations.set(offlineX, basedOn: baseX, for: remote, in: storeA) == .queuedPending)
            try FileManager.default.removeItem(at: lockPath)
            try PullRequestAssociations.set(peerX, basedOn: baseX, for: remote, in: storeB)
            #expect(storeA.flushPendingWritesOutcome() == .conflicted)
            engineA.refreshPendingPersistenceState()
            #expect(engineA.hasPendingPersistenceWrites)
        }

        defer { try? FileManager.default.removeItem(at: lockPath) }

        // 1. `AssociateRemoteDialog.FormState.submit` 在 `remoteX1` 命中 `.replayConflict` 后触发刷新回调并归零待写状态。
        let remoteX1 = "git@corp:team/conflict-x1.git"
        try makeReplayConflict(remoteX1)

        let conflictForm = AssociateRemoteDialog.FormState(account: bob.id, project: "team/retry-x1", expectedBase: baseX)
        var dialogReplayCleared = 0
        let dialogConflictResult = conflictForm.submit(
            remoteURL: remoteX1,
            accounts: engineA.accounts.items,
            persistence: storeA,
            onSaved: { },
            onReplayConflictCleared: {
                dialogReplayCleared += 1
                engineA.credentials.reloadScopes()
                engineA.refreshPendingPersistenceState()
            },
            close: { }
        )

        #expect(!dialogConflictResult && dialogReplayCleared == 1)
        #expect(conflictForm.expectedBase == peerX && !engineA.hasPendingPersistenceWrites)

        // 2. `PullRequestAccountChoice.performSaveSelection` 在 `remoteX2` 命中 `.replayConflict` 后，
        //    清理冲突远端并刷新凭据与 `pendingPersistenceState` 使待写标志立即归零。
        let remoteX2 = "git@corp:team/conflict-x2.git"
        try makeReplayConflict(remoteX2)

        var choiceState = PullRequestAccountChoice.SelectionSaveState(selection: bob.id, expectedBase: baseX)
        var choiceRefreshedPending = 0
        var choiceReloadedCredentials = 0

        let choiceConflictResult = PullRequestAccountChoice.performSaveSelection(
            state: &choiceState,
            remoteURL: remoteX2,
            accounts: engineA.accounts.items,
            persistence: storeA,
            handlers: PullRequestAccountChoice.SelectionSaveHandlers(
                reloadAccounts: { },
                refreshPendingState: {
                    choiceRefreshedPending += 1
                    engineA.refreshPendingPersistenceState()
                },
                reloadCredentials: {
                    choiceReloadedCredentials += 1
                    engineA.credentials.reloadScopes()
                },
                reloadPullRequests: { }
            )
        )

        #expect(!choiceConflictResult)
        #expect(choiceRefreshedPending == 1)
        #expect(choiceReloadedCredentials == 1)
        #expect(choiceState.expectedBase == peerX)
        #expect(!engineA.hasPendingPersistenceWrites)
    }

    /// 当远端 X 与远端 Y 同时处于离线重放冲突时，仅通过对话框处理远端 X 的 `.replayConflict` 并执行凭据重载与待写刷新回调，
    /// 绝不得误清远端 Y 的冲突标志或将全局 `hasPendingPersistenceWrites` 提前清零。
    @Test("仅消解远端 X 的重放冲突并刷新凭据时，必须保留远端 Y 的冲突标志与全局待写状态")
    func resolvingOneRemoteReplayConflictPreservesOtherRemoteConflictAndPendingState() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let sharedSecrets = InMemorySecretStore()
        let storeA = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let storeB = FilePersistenceStore(applicationSupportDirectory: env.supportDir, cachesDirectory: env.cachesDir)
        let engineA = SpookyEngine(persistence: storeA, secrets: sharedSecrets)
        let engineB = SpookyEngine(persistence: storeB, secrets: sharedSecrets)
        defer {
            engineA.core.close()
            engineB.core.close()
        }

        let alice = try engineA.accounts.save(
            HostingUser(username: "alice", name: "Alice"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_dual_remote_conflict_token"
        )
        engineB.accounts.reload()

        let remoteX = "git@corp:team/dual-x.git"
        let remoteY = "git@corp:team/dual-y.git"
        let baseX = PullRequestAssociation(account: alice.id, project: "team/base-x")
        let baseY = PullRequestAssociation(account: alice.id, project: "team/base-y")
        let offlineX = PullRequestAssociation(account: alice.id, project: "team/offline-x")
        let offlineY = PullRequestAssociation(account: alice.id, project: "team/offline-y")
        let peerX = PullRequestAssociation(account: alice.id, project: "team/peer-x")
        let peerY = PullRequestAssociation(account: alice.id, project: "team/peer-y")

        try PullRequestAssociations.set(baseX, basedOn: nil, for: remoteX, in: storeA)
        try PullRequestAssociations.set(baseY, basedOn: nil, for: remoteY, in: storeA)

        // 阻塞锁后，实例 A 离线修改远端 X、Y 的关联，均进入 `QueuedPending`。
        try blockLockPath(lockPath)
        defer { try? FileManager.default.removeItem(at: lockPath) }

        #expect(try PullRequestAssociations.set(offlineX, basedOn: baseX, for: remoteX, in: storeA) == .queuedPending)
        #expect(try PullRequestAssociations.set(offlineY, basedOn: baseY, for: remoteY, in: storeA) == .queuedPending)
        try FileManager.default.removeItem(at: lockPath)

        // 实例 B 同时改写远端 X、Y 并落盘，实例 A 冲刷触发双远端冲突。
        try PullRequestAssociations.set(peerX, basedOn: baseX, for: remoteX, in: storeB)
        try PullRequestAssociations.set(peerY, basedOn: baseY, for: remoteY, in: storeB)

        #expect(storeA.flushPendingWritesOutcome() == .conflicted)
        engineA.refreshPendingPersistenceState()

        #expect(storeA.hasPendingAssociationConflict(forRemote: remoteX))
        #expect(storeA.hasPendingAssociationConflict(forRemote: remoteY))
        #expect(storeA.hasPendingConflict(forKey: PullRequestAssociations.key))
        #expect(engineA.hasPendingPersistenceWrites)

        // 仅提交远端 X 触发 `.replayConflict`，并按界面回调执行 `credentials.reloadScopes()` 与 `refreshPendingPersistenceState()`。
        let formX = AssociateRemoteDialog.FormState(
            account: alice.id,
            project: "team/retry-x",
            expectedBase: baseX
        )

        var clearedCount = 0
        let submitted = formX.submit(
            remoteURL: remoteX,
            accounts: engineA.accounts.items,
            persistence: storeA,
            onSaved: { },
            onReplayConflictCleared: {
                clearedCount += 1
                engineA.credentials.reloadScopes()
                engineA.refreshPendingPersistenceState()
            },
            close: { }
        )

        #expect(!submitted)
        #expect(clearedCount == 1)
        #expect(!storeA.hasPendingAssociationConflict(forRemote: remoteX))

        #expect(
            storeA.hasPendingAssociationConflict(forRemote: remoteY),
            "clearing conflict for remote X and reloading credentials must not wipe conflict for remote Y"
        )
        #expect(
            storeA.hasPendingConflict(forKey: PullRequestAssociations.key),
            "key-level conflict flag for hostingAssociations must remain true while remote Y is still conflicted"
        )
        #expect(
            engineA.hasPendingPersistenceWrites,
            "engineA.hasPendingPersistenceWrites must remain true while remote Y conflict is unresolved"
        )
    }
}
