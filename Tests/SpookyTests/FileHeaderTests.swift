import AppKit
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

/// 文件详情头部的原生控件、目录动作与重命名显示。
@MainActor
struct FileHeaderTests {

    /// 目录历史按字面路径限定提交，合成目录和末尾斜线条目使用同样的入口。
    @Test("目录头部只启用历史并排除目录外提交")
    func directoryActions() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        // 目录里的提交在前，目录外的提交在后
        let path = "文档 [v2]"
        try FileManager.default.createDirectory(at: directory.appending(path: path), withIntermediateDirectories: false)
        try Data("one\n".utf8).write(to: directory.appending(path: path + "/a.txt"))
        try Data("two\n".utf8).write(to: directory.appending(path: path + "/b.txt"))
        _ = try await runner.run(["add", "."])
        _ = try await runner.run(["commit", "-qm", "directory"])

        try Data("outside\n".utf8).write(to: directory.appending(path: "outside.txt"))
        _ = try await runner.run(["add", "."])
        _ = try await runner.run(["commit", "-qm", "outside"])

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()

        // 末尾斜线的目录只启用历史
        let actions = session.workingCopyFileActions(path + "/", entry: nil, isDirectory: true)
        #expect(actions.map(\.enabled) == [false, true, false])
        #expect(actions.map(\.title) == [
            AppLocalization.text("blame.title"),
            AppLocalization.text("fileHistory.title"),
            AppLocalization.text("externalTool.action.diffTool"),
        ])

        actions[1].perform()
        await until { session.fileHistory.totalCount != nil }
        #expect(session.fileHistory.path == path)
        #expect(session.fileHistory.commits.map(\.subject) == ["directory"])

        // 冲突文件不能交给外部 Diff 工具
        let conflict = StatusEntry(kind: .conflicted, path: "conflict.txt")
        #expect(!session.workingCopyFileActions(conflict.path, entry: conflict, isDirectory: false)[2].enabled)

        // 没有提交的目录
        session.showFileHistory("empty/")
        await until { session.fileHistory.totalCount != nil }
        #expect(session.fileHistory.commits.isEmpty)
    }

}
