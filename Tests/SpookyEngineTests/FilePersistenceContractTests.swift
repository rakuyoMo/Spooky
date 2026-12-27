import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - FilePersistenceContractTests

/// `FilePersistenceStore` 与无头 `CoreEngine` 的跨平台持久化契约测试：
/// 仅依赖 `SpookyDomain` 与 `SpookyServices`，全程使用隔离临时目录与内存密钥库。
@Suite("跨平台文件持久化无头契约")
@MainActor
struct FilePersistenceContractTests {

    /// 迁移前只读兜底（`migrateImmediately: false`）：从旧源无损读出全部跨平台数据，
    /// 不生成 `migration.json`，且修改或删除 `FilePersistenceStore` 键值不会反向污染旧源。
    @Test("迁移前只读兜底不落盘且不反向污染旧源")
    func legacyReadOnlyFallbackBeforeMigration() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let legacy = InMemoryPersistence(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let secrets = InMemorySecretStore()
        let seed = try seedLegacyPersistence(legacy, secrets: secrets, themesDir: env.themesDir)

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: false
        )
        let engine = CoreEngine(
            persistence: store,
            secrets: secrets,
            themesDirectory: env.themesDir
        )
        defer { engine.close() }

        // 尚未迁移时仅走只读兜底，磁盘不应生成 migration.json
        #expect(!store.isMigrated)
        #expect(!FileManager.default.fileExists(atPath: env.migrationMarker.path))

        verifyMigratedState(engine: engine, store: store, seed: seed)

        // 修改与删除新存储中的键值，验证新存储生效而旧源丝毫未变
        engine.settings.setAutoFetchInterval(600)
        store.removeObject(forKey: "darkTheme")
        engine.themes.reload()

        let extraButton = CustomToolbarButton(symbol: "bolt", name: "Extra", script: "echo extra")
        try engine.toolbarButtons.save(extraButton)

        #expect(engine.settings.current.autoFetchInterval == 600)
        #expect(store.string(forKey: "darkTheme") == nil)
        #expect(engine.themes.darkThemeID == nil)
        #expect(engine.toolbarButtons.buttons.count == 2)

        // 旧源仍保持初始内容，未被写入或删键污染
        #expect(legacy.integer(forKey: EngineSettingsKey.autoFetchInterval) == 300)
        #expect(legacy.string(forKey: "darkTheme") == seed.darkThemeID)

