import AppKit
import Foundation
import SpookyDomain
import SpookyServices
import SwiftUI
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - DeveloperMenuTests

/// Developer 菜单：General 页的勾选决定它是否出现在主菜单；Reset 先询问、只删设置并保留用户的数据，Clear 什么都不留；
/// 关掉 Auto-Reload Repository 后文件监听与轮询不再刷新仓库。
@MainActor
struct DeveloperMenuTests {

    /// Reset 之后只剩书签、身份档案、托管账号、账号关联与服务器仓库的本机位置，设置都回到默认；Clear 之后整个域都空了。
    @Test("Reset 保留数据，Clear 全部删掉")
    func resetAndClear() throws {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.developer." + UUID().uuidString)

        let domain = directory.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: domain))

        defer { try? FileManager.default.removeItem(at: directory) }

        for key in DeveloperPreferences.dataKeys {
            defaults.set(Data("[]".utf8), forKey: key)
        }

        defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)
        defaults.set(AppAppearance.dark.rawValue, forKey: AppAppearance.key)
        defaults.set(["/tmp/仓 库": 1.0], forKey: BranchArchiving.lastCheckKey)

        DeveloperPreferences.removeValues(in: domain, of: defaults, keepingData: true)

        let kept = defaults.persistentDomain(forName: domain) ?? [:]

        #expect(Set(kept.keys) == Set(DeveloperPreferences.dataKeys))
        #expect(defaults.object(forKey: AppAppearance.key) == nil)
        #expect(defaults.object(forKey: BranchArchiving.lastCheckKey) == nil)
        #expect(!defaults.bool(forKey: DeveloperPreferences.showsMenuKey))

        DeveloperPreferences.removeValues(in: domain, of: defaults, keepingData: false)

        #expect(defaults.persistentDomain(forName: domain)?.isEmpty ?? true)
        #expect(DeveloperPreferences.dataKeys.allSatisfy { defaults.object(forKey: $0) == nil })
    }

    /// Reset User Defaults 先以确认对话框询问：说明保留哪些数据，Reset 是主按钮；选 Cancel 不执行，选 Reset 才执行。
    @Test("Reset 先询问，Cancel 时不执行")
    func resetConfirmation() async throws {
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 600, height: 400),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )

        window.isReleasedWhenClosed = false

        defer { window.close() }

        for confirms in [false, true] {
            let answer = Task { await SpookyApplicationController.confirmResetUserDefaults(in: window) }

            let sheet = try await PromptDialogTests.attachedSheet(of: window)
            let hosting = sheet.contentViewController as? NSHostingController<DialogWindowContent<ConfirmationDialog>>
            let dialog = try #require(hosting?.rootView.content)

            // 标题与说明来自资源，Reset 是主按钮
            #expect(dialog.title == AppLocalization.text("developer.resetUserDefaults.title"))
            #expect(dialog.message == AppLocalization.text("developer.resetUserDefaults.message"))
            #expect(dialog.submitTitle == AppLocalization.text("developer.resetUserDefaults.confirm"))
            #expect(dialog.cancelTitle == AppLocalization.text("action.cancel"))

            // 照这一轮的选择走对话框的取消或主按钮：Cancel 不执行，Reset 才执行
            dialog.close()

            if confirms {
                dialog.submit(false)
            } else {
                dialog.cancel(false)
            }

            #expect(await answer.value == confirms)
        }
    }
}

// MARK: - Dual-Store Reset & Clear

extension DeveloperMenuTests {
    /// 隔离偏好域与跨平台文件存储联合测试夹具。
    private struct DualStoreFixture {
        /// 测试仓库位置。
        let repo: RepositoryLocation

        /// 书签文件夹标识。
        let folderID: Bookmark.ID

        /// 仓库书签标识。
        let repoBookmarkID: Bookmark.ID

        /// 最近打开列表清空时间。
        let recentsCleared: Date

        /// 维护检查与获取时间戳。
        let timestamp: Date

        /// 提交人身份档案。
        let profile: UserProfile

        /// 托管服务账号。
        let account: HostingAccount

        /// 手动关联远端地址。
        let associatedRemoteURL: String

