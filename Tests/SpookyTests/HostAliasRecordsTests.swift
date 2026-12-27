import Foundation
import SpookyDomain
import SpookyMacAdapters
import Testing
import TestSupport

@testable import Spooky

// MARK: - HostAliasRecordsTests

/// 主机别名改名在 macOS 适配器上的集成：同步迁移 `RepositoryBookmarks`、`SecurityKeychain` 临时钥匙串与纯 UI 侧边栏展开态。
/// 全部六项强类型字典与 Windows 盘符隔离由 Rust `crates/spooky-core/src/engine/tests.rs` 承担。
@MainActor
struct HostAliasRecordsTests {
    /// 改名后 `RepositoryBookmarks`、`SecurityKeychain` 与 `SidebarExpansion` 均切到新别名，且本机仓库保持不变。
    @Test("macOS 钥匙串、书签与侧边栏展开态随主机别名迁移")
    func renameMacAdapters() throws {
        let temporary = try TemporaryKeychain()
        defer { temporary.remove() }

        let keychain = SecurityKeychain(keychain: temporary.path)
        let defaults = MemoryDefaults()
        let bookmarks = RepositoryBookmarks(defaults: defaults)

        let app = RepositoryLocation.remote(host: "b", path: "/srv/应用 app")
        let local = RepositoryLocation.local(path: "/tmp/b:repo")
        let renamedApp = RepositoryLocation.remote(host: "new", path: "/srv/应用 app")

        try bookmarks.add(app)
        try bookmarks.add(local)
        bookmarks.markMissing(app)

        for repository in [app, local] {
            let expansion = SidebarExpansion()
            expansion.load(repository, defaults: defaults)
            expansion.expand(groups: [.tags], nodes: [])
        }

        let oldService = RemoteCallbackPresenter.keychainService(for: "b")
        let newService = RemoteCallbackPresenter.keychainService(for: "new")
        try keychain.setPassword("secret", service: oldService, account: "password")

        HostAliasRecords.rename("b", to: "new", bookmarks: bookmarks, defaults: defaults, keychain: keychain)

        #expect(bookmarks.repositories.compactMap(\.location) == [renamedApp, local])
        #expect(!bookmarks.isMissing(renamedApp))
        #expect(keychain.password(service: newService, account: "password") == "secret")
        #expect(keychain.password(service: oldService, account: "password") == nil)

        let migratedExpansion = SidebarExpansion()
        migratedExpansion.load(renamedApp, defaults: defaults)
        #expect(migratedExpansion.binding(for: .tags, filtering: false).wrappedValue)
    }
}
