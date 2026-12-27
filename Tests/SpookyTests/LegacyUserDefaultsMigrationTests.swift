import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import Testing

@testable import Spooky

// MARK: - LegacyUserDefaultsMigrationTests

/// macOS 隔离 `UserDefaults` 升级迁移、降级回滚可读性与跨边界 SSH 主机别名改名测试。
/// 全程使用隔离 `UserDefaults(suiteName:)`、临时目录、内存密钥库与临时钥匙串，绝不触碰宿主机数据。
@MainActor
struct LegacyUserDefaultsMigrationTests {

    /// 预置完整旧版 `UserDefaults` 存量数据后以 `FilePersistenceStore` 迁移启动 `SpookyEngine`，
    /// 逐项核对零丢失、降级回滚可读性与跨 `FilePersistenceStore` + `UserDefaults` 的 SSH 主机别名改名。
    @Test("隔离 UserDefaults 全量升级迁移、降级回滚可读与跨边界 SSH 别名改名")
    func upgradeMigrationRollbackReadabilityAndHostAliasRename() throws {
        let env = try makeEnvironment()
        defer { env.cleanup() }

        let legacyPersistence = UserDefaultsPersistence(
            defaults: env.defaults,
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir
        )
        let secrets = InMemorySecretStore()

        // 1. 预置完整旧版 UserDefaults 与历史格式存量数据
        let seed = try seedLegacyDefaults(
            defaults: env.defaults,
            persistence: legacyPersistence,
            secrets: secrets,
            themesDir: env.themesDir
        )

        // 2. 以 FilePersistenceStore 立即迁移并启动 SpookyEngine，核对全部跨平台数据与主题零丢失
        let fileStore = FilePersistenceStore(
            applicationSupportDirectory: env.supportDir,
            cachesDirectory: env.cachesDir,
            legacyFallback: legacyPersistence,
            migrateImmediately: true
        )
        let engine = SpookyEngine(persistence: fileStore, secrets: secrets)
        defer { engine.core.close() }

        #expect(fileStore.isMigrated)
        #expect(FileManager.default.fileExists(atPath: env.migrationMarker.path))

        verifyMigratedUserData(engine: engine, fileStore: fileStore, seed: seed)
        verifyMigratedSettingsAndThemes(engine: engine, fileStore: fileStore, defaults: env.defaults, seed: seed)

        // 3. 在新引擎中改动配置并增删书签与按钮，再直接用旧版 UserDefaultsPersistence 核对回滚可读性
        try mutateMigratedEngine(engine: engine, fileStore: fileStore, seed: seed)
        verifyRollbackReadability(defaults: env.defaults, secrets: secrets, seed: seed)

        // 4. 跨 FilePersistenceStore 与 UserDefaults 执行 SSH 主机别名改名并逐项核对
        try verifyCrossBoundaryHostAliasRename(
            engine: engine,
            fileStore: fileStore,
            defaults: env.defaults,
            seed: seed
        )
    }
}

// MARK: - Fixtures & Setup

extension LegacyUserDefaultsMigrationTests {
    /// 隔离测试环境，统一在 `defer` 中移除偏好域与临时目录。
    private struct TestEnvironment {
        /// 临时根目录。
        let root: URL

        /// 模拟 `Application Support` 目录。
        let supportDir: URL

        /// 模拟 `Caches` 目录。
        let cachesDir: URL

        /// 隔离偏好域名。
        let domain: String

        /// 隔离 `UserDefaults` 实例。
        let defaults: UserDefaults

        /// 主题目录。
        var themesDir: URL {
            supportDir.appending(path: "Themes", directoryHint: .isDirectory)
        }

        /// 迁移完成标记文件路径。
        var migrationMarker: URL {
            supportDir.appending(path: "migration.json")
        }

        /// 彻底清理偏好域与临时目录。
        func cleanup() {
            defaults.removePersistentDomain(forName: domain)
            try? FileManager.default.removeItem(at: root)
        }
    }

    /// 预置存量数据快照，供迁移核对、回滚核对与改名核对共用。
    private struct LegacySeed {
        /// 书签文件夹标识。
        let folderID: UUID

        /// 远端仓库书签标识。
        let remoteBookmarkID: UUID

        /// 本机特殊字符仓库书签标识。
        let localBookmarkID: UUID

