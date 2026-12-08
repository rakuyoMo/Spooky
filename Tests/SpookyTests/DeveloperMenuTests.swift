import AppKit
import Foundation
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

}