        /// 手动关联记录。
        let association: PullRequestAssociation

        /// 服务器本机位置。
        let serverLocation: ServerLocalLocation

        /// 自定义工具栏按钮。
        let button: CustomToolbarButton

        /// 自定义终端配置。
        let terminal: CustomTerminal
    }

    /// `Reset User Defaults` 仅保留 `DeveloperPreferences.dataKeys` 与跨平台用户数据、重置全部设置与仓库态；
    /// `Clear User Defaults` 同时清空偏好域与跨平台文件存储中的设置及全部用户数据，重启后均保持一致。
    @Test("Reset 与 Clear 协同 UserDefaults 与 FilePersistenceStore 及引擎重载")
    func resetAndClearCoordinateUserDefaultsAndFilePersistence() throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.developer.dual.\(UUID().uuidString)", directoryHint: .isDirectory)

        let supportDir = root.appending(path: "Support", directoryHint: .isDirectory)
        let cachesDir = root.appending(path: "Caches", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: supportDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cachesDir, withIntermediateDirectories: true)

        let domain = root.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: domain))

        defer {
            defaults.removePersistentDomain(forName: domain)
            try? FileManager.default.removeItem(at: root)
        }

        let secrets = InMemorySecretStore()
        let fileStore = FilePersistenceStore(
            applicationSupportDirectory: supportDir,
            cachesDirectory: cachesDir
        )
        let engine = SpookyEngine(persistence: fileStore, secrets: secrets)
        defer { engine.core.close() }

        let fixture = try populateDualStore(
            defaults: defaults,
            fileStore: fileStore,
            engine: engine
        )

        // 1. Reset User Defaults（keepingData: true）+ 引擎重载
        DeveloperPreferences.removeValues(
            in: domain,
            of: defaults,
            keepingData: true,
            persistence: fileStore
        )
        engine.reloadAfterPreferencesReset()

        verifyUserDefaultsAfterReset(domain: domain, defaults: defaults, fixture: fixture)
        verifyEngineAfterReset(engine: engine, fileStore: fileStore, fixture: fixture)

        // 重启后重新从磁盘加载，核对 Reset 结果持久化一致
        let resetReopenedStore = FilePersistenceStore(
            applicationSupportDirectory: supportDir,
            cachesDirectory: cachesDir
        )
        let resetReopenedEngine = SpookyEngine(persistence: resetReopenedStore, secrets: secrets)
        defer { resetReopenedEngine.core.close() }

        verifyEngineAfterReset(engine: resetReopenedEngine, fileStore: resetReopenedStore, fixture: fixture)

        // 2. Clear User Defaults（keepingData: false）+ 引擎重载
        DeveloperPreferences.removeValues(
            in: domain,
            of: defaults,
            keepingData: false,
            persistence: fileStore
        )
        engine.reloadAfterPreferencesReset()

        #expect(defaults.persistentDomain(forName: domain)?.isEmpty ?? true)
        verifyEngineAfterClear(engine: engine, fileStore: fileStore, fixture: fixture)

        // 重启后重新从磁盘加载，核对 Clear 结果彻底清空
        let clearedReopenedStore = FilePersistenceStore(
            applicationSupportDirectory: supportDir,
            cachesDirectory: cachesDir
        )
        let clearedReopenedEngine = SpookyEngine(persistence: clearedReopenedStore, secrets: secrets)
        defer { clearedReopenedEngine.core.close() }

        verifyEngineAfterClear(engine: clearedReopenedEngine, fileStore: clearedReopenedStore, fixture: fixture)
    }

    /// 向隔离 `UserDefaults` 与 `FilePersistenceStore` / `SpookyEngine` 写入全量设置、仓库态与用户数据。
    private func populateDualStore(
        defaults: UserDefaults,
        fileStore: FilePersistenceStore,
        engine: SpookyEngine
    ) throws -> DualStoreFixture {
        let repo = RepositoryLocation.remote(host: "srv-dual", path: "/srv/dual-app")
        let recentsCleared = Date(timeIntervalSince1970: 1_700_000_000)
        let timestamp = Date(timeIntervalSince1970: 1_700_000_600)

        // 填充 UserDefaults 中的保留数据键（含回滚键、终端、侧边栏呈现方式）与非保留 UI 偏好
        for key in DeveloperPreferences.dataKeys {
            defaults.set(Data("[]".utf8), forKey: key)
        }

        let terminal = CustomTerminal(
            application: "/Applications/Ghostty.app",
            program: "/Applications/Ghostty.app/Contents/MacOS/ghostty",
            local: CustomTerminal.Launch(method: .openDirectory, arguments: ""),
            remote: CustomTerminal.Launch(method: .runProgram, arguments: "-e {command}")
        )
        terminal.save(in: defaults)
        defaults.set(SidebarPresentation.floating.rawValue, forKey: SidebarPresentation.key)
        defaults.set(AppAppearance.dark.rawValue, forKey: AppAppearance.key)
        defaults.set(true, forKey: DeveloperPreferences.showsMenuKey)

        let expansion = SidebarExpansion()
        expansion.load(repo, defaults: defaults)
        expansion.expand(groups: [.tags], nodes: [.remote("upstream")])

        // 填充 Rust FilePersistenceStore 中的核心设置、应用设置、主题、本机执行偏好与仓库态
        engine.settings.setAutoFetchInterval(300)
        engine.settings.setInteger(500, forKey: EngineSettingsKey.historyPageSize)
        engine.settings.setBool(false, forKey: EngineSettingsKey.autoReloadRepository)
        engine.appSettings.historyShowGraph = false
        engine.appSettings.historyAutoExpand = 12

        try engine.themes.installDefaultThemes()
        _ = try engine.themes.create(named: "Dual Light", dark: false)
        _ = try engine.themes.create(named: "Dual Dark", dark: true)

        engine.executionPreferences.setUsesLoginShell(false)
        engine.executionPreferences.selectGitExecutable("/opt/homebrew/bin/git")
        engine.executionPreferences.saveCustomVariables([
            CustomEnvironmentVariable(name: "FOO", value: "bar"),
        ])

        let folderID = engine.bookmarks.addFolder(named: "Dual Folder")
        let repoBookmarkID = engine.bookmarks.add(repo, into: folderID)
        engine.bookmarks.clearRecentlyOpened(at: recentsCleared)
        engine.core.worktrees.setExpanded(repoBookmarkID, true)

        BranchArchiving.recordCheck(for: repo, persistence: fileStore, now: timestamp)
        RemoteFetchTimes.record("origin", in: repo, at: timestamp, persistence: fileStore)
        PullRequestServices.store(.github, for: repo, persistence: fileStore)

        // 填充必须跨 Reset 保留的全部跨平台用户数据
        let profile = try engine.userProfiles.save(
            UserProfile(title: "Work", name: "Alice", email: "alice@example.com", signingKey: "SIGN-01")
        )
        let account = try engine.accounts.save(
            HostingUser(username: "rakuyo", name: "Rakuyo"),
            on: .github,
            authentication: .personalAccessToken,
            token: "ghp_dual_token"
        )
        let associatedRemoteURL = "https://mirror.example.com/org/dual.git"
        let association = PullRequestAssociation(account: account.id, project: "org/dual")
        PullRequestAssociations.set(association, for: associatedRemoteURL, in: fileStore)

        let serverLocation = ServerLocalLocation.chosenFolder(URL(filePath: "/tmp/mounts/dual"))
        ServerLocalLocation.store(serverLocation, for: repo, persistence: fileStore)

        let button = CustomToolbarButton(symbol: "hammer", name: "Test", script: "echo test")
        engine.toolbarButtons.save(button)

        return DualStoreFixture(
            repo: repo,
            folderID: folderID,
            repoBookmarkID: repoBookmarkID,
            recentsCleared: recentsCleared,
            timestamp: timestamp,
            profile: profile,
            account: account,
            associatedRemoteURL: associatedRemoteURL,
            association: association,
            serverLocation: serverLocation,
            button: button,
            terminal: terminal
        )
    }

    /// 核对 Reset 后 `UserDefaults` 仅保留 `DeveloperPreferences.dataKeys`，其余 UI 偏好已清除。
    private func verifyUserDefaultsAfterReset(
        domain: String,
        defaults: UserDefaults,
        fixture: DualStoreFixture
    ) {
        let kept = defaults.persistentDomain(forName: domain) ?? [:]

        #expect(Set(kept.keys) == Set(DeveloperPreferences.dataKeys))
        #expect(CustomTerminal.saved(in: defaults) == fixture.terminal)
        #expect(SidebarPresentation.current(in: defaults) == .floating)
        #expect(defaults.object(forKey: AppAppearance.key) == nil)
        #expect(defaults.object(forKey: DeveloperPreferences.showsMenuKey) == nil)
        #expect(defaults.object(forKey: SidebarExpansion.storageKey) == nil)
    }

    /// 核对 Reset 后设置、主题选择、执行偏好与仓库态全部归位，全部跨平台用户数据 100% 保留。
    private func verifyEngineAfterReset(
        engine: SpookyEngine,
        fileStore: FilePersistenceStore,
        fixture: DualStoreFixture
    ) {
        #expect(engine.settings.current.autoFetchInterval == EngineSettings.defaultAutoFetchInterval)
        #expect(engine.settings.current.historyPageSize == EngineSettings.defaultHistoryPageSize)
        #expect(engine.settings.current.autoReloadsRepository)
        #expect(engine.appSettings.historyShowGraph)
        #expect(engine.appSettings.historyAutoExpand == 0)
        #expect(engine.themes.lightThemeID == nil)
        #expect(engine.themes.darkThemeID == nil)
        #expect(engine.executionPreferences.usesLoginShell)
        #expect(engine.executionPreferences.gitExecutable == LocalExecutionSettings.defaultGitExecutable)
        #expect(engine.executionPreferences.customVariables.isEmpty)

        #expect(
            BranchArchiving.isDue(
                for: fixture.repo,
                persistence: fileStore,
                now: fixture.timestamp.addingTimeInterval(60)
            )
        )
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: fixture.repo, persistence: fileStore) == nil)
        #expect(PullRequestServices.stored(for: fixture.repo, persistence: fileStore) == nil)
        #expect(!engine.core.worktrees.isExpanded(fixture.repoBookmarkID))

        // 书签与清空时间、身份档案、托管账号、PR 关联、服务器本机位置、自定义按钮均完整保留
        #expect(engine.bookmarks.bookmark(fixture.folderID)?.name == "Dual Folder")
        #expect(engine.bookmarks.bookmark(for: fixture.repo)?.id == fixture.repoBookmarkID)
        #expect(engine.bookmarks.recentsCleared == fixture.recentsCleared)
        #expect(engine.userProfiles.items == [fixture.profile])
        #expect(engine.accounts.items.map(\.id) == [fixture.account.id])
        #expect(PullRequestAssociations.load(from: fileStore) == [fixture.associatedRemoteURL: fixture.association])
        #expect(ServerLocalLocation.stored(for: fixture.repo, persistence: fileStore) == fixture.serverLocation)
        #expect(engine.toolbarButtons.buttons == [fixture.button])
    }

    /// 核对 Clear 后跨平台配置与全部用户数据彻底清空。
    private func verifyEngineAfterClear(
        engine: SpookyEngine,
        fileStore: FilePersistenceStore,
        fixture: DualStoreFixture
    ) {
        #expect(engine.settings.current.autoFetchInterval == EngineSettings.defaultAutoFetchInterval)
        #expect(engine.appSettings.historyShowGraph)
        #expect(engine.themes.lightThemeID == nil)
        #expect(engine.themes.darkThemeID == nil)
        #expect(!engine.core.worktrees.isExpanded(fixture.repoBookmarkID))
        #expect(engine.bookmarks.items.isEmpty)
        #expect(engine.bookmarks.recentsCleared == nil)
        #expect(engine.userProfiles.items.isEmpty)
        #expect(engine.accounts.items.isEmpty)
        #expect(PullRequestAssociations.load(from: fileStore).isEmpty)
        #expect(ServerLocalLocation.stored(for: fixture.repo, persistence: fileStore) == .automatic)
        #expect(engine.toolbarButtons.buttons.isEmpty)
    }
}
