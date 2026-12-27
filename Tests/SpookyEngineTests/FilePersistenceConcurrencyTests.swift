import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - FilePersistenceConcurrencyTests

/// 跨 FFI `FilePersistenceStore` 多实例并发更新、锁阻塞恢复与活动引擎重载测试。
@Suite("跨 FFI 文件持久化并发与恢复")
@MainActor
struct FilePersistenceConcurrencyTests {

    /// 两个指向同一目录的 `FilePersistenceStore` 与 `CoreEngine` 并发更新字典和集合互不覆盖，
    /// 同名托管账号跨实例登录标识保持一致，重启第三个实例后全部条目与关联完整保留。
    @Test("多实例并发更新字典与集合互不覆盖")
    func multiInstanceConcurrentUpdatesDoNotOverwrite() async throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let secrets = InMemorySecretStore()
        let target = ConcurrentTarget(
            repoA: RepositoryLocation.remote(host: "srv-a", path: "/srv/repo-a"),
            repoB: RepositoryLocation.remote(host: "srv-b", path: "/srv/repo-b"),
            tsA: Date(timeIntervalSince1970: 1_700_100_000),
            tsB: Date(timeIntervalSince1970: 1_700_100_300)
        )

        let storeA = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let storeB = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )

        let engineA = CoreEngine(
            persistence: storeA,
            secrets: secrets,
            themesDirectory: env.themesDir
        )
        let engineB = CoreEngine(
            persistence: storeB,
            secrets: secrets,
            themesDirectory: env.themesDir
        )
        defer {
            engineA.close()
            engineB.close()
        }

        // 跨线程并发经由 UniFFI 写入各仓储字典与集合，触发 Rust 文件锁竞争路径
        await runConcurrentStoreWrites(storeA: storeA, storeB: storeB, target: target)

        // 主线程交错写入包含同仓库不同远端时间戳在内的引擎与关联状态
        let seeded = try seedInterleavedEngineUpdates(
            storeA: storeA,
            storeB: storeB,
            engineA: engineA,
            engineB: engineB,
            target: target
        )

        let reopenedStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let reopenedEngine = CoreEngine(
            persistence: reopenedStore,
            secrets: secrets,
            themesDirectory: env.themesDir
        )
        defer { reopenedEngine.close() }

        verifyReopenedState(
            store: reopenedStore,
            engine: reopenedEngine,
            target: target,
            seeded: seeded
        )
    }

    /// 目录锁阻塞导致 `resetSettings()` / `clearAll()` 失败时准确置位 `hasPendingWrites`，
    /// 解锁后写其他设置不使旧设置复活，补偿冲刷及 `reloadPersisted()` 后旧基准不会回写磁盘。
    @Test("目录锁阻塞失败识别、补偿恢复与活动重载")
    func lockContentionRecoveryAndActivityReloadPersisted() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let secrets = InMemorySecretStore()
        let repo = RepositoryLocation.remote(host: "srv-lock", path: "/srv/lock-repo")
        let now = Date(timeIntervalSince1970: 1_700_200_000)

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let engine = CoreEngine(
            persistence: store,
            secrets: secrets,
            themesDirectory: env.themesDir,
            activityDirectory: env.activityDir,
            baselinesDirectory: env.baselinesDir
        )
        defer { engine.close() }

        let fixture = try seedSettingsAndActivityArchives(
            store: store,
            engine: engine,
            repo: repo,
            now: now,
            env: env
        )

        // 放置同名目录阻塞 `.storage.lock`，验证 resetSettings() 失败状态与解锁后无旧设置复活
        let lockDir = env.supportDir.appending(path: ".storage.lock", directoryHint: .isDirectory)
        try? FileManager.default.removeItem(at: lockDir)
        try FileManager.default.createDirectory(at: lockDir, withIntermediateDirectories: false)

        #expect(!store.resetSettings())
        #expect(store.hasPendingWrites)

        try FileManager.default.removeItem(at: lockDir)

        #expect(store.retryPendingClears(keepingData: true) == .succeeded)

        engine.settings.setInteger(200, forKey: EngineSettingsKey.historyPageSize)
        engine.settings.reload()

        #expect(store.integer(forKey: EngineSettingsKey.autoFetchInterval) == nil)
        #expect(engine.settings.current.autoFetchInterval == EngineSettings.defaultAutoFetchInterval)
        #expect(engine.settings.current.historyPageSize == 200)
        #expect(engine.bookmarks.bookmark(fixture.bookmarkID) != nil)
        #expect(engine.userProfiles.profiles == [fixture.profile])

        // 再次阻塞 `.storage.lock`，验证 clearAll() 失败识别、普通冲刷不越权清盘与显式重试清理及活动内存重载防回写
        try? FileManager.default.removeItem(at: lockDir)
        try FileManager.default.createDirectory(at: lockDir, withIntermediateDirectories: false)

        #expect(!store.clearAll())
        #expect(store.hasPendingWrites)

        try FileManager.default.removeItem(at: lockDir)

        #expect(!store.flushPendingWrites())
        #expect(store.retryPendingClears(keepingData: false) == .succeeded)
        #expect(!store.hasPendingWrites)

        engine.activities.reloadPersisted()

        #expect(engine.activities.items().isEmpty)
        #expect(engine.activities.baselines(for: repo).isEmpty)
        #expect(!FileManager.default.fileExists(atPath: env.activityDir.appending(path: "\(fixture.activityID).json").path))
        #expect(ActivityBaselineArchive(directory: env.baselinesDir).load(repo).isEmpty)

        // 清空基准后按空旧基准对比新清单，且旧 `.remotes` 基准不会随新写入回写磁盘
        let afterClear = engine.activities.changes(
            of: .branches,
            items: ["refs/heads/main": "b2"],
            in: repo
        )
        #expect(afterClear == ActivityChangeCounts(updated: 0, added: 1, deleted: 0))

        let persistedBaselines = ActivityBaselineArchive(directory: env.baselinesDir).load(repo)
        #expect(persistedBaselines[.remotes] == nil)
        #expect(persistedBaselines[.branches] == ["refs/heads/main": "b2"])
    }
}

