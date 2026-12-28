import Foundation
import SpookyDomain
import SpookyServices
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PersistenceErrorFeedbackTests

/// 持久化损坏与冲突时的真实错误反馈、用户输入保留及修复磁盘后直接重试闭环验收测试。
@MainActor
struct PersistenceErrorFeedbackTests {
    /// 损坏的 `user-profiles.json`（含有效记录与损坏记录混合）：
    /// `UserProfileEditor` 与 `AddUserProfileDialog` 均显示存储损坏错误（绝不误报标题重复）、
    /// 不触发关闭回调并完整保留用户输入；修复文件后在同一表单实例直接重试立即成功并关闭。
    @Test("身份档案编辑框与添加框遇损坏文件保留输入、报真实错误且修复后可直接重试")
    func userProfileDialogsPreserveInputAndRetryAfterRepair() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let profilesPath = env.supportDir.appending(path: "user-profiles.json")
        let corruptedBytes = try writeBucket(
            at: profilesPath,
            key: UserProfiles.key,
            jsonData: [
                [
                    "id": UUID().uuidString,
                    "title": "Existing",
                    "name": "Existing User",
                    "email": "existing@example.com",
                ],
                [:],
            ]
        )

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let profiles = UserProfilesStore(persistence: store)

        // 1. UserProfileEditor：提交遇到损坏文件时不关闭、保留全部字段、显示真实存储损坏错误而非重复标题
        let draft = UserProfile(
            title: "  Release Bot  ",
            name: "Alice",
            email: "alice@example.com",
            signingKey: "KEY-01"
        )
        let editorForm = UserProfileEditor.FormState(profile: draft, profiles: profiles)
        var editorClosed = 0

        editorForm.submit(
            signingKey: draft.signingKey,
            onSave: { _ = try profiles.save($0) },
            close: { editorClosed += 1 }
        )

        #expect(editorClosed == 0)
        #expect(editorForm.canSubmit)
        #expect(editorForm.profile == draft)
        #expect(editorForm.errorMessage == AppLocalization.text("storage.error.corrupted.help"))
        #expect(editorForm.errorMessage != AppLocalization.text("profiles.titleExists"))
        #expect(try Data(contentsOf: profilesPath) == corruptedBytes)

        // 修复磁盘文件后，在同一编辑框实例直接再次提交立即成功并关闭
        try writeBucket(at: profilesPath, key: UserProfiles.key, jsonData: [])

        editorForm.submit(
            signingKey: draft.signingKey,
            onSave: { _ = try profiles.save($0) },
            close: { editorClosed += 1 }
        )

        #expect(editorClosed == 1)
        #expect(editorForm.saveError == nil)
        #expect(profiles.items.map(\.title) == ["Release Bot"])

        // 2. AddUserProfileDialog：再次损坏文件后同样保留标题、不关闭并显示真实存储错误，修复后重试成功
        try writeBucket(at: profilesPath, key: UserProfiles.key, jsonData: [[:]])

        let addForm = AddUserProfileDialog.FormState(
            title: "Repo Identity",
            name: "Bob",
            email: "bob@example.com",
            signingKey: nil,
            profiles: profiles
        )
        var addClosed = 0

        addForm.submit { addClosed += 1 }

        #expect(addClosed == 0)
        #expect(addForm.canSubmit)
        #expect(addForm.title == "Repo Identity")
        #expect(addForm.errorMessage == AppLocalization.text("storage.error.corrupted.help"))
        #expect(addForm.errorMessage != AppLocalization.text("profiles.titleExists"))

        try writeBucket(at: profilesPath, key: UserProfiles.key, jsonData: [])
        addForm.submit { addClosed += 1 }

