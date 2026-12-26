import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

/// 文件历史、原文与 Blame 的会话状态：入口切换视图、跟随 HEAD、回到提交、恢复与 Unicode 路径。
@MainActor
struct FileViewsTests {
    /// 测试独占的临时目录。
    static func temporaryDirectory() throws -> URL {
        let directory = FileManager.default.temporaryDirectory.appending(path: "spooky-file-views-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        return directory
    }

    /// 忽略系统与用户的全局配置，提交身份只写入仓库本地配置。
    ///
    /// - Parameter allowsFileSubmodules: 允许子模块经 file 协议克隆本机路径；Git 默认不许，只能经命令级的配置打开。
    static func initializeRepository(
        at location: RepositoryLocation,
        allowsFileSubmodules: Bool = false
    ) async throws -> GitRunner {
        let runner = GitRunner(
            location: location,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_COUNT": allowsFileSubmodules ? "1" : nil,
                "GIT_CONFIG_KEY_0": allowsFileSubmodules ? "protocol.file.allow" : nil,
                "GIT_CONFIG_VALUE_0": allowsFileSubmodules ? "always" : nil,
            ]),
            transport: TransportRuntime(localTrash: MacLocalTrashPort())
        )

        try await RepositoryTemplate.create(at: URL(filePath: location.path, directoryHint: .isDirectory))

        return runner
    }

    /// 跟随 HEAD 的 Blame 在提交后重读；选定的版本不随 HEAD 变化。
    @Test("Blame 跟随 HEAD，恢复到某个版本需要确认")
    func blameFollowsHead() async throws {
        let directory = try Self.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await Self.initializeRepository(at: location)
        let file = directory.appending(path: "a [*].txt")
        try Data("one\n".utf8).write(to: file)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "first"])
        let first = try await RepositoryReferences(runner: runner).resolve("HEAD")

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()

        session.showFile("a [*].txt", at: nil, mode: .blame)
        #expect(session.activeView == .fileContent)
        await until { session.fileContent.blame != nil }
        #expect(session.fileContent.blameLines == ["one"])
        #expect(session.fileContent.contributors?.map(\.name) == ["Spooky Test"])

        // 提交新的一行后完整刷新，Blame 读取新的 HEAD
        try Data("one\ntwo\n".utf8).write(to: file)
        _ = try await runner.run(["commit", "-q", "-a", "-m", "second"])
        session.refresh(full: true)
        await session.waitForRefresh()
        await until { session.fileContent.blame?.lines == ["one", "two"] }
        #expect(Set(session.fileContent.blame?.groups.map(\.commitID) ?? []).count == 2)

        // 恢复到第一个版本：确认说明写出文件与仓库位置，确认后才写入
        var confirmation: (message: String, action: () -> Void)? = nil
        session.onConfirm = { confirmation = ($0.message, $0.action) }
        session.restoreFile("a [*].txt", at: first)

        let confirm = try #require(confirmation)
        #expect(confirm.message.contains("a [*].txt"))
        #expect(confirm.message.contains(directory.path))
        #expect(try Data(contentsOf: file) == Data("one\ntwo\n".utf8))

        confirm.action()
        await session.writeTask?.value
        #expect(try Data(contentsOf: file) == Data("one\n".utf8))
    }

    /// 在新的滚动视图里显示全部行，返回标尺按当前偏好取的初始宽度。
    private func ruleThickness(lines: [String], style: FileTextStyle) -> CGFloat {
        let rendering = TextStyle(theme: TextTheme.builtin[0], tabWidth: 4, showsInvisibles: false)
        let document = FileTextDocumentView.make()
        let scroll = NSScrollView()
        scroll.documentView = document
        document.show(lines, source: lines.joined(separator: "\n"), style: style, rendering: rendering, spans: nil)

        let gutter = FileGutterView(scrollView: scroll, document: document)
        gutter.update(lineCount: lines.count)
        return gutter.ruleThickness
    }
}