// MARK: - Fixture Types

extension FilePersistenceConcurrencyTests {
    /// 隔离测试环境目录集合。
    private struct TestEnvironment {
        /// 临时根目录。
        let root: URL

        /// 模拟 `Application Support` 目录。
        let supportDir: URL

        /// 模拟 `Caches` 目录。
        let cachesDir: URL

        /// 主题文件目录。
        var themesDir: URL {
            supportDir.appending(path: "Themes", directoryHint: .isDirectory)
        }

        /// Remote 活动归档目录。
        var activityDir: URL {
            supportDir.appending(path: "Activity", directoryHint: .isDirectory)
        }

        /// 活动计数基准归档目录。
        var baselinesDir: URL {
            supportDir.appending(path: "Baselines", directoryHint: .isDirectory)
        }

        /// 清理临时目录。
        func cleanup() {
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 跨实例并发测试的目标仓库与时间戳集合。
    private struct ConcurrentTarget {
        /// 第一组测试仓库位置。
        let repoA: RepositoryLocation

        /// 第二组测试仓库位置。
        let repoB: RepositoryLocation

        /// 第一组基准时间戳。
        let tsA: Date

        /// 第二组基准时间戳。
        let tsB: Date
    }

    /// 跨实例交错写入的期望夹具。
    private struct ConcurrentSeed {
        /// `repoA` 所属文件夹标识。
        let folderAID: Bookmark.ID

        /// `repoB` 所属文件夹标识。
        let folderBID: Bookmark.ID

        /// `repoA` 书签标识。
        let bookmarkAID: Bookmark.ID

        /// `repoB` 书签标识。
        let bookmarkBID: Bookmark.ID

        /// 跨实例复用的同名账号标识。
        let sharedAccountID: UUID

        /// 第二实例独立登录的账号标识。
        let otherAccountID: UUID

        /// `repoA` 手动关联地址。
        let remoteURLA: String

        /// `repoB` 手动关联地址。
        let remoteURLB: String
    }

    /// 归档与设置种子夹具。
    private struct ArchiveSeed {
        /// 预置书签标识。
        let bookmarkID: Bookmark.ID

        /// 预置身份档案。
        let profile: UserProfile

        /// 预置活动记录标识。
        let activityID: UUID
    }
}

// MARK: - Helpers

extension FilePersistenceConcurrencyTests {

    /// 构造完全隔离的临时目录测试环境。
    private func makeEnvironment() throws -> TestEnvironment {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-persistence-concurrency-\(UUID().uuidString)", directoryHint: .isDirectory)

        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)

        return TestEnvironment(root: root, supportDir: supportDir, cachesDir: cachesDir)
    }