        /// 旧键 `serverLocalFolders` 对应的远端仓库书签标识。
        let legacyFolderBookmarkID: UUID

        /// 待改名的远端仓库位置（`old-host`）。
        let remoteRepo: RepositoryLocation

        /// 含中文与空格的本机仓库位置。
        let localRepo: RepositoryLocation

        /// 仅在旧键 `serverLocalFolders` 中登记的远端仓库位置。
        let legacyFolderRepo: RepositoryLocation

        /// 最近打开列表清空时间。
        let recentsCleared: Date

        /// 自动归档上次检查时间。
        let archiveCheckDate: Date

        /// 远端上次获取时间。
        let fetchDate: Date

        /// 提交人身份档案（含签名密钥）。
        let profile: UserProfile

        /// GitHub 托管账号。
        let githubAccount: HostingAccount

        /// 自建 GitLab 托管账号。
        let gitlabAccount: HostingAccount

        /// 手动关联的远端地址。
        let associatedRemoteURL: String

        /// 手动关联记录。
        let association: PullRequestAssociation

        /// `serverLocalLocations` 对应的本机挂载路径。
        let sshfsFolder: URL

        /// `serverLocalFolders` 旧键对应的本机目录路径。
        let legacyManualFolder: URL

        /// 自定义工具栏按钮。
        let toolbarButton: CustomToolbarButton

        /// 自定义浅色主题。
        let customLightTheme: TextTheme

        /// 自定义深色主题。
        let customDarkTheme: TextTheme

        /// 自定义终端配置。
        let customTerminal: CustomTerminal
    }

    /// 创建隔离的临时目录与 `UserDefaults` 偏好域。
    private func makeEnvironment() throws -> TestEnvironment {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.migration.\(UUID().uuidString)", directoryHint: .isDirectory)

        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)

