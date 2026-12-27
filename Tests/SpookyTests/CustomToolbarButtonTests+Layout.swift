import AppKit
import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - CustomToolbarButtonTests + Layout

extension CustomToolbarButtonTests {
    /// 单个自定义工具栏按钮读取当前界面状态变量并组合切换 Diff 视图、侧边栏模式与显隐，
    /// 以及无状态 `toggle`、`show`、`hide`、`toggle-visibility` 在常规与极窄版式下的端到端行为。
    @Test("自定义工具栏按钮支持单按钮切换 Diff 视图、侧边栏模式与显隐并传入状态变量")
    func switchesDiffViewAndSidebar() async throws {
        await StandardPreferences.acquire()
        defer { StandardPreferences.release() }

        let savedDiffView = UserDefaults.standard.object(forKey: DiffViewMode.preferenceKey)
        let framesKey = RepositoryWindowController.splitFramesKey(RepositoryWindowController.repositorySplitName)
        let savedFrames = UserDefaults.standard.object(forKey: framesKey)

        defer {
            UserDefaults.standard.set(savedDiffView, forKey: DiffViewMode.preferenceKey)
            UserDefaults.standard.set(savedFrames, forKey: framesKey)
        }

        UserDefaults.standard.set(DiffViewMode.unified.rawValue, forKey: DiffViewMode.preferenceKey)

        let logDirectory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: logDirectory) }

        let logFile = logDirectory.appending(path: "state.log")
        let buttons = Self.makeLayoutButtons(logFile: logFile)
        let store = CustomToolbarButtonStore(persistence: InMemoryPersistence())

        for button in [buttons.smart, buttons.stateless, buttons.show, buttons.hide] {
            try store.save(button)
        }

        let sidebarDefaults = MemoryDefaults()
        let fixture = try await NavigationTests.makeWindow(
            isolatesToolbar: true,
            toolbarButtons: store,
            sidebarDefaults: sidebarDefaults
        )
        defer { fixture.close() }

        let controller = fixture.controller
        let window = try #require(controller.window)
        window.setFrameAutosaveName("")
        window.setContentSize(NSSize(width: 1200, height: 700))

        // 初始为常规版式的单栏 Diff、固定且显示的侧边栏
        #expect(DiffViewMode.current() == .unified)
        #expect(SidebarPresentation.current(in: sidebarDefaults) == .fixed)
        #expect(controller.overlayContent == nil)
        #expect(controller.isSidebarShown)

        // 点按单按钮脚本来回切换，核对传入的 SPOOKY_* 状态变量
        try await Self.verifyRoundTrip(button: buttons.smart, in: controller, defaults: sidebarDefaults)

        let recordedStates = try String(contentsOf: logFile, encoding: .utf8)
            .split(whereSeparator: \.isNewline)
            .map(String.init)

        #expect(recordedStates == ["unified|fixed|1", "side-by-side|floating|0"])

        // 无状态 toggle 组合在两个方向间来回切换
        try await Self.verifyRoundTrip(button: buttons.stateless, in: controller, defaults: sidebarDefaults)

        // 显式 show / hide 在极窄版式下同样控制浮层侧边栏
        window.setContentSize(NSSize(width: 480, height: 700))
        #expect(controller.layout == .narrow)
        #expect(!controller.isSidebarShown)

        try Self.trigger(buttons.show, in: controller)
        await until { controller.isSidebarShown }

        try Self.trigger(buttons.hide, in: controller)
        await until { !controller.isSidebarShown }
    }
}

// MARK: - Helpers

extension CustomToolbarButtonTests {
    /// 测试用的一组布局切换与显隐控制按钮。
    ///
    /// - Parameter logFile: 单按钮脚本记录环境变量快照的文件路径。
    private static func makeLayoutButtons(logFile: URL) -> (
        smart: CustomToolbarButton,
        stateless: CustomToolbarButton,
        show: CustomToolbarButton,
        hide: CustomToolbarButton
    ) {
        let quotedLog = "'" + logFile.path.replacingOccurrences(of: "'", with: "'\\''") + "'"

        let smart = CustomToolbarButton(
            name: "Toggle Diff Layout",
            script: """
                printf '%s|%s|%s\\n' "$SPOOKY_DIFF_VIEW" "$SPOOKY_SIDEBAR_MODE" "$SPOOKY_SIDEBAR_VISIBLE" >> \(quotedLog)
                if [ "$SPOOKY_DIFF_VIEW" = "side-by-side" ]; then
                  spooky diff-view unified
                  spooky sidebar fixed
                  spooky sidebar show
                else
                  spooky diff-view side-by-side
                  spooky sidebar floating
                  spooky sidebar hide
                fi
                """
        )

        let stateless = CustomToolbarButton(
            name: "Stateless Toggle",
            script: """
                spooky diff-view toggle
                spooky sidebar toggle
                spooky sidebar toggle-visibility
                """
        )

        let show = CustomToolbarButton(name: "Show Sidebar", script: "spooky sidebar show")
        let hide = CustomToolbarButton(name: "Hide Sidebar", script: "spooky sidebar hide")

        return (smart, stateless, show, hide)
    }

    /// 连续两次触发同一个切换按钮，验证 “单栏 + 固定展开 ↔ 两栏 + 悬浮隐藏” 完整往返。
    ///
    /// - Parameters:
    ///   - button: 切换按钮。
    ///   - controller: 仓库窗口控制器。
    ///   - defaults: 窗口使用的侧边栏偏好域。
    private static func verifyRoundTrip(
        button: CustomToolbarButton,
        in controller: RepositoryWindowController,
        defaults: UserDefaults
    ) async throws {
        try trigger(button, in: controller)

        await until {
            DiffViewMode.current() == .sideBySide
                && SidebarPresentation.current(in: defaults) == .floating
                && controller.overlayContent != nil
                && !controller.isSidebarShown
        }

        try trigger(button, in: controller)

        await until {
            DiffViewMode.current() == .unified
                && SidebarPresentation.current(in: defaults) == .fixed
                && controller.overlayContent == nil
                && controller.isSidebarShown
        }
    }

    /// 构造指定按钮对应的工具栏项并立即触发执行。
    ///
    /// - Parameters:
    ///   - button: 要触发的自定义按钮。
    ///   - controller: 所在仓库窗口控制器。
    private static func trigger(
        _ button: CustomToolbarButton,
        in controller: RepositoryWindowController
    ) throws {
        let item = try #require(
            controller.makeCustomButtonItem(RepositoryToolbar.identifier(of: button))
        )
        controller.runCustomButton(item)
    }
}