    /// 从两个独立 `FilePersistenceStore` 实例并发向同一目录写入仓库级字典与集合。
    private func runConcurrentStoreWrites(
        storeA: FilePersistenceStore,
        storeB: FilePersistenceStore,
        target: ConcurrentTarget
    ) async {
        await withTaskGroup(of: Void.self) { group in
            group.addTask {
                WorkingCopyListMode.store(.tree, for: target.repoA, persistence: storeA)
                ServerLocalLocation.store(
                    .chosenFolder(URL(filePath: "/tmp/mounts/repo-a")),
                    for: target.repoA,
                    persistence: storeA
                )
                BranchArchiving.recordCheck(for: target.repoA, persistence: storeA, now: target.tsA)
                PullRequestServices.store(.github, for: target.repoA, persistence: storeA)
            }

            group.addTask {
                WorkingCopyListMode.store(.allFiles, for: target.repoB, persistence: storeB)
                ServerLocalLocation.store(
                    .sshfsMount(folder: URL(filePath: "/tmp/mounts/repo-b")),
                    for: target.repoB,
                    persistence: storeB
                )
                BranchArchiving.recordCheck(for: target.repoB, persistence: storeB, now: target.tsB)
                PullRequestServices.store(.gitlab, for: target.repoB, persistence: storeB)
            }
        }
    }

    /// 在两套 `CoreEngine` 与 `FilePersistenceStore` 上交错写入远端抓取时刻、书签、工作树展开态与托管账号。
    private func seedInterleavedEngineUpdates(
        storeA: FilePersistenceStore,
        storeB: FilePersistenceStore,
        engineA: CoreEngine,
        engineB: CoreEngine,
        target: ConcurrentTarget
    ) throws -> ConcurrentSeed {
        RemoteFetchTimes.record("origin", in: target.repoA, at: target.tsA, persistence: storeA)
        RemoteFetchTimes.record("upstream", in: target.repoA, at: target.tsB, persistence: storeB)
        RemoteFetchTimes.record("origin", in: target.repoB, at: target.tsB, persistence: storeB)

        let folderAID = try engineA.bookmarks.addFolder(named: "Group A").id
        let bookmarkAID = try engineA.bookmarks.add(target.repoA, into: folderAID).id
        engineA.worktrees.setExpanded(bookmarkAID, true)

        let folderBID = try engineB.bookmarks.addFolder(named: "Group B").id
        let bookmarkBID = try engineB.bookmarks.add(target.repoB, into: folderBID).id
        engineB.worktrees.setExpanded(bookmarkBID, true)

        let sharedUser = HostingUser(username: "rakuyo", name: "Rakuyo")
        let accountA = try engineA.hostingAccounts.saveToken(
            sharedUser,
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_token_a"
        )

        let remoteURLA = "https://mirror.example.com/org/repo-a.git"
        try PullRequestAssociations.set(
            PullRequestAssociation(account: accountA.id, project: "org/repo-a"),
            for: remoteURLA,
            in: storeA
        )

        // 同名同实例账号跨实例保存时复用同一账号标识，使既有关联持续有效
        let accountB = try engineB.hostingAccounts.saveToken(
            sharedUser,
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_token_b"
        )
        #expect(accountB.id == accountA.id)

        let otherUser = HostingUser(username: "alice", name: "Alice")
        let otherAccount = try engineB.hostingAccounts.saveToken(
            otherUser,
            on: .gitlabCom,
            authentication: .personalAccessToken,
            token: "glpat_token_b"
        )

        let remoteURLB = "https://mirror.example.com/org/repo-b.git"
        try PullRequestAssociations.set(
            PullRequestAssociation(account: otherAccount.id, project: "org/repo-b"),
            for: remoteURLB,
            in: storeB
        )

        return ConcurrentSeed(
            folderAID: folderAID,
            folderBID: folderBID,
            bookmarkAID: bookmarkAID,
            bookmarkBID: bookmarkBID,
            sharedAccountID: accountA.id,
            otherAccountID: otherAccount.id,
            remoteURLA: remoteURLA,
            remoteURLB: remoteURLB
        )
    }