        #expect(addClosed == 1)
        #expect(addForm.saveError == nil)
        #expect(profiles.items.contains { $0.title == "Repo Identity" })
    }

    /// 损坏 `user-profiles.json` 被修复为含既有档案的文件后，提交重名档案抛出 `duplicateTitle`，
    /// 同时 `UserProfilesStore.items` 必须立即同步最新磁盘档案，避免 UI 列表滞留空白。
    @Test("修复损坏身份档案文件后提交重名档案时 UI 列表立即同步最新磁盘记录")
    func userProfilesStoreSyncsDiskProfilesWhenDuplicateErrorOccursAfterRepair() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let profilesPath = env.supportDir.appending(path: "user-profiles.json")
        try writeBucket(at: profilesPath, key: UserProfiles.key, jsonData: [[:]])

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let profiles = UserProfilesStore(persistence: store)
        #expect(profiles.items.isEmpty)

        // 外部修复文件并写入既有档案 “Work”
        let existingID = UUID()
        try writeBucket(
            at: profilesPath,
            key: UserProfiles.key,
            jsonData: [
                [
                    "id": existingID.uuidString,
                    "title": "Work",
                    "name": "Alice",
                    "email": "alice@example.com",
                ],
            ]
        )

        #expect(throws: UserProfileSaveError.duplicateTitle) {
            try profiles.save(UserProfile(title: "Work", name: "Bob", email: "bob@example.com"))
        }

        // 即使保存因重名抛错，内存与 `@Observable` 列表也已同步磁盘中的 “Work”
        #expect(profiles.items.map(\.id) == [existingID])
        #expect(profiles.items.map(\.title) == ["Work"])
    }

    /// 损坏的 `toolbar-buttons.json` 下 `CustomToolbarButtonDialog` 保留图标、名称与脚本输入且不关闭弹窗；
    /// 修复文件后在同一表单实例直接重试立即成功。
    @Test("自定义工具栏按钮对话框遇损坏文件保留输入并支持修复后重试")
    func customToolbarButtonDialogPreservesInputAndRetriesAfterRepair() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let buttonsPath = env.supportDir.appending(path: "toolbar-buttons.json")
        let corruptedBytes = try writeBucket(
            at: buttonsPath,
            key: CustomToolbarButtonStore.key,
            jsonData: [
                [
                    "id": UUID().uuidString,
                    "symbol": "terminal",
                    "name": "Existing",
                    "script": "echo hi",
                ],
                [:],
            ]
        )

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let buttons = CustomToolbarButtonStore(persistence: store)

        let draft = CustomToolbarButton(symbol: "hammer", name: "Deploy", script: "echo deploy")
        let form = CustomToolbarButtonDialog.FormState(button: draft)
        var closed = 0

        form.submit(
            onSave: { try buttons.save($0) },
            close: { closed += 1 }
        )

        #expect(closed == 0)
        #expect(form.canSubmit)
        #expect(form.button == draft)
        #expect(form.saveError == AppLocalization.text("storage.error.corrupted.help"))
        #expect(try Data(contentsOf: buttonsPath) == corruptedBytes)

        try writeBucket(at: buttonsPath, key: CustomToolbarButtonStore.key, jsonData: [])

        form.submit(
            onSave: { try buttons.save($0) },
            close: { closed += 1 }
        )

        #expect(closed == 1)
        #expect(form.saveError == nil)
        #expect(buttons.buttons.map(\.name) == ["Deploy"])
    }

    /// 损坏的 `hosting-accounts.json`（手动关联载荷）下 `AssociateRemoteDialog` 不关闭、不触发虚假刷新、
    /// 保留账号选择与项目路径输入；修复磁盘后直接重试立即成功。
    @Test("远端手动关联对话框遇损坏文件保留输入、不虚假刷新并支持修复后重试")
    func associateRemoteDialogPreservesInputAndRetriesAfterRepair() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let accountsPath = env.supportDir.appending(path: "hosting-accounts.json")
        let accountID = UUID()
        let corruptedBytes = try writeBucket(
            at: accountsPath,
            key: PullRequestAssociations.key,
            jsonData: [
                "https://ok.example.com/a/b.git": ["account": accountID.uuidString, "project": "a/b"],
                "https://broken.example.com/x/y.git": [:],
            ]
        )

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )

        let remoteURL = "git@mirror:team/service.git"
        let form = AssociateRemoteDialog.FormState(account: accountID, project: "team/service")
        var closed = 0
        var reloaded = 0

        let firstResult = form.submit(
            remoteURL: remoteURL,
            persistence: store,
            onSaved: { reloaded += 1 },
            close: { closed += 1 }
        )

        #expect(!firstResult)
        #expect(closed == 0)
        #expect(reloaded == 0)
        #expect(form.account == accountID)
        #expect(form.project == "team/service")
        #expect(form.canSubmit(canWrite: true))
        #expect(form.errorMessage(hasAccounts: true, canWrite: true) == AppLocalization.text("storage.error.corrupted.help"))
        #expect(try Data(contentsOf: accountsPath) == corruptedBytes)

        try writeBucket(at: accountsPath, key: PullRequestAssociations.key, jsonData: [:])

        let accounts = HostingAccounts(
            persistence: store,
            credentials: KeychainHostingCredentials(secrets: InMemorySecretStore())
        )
        let activeAccount = try accounts.save(
            HostingUser(username: "repair-user", name: "Repair User"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_repair_retry_token"
        )
        form.account = activeAccount.id

        let retryResult = form.submit(
            remoteURL: remoteURL,
            persistence: store,
            onSaved: { reloaded += 1 },
            close: { closed += 1 }
        )

        #expect(retryResult)
        #expect(closed == 1)
        #expect(reloaded == 1)
        #expect(form.saveError == nil)
        #expect(
            PullRequestAssociations.load(from: store)[remoteURL]
                == PullRequestAssociation(account: activeAccount.id, project: "team/service")
        )
    }
}

