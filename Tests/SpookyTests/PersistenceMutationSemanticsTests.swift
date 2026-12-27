import Foundation
import SpookyDomain
import SpookyServices
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PersistenceMutationSemanticsTests

/// 持久化变更语义的 App 层测试：书签删除快照校验、排队删除不触发废纸篓副作用与过期编辑副本防复活。
@MainActor
struct PersistenceMutationSemanticsTests {
    /// 记录模拟废纸篓入口收到的本机与服务器调用。
    @MainActor
    private final class TrashRecorder {
        /// 交给本机废纸篓入口的目录列表。
        var local: [URL] = []

        /// 交给服务器废纸篓入口的仓库列表。
        var remote: [RepositoryLocation] = []
    }

    /// 实例 A 持有空文件夹快照或已打开删除确认弹窗期间，实例 B 向同一文件夹新增子书签后，
    /// 实例 A 执行删除不得删掉未确认的新子项，也不得触发任何废纸篓移动。
    @Test("书签删除快照过期时保留并发新增子书签且不调用废纸篓")
    func staleBookmarkDeletionPreservesConcurrentlyAddedChildrenAndSkipsTrash() async throws {
        let env = try makeEnvironment("stale-bookmark-delete")
        defer { env.cleanup() }

        let home = try makeDirectory("home", in: env.root)
        let repoOne = try makeDirectory("home/repo-one", in: env.root)
        let repoTwo = try makeDirectory("home/repo-two", in: env.root)

        let storeA = env.makeStore()
        let storeB = env.makeStore()
        let coordinatorA = SpookyApplicationController(
            persistence: storeA,
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        let engineB = SpookyEngine(persistence: storeB, secrets: InMemorySecretStore())
        defer {
            coordinatorA.engine.core.close()
            engineB.core.close()
        }

        let recorder = TrashRecorder()
        let managerA = RepositoryManagerController(
            bookmarks: coordinatorA.bookmarks,
            session: RepositorySession(engine: coordinatorA.engine)
        )
        managerA.coordinator = coordinatorA
        managerA.folderTrash = makeTrash(home: home, recorder: recorder)

        // 1. 免确认路径：A 创建空文件夹 F，B 向 F 加入子书签后，A 仍按空文件夹直接执行 `confirmDelete`。
        let emptyFolderID = try coordinatorA.bookmarks.addFolder(named: "EmptyFolder")
        let addedByB = try engineB.bookmarks.add(.local(path: repoOne.path), into: emptyFolderID)

        managerA.confirmDelete([emptyFolderID])
        _ = await managerA.trashTask?.value

        #expect(recorder.local.isEmpty)
        #expect(recorder.remote.isEmpty)

        let reopenedAfterEmpty = BookmarkEngine(persistence: env.makeStore())
        #expect(reopenedAfterEmpty.bookmark(emptyFolderID) != nil)
        #expect(reopenedAfterEmpty.bookmark(addedByB) != nil)

        // 2. 确认弹窗路径：A 打开包含 `repoOne` 的文件夹确认框，B 再加入 `repoTwo` 后，A 提交勾选移入废纸篓。
        coordinatorA.bookmarks.reload()
        let folderSnapshot = try #require(coordinatorA.bookmarks.bookmark(emptyFolderID))
        let prompt = managerA.deleteBookmarksPrompt([folderSnapshot]) { }

        let secondChildByB = try engineB.bookmarks.add(.local(path: repoTwo.path), into: emptyFolderID)
        prompt.submit(true)
        _ = await managerA.trashTask?.value

        #expect(recorder.local.isEmpty)
        #expect(recorder.remote.isEmpty)

        let reopenedAfterPrompt = BookmarkEngine(persistence: env.makeStore())
        #expect(reopenedAfterPrompt.bookmark(emptyFolderID) != nil)
        #expect(reopenedAfterPrompt.bookmark(addedByB) != nil)
        #expect(reopenedAfterPrompt.bookmark(secondChildByB) != nil)
    }

    /// 目录锁受阻导致书签删除未能落盘（仅排队）时，勾选移入废纸篓绝不得调用 `RepositoryFolderTrash`，
    /// 且重开磁盘存储仍保留原书签记录。
    @Test("书签删除因目录锁受阻仅排队时绝不调用废纸篓且磁盘保留书签")
    func queuedBookmarkDeletionDoesNotInvokeRepositoryFolderTrash() async throws {
        let env = try makeEnvironment("queued-bookmark-delete")
        defer { env.cleanup() }

        let home = try makeDirectory("home", in: env.root)
        let repoDir = try makeDirectory("home/queued-repo", in: env.root)

        let store = env.makeStore()
        let coordinator = SpookyApplicationController(
            persistence: store,
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        defer { coordinator.engine.core.close() }

        let recorder = TrashRecorder()
        let manager = RepositoryManagerController(
            bookmarks: coordinator.bookmarks,
            session: RepositorySession(engine: coordinator.engine)
        )
        manager.coordinator = coordinator
        manager.folderTrash = makeTrash(home: home, recorder: recorder)

        let repoLocation = RepositoryLocation.local(path: repoDir.path)
        let bookmarkID = try coordinator.bookmarks.add(repoLocation)
        let target = try #require(coordinator.bookmarks.bookmark(bookmarkID))

        // 手动用同名目录阻断 `.storage.lock`，使删除操作无法落盘。
        try blockPathWithDirectory(env.lockPath)

        let prompt = manager.deleteBookmarksPrompt([target]) { }
        prompt.submit(true)
        _ = await manager.trashTask?.value

        // 未落盘时绝不能触发不可逆的废纸篓目录移动。
        #expect(recorder.local.isEmpty)
        #expect(recorder.remote.isEmpty)

        // 重开全新存储实例，核对磁盘书签完好保留。
        try FileManager.default.removeItem(at: env.lockPath)
        let reopened = BookmarkEngine(persistence: env.makeStore())
        #expect(reopened.bookmark(bookmarkID) != nil)
    }

    /// 实例 A 打开已有身份档案或自定义工具栏按钮编辑副本期间，实例 B 删除了对应记录；
    /// 实例 A 修改副本后提交，必须报告冲突、保持弹窗不关闭且磁盘记录数为 0。
    @Test("过期编辑副本提交时报告冲突且不得复活已删除的身份档案与工具栏按钮")
    func staleEditorCopiesRejectResurrectionOfDeletedProfileAndToolbarButton() throws {
        let env = try makeEnvironment("stale-editor-resurrect")
        defer { env.cleanup() }

        let storeA = env.makeStore()
        let storeB = env.makeStore()
        let conflictHelp = AppLocalization.text("storage.error.conflict.help")

        // 1. 身份档案：A 保存并持有副本，B 删除，A 修改标题提交。
        let profilesA = UserProfilesStore(persistence: storeA)
        let profilesB = UserProfilesStore(persistence: storeB)
        let seededProfile = try profilesA.save(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com")
        )
        profilesB.reload()
        try profilesB.delete(seededProfile.id)

        var editedProfile = seededProfile
        editedProfile.title = "Work Renamed"

        let profileForm = UserProfileEditor.FormState(profile: editedProfile, profiles: profilesA)
        var profileClosed = 0

        profileForm.submit(
            signingKey: editedProfile.signingKey,
            onSave: { _ = try profilesA.save($0) },
            close: { profileClosed += 1 }
        )

        #expect(profileClosed == 0)
        #expect(profileForm.errorMessage == conflictHelp)
        #expect(UserProfilesStore(persistence: env.makeStore()).items.isEmpty)

        // 2. 自定义工具栏按钮：A 保存并持有副本，B 删除，A 修改名称提交。
        let buttonsA = CustomToolbarButtonStore(persistence: storeA)
        let buttonsB = CustomToolbarButtonStore(persistence: storeB)
        let seededButton = CustomToolbarButton(symbol: "play", name: "Deploy", script: "echo deploy")
        try buttonsA.save(seededButton)
        buttonsB.reload()
        try buttonsB.remove(seededButton.id)

        var editedButton = seededButton
        editedButton.name = "Deploy Renamed"

        let buttonForm = CustomToolbarButtonDialog.FormState(button: editedButton)
        var buttonClosed = 0

        buttonForm.submit(
            onSave: { try buttonsA.save($0) },
            close: { buttonClosed += 1 }
        )

        #expect(buttonClosed == 0)
        #expect(buttonForm.saveError == conflictHelp)
        #expect(CustomToolbarButtonStore(persistence: env.makeStore()).buttons.isEmpty)
    }
}

// MARK: - Helpers

extension PersistenceMutationSemanticsTests {
    /// 隔离文件持久化测试环境。
    private struct Environment {
        /// 临时根目录。
        let root: URL

        /// 模拟 `Application Support` 目录。
        let supportDir: URL

        /// 模拟 `Caches` 目录。
        let cachesDir: URL

        /// 目录排他锁路径。
        var lockPath: URL {
            supportDir.appending(path: ".storage.lock")
        }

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

    /// 在临时根目录内创建子目录。
    private func makeDirectory(_ name: String, in root: URL) throws -> URL {
        let url = root.appending(path: name, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    /// 用同名目录阻断锁路径。
    private func blockPathWithDirectory(_ path: URL) throws {
        try? FileManager.default.removeItem(at: path)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true)
    }

    /// 构造仅记录调用而不移动真实文件的模拟废纸篓端口。
    private func makeTrash(home: URL, recorder: TrashRecorder) -> RepositoryFolderTrash {
        RepositoryFolderTrash(
            homeDirectory: home.path,
            moveLocal: { url in
                recorder.local.append(url)
            },
            moveRemote: { location in
                recorder.remote.append(location)
                return .moved
            }
        )
    }
}