    /// 用第三个重开实例核对全部仓库级条目、书签、账号与关联 100% 保留。
    private func verifyReopenedState(
        store: FilePersistenceStore,
        engine: CoreEngine,
        target: ConcurrentTarget,
        seeded: ConcurrentSeed
    ) {
        #expect(WorkingCopyListMode.stored(for: target.repoA, persistence: store) == .tree)
        #expect(WorkingCopyListMode.stored(for: target.repoB, persistence: store) == .allFiles)

        #expect(
            ServerLocalLocation.stored(for: target.repoA, persistence: store)
                == .chosenFolder(URL(filePath: "/tmp/mounts/repo-a"))
        )
        #expect(
            ServerLocalLocation.stored(for: target.repoB, persistence: store)
                == .sshfsMount(folder: URL(filePath: "/tmp/mounts/repo-b"))
        )

        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: target.repoA, persistence: store) == target.tsA)
        #expect(RemoteFetchTimes.lastFetch(of: "upstream", in: target.repoA, persistence: store) == target.tsB)
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: target.repoB, persistence: store) == target.tsB)

        #expect(!BranchArchiving.isDue(for: target.repoA, persistence: store, now: target.tsA.addingTimeInterval(60)))
        #expect(!BranchArchiving.isDue(for: target.repoB, persistence: store, now: target.tsB.addingTimeInterval(60)))

        #expect(PullRequestServices.stored(for: target.repoA, persistence: store) == .github)
        #expect(PullRequestServices.stored(for: target.repoB, persistence: store) == .gitlab)

        #expect(engine.bookmarks.bookmark(seeded.folderAID)?.name == "Group A")
        #expect(engine.bookmarks.bookmark(seeded.folderBID)?.name == "Group B")
        #expect(engine.bookmarks.bookmark(for: target.repoA)?.id == seeded.bookmarkAID)
        #expect(engine.bookmarks.bookmark(for: target.repoB)?.id == seeded.bookmarkBID)
        #expect(engine.worktrees.isExpanded(seeded.bookmarkAID))
        #expect(engine.worktrees.isExpanded(seeded.bookmarkBID))

        let accountIDs = Set(engine.hostingAccounts.items.map(\.id))
        #expect(accountIDs == [seeded.sharedAccountID, seeded.otherAccountID])

        let associations = PullRequestAssociations.load(from: store)
        #expect(associations[seeded.remoteURLA]?.account == seeded.sharedAccountID)
        #expect(associations[seeded.remoteURLB]?.account == seeded.otherAccountID)

        let resolvedA = PullRequestTarget.resolve(
            remoteURL: seeded.remoteURLA,
            accounts: engine.hostingAccounts.items,
            associations: associations
        )
        if case .resolved(let account, let project) = resolvedA {
            #expect(account.id == seeded.sharedAccountID)
            #expect(project == "org/repo-a")
        } else {
            Issue.record("预期 remoteURLA 解析到已有共享账号，实际为 \(resolvedA)")
        }
    }

    /// 预置设置、用户数据与活动归档及读取基准，并预热内存恢复记录。
    private func seedSettingsAndActivityArchives(
        store: FilePersistenceStore,
        engine: CoreEngine,
        repo: RepositoryLocation,
        now: Date,
        env: TestEnvironment
    ) throws -> ArchiveSeed {
        engine.settings.setAutoFetchInterval(900)
        engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)

        let bookmarkID = try engine.bookmarks.add(repo).id
        let profile = try engine.userProfiles.save(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com")
        ).profile

        let activityID = UUID()
        let record = ActivityRecord(
            id: activityID,
            kind: .remote,
            target: .fetch("origin"),
            repository: repo,
            operation: .sync(.quickFetch),
            legacyTitle: nil,
            started: now,
            status: .finished,
            stdout: Data(),
            stderr: Data()
        )
        ActivityArchive(directory: env.activityDir).save(record)

        // 同时写入 `.remotes` 与 `.branches` 基准，确保清空后旧类别基准不会随后续增量写入复活
        ActivityBaselineArchive(directory: env.baselinesDir).save(
            [
                .remotes: ["origin": "r1"],
                .branches: ["refs/heads/main": "b1"],
            ],
            of: repo
        )

        let restored = engine.activities.restoreFromArchive(now: now)
        #expect(restored.map(\.id) == [activityID])

        let warmup = engine.activities.changes(
            of: .branches,
            items: ["refs/heads/main": "b1"],
            in: repo
        )
        #expect(warmup == ActivityChangeCounts(updated: 0, added: 0, deleted: 0))
        #expect(!engine.activities.baselines(for: repo).isEmpty)
        #expect(!store.hasPendingWrites)

        return ArchiveSeed(bookmarkID: bookmarkID, profile: profile, activityID: activityID)
    }
}