        let legacyButtons = CustomToolbarButtonEngine(persistence: legacy)
        #expect(legacyButtons.buttons == [seed.button])
    }

    /// 显式 `migrate()` 落盘后，不带 `legacyFallback` 重启仍零丢失往返；
    /// 修改与删除数据后再次携带旧源启动保持幂等，绝不回退为旧源数据。
    @Test("显式迁移落盘、无旧源重启往返与二次启动幂等防回退")
    func explicitMigrateRestartAndIdempotentNoRegression() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let legacy = InMemoryPersistence(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let secrets = InMemorySecretStore()
        let seed = try seedLegacyPersistence(legacy, secrets: secrets, themesDir: env.themesDir)

        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: false
        )

        #expect(!store.isMigrated)
        #expect(!FileManager.default.fileExists(atPath: env.migrationMarker.path))

        // 显式迁移落盘并生成 migration.json
        #expect(store.migrate())
        #expect(store.isMigrated)
        #expect(FileManager.default.fileExists(atPath: env.migrationMarker.path))

        // 新进程无 legacyFallback 重启，核对全部跨平台数据零丢失
        let reopenedStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let reopenedEngine = CoreEngine(
            persistence: reopenedStore,
            secrets: secrets,
            themesDirectory: env.themesDir
        )

        #expect(reopenedStore.isMigrated)
        verifyMigratedState(engine: reopenedEngine, store: reopenedStore, seed: seed)

        // 在已迁移的新存储上修改配置并删除多项用户数据
        reopenedEngine.settings.setAutoFetchInterval(3600)
        try reopenedEngine.bookmarks.delete([seed.repoBookmarkID])
        try reopenedEngine.toolbarButtons.remove(seed.button.id)
        try reopenedEngine.userProfiles.delete(seed.profile.id)
        reopenedEngine.close()

        // 再次携带原始旧源重启，迁移保持幂等，已改与已删项不会复活回退
        let idempotentStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacy,
            migrateImmediately: true
        )
        let idempotentEngine = CoreEngine(
            persistence: idempotentStore,
            secrets: secrets,
            themesDirectory: env.themesDir
        )
        defer { idempotentEngine.close() }

        #expect(idempotentStore.isMigrated)
        #expect(idempotentEngine.settings.current.autoFetchInterval == 3600)
        #expect(idempotentEngine.bookmarks.bookmark(seed.repoBookmarkID) == nil)
        #expect(idempotentEngine.toolbarButtons.buttons.isEmpty)
        #expect(idempotentEngine.userProfiles.profiles.isEmpty)
    }

    /// 单个设置分桶（`settings.json`）损坏时仅该分桶安全回退默认，
    /// `bookmarks`、`userProfiles`、`hostingAccounts`、`toolbarButtons` 等用户数据分桶完好无损。
    @Test("单分桶文件损坏隔离不影响其它分桶")
    func corruptedSingleBucketIsolation() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let secrets = InMemorySecretStore()
        let initialStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let initialEngine = CoreEngine(
            persistence: initialStore,
            secrets: secrets,
            themesDirectory: env.themesDir
        )

        let seed = try populateEngine(initialEngine, store: initialStore)
        initialEngine.close()

        // 手工破坏 settings.json 内容
        let settingsURL = env.supportDir.appending(path: "settings.json")
        try Data("{ corrupted settings json".utf8).write(to: settingsURL, options: .atomic)

        // 重新加载引擎：核心设置回退默认，全部用户数据分桶保持完好
        let recoveredStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let recoveredEngine = CoreEngine(
            persistence: recoveredStore,
            secrets: secrets,
            themesDirectory: env.themesDir
        )
        defer { recoveredEngine.close() }

        #expect(recoveredEngine.settings.current.autoFetchInterval == EngineSettings.defaultAutoFetchInterval)
        #expect(recoveredEngine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
        #expect(recoveredEngine.settings.current.autoReloadsRepository)

        verifyUserDataIntact(engine: recoveredEngine, store: recoveredStore, seed: seed)
    }

    /// `resetSettings()` 仅重置非用户数据设置与仓库态，`clearAll()` 彻底清空全部数据；
    /// 配合各无头子引擎 `reload()` 后内存与磁盘状态完全一致。
    @Test("resetSettings 与 clearAll 配合无头子引擎 reload")
    func resetSettingsAndClearAllWithSubEngineReload() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let secrets = InMemorySecretStore()
        let store = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: InMemoryPersistence(),
            migrateImmediately: true
        )
        let engine = CoreEngine(
            persistence: store,
            secrets: secrets,
            themesDirectory: env.themesDir
        )
        defer { engine.close() }

        let seed = try populateEngine(engine, store: store)
        let defaultLightName = HeadlessThemeEngine.builtin()[0].name
        let defaultDarkName = HeadlessThemeEngine.builtin()[1].name

        // 1. resetSettings：设置、工作树展开态、浅深色主题选择与仓库态归位，用户数据完整保留
        store.resetSettings()
        reloadAllSubEngines(of: engine)

        #expect(engine.settings.current.autoFetchInterval == EngineSettings.defaultAutoFetchInterval)
        #expect(engine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
        #expect(engine.settings.current.fetchesOnEnter)
        #expect(!engine.worktrees.isExpanded(seed.repoBookmarkID))
        #expect(engine.themes.lightThemeID == nil)
        #expect(engine.themes.darkThemeID == nil)
        #expect(engine.themes.current(dark: false).name == defaultLightName)
        #expect(engine.themes.current(dark: true).name == defaultDarkName)
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: seed.remoteRepo, persistence: store) == nil)
        #expect(PullRequestServices.stored(for: seed.remoteRepo, persistence: store) == nil)
        #expect(
            BranchArchiving.isDue(
                for: seed.remoteRepo,
                persistence: store,
                now: seed.timestamp.addingTimeInterval(60)
            )
        )
        #expect(WorkingCopyListMode.stored(for: seed.remoteRepo, persistence: store) == .list)

        verifyUserDataIntact(engine: engine, store: store, seed: seed)

        // 2. clearAll：配置与全部跨平台用户数据均彻底清空，且落盘后重启保持清空
        store.clearAll()
        reloadAllSubEngines(of: engine)

        verifyAllCleared(engine: engine, store: store, seed: seed)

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

        verifyAllCleared(engine: reopenedEngine, store: reopenedStore, seed: seed)
    }
}

