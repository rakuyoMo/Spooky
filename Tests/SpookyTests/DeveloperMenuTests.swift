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