        let domain = root.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: domain))

        return TestEnvironment(
            root: root,
            supportDir: supportDir,
            cachesDir: cachesDir,
            domain: domain,
            defaults: defaults
        )
    }

    /// 预置完整旧版 `UserDefaults` 存量数据与自定义 `.spookytheme` 文件。
    private func seedLegacyDefaults(
        defaults: UserDefaults,
        persistence: UserDefaultsPersistence,
        secrets: InMemorySecretStore,
        themesDir: URL
    ) throws -> LegacySeed {
        let remoteRepo = RepositoryLocation.remote(host: "old-host", path: "/srv/项目 space/repo")
        let localRepo = RepositoryLocation.local(path: "/tmp/工作 目录/demo repo")
        let legacyFolderRepo = RepositoryLocation.remote(host: "legacy-host", path: "/srv/legacy-repo")

        let recentsCleared = Date(timeIntervalSince1970: 1_700_000_000)
        let archiveCheckDate = Date(timeIntervalSince1970: 1_700_001_000)
        let fetchDate = Date(timeIntervalSince1970: 1_700_002_000)

        let bookmarkIDs = try seedLegacyBookmarks(
            to: persistence,
            recentsCleared: recentsCleared
        )

        let profile = try UserProfilesEngine(persistence: persistence).save(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com", signingKey: "GPG-KEY-99")
        ).profile

        let (githubAccount, gitlabAccount, associatedRemoteURL, association) = try seedLegacyHosting(
            persistence: persistence,
            secrets: secrets,
            remoteRepo: remoteRepo
        )

        BranchArchiving.recordCheck(for: remoteRepo, persistence: persistence, now: archiveCheckDate)
        RemoteFetchTimes.record("origin", in: remoteRepo, at: fetchDate, persistence: persistence)

        let sshfsFolder = URL(filePath: "/tmp/mounts/old-host")
        let legacyManualFolder = URL(filePath: "/tmp/manual/legacy-folder")
        ServerLocalLocation.store(.sshfsMount(folder: sshfsFolder), for: remoteRepo, persistence: persistence)
        defaults.set([legacyFolderRepo.displayPath: legacyManualFolder.path], forKey: ServerLocalLocation.legacyKey)

        let toolbarButton = CustomToolbarButton(symbol: "hammer", name: "Release", script: "echo release")
        try CustomToolbarButtonStore(persistence: persistence).save(toolbarButton)

        // 自定义 .spookytheme 文件与浅深色选择、核心配置、执行偏好、历史与工作区视图、macOS UI 偏好
        let (customLight, customDark) = try seedLegacyThemes(in: themesDir, persistence: persistence)
        seedLegacySettings(persistence: persistence, remoteRepo: remoteRepo)
        let customTerminal = seedMacUIPreferences(defaults: defaults, remoteRepo: remoteRepo)

        return LegacySeed(
            folderID: bookmarkIDs.folderID,
            remoteBookmarkID: bookmarkIDs.remoteBookmarkID,
            localBookmarkID: bookmarkIDs.localBookmarkID,
            legacyFolderBookmarkID: bookmarkIDs.legacyFolderBookmarkID,
            remoteRepo: remoteRepo,
            localRepo: localRepo,
            legacyFolderRepo: legacyFolderRepo,
            recentsCleared: recentsCleared,
            archiveCheckDate: archiveCheckDate,
            fetchDate: fetchDate,
            profile: profile,
            githubAccount: githubAccount,
            gitlabAccount: gitlabAccount,
            associatedRemoteURL: associatedRemoteURL,
            association: association,
            sshfsFolder: sshfsFolder,
            legacyManualFolder: legacyManualFolder,
            toolbarButton: toolbarButton,
            customLightTheme: customLight,
            customDarkTheme: customDark,
            customTerminal: customTerminal
        )
    }

    /// 构造并写入包含历史 `"<host>:<path>"` 字符串位置编码的原始书签 JSON、清空时间与工作树展开态。
    private func seedLegacyBookmarks(
        to persistence: UserDefaultsPersistence,
        recentsCleared: Date
    ) throws -> (folderID: UUID, remoteBookmarkID: UUID, localBookmarkID: UUID, legacyFolderBookmarkID: UUID) {
        let folderID = UUID()
        let remoteBookmarkID = UUID()
        let localBookmarkID = UUID()
        let legacyFolderBookmarkID = UUID()

        let rawTree: [[String: Any]] = [
            [
                "id": folderID.uuidString,
                "name": "工作组 Work",
                "children": [
                    [
                        "id": remoteBookmarkID.uuidString,
                        "name": "repo",
                        "location": "old-host:/srv/项目 space/repo",
                        "children": [],
                        "lastOpened": recentsCleared.addingTimeInterval(300).timeIntervalSinceReferenceDate,
                    ],
                    [
                        "id": localBookmarkID.uuidString,
                        "name": "demo repo",
                        "location": "/tmp/工作 目录/demo repo",
                        "children": [],
                        "lastOpened": recentsCleared.addingTimeInterval(-300).timeIntervalSinceReferenceDate,
                    ],
                ],
            ],
            [
                "id": legacyFolderBookmarkID.uuidString,
                "name": "legacy-repo",
                "location": "legacy-host:/srv/legacy-repo",
                "children": [],
            ],
        ]

        let data = try JSONSerialization.data(withJSONObject: rawTree)
        persistence.set(data, forKey: RepositoryBookmarks.key)
        persistence.set(recentsCleared, forKey: RepositoryBookmarks.recentsClearedKey)
        persistence.set([remoteBookmarkID.uuidString], forKey: BookmarkWorktreesEngine.expandedKey)

        return (folderID, remoteBookmarkID, localBookmarkID, legacyFolderBookmarkID)
    }

    /// 写入 GitHub 与自建 GitLab 托管账号、PR 手动关联及仓库服务记录。
    private func seedLegacyHosting(
        persistence: UserDefaultsPersistence,
        secrets: InMemorySecretStore,
        remoteRepo: RepositoryLocation
    ) throws -> (HostingAccount, HostingAccount, String, PullRequestAssociation) {
        let hostingRuntime = HostingRuntime()
        let accountsEngine = HeadlessHostingAccountsEngine(
            persistence: persistence,
            secrets: secrets,
            runtime: hostingRuntime.ffi
        )

        let githubAccount = try accountsEngine.saveToken(
            HostingUser(username: "rakuyo", name: "Rakuyo"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_legacy_github"
        )
        let gitlabInstance = try #require(HostingInstance.gitlab(address: "https://git.example.com:8443/gitlab"))
        let gitlabAccount = try accountsEngine.saveToken(
            HostingUser(username: "dev", name: "Developer"),
            on: gitlabInstance,
            authentication: .personalAccessToken,
            token: "glpat_legacy_gitlab"
        )

        let associatedRemoteURL = "https://git.example.com:8443/gitlab/team/app.git"
        let association = PullRequestAssociation(account: gitlabAccount.id, project: "team/app")
        try PullRequestAssociations.set(association, for: associatedRemoteURL, in: persistence)
        PullRequestServices.store(.gitlab, for: remoteRepo, persistence: persistence)

        return (githubAccount, gitlabAccount, associatedRemoteURL, association)
    }

    /// 写入两份自定义 `.spookytheme` 文件并在旧存储中记录 `lightTheme` 与 `darkTheme`。
    private func seedLegacyThemes(
        in themesDir: URL,
        persistence: UserDefaultsPersistence
    ) throws -> (light: TextTheme, dark: TextTheme) {
        try FileManager.default.createDirectory(at: themesDir, withIntermediateDirectories: true)

        var customLight = TextTheme.builtin[0]
        customLight.id = "legacy-custom-light"
        customLight.name = "Legacy Light"
        customLight.fontName = "Menlo"
        customLight.fontSize = 14

        var customDark = TextTheme.builtin[1]
        customDark.id = "legacy-custom-dark"
        customDark.name = "Legacy Dark"
        customDark.fontName = "Monaco"
        customDark.fontSize = 15

        try customLight.encoded().write(
            to: themesDir.appending(path: TextTheme.fileName(for: customLight.name)),
            options: .atomic
        )
        try customDark.encoded().write(
            to: themesDir.appending(path: TextTheme.fileName(for: customDark.name)),
            options: .atomic
        )

        persistence.set(customLight.id, forKey: "lightTheme")
        persistence.set(customDark.id, forKey: "darkTheme")

        return (customLight, customDark)
    }

    /// 写入非默认核心运行配置、本机执行环境偏好、历史视图设置与工作区列表模式。
    private func seedLegacySettings(
        persistence: UserDefaultsPersistence,
        remoteRepo: RepositoryLocation
    ) {
        persistence.set(600, forKey: EngineSettingsKey.autoFetchInterval)
        persistence.set(500, forKey: EngineSettingsKey.historyPageSize)
        persistence.set(40_000, forKey: EngineSettingsKey.diffWarningKilobytes)
        persistence.set(false, forKey: EngineSettingsKey.fetchOnEnterRepository)
        persistence.set(true, forKey: EngineSettingsKey.submoduleAlwaysUpdate)
        persistence.set(false, forKey: EngineSettingsKey.autoReloadRepository)
        persistence.set(false, forKey: EngineSettingsKey.warnsEmptyCommit)
        persistence.set(false, forKey: ServerConfirmationKind.deletePermanently.key)
        persistence.set(12, forKey: EngineSettingsKey.staleBranchInterval)
        persistence.set(true, forKey: EngineSettingsKey.commitSignOff)

        persistence.set(false, forKey: LocalExecutionPreferences.loginShellKey)
        persistence.set("/opt/homebrew/bin/git", forKey: LocalExecutionPreferences.gitExecutableKey)
        persistence.set(SSHAgent.system.rawValue, forKey: LocalExecutionPreferences.sshAgentKey)
        persistence.set(
            [["SPOOKY_CUSTOM_ENV", "enabled"]],
            forKey: LocalExecutionPreferences.customVariablesKey
        )

        persistence.set(false, forKey: HistoryViewSettings.showGraphKey)
        persistence.set(true, forKey: HistoryViewSettings.smallRowsKey)
        persistence.set(true, forKey: HistoryViewSettings.firstParentKey)
        persistence.set(true, forKey: HistoryViewSettings.topoOrderKey)
        persistence.set(false, forKey: HistoryViewSettings.dateOrderKey)
        persistence.set(HistoryGrouping.week.rawValue, forKey: HistoryViewSettings.groupingKey)
        persistence.set(
            WorkingCopyPreferences.DoubleClickAction.openDiff.rawValue,
            forKey: WorkingCopyPreferences.doubleClickAction
        )

        WorkingCopyListMode.store(.tree, for: remoteRepo, persistence: persistence)
    }

    /// 写入仅保留在 macOS `UserDefaults` 中的纯 UI 偏好。
    private func seedMacUIPreferences(
        defaults: UserDefaults,
        remoteRepo: RepositoryLocation
    ) -> CustomTerminal {
        let terminal = CustomTerminal(
            application: "/Applications/Ghostty.app",
            program: "/Applications/Ghostty.app/Contents/MacOS/ghostty",
            local: CustomTerminal.Launch(method: .openDirectory, arguments: ""),
            remote: CustomTerminal.Launch(method: .runProgram, arguments: "-e {command}")
        )
        terminal.save(in: defaults)

        defaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
        defaults.set(AppAppearance.dark.rawValue, forKey: AppAppearance.key)

        let expansion = SidebarExpansion()
        expansion.load(remoteRepo, defaults: defaults)
        expansion.expand(groups: [.tags], nodes: [.remote("upstream")])

        return terminal
    }
}