// MARK: - Helpers

extension FilePersistenceContractTests {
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

        /// 迁移标记文件路径。
        var migrationMarker: URL {
            supportDir.appending(path: "migration.json")
        }

        /// 清理临时目录。
        func cleanup() {
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 跨分桶测试夹具快照。
    private struct SeedFixture {
        /// 远端仓库位置。
        let remoteRepo: RepositoryLocation

        /// 文件夹书签标识。
        let folderID: Bookmark.ID

        /// 仓库书签标识。
        let repoBookmarkID: Bookmark.ID

        /// 最近打开列表清空时间。
        let recentsCleared: Date

        /// 自动维护与获取时间戳。
        let timestamp: Date

        /// 提交人身份档案。
        let profile: UserProfile

        /// 自定义工具栏按钮。
        let button: CustomToolbarButton

        /// 托管服务账号。
        let account: HostingAccount

        /// 手动关联的远端地址。
        let associatedRemoteURL: String

        /// 关联记录。
        let association: PullRequestAssociation

        /// 服务器本机位置。
        let serverLocation: ServerLocalLocation

        /// 浅色主题标识。
        let lightThemeID: String

        /// 深色主题标识。
        let darkThemeID: String
    }

    /// 构造完全隔离的临时目录测试环境。
    private func makeEnvironment() throws -> TestEnvironment {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-file-persistence-\(UUID().uuidString)", directoryHint: .isDirectory)

        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)

        return TestEnvironment(root: root, supportDir: supportDir, cachesDir: cachesDir)
    }

    /// 向内存旧源写入覆盖全部 7 个分桶的测试数据。
    private func seedLegacyPersistence(
        _ legacy: InMemoryPersistence,
        secrets: InMemorySecretStore,
        themesDir: URL
    ) throws -> SeedFixture {
        let engine = CoreEngine(
            persistence: legacy,
            secrets: secrets,
            themesDirectory: themesDir
        )
        defer { engine.close() }

        return try populateEngine(engine, store: legacy)
    }

