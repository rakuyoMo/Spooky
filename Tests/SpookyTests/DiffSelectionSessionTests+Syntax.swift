import AppKit
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

extension DiffSelectionSessionTests {
    /// 初次打开等着色再显示正文；保留同一宿主换快照时，着色跟随新正文。
    @Test("新快照在同一宿主重启语法任务")
    func syntaxReload() async throws {
        await StandardPreferences.acquire()
        defer { StandardPreferences.release() }

        _ = NSApplication.shared

        // 本测试打开语法着色，结束时还原
        let defaults = UserDefaults.standard
        let saved = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
        var arguments = saved
        arguments[TextPreferences.syntaxColoringKey] = true
        arguments[TextPreferences.diffSyntaxColoringKey] = true
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        defer { defaults.setVolatileDomain(saved, forName: UserDefaults.argumentDomain) }

        let fixture = try await UndoSessionTests.Fixture()
        defer { fixture.remove() }

        let url = fixture.directory.appending(path: "code.swift")
        try Data("let base = 0\n".utf8).write(to: url)
        _ = try await fixture.runner.run(["add", "--all"])
        _ = try await fixture.runner.run(["commit", "-qm", "code"])
        try Data("let answer = 1\n".utf8).write(to: url)
        await fixture.refresh()

        let session = fixture.session
        let entry = try #require(session.status?.entries.first { $0.path == "code.swift" })
        session.selectedID = StatusRowID(path: entry.path, kind: entry.kind)
        await until { !session.isLoadingDiff && session.diffSnapshot?.diff != nil }

        // 显示用的会话经闸门读全文，着色任务可以停在读取上；闸门与脚本放在仓库之外，它们的变化不触发刷新
        let first = try #require(session.diffSnapshot)
        let tools = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: tools) }

        let gate = try ProcessGate(in: tools)
        defer { gate.release() }

        let runner = try gatedRunner(fixture, gate: gate, tools: tools)
        let display = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        display.display(fixture.location)
        defer { display.close() }

        // 拦住首次全文读取，确认这时没有创建会先显示纯色的正文。
        try gate.arm()
        let host = NSHostingView(
            rootView: DiffContentView(session: display, snapshot: first, diff: try #require(first.diff))
        )

        host.frame = NSRect(x: 0, y: 0, width: 700, height: 500)
        host.layoutSubtreeIfNeeded()
        await gate.arrival()
        #expect(DiffHeaderTests().descendants(DiffHunkTextContainer.self, in: host).isEmpty)
        gate.release()

        await waitForColor("keyword", in: host)

        // 换成新快照：着色跟随新正文，选择的版本不变
        let revision = session.diffSelections.revision
        try Data("/* a comment */\n".utf8).write(to: url)
        session.loadDiff()
        await until { !session.isLoadingDiff && session.diffSnapshot?.fingerprint != first.fingerprint }

        let second = try #require(session.diffSnapshot)
        #expect(session.diffSelections.revision == revision)
        #expect(
            DiffContentView.SyntaxKey(fingerprint: first.fingerprint, enabled: true)
                != DiffContentView.SyntaxKey(fingerprint: second.fingerprint, enabled: true)
        )

        host.rootView = DiffContentView(session: display, snapshot: second, diff: try #require(second.diff))
        await waitForColor("comment", in: host)

        // 旧全文已读完但尚未返回时换快照，新任务结果不能再被旧着色覆盖
        try Data("let answer = 1\n".utf8).write(to: url)
        try gate.arm()
        host.rootView = DiffContentView(session: display, snapshot: first, diff: try #require(first.diff))
        host.layoutSubtreeIfNeeded()
        await gate.arrival()

        try Data("/* a comment */\n".utf8).write(to: url)
        host.rootView = DiffContentView(session: display, snapshot: second, diff: try #require(second.diff))
        host.layoutSubtreeIfNeeded()
        gate.release()

        await waitForColor("comment", in: host)
        await DiffHeaderTests().settle(host)
        await waitForColor("comment", in: host)
        #expect(host.window == nil)

        await display.shutdown()
    }

    /// 查看真实新增行的首字颜色，等待生产语法任务更新原生文本存储。
    private func waitForColor(_ key: String, in host: NSHostingView<some View>) async {
        let helper = DiffHeaderTests()

        await until {
            host.layoutSubtreeIfNeeded()

            guard
                let view = helper.descendants(DiffHunkTextContainer.self, in: host).first,
                let row = view.content?.rows.first(where: { $0.line.prefix == 43 }),
                let storage = view.document.textStorage,
                let expected = view.style?.theme.colors[key]?.calibratedNSColor
            else { return false }

            let color = storage.attribute(
                .foregroundColor,
                at: row.range.location,
                effectiveRange: nil
            ) as? NSColor

            return color == expected
        }
    }
}
