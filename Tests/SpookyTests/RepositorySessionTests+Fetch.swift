import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

/// 跳过对话框的获取所用的选项与清理结果，以及添加远端后随即获取。
extension RepositorySessionTests {

    /// 添加远端成功后随即获取它，Repository 页记添加、Remote 页记获取；
    /// 地址连得上而获取失败时远端仍在，获取的记录如实失败并报告错误，添加不重复。
    @Test("添加远端后获取，获取失败时远端保留")
    func addRemoteThenFetch() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let (runner, other) = try await makeSyncRepository(in: directory)
        let activities = RepositoryActivities()
        let session = try await openSession(runner, activities: activities)
        defer { session.close() }

        var failures: [CoreFailure] = []
        session.onFailure = { failures.append($0) }

        // 添加成功并取到远端分支
        let mirror = directory.appending(path: "mirror.git").path
        _ = try await other.run(["init", "-q", "--bare", mirror])
        _ = try await other.run(["push", "-q", mirror, "HEAD:main"])

        try await addRemote("mirror", url: mirror, to: session, runner: runner, activities: activities)

        #expect(try await references(runner).contains("refs/remotes/mirror/main"))
        let mirrorFetch = remoteRecords(runner, in: activities).first { $0.target == .fetch("mirror") }

        #expect(mirrorFetch?.status == .finished)
        #expect(failures.isEmpty)

        // 远端的引用读得到，但缺了提交的树对象：添加成功、获取失败。空树是 Git 内置的对象，提交里须有文件
        let broken = directory.appending(path: "broken.git").path
        try Data("a\n".utf8).write(to: directory.appending(path: "other/a.txt"))
        _ = try await other.run(["add", "a.txt"])
        _ = try await other.run(["commit", "-q", "-m", "file"])
        _ = try await other.run(["init", "-q", "--bare", broken])
        _ = try await other.run(["push", "-q", broken, "HEAD:main"])

        let tree = String(decoding: try await other.run(["rev-parse", "HEAD^{tree}"]), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)

        try FileManager.default.removeItem(
            atPath: broken + "/objects/" + tree.prefix(2) + "/" + tree.dropFirst(2)
        )

        try await addRemote("broken", url: broken, to: session, runner: runner, activities: activities)

        let remotes = String(decoding: try await runner.run(["remote"]), as: UTF8.self)
        let fetch = remoteRecords(runner, in: activities).first

        #expect(remotes.split(separator: "\n") == ["broken", "mirror", "origin"])
        #expect(fetch?.target == .fetch("broken"))
        #expect(fetch?.status == .failed)
        #expect(failures.count == 1)
    }
}

// MARK: - Fetch Helpers

extension RepositorySessionTests {
    /// 经会话添加远端，等添加与随后的获取都结束；添加记在 Repository 页且已完成。
    private func addRemote(
        _ name: String,
        url: String,
        to session: RepositorySession,
        runner: GitRunner,
        activities: RepositoryActivities
    ) async throws {
        let adding = AppLocalization.text("remote.add.submit")

        #expect(session.addRemote(name: name, url: url))
        await session.writeTask?.value

        let added = activities.items.first {
            $0.repository == runner.location && $0.title == adding
        }

        #expect(added?.kind == .repository)
        #expect(added?.status == .finished)

        // 获取在添加的写操作结束后才开始
        await until {
            remoteRecords(runner, in: activities).contains { $0.target == .fetch(name) && $0.ended != nil }
        }
    }

    /// 本地仓库里的分支、远端跟踪分支与标签的完整引用名。
    private func references(_ runner: GitRunner) async throws -> Set<String> {
        let output = try await runner.run(["for-each-ref", "--format=%(refname)"])
        return Set(String(decoding: output, as: UTF8.self).split(separator: "\n").map(String.init))
    }
}