    /// 向指定 `CoreEngine` 与持久化端口写入完整跨分桶数据。
    private func populateEngine(
        _ engine: CoreEngine,
        store: any PersistencePort
    ) throws -> SeedFixture {
        let remoteRepo = RepositoryLocation.remote(host: "srv-box", path: "/srv/app")
        let recentsCleared = Date(timeIntervalSince1970: 1_700_000_000)
        let timestamp = Date(timeIntervalSince1970: 1_700_000_500)

        engine.settings.setAutoFetchInterval(300)
        engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        engine.settings.setFetchesOnEnter(false)
        engine.settings.setBool(false, forKey: EngineSettingsKey.autoReloadRepository)

        let folderID = try engine.bookmarks.addFolder(named: "Work").id
        let repoBookmarkID = try engine.bookmarks.add(remoteRepo, into: folderID).id
        engine.bookmarks.clearRecentlyOpened(at: recentsCleared)
        engine.worktrees.setExpanded(repoBookmarkID, true)

        let profile = try engine.userProfiles.save(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com", signingKey: "KEY01")
        ).profile

        let button = CustomToolbarButton(symbol: "hammer", name: "Build", script: "echo build")
        try engine.toolbarButtons.save(button)

        let account = try engine.hostingAccounts.saveToken(
            HostingUser(username: "rakuyo", name: "Rakuyo"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_contract_token"
        )

        let associatedRemoteURL = "https://mirror.example.com/org/app.git"
        let association = PullRequestAssociation(account: account.id, project: "org/app")
        try PullRequestAssociations.set(association, for: associatedRemoteURL, in: store)
        PullRequestServices.store(.github, for: remoteRepo, persistence: store)

        let serverLocation = ServerLocalLocation.chosenFolder(URL(filePath: "/tmp/mounts/srv-box"))
        ServerLocalLocation.store(serverLocation, for: remoteRepo, persistence: store)

        RemoteFetchTimes.record("origin", in: remoteRepo, at: timestamp, persistence: store)
        BranchArchiving.recordCheck(for: remoteRepo, persistence: store, now: timestamp)
        WorkingCopyListMode.store(.tree, for: remoteRepo, persistence: store)

        try engine.themes.installDefaultThemes()
        let customLight = try engine.themes.create(named: "Contract Light", dark: false)
        let customDark = try engine.themes.create(named: "Contract Dark", dark: true)

        return SeedFixture(
            remoteRepo: remoteRepo,
            folderID: folderID,
            repoBookmarkID: repoBookmarkID,
            recentsCleared: recentsCleared,
            timestamp: timestamp,
            profile: profile,
            button: button,
            account: account,
            associatedRemoteURL: associatedRemoteURL,
            association: association,
            serverLocation: serverLocation,
            lightThemeID: customLight.id,
            darkThemeID: customDark.id
        )
    }

    /// 核对设置、仓库态、主题选择与全部用户数据均与夹具一致。
    private func verifyMigratedState(
        engine: CoreEngine,
        store: any PersistencePort,
        seed: SeedFixture
    ) {
        #expect(engine.settings.current.autoFetchInterval == 300)
        #expect(engine.settings.current.historyPageSize == 500)
        #expect(!engine.settings.current.fetchesOnEnter)
        #expect(!engine.settings.current.autoReloadsRepository)
        #expect(engine.worktrees.isExpanded(seed.repoBookmarkID))
        #expect(engine.themes.lightThemeID == seed.lightThemeID)
        #expect(engine.themes.darkThemeID == seed.darkThemeID)
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: seed.remoteRepo, persistence: store) == seed.timestamp)
        #expect(PullRequestServices.stored(for: seed.remoteRepo, persistence: store) == .github)
        #expect(
            !BranchArchiving.isDue(
                for: seed.remoteRepo,
                persistence: store,
                now: seed.timestamp.addingTimeInterval(60)
            )
        )
        #expect(WorkingCopyListMode.stored(for: seed.remoteRepo, persistence: store) == .tree)

        verifyUserDataIntact(engine: engine, store: store, seed: seed)
    }

    /// 核对全部跨平台用户数据分桶完好无损。
    private func verifyUserDataIntact(
        engine: CoreEngine,
        store: any PersistencePort,
        seed: SeedFixture
    ) {
        #expect(engine.bookmarks.bookmark(seed.folderID)?.name == "Work")
        #expect(engine.bookmarks.bookmark(for: seed.remoteRepo)?.id == seed.repoBookmarkID)
        #expect(engine.bookmarks.parent(of: seed.repoBookmarkID) == seed.folderID)
        #expect(engine.bookmarks.recentsCleared == seed.recentsCleared)
        #expect(engine.userProfiles.profiles == [seed.profile])
        #expect(engine.toolbarButtons.buttons == [seed.button])
        #expect(engine.hostingAccounts.items.map(\.id) == [seed.account.id])
        #expect(PullRequestAssociations.load(from: store) == [seed.associatedRemoteURL: seed.association])
        #expect(ServerLocalLocation.stored(for: seed.remoteRepo, persistence: store) == seed.serverLocation)
    }

    /// 核对清空后设置与全部跨平台用户数据均归位为空或默认。
    private func verifyAllCleared(
        engine: CoreEngine,
        store: FilePersistenceStore,
        seed: SeedFixture
    ) {
        #expect(store.isMigrated)
        #expect(engine.settings.current.autoFetchInterval == EngineSettings.defaultAutoFetchInterval)
        #expect(engine.bookmarks.items.isEmpty)
        #expect(engine.bookmarks.recentsCleared == nil)
        #expect(!engine.worktrees.isExpanded(seed.repoBookmarkID))
        #expect(engine.userProfiles.profiles.isEmpty)
        #expect(engine.toolbarButtons.buttons.isEmpty)
        #expect(engine.hostingAccounts.items.isEmpty)
        #expect(PullRequestAssociations.load(from: store).isEmpty)
        #expect(ServerLocalLocation.stored(for: seed.remoteRepo, persistence: store) == .automatic)
        #expect(engine.themes.lightThemeID == nil)
        #expect(engine.themes.darkThemeID == nil)
    }

    /// 重载 `CoreEngine` 持有的全部无头子引擎。
    private func reloadAllSubEngines(of engine: CoreEngine) {
        engine.settings.reload()
        engine.bookmarks.reload()
        engine.worktrees.reload()
        engine.userProfiles.reload()
        engine.toolbarButtons.reload()
        engine.themes.reload()
        engine.hostingAccounts.reload()
        engine.credentials.reload()
    }
}
