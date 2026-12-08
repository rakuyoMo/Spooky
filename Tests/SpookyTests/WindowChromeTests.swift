import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - WindowChromeTests

/// 仓库窗口的工具栏、窗口标题、标签页与启动窗口。
@MainActor
struct WindowChromeTests {

    /// 只关闭仓库时句柄继续收设置事件；关闭整扇窗口时结束该句柄的事件流。
    @Test("关窗时释放仓库引擎句柄")
    func closesRepositoryHandleWithWindow() async throws {
        let fixture = try await NavigationTests.makeCoordinator()
        defer { fixture.close() }

        let controller = fixture.coordinator.makeWindow()
        let window = try #require(controller.window)
        controller.display(fixture.location)
        controller.closeRepository()

        let handle = controller.session.engineHandle
        var events = handle.events().makeAsyncIterator()
        let settings = controller.session.engine.settings

        // 返回管理页后，窗口仍能用同一个句柄接收配置并切换仓库
        settings.setFetchesOnEnter(!settings.current.fetchesOnEnter)
        #expect(await events.next() == .settingsChanged(settings.current))

        // 关窗后再改一次配置。旧句柄若仍订阅，会多收到一条设置事件
        window.close()
        settings.setFetchesOnEnter(!settings.current.fetchesOnEnter)

        let closed = RepositoryEngineEvent.closed(generation: handle.generation)
        let settingsChanged = RepositoryEngineEvent.settingsChanged(settings.current)
        var event = await events.next()

        while let current = event, current != closed, current != settingsChanged {
            event = await events.next()
        }

        try #require(event == closed)
        #expect(await events.next() == nil)
    }

}