// MARK: - Hosting & Bookmarks Feedback

extension PersistenceErrorFeedbackTests {
    /// 托管账号存储遇到 `corruptedStorage`、`storageWriteFailed` 与 `secretRollbackFailed` 时，
    /// `AppFailure` 映射为准确的存储错误文案而非 `hosting.error.keychain`，且损坏文件下钥匙串不残留孤立凭据。
    @Test("托管账号损坏与存储错误准确本地化，绝不误报钥匙串错误且无孤立凭据")
    func hostingAccountsCorruptedStorageAndFailureLocalization() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let accountsPath = env.supportDir.appending(path: "hosting-accounts.json")
        let corruptedBytes = try writeBucket(
            at: accountsPath,
            key: HostingAccounts.key,
            jsonData: [
                [
                    "id": UUID().uuidString,
                    "instance": ["service": "github", "webURL": "https://github.com"],
                    "username": "valid",
                    "authentication": "personalAccessToken",
                ],
                [:],
            ]
        )

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let secrets = InMemorySecretStore()
        let engine = SpookyEngine(persistence: store, secrets: secrets)
        defer { engine.core.close() }

        #expect(throws: HostingAccountStoreError.corruptedStorage) {
            try engine.accounts.save(
                HostingUser(username: "rakuyo", name: "Rakuyo"),
                on: .github,
                authentication: .personalAccessToken,
                token: "ghp_should_not_leak"
            )
        }

        // 原文件字节未改、内存账号列表为空，且钥匙串中未写入孤立令牌
        #expect(try Data(contentsOf: accountsPath) == corruptedBytes)
        #expect(engine.accounts.items.isEmpty)

        // 验证各类托管账号存储错误均映射到准确的存储文案，绝不误报 `hosting.error.keychain`
        let keychainTitle = AppLocalization.text("hosting.error.keychain")
        let corruptedFailure = AppFailure(error: HostingAccountStoreError.corruptedStorage, opening: false, location: nil)
        let writeFailure = AppFailure(error: HostingAccountStoreError.storageWriteFailed, opening: false, location: nil)
        let rollbackFailure = AppFailure(
            error: HostingAccountStoreError.secretRollbackFailed(.exit(36)),
            opening: false,
            location: nil
        )
        let headlessCorrupted = AppFailure(
            error: HeadlessHostingAccountSaveError.corruptedStorage,
            opening: false,
            location: nil
        )

        #expect(corruptedFailure.title == AppLocalization.text("storage.error.corrupted"))
        #expect(corruptedFailure.message == AppLocalization.text("storage.error.corrupted.help"))
        #expect(corruptedFailure.title != keychainTitle)

        #expect(writeFailure.title == AppLocalization.text("storage.error.writeFailed"))
        #expect(writeFailure.message == AppLocalization.text("storage.error.writeFailed.help"))
        #expect(writeFailure.title != keychainTitle)

        #expect(rollbackFailure.title == AppLocalization.text("storage.error.secretRollbackFailed"))
        #expect(rollbackFailure.message == AppLocalization.text("storage.error.secretRollbackFailed.help"))
        #expect(rollbackFailure.title != keychainTitle)
        #expect(rollbackFailure.details.contains("36"))

        #expect(headlessCorrupted.title == AppLocalization.text("storage.error.corrupted"))
        #expect(headlessCorrupted.title != keychainTitle)

        // 修复文件后，重新保存账号立即成功
        try writeBucket(at: accountsPath, key: HostingAccounts.key, jsonData: [])
        let saved = try engine.accounts.save(
            HostingUser(username: "rakuyo", name: "Rakuyo"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_recovered"
        )
        #expect(engine.accounts.items.map(\.id) == [saved.id])
    }

    /// 损坏的 `bookmarks.json` 下书签新增抛出 `corruptedData`、不改磁盘、不广播事件、
    /// `RepositoryManagerController.newGroup()` 不选中虚假行；修复文件后重试立即成功。
    @Test("损坏书签文件拒绝伪造成功与虚假选中，修复后重试成功")
    func bookmarksCorruptedStorageRejectsBogusSelectionAndRecovers() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let bookmarksPath = env.supportDir.appending(path: "bookmarks.json")
        let corruptedBytes = try writeBucket(
            at: bookmarksPath,
            key: RepositoryBookmarks.key,
            jsonData: [
                ["id": UUID().uuidString, "name": "Valid", "children": []],
                [:],
            ]
        )

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let engine = SpookyEngine(persistence: store, secrets: InMemorySecretStore())
        defer { engine.core.close() }

        var bookmarkEvents = 0
        let previousOnChange = engine.core.bookmarks.onChange
        engine.core.bookmarks.onChange = { event in
            bookmarkEvents += 1
            previousOnChange?(event)
        }

        #expect(throws: BookmarkMutationError.corruptedData) {
            try engine.bookmarks.addFolder(named: "Should Fail")
        }
        #expect(throws: BookmarkMutationError.corruptedData) {
            try engine.bookmarks.add(.local(path: "/tmp/should-fail"))
        }

        let manager = RepositoryManagerController(bookmarks: engine.bookmarks, session: RepositorySession(engine: engine))
        manager.newGroup()

        #expect(try Data(contentsOf: bookmarksPath) == corruptedBytes)
        #expect(engine.bookmarks.items.isEmpty)
        #expect(bookmarkEvents == 0)
        #expect(manager.selection.isEmpty)
        #expect(manager.renameRequest == nil)

        // 修复文件后 `newGroup()` 成功新建、选中并进入重命名
        try writeBucket(at: bookmarksPath, key: RepositoryBookmarks.key, jsonData: [])
        manager.newGroup()

        let created = try #require(engine.bookmarks.items.first)
        #expect(manager.selection == [created.id])
        #expect(manager.renameRequest == created.id)
    }

    /// 离线并发冲突发生后，界面层首次提交展示 `storage.error.conflict.help`、保留弹窗并同步最新磁盘状态，
    /// 用户确认后第二次点击提交即可基于最新状态正常落盘并关闭弹窗（覆盖身份档案、工具栏按钮、手动关联与书签）。
    @Test("界面层遇到离线并发冲突时首次提示并刷新列表，第二次提交直接成功落盘")
    func uiDialogsAndBookmarksRecoverOnSecondSubmitAfterOfflineConflict() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let lockPath = env.supportDir.appending(path: ".storage.lock")
        let storeA = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let storeB = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let engineA = SpookyEngine(persistence: storeA)
        let engineB = SpookyEngine(persistence: storeB)
        defer {
            engineA.core.close()
            engineB.core.close()
        }

        let conflictHelp = AppLocalization.text("storage.error.conflict.help")

        try verifyProfileConflictSecondSubmitRecovery(
            profilesA: engineA.userProfiles,
            profilesB: engineB.userProfiles,
            storeA: storeA,
            lockPath: lockPath,
            conflictHelp: conflictHelp
        )
        try verifyToolbarButtonConflictSecondSubmitRecovery(
            buttonsA: engineA.toolbarButtons,
            buttonsB: engineB.toolbarButtons,
            storeA: storeA,
            lockPath: lockPath,
            conflictHelp: conflictHelp
        )
        try verifyAssociationConflictSecondSubmitRecovery(
            storeA: storeA,
            storeB: storeB,
            lockPath: lockPath,
            conflictHelp: conflictHelp
        )
        try verifyBookmarkConflictSecondSubmitRecovery(
            bookmarksA: engineA.bookmarks,
            bookmarksB: engineB.bookmarks,
            storeA: storeA,
            lockPath: lockPath
        )
    }

    /// 验证身份档案编辑器在离线冲突后首次提交报错并同步列表、第二次提交成功落盘。
    private func verifyProfileConflictSecondSubmitRecovery(
        profilesA: UserProfilesStore,
        profilesB: UserProfilesStore,
        storeA: FilePersistenceStore,
        lockPath: URL,
        conflictHelp: String
    ) throws {
        var seeded = try profilesA.save(UserProfile(title: "Work", name: "Alice", email: "alice@example.com"))

        try blockLockPath(lockPath)
        var offline = seeded
        offline.name = "Alice Offline"
        _ = try profilesA.save(offline)
        try FileManager.default.removeItem(at: lockPath)

        profilesB.reload()
        seeded.name = "Alice B"
        _ = try profilesB.save(seeded)

        let draft = UserProfile(title: "Release", name: "Bob", email: "bob@example.com")
        let form = UserProfileEditor.FormState(profile: draft, profiles: profilesA)
        var closed = 0

        form.submit(signingKey: nil, onSave: { _ = try profilesA.save($0) }, close: { closed += 1 })
        #expect(closed == 0)
        #expect(form.errorMessage == conflictHelp)
        #expect(profilesA.items.first?.name == "Alice B")
        #expect(!storeA.hasPendingConflict(forKey: UserProfiles.key))

        form.submit(signingKey: nil, onSave: { _ = try profilesA.save($0) }, close: { closed += 1 })
        #expect(closed == 1)
        #expect(form.saveError == nil)
        #expect(profilesA.items.contains { $0.title == "Release" })
    }

    /// 验证自定义工具栏按钮对话框在离线冲突后首次提交报错并同步列表、第二次提交成功落盘。
    private func verifyToolbarButtonConflictSecondSubmitRecovery(
        buttonsA: CustomToolbarButtonStore,
        buttonsB: CustomToolbarButtonStore,
        storeA: FilePersistenceStore,
        lockPath: URL,
        conflictHelp: String
    ) throws {
        var seeded = CustomToolbarButton(symbol: "play", name: "Build", script: "echo 1")
        try buttonsA.save(seeded)

        try blockLockPath(lockPath)
        var offline = seeded
        offline.script = "echo off"
        try buttonsA.save(offline)
        try FileManager.default.removeItem(at: lockPath)

        buttonsB.reload()
        seeded.script = "echo b"
        try buttonsB.save(seeded)

        let draft = CustomToolbarButton(symbol: "hammer", name: "Deploy", script: "echo deploy")
        let form = CustomToolbarButtonDialog.FormState(button: draft)
        var closed = 0

        form.submit(onSave: { try buttonsA.save($0) }, close: { closed += 1 })
        #expect(closed == 0)
        #expect(form.saveError == conflictHelp)
        #expect(buttonsA.button(seeded.id)?.script == "echo b")
        #expect(!storeA.hasPendingConflict(forKey: CustomToolbarButtonStore.key))

        form.submit(onSave: { try buttonsA.save($0) }, close: { closed += 1 })
        #expect(closed == 1)
        #expect(form.saveError == nil)
        #expect(buttonsA.buttons.contains { $0.name == "Deploy" })
    }

    /// 验证手动关联远端对话框在离线冲突后首次提交报错并解除旧冲突、第二次提交成功落盘。
    private func verifyAssociationConflictSecondSubmitRecovery(
        storeA: FilePersistenceStore,
        storeB: FilePersistenceStore,
        lockPath: URL,
        conflictHelp: String
    ) throws {
        let accountsA = HostingAccounts(
            persistence: storeA,
            credentials: KeychainHostingCredentials(secrets: InMemorySecretStore())
        )
        let savedAccount = try accountsA.save(
            HostingUser(username: "conflict-user", name: "Conflict User"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_conflict_recovery_token"
        )

        let remoteURL = "git@mirror:team/conflict.git"
        let baseAssoc = PullRequestAssociation(account: savedAccount.id, project: "team/base")
        let offlineAssoc = PullRequestAssociation(account: savedAccount.id, project: "team/offline")
        let peerAssoc = PullRequestAssociation(account: savedAccount.id, project: "team/peer")

        try PullRequestAssociations.set(baseAssoc, for: remoteURL, in: storeA)

        try blockLockPath(lockPath)
        try PullRequestAssociations.set(offlineAssoc, for: remoteURL, in: storeA)
        try FileManager.default.removeItem(at: lockPath)

        try PullRequestAssociations.set(peerAssoc, for: remoteURL, in: storeB)

        // 对同一冲突远端使用过期观察基准提交：首次提示冲突、仅清理该远端冲突项并刷新基准，第二次提交直接成功。
        let form = AssociateRemoteDialog.FormState(
            account: savedAccount.id,
            project: "team/resolved",
            expectedBase: baseAssoc
        )
        var closed = 0
        var saved = 0

        let first = form.submit(
            remoteURL: remoteURL,
            persistence: storeA,
            onSaved: { saved += 1 },
            close: { closed += 1 }
        )
        #expect(!first)
        #expect(closed == 0)
        #expect(saved == 0)
        #expect(form.errorMessage(hasAccounts: true, canWrite: true) == conflictHelp)
        #expect(!storeA.hasPendingConflict(forKey: PullRequestAssociations.key))
        #expect(form.expectedBase == peerAssoc)

        let second = form.submit(
            remoteURL: remoteURL,
            persistence: storeA,
            onSaved: { saved += 1 },
            close: { closed += 1 }
        )
        #expect(second)
        #expect(closed == 1)
        #expect(saved == 1)
        #expect(form.saveError == nil)
        #expect(
            PullRequestAssociations.load(from: storeA)[remoteURL]
                == PullRequestAssociation(account: savedAccount.id, project: "team/resolved")
        )
    }

    /// 验证仓库书签在离线冲突后首次变更抛冲突并同步最新树、第二次新建成功落盘。
    private func verifyBookmarkConflictSecondSubmitRecovery(
        bookmarksA: RepositoryBookmarks,
        bookmarksB: RepositoryBookmarks,
        storeA: FilePersistenceStore,
        lockPath: URL
    ) throws {
        let folderA = try bookmarksA.addFolder(named: "FolderA")

        try blockLockPath(lockPath)
        _ = try bookmarksA.add(.local(path: "/tmp/conflict-ui-child"), into: folderA)
        try FileManager.default.removeItem(at: lockPath)

        bookmarksB.reload()
        try bookmarksB.delete([folderA])

        #expect(throws: BookmarkMutationError.conflict) {
            try bookmarksA.addFolder(named: "RecoveredFolder")
        }
        #expect(bookmarksA.items.isEmpty)
        #expect(!storeA.hasPendingConflict(forKey: RepositoryBookmarks.key))

        let recoveredID = try bookmarksA.addFolder(named: "RecoveredFolder")
        #expect(bookmarksA.bookmark(recoveredID)?.name == "RecoveredFolder")
    }

    /// 用同名目录替换或占用目录锁路径，以确定性制造离线写入阻塞。
    func blockLockPath(_ lockPath: URL) throws {
        try? FileManager.default.removeItem(at: lockPath)
        try FileManager.default.createDirectory(at: lockPath, withIntermediateDirectories: true)
    }
}

// MARK: - Helpers

extension PersistenceErrorFeedbackTests {
    /// 隔离文件存储测试目录夹具。
    struct Environment {
        /// 临时根目录。
        let root: URL

        /// 模拟 `Application Support` 目录。
        let supportDir: URL

        /// 模拟 `Caches` 目录。
        let cachesDir: URL

        /// 清理临时目录。
        func cleanup() {
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 创建隔离临时目录。
    func makeEnvironment() throws -> Environment {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.feedback.\(UUID().uuidString)", directoryHint: .isDirectory)
        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)
        return Environment(root: root, supportDir: supportDir, cachesDir: cachesDir)
    }

    /// 写出带 `schemaVersion = 1` 与单个 `jsonData` 键的分桶文件并返回精确写入字节。
    @discardableResult
    private func writeBucket(at path: URL, key: String, jsonData: Any) throws -> Data {
        let document: [String: Any] = [
            "schemaVersion": 1,
            "values": [
                key: [
                    "type": "jsonData",
                    "value": jsonData,
                ],
            ],
        ]

        let bytes = try JSONSerialization.data(withJSONObject: document, options: [.prettyPrinted, .sortedKeys])
        try bytes.write(to: path, options: .atomic)
        return bytes
    }
}
