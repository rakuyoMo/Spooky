import Foundation
import SpookyDomain
import Testing

@testable import Spooky

// MARK: - ThemeStoreTests

/// 主题存储的 `@Observable` 同步、`TextTheme.current(dark:in:)` 零 FFI 读取、`UserDefaults` 往返与 `UserProfilesStore` 桥接。
/// 重名冲突解决、旧版默认主题退役与导入错误分类由 Rust `crates/spooky-core/src/engine/tests.rs` 承担。
@MainActor
struct ThemeStoreTests {
    /// `@Observable` 主题存储新建、更新与删除同步刷新 `themes`、`lightThemeID`、`darkThemeID`，且 `TextTheme.current` 正确返回。
    @Test("@Observable 主题存储同步与 UserDefaults 持久化往返")
    func observableSyncAndPersistence() throws {
        let root = try Self.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let store = try Self.store(in: root)
        let theme = try store.create(named: "New Theme", dark: false)

        #expect(TextTheme.current(dark: false, in: store) == theme)

        try store.update(theme.id) {
            $0.fontName = "Monaco"
            $0.fontSize = 13
        }

        let updated = TextTheme.current(dark: false, in: store)
        #expect(updated.fontName == "Monaco" && updated.fontSize == 13)

        let reopened = try Self.store(in: root)
        #expect(TextTheme.current(dark: false, in: reopened) == updated)

        try reopened.delete(theme.id)
        #expect(reopened.lightThemeID == nil)
        #expect(TextTheme.current(dark: false, in: reopened) == TextTheme.builtin[0])
    }

    /// `UserProfilesStore` 经无头引擎读写与判重，不直接读写 `@AppStorage`。
    @Test("UserProfilesStore 无 @AppStorage 增删改查与判重")
    func userProfilesStoreCRUD() throws {
        let persistence = InMemoryPersistence()
        let store = UserProfilesStore(persistence: persistence)

        let first = try store.save(UserProfile(title: "  Work  ", name: "Alice", email: "alice@example.com"))
        #expect(first.title == "Work")
        #expect(store.items == [first])

        let dupTitle = UserProfile(title: "Work ", name: "Bob", email: "bob@example.com")
        #expect(store.duplicate(of: dupTitle) == .title)
        #expect(throws: UserProfileSaveError.duplicateTitle) {
            try store.save(dupTitle)
        }

        let reloaded = UserProfilesStore(persistence: persistence)
        #expect(reloaded.items == [first])

        try reloaded.delete(first.id)
        #expect(reloaded.items.isEmpty)
    }

    /// 无事件总线的两个 `ThemeStore` 共享同一目录时，跨实例删除并同名重建后触发冲突，
    /// `update`、`rename(from:to:)` 与 `delete(_:)` 抛出 `.conflict` 时须立即刷新 `@Observable` 快照。
    @Test("无事件总线的 ThemeStore 冲突抛错时立即刷新 @Observable 快照")
    func conflictRefreshesObservableSnapshotImmediatelyWithoutEventBus() throws {
        let root = try Self.makeRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let themesDir = Self.themes(root)
        let persistenceA = InMemoryPersistence()
        let persistenceB = InMemoryPersistence()

        // 1. update 冲突时立即同步最新主题列表（含 id2，不再含 id1）。
        do {
            let storeA = ThemeStore(directory: themesDir, persistence: persistenceA)
            let storeB = ThemeStore(directory: themesDir, persistence: persistenceB)

            let created1 = try storeA.create(named: "Nord", dark: true)
            storeB.reload()
            try storeB.delete(created1.id)
            let created2 = try storeB.create(named: "Nord", dark: true)
            #expect(created1.id != created2.id)

            #expect(throws: ThemeStoreError.conflict) {
                try storeA.update(created1.id) {
                    $0.fontSize = 16
                }
            }

            #expect(
                storeA.themes.contains { $0.id == created2.id },
                "storeA.themes must immediately contain replacement id2 after update conflict without manual reload"
            )
            #expect(
                !storeA.themes.contains { $0.id == created1.id },
                "storeA.themes must no longer contain stale id1 after update conflict"
            )
        }

        // 2. rename(from:to:) 冲突时立即同步最新主题列表。
        do {
            let storeA = ThemeStore(directory: themesDir, persistence: persistenceA)
            let storeB = ThemeStore(directory: themesDir, persistence: persistenceB)

            let currentNord = try #require(storeA.themes.first { $0.name == "Nord" })
            try storeB.delete(currentNord.id)
            let replacedNord = try storeB.create(named: "Nord", dark: true)

            #expect(throws: ThemeStoreError.conflict) {
                try storeA.rename(from: currentNord, to: "Nord Renamed")
            }

            #expect(
                storeA.themes.contains { $0.id == replacedNord.id },
                "storeA.themes must immediately contain replacement theme after rename conflict"
            )
            #expect(!storeA.themes.contains { $0.id == currentNord.id })
        }

        // 3. delete(_:) 冲突时立即同步最新主题列表。
        do {
            let storeA = ThemeStore(directory: themesDir, persistence: persistenceA)
            let storeB = ThemeStore(directory: themesDir, persistence: persistenceB)

            let currentNord = try #require(storeA.themes.first { $0.name == "Nord" })
            try storeB.delete(currentNord.id)
            let replacedNord = try storeB.create(named: "Nord", dark: true)

            #expect(throws: ThemeStoreError.conflict) {
                try storeA.delete(currentNord)
            }

            #expect(
                storeA.themes.contains { $0.id == replacedNord.id },
                "storeA.themes must immediately contain replacement theme after delete conflict"
            )
            #expect(!storeA.themes.contains { $0.id == currentNord.id })
        }
    }
}

// MARK: - Helpers

extension ThemeStoreTests {
    /// 新建一个临时目录，测试结束时由调用方删除。
    static func makeRoot() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appending(path: "spooky-themes-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        return root
    }

    /// 临时目录里的 Themes 目录。
    static func themes(_ root: URL) -> URL {
        root.appending(path: "Themes", directoryHint: .isDirectory)
    }

    /// 使用临时目录里的 Themes 目录与偏好文件的存储；偏好以文件路径作 suite 名，随目录删除。
    static func store(in root: URL) throws -> ThemeStore {
        let defaults = try #require(UserDefaults(suiteName: root.appending(path: "defaults").path))
        return ThemeStore(directory: themes(root), defaults: defaults)
    }
}