// MARK: - Verification Helpers

extension LegacyUserDefaultsMigrationTests {
    /// 核对全部跨平台用户数据、工作树展开态与旧键 `serverLocalFolders` 均零丢失迁移。
    private func verifyMigratedUserData(
        engine: SpookyEngine,
        fileStore: FilePersistenceStore,
        seed: LegacySeed
    ) {
        #expect(engine.bookmarks.bookmark(seed.folderID)?.name == "工作组 Work")
        #expect(engine.bookmarks.bookmark(for: seed.remoteRepo)?.id == seed.remoteBookmarkID)
        #expect(engine.bookmarks.bookmark(for: seed.localRepo)?.id == seed.localBookmarkID)
        #expect(engine.bookmarks.bookmark(for: seed.legacyFolderRepo)?.id == seed.legacyFolderBookmarkID)
        #expect(engine.bookmarks.parent(of: seed.remoteBookmarkID) == seed.folderID)
        #expect(engine.bookmarks.parent(of: seed.localBookmarkID) == seed.folderID)
        #expect(engine.bookmarks.recentsCleared == seed.recentsCleared)
        #expect(engine.bookmarks.recentlyOpened.map(\.id) == [seed.remoteBookmarkID])

        #expect(engine.core.worktrees.isExpanded(seed.remoteBookmarkID))
        #expect(engine.userProfiles.items == [seed.profile])
        #expect(engine.accounts.items.map(\.id) == [seed.githubAccount.id, seed.gitlabAccount.id])
        #expect(PullRequestAssociations.load(from: fileStore) == [seed.associatedRemoteURL: seed.association])
        #expect(PullRequestServices.stored(for: seed.remoteRepo, persistence: fileStore) == .gitlab)
        #expect(
            !BranchArchiving.isDue(
                for: seed.remoteRepo,
                persistence: fileStore,
                now: seed.archiveCheckDate.addingTimeInterval(60)
            )
        )
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: seed.remoteRepo, persistence: fileStore) == seed.fetchDate)

        // `serverLocalLocations` 原样保留，旧键 `serverLocalFolders` 平滑映射为 `.chosenFolder`
        #expect(
            ServerLocalLocation.stored(for: seed.remoteRepo, persistence: fileStore)
                == .sshfsMount(folder: seed.sshfsFolder)
        )
        #expect(
            ServerLocalLocation.stored(for: seed.legacyFolderRepo, persistence: fileStore)
                == .chosenFolder(seed.legacyManualFolder)
        )
        #expect(engine.toolbarButtons.buttons == [seed.toolbarButton])
    }

    /// 核对核心配置、本机执行偏好、历史与工作区视图、主题选择以及 macOS UI 偏好均完整保留。
    private func verifyMigratedSettingsAndThemes(
        engine: SpookyEngine,
        fileStore: FilePersistenceStore,
        defaults: UserDefaults,
        seed: LegacySeed
    ) {
        #expect(engine.settings.current.autoFetchInterval == 600)
        #expect(engine.settings.current.historyPageSize == 500)
        #expect(engine.settings.current.diffWarningKilobytes == 40_000)
        #expect(!engine.settings.current.fetchesOnEnter)
        #expect(engine.settings.current.autoUpdatesSubmodules)
        #expect(!engine.settings.current.autoReloadsRepository)
        #expect(!engine.settings.current.warnsEmptyCommit)
        #expect(!engine.settings.current.isConfirmationEnabled(.deletePermanently))
        #expect(engine.settings.current.staleBranchMonths == 12)
        #expect(engine.settings.current.addsCommitSignOff)

        #expect(!engine.executionPreferences.usesLoginShell)
        #expect(engine.executionPreferences.gitExecutable == "/opt/homebrew/bin/git")
        #expect(engine.executionPreferences.sshAgent == .system)
        #expect(engine.executionPreferences.customVariables.map(\.name) == ["SPOOKY_CUSTOM_ENV"])
        #expect(engine.executionPreferences.customVariables.map(\.value) == ["enabled"])

        let historySettings = HistoryViewSettings(persistence: fileStore)
        #expect(!historySettings.showsGraph)
        #expect(historySettings.showsFirstParentOnly)
        #expect(historySettings.sortsByTopoOrder)
        #expect(!historySettings.sortsByDate)
        #expect(historySettings.selectedGrouping == .week)
        #expect(engine.appSettings.workingCopyDoubleClickAction == .openDiff)
        #expect(WorkingCopyListMode.stored(for: seed.remoteRepo, persistence: fileStore) == .tree)

        #expect(engine.themes.lightThemeID == seed.customLightTheme.id)
        #expect(engine.themes.darkThemeID == seed.customDarkTheme.id)
        #expect(TextTheme.current(dark: false, in: engine.themes) == seed.customLightTheme)
        #expect(TextTheme.current(dark: true, in: engine.themes) == seed.customDarkTheme)

        // macOS 纯 UI 偏好留在 UserDefaults 中未受影响
        #expect(CustomTerminal.saved(in: defaults) == seed.customTerminal)
        #expect(SidebarPresentation.current(in: defaults) == .floating)
        #expect(defaults.integer(forKey: AppAppearance.key) == AppAppearance.dark.rawValue)

        let expansion = SidebarExpansion()
        expansion.load(seed.remoteRepo, defaults: defaults)
        #expect(expansion.binding(for: .tags, filtering: false).wrappedValue)
        #expect(expansion.binding(for: .remote("upstream"), filtering: false).wrappedValue)
    }

    /// 在已迁移的新引擎上执行配置修改与书签 / 按钮增删，以检验不会反向改动旧 `UserDefaults`。
    private func mutateMigratedEngine(
        engine: SpookyEngine,
        fileStore: FilePersistenceStore,
        seed: LegacySeed
    ) throws {
        engine.settings.setAutoFetchInterval(3600)
        engine.appSettings.historyShowGraph = true
        try engine.bookmarks.delete([seed.localBookmarkID])
        try engine.bookmarks.add(RepositoryLocation.local(path: "/tmp/newly-added"))
        try engine.toolbarButtons.remove(seed.toolbarButton.id)
        try engine.toolbarButtons.save(CustomToolbarButton(symbol: "play", name: "New", script: "echo new"))
        ServerLocalLocation.store(.automatic, for: seed.legacyFolderRepo, persistence: fileStore)
    }

    /// 直接以旧版 `UserDefaultsPersistence` 读取隔离偏好域，核对全部存量键完好且旧版读取器立即可读。
    private func verifyRollbackReadability(
        defaults: UserDefaults,
        secrets: InMemorySecretStore,
        seed: LegacySeed
    ) {
        let rollbackPersistence = UserDefaultsPersistence(defaults: defaults)

        #expect(defaults.object(forKey: RepositoryBookmarks.key) != nil)
        #expect(defaults.object(forKey: RepositoryBookmarks.recentsClearedKey) != nil)
        #expect(defaults.object(forKey: UserProfilesStore.key) != nil)
        #expect(defaults.object(forKey: HostingAccounts.key) != nil)
        #expect(defaults.object(forKey: PullRequestAssociations.key) != nil)
        #expect(defaults.object(forKey: ServerLocalLocation.key) != nil)
        #expect(defaults.object(forKey: ServerLocalLocation.legacyKey) != nil)
        #expect(defaults.object(forKey: CustomToolbarButtonStore.key) != nil)

        // 旧版读取器直接从 UserDefaults 读回升级前的原始数据与配置
        let legacyBookmarks = RepositoryBookmarks(defaults: defaults)
        #expect(legacyBookmarks.bookmark(for: seed.localRepo)?.id == seed.localBookmarkID)
        #expect(legacyBookmarks.bookmark(for: seed.remoteRepo)?.id == seed.remoteBookmarkID)
        #expect(legacyBookmarks.recentsCleared == seed.recentsCleared)

        let legacyProfiles = UserProfilesStore(persistence: rollbackPersistence)
        #expect(legacyProfiles.items == [seed.profile])

        let legacyAccounts = HostingAccounts(
            defaults: defaults,
            credentials: KeychainHostingCredentials(secrets: secrets)
        )
        #expect(legacyAccounts.items.map(\.id) == [seed.githubAccount.id, seed.gitlabAccount.id])

        #expect(PullRequestAssociations.load(from: defaults) == [seed.associatedRemoteURL: seed.association])
        #expect(CustomToolbarButtonStore(defaults: defaults).buttons == [seed.toolbarButton])
        #expect(rollbackPersistence.integer(forKey: EngineSettingsKey.autoFetchInterval) == 600)

        let legacyFolders = defaults.dictionary(forKey: ServerLocalLocation.legacyKey) as? [String: String]
        #expect(legacyFolders?[seed.legacyFolderRepo.displayPath] == seed.legacyManualFolder.path)
    }

    /// 跨 `FilePersistenceStore`、`UserDefaults` 与临时钥匙串执行 SSH 主机别名改名并逐项核对。
    private func verifyCrossBoundaryHostAliasRename(
        engine: SpookyEngine,
        fileStore: FilePersistenceStore,
        defaults: UserDefaults,
        seed: LegacySeed
    ) throws {
        let temporaryKeychain = try TemporaryKeychain()
        defer { temporaryKeychain.remove() }

        let keychain = SecurityKeychain(keychain: temporaryKeychain.path)
        let oldService = RemoteCallbackPresenter.keychainService(for: "old-host")
        let newService = RemoteCallbackPresenter.keychainService(for: "new-host")
        try keychain.setPassword("ssh-passphrase", service: oldService, account: "key")

        let renamedRepo = RepositoryLocation.remote(host: "new-host", path: seed.remoteRepo.path)

        HostAliasRecords.rename(
            "old-host",
            to: "new-host",
            bookmarks: engine.bookmarks,
            persistence: fileStore,
            defaults: defaults,
            keychain: keychain
        )

        // FilePersistenceStore 中的全部跨平台记录均同步迁移到 new-host
        #expect(engine.bookmarks.bookmark(for: seed.remoteRepo) == nil)
        #expect(engine.bookmarks.bookmark(for: renamedRepo)?.id == seed.remoteBookmarkID)
        #expect(ServerLocalLocation.stored(for: seed.remoteRepo, persistence: fileStore) == .automatic)
        #expect(
            ServerLocalLocation.stored(for: renamedRepo, persistence: fileStore)
                == .sshfsMount(folder: seed.sshfsFolder)
        )
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: seed.remoteRepo, persistence: fileStore) == nil)
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: renamedRepo, persistence: fileStore) == seed.fetchDate)
        #expect(PullRequestServices.stored(for: seed.remoteRepo, persistence: fileStore) == nil)
        #expect(PullRequestServices.stored(for: renamedRepo, persistence: fileStore) == .gitlab)
        #expect(
            BranchArchiving.isDue(
                for: seed.remoteRepo,
                persistence: fileStore,
                now: seed.archiveCheckDate.addingTimeInterval(60)
            )
        )
        #expect(
            !BranchArchiving.isDue(
                for: renamedRepo,
                persistence: fileStore,
                now: seed.archiveCheckDate.addingTimeInterval(60)
            )
        )
        #expect(WorkingCopyListMode.stored(for: seed.remoteRepo, persistence: fileStore) == .list)
        #expect(WorkingCopyListMode.stored(for: renamedRepo, persistence: fileStore) == .tree)

        // UserDefaults 里的纯 UI 侧边栏展开态与临时钥匙串同步迁移到 new-host
        let migratedExpansion = SidebarExpansion()
        migratedExpansion.load(renamedRepo, defaults: defaults)
        #expect(migratedExpansion.binding(for: .tags, filtering: false).wrappedValue)
        #expect(migratedExpansion.binding(for: .remote("upstream"), filtering: false).wrappedValue)

        let oldExpansion = SidebarExpansion()
        oldExpansion.load(seed.remoteRepo, defaults: defaults)
        #expect(!oldExpansion.binding(for: .tags, filtering: false).wrappedValue)

        #expect(keychain.password(service: oldService, account: "key") == nil)
        #expect(keychain.password(service: newService, account: "key") == "ssh-passphrase")
    }
}
