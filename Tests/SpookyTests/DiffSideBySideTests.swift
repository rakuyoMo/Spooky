import AppKit
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - DiffSideBySideTests

/// 两栏视图与单栏共用同一份补丁行：视图只换排法，偏好、行选择与复制都不能因此指向别的行。
@MainActor
struct DiffSideBySideTests {
    /// 字体测量先建立 AppKit 应用环境，定向运行不依赖其它套件的初始化顺序。
    init() {
        _ = NSApplication.shared
    }

    /// 升级前没有这个偏好的用户保持单栏；偏好里的值认不出时同样回到单栏，不会让 Diff 无法显示。
    @Test("视图偏好的默认值与非法值")
    func viewModePreference() throws {
        let name = "spooky-diff-view-mode-" + UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: name))

        defer { defaults.removePersistentDomain(forName: name) }

        #expect(DiffViewMode.current(in: defaults) == .unified)

        defaults.set("sideBySide", forKey: DiffViewMode.preferenceKey)
        #expect(DiffViewMode.current(in: defaults) == .sideBySide)

        for invalid in ["split", ""] as [Any] + [1] {
            defaults.set(invalid, forKey: DiffViewMode.preferenceKey)
            #expect(DiffViewMode.current(in: defaults) == .unified)
        }
    }
}
