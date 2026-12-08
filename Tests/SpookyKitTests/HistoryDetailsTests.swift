import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - HistoryDetailsTests

/// 真实 Git 验证合并提交的三种 Diff 方式、历史文件树与两个版本的比较。
struct HistoryDetailsTests {
    /// 冲突解决过的合并：第一父列出相对第一父的全部改动，组合 Diff 只列出两侧都改过的文件，不显示时为空；
    /// 八爪鱼合并有三个父提交，没有冲突的合并在组合 Diff 下没有文件。
    @Test("合并提交的三种 Diff 方式与八爪鱼合并")
    func mergeModes() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let runner = fixture.runner
        let references = RepositoryReferences(runner: runner)
        let history = RepositoryHistory(runner: runner)
        let path = "合并 [*]'\".txt"

        try await commit(fixture, files: [path: "a\nb\nc\n", "g.txt": "x\n"], message: "root")
        _ = try await runner.run(["switch", "-q", "-c", "side"])
        try await commit(fixture, files: [path: "a\nB\nc\n", "h.txt": "side\n"], message: "side")
        _ = try await runner.run(["switch", "-q", "main"])
        try await commit(fixture, files: [path: "a\nb\nC\n", "g.txt": "y\n"], message: "main")

        // 相邻两行的改动在合并时冲突，手工解决后提交
        _ = try await runner.execute(["merge", "--no-edit", "side"], acceptedExitCodes: [0, 1])
        try await commit(fixture, files: [path: "a\nB\nC\nresolved\n"], message: "merge")

        let merge = try await references.resolve("HEAD")
        let first = try await history.changes(in: merge, mergeMode: .firstParent)

        #expect(Set(first.map(\.path)) == [path, "h.txt"])
        #expect(first.first { $0.path == path }?.additions == 2)

        #expect(try await history.changes(in: merge, mergeMode: .off).isEmpty)

        let combined = try await history.changes(in: merge, mergeMode: .mergedFilePaths)
        let file = try #require(combined.first)

        #expect(combined.map(\.path) == [path])
        #expect(file.status == "M" && file.additions == nil)

        // 组合补丁折成单列：两侧各自删除的行、各自新增的行与解决时新增的行
        let diff = try #require(
            try await history.diff(in: merge, file: file, mergeMode: .mergedFilePaths).diff
        )

        let lines = try #require(diff.files.first?.hunks.first?.lines)

        #expect(lines.map { String(decoding: [$0.prefix], as: UTF8.self) } == [" ", "-", "+", "-", "+", "+"])
        #expect(lines.map { String(decoding: $0.content, as: UTF8.self) } == ["a", "b", "B", "c", "C", "resolved"])
        #expect(lines.map(\.newNumber) == [1, nil, 2, nil, 3, 4])
        #expect(lines.map(\.oldNumber) == [1, 2, nil, nil, nil, nil])

        // 普通提交不受方式影响，组合 Diff 下仍有增删行数
        let parent = try await references.resolve("HEAD^1")
        let parentChanges = try await history.changes(in: parent, mergeMode: .mergedFilePaths)

        #expect(parentChanges.first { $0.path == "g.txt" }?.additions == 1)
        #expect(try await history.changes(in: parent, mergeMode: .off).count == 2)

        // 八爪鱼合并：两个分支各加一个文件，与 main 的新提交一起干净地合并
        for branch in ["one", "two"] {
            _ = try await runner.run(["switch", "-q", "-c", branch, "main"])
            try await commit(fixture, files: [branch + ".txt": branch + "\n"], message: branch)
        }

        _ = try await runner.run(["switch", "-q", "main"])
        try await commit(fixture, files: ["main.txt": "main\n"], message: "main")
        _ = try await runner.run(["merge", "-q", "-m", "octopus", "one", "two"])

        let octopus = try await references.resolve("HEAD")

        #expect(try await history.changes(in: octopus).map(\.path).sorted() == ["one.txt", "two.txt"])
        #expect(try await history.changes(in: octopus, mergeMode: .mergedFilePaths).isEmpty)
        #expect(try await history.changes(in: octopus, mergeMode: .off).isEmpty)
    }

    /// 比较列出目标独有的提交与两侧之间的改动，单个文件的补丁按需读取；
    /// 参与者只算目标独有的提交，经 `.mailmap` 合并同一个人，按提交数从多到少，姓名里的符号与文字原样保留。
    @Test("两个版本的比较与比较范围的参与者")
    func comparison() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let runner = fixture.runner
        let references = RepositoryReferences(runner: runner)
        let path = "比较 [*] '\".txt"

        try await commit(fixture, files: [path: "one\n"], message: "base")
        let base = try await references.resolve("HEAD")

        // 同一个人用过两个身份，另一位作者的姓名带符号、非拉丁文字与 emoji
        let authors = [
            "Alice Old <alice@old.invalid>",
            "Alice <alice@example.invalid>",
            "Zoë “Q” O'Brien 李 🐈 [x] <zoe@example.invalid>",
            "Alice <alice@example.invalid>",
        ]

        for author in authors {
            _ = try await runner.run(["commit", "-q", "--allow-empty", "--author=" + author, "-m", "change"])
        }

        try await commit(fixture, files: [path: "one\ntwo\n"], message: "second")
        try await commit(fixture, files: ["other.bin": "\u{0}\u{1}"], message: "third")
        let target = try await references.resolve("HEAD")

        // 目标独有的提交按页读取，改动列出两侧之间的文件
        let comparison = RevisionComparison(runner: runner, base: base, target: target)
        let page = try await comparison.commits(limit: 1)

        #expect(page.commits.map(\.subject) == ["third"])
        #expect(page.hasMore)

        let changes = try await comparison.changes()

        #expect(Set(changes.map(\.path)) == [path, "other.bin"])
        #expect(changes.first { $0.path == "other.bin" }?.additions == nil)

        let file = try #require(changes.first { $0.path == path })
        let lines = try #require(try await comparison.diff(of: file).diff?.files.first?.hunks.first?.lines)

        #expect(lines.filter(\.isChange).map { String(decoding: $0.content, as: UTF8.self) } == ["two"])

        // 参与者：.mailmap 在全部提交之后写入，不进入比较的改动
        try Data("Alice <alice@example.invalid> Alice Old <alice@old.invalid>\n".utf8)
            .write(to: fixture.directory.appending(path: ".mailmap"))

        #expect(
            try await comparison.contributors() == [
                FileContributor(name: "Alice", email: "alice@example.invalid", commitCount: 3),
                FileContributor(
                    name: RepositoryTemplate.userName,
                    email: RepositoryTemplate.userEmail,
                    commitCount: 2
                ),
                FileContributor(name: "Zoë “Q” O'Brien 李 🐈 [x]", email: "zoe@example.invalid", commitCount: 1),
            ]
        )

        // 反过来比较时没有目标独有的提交与参与者，改动方向相反
        let reversed = RevisionComparison(runner: runner, base: target, target: base)

        #expect(try await reversed.commits().commits.isEmpty)
        #expect(try await reversed.contributors().isEmpty)
        #expect(try await reversed.changes().first { $0.path == "other.bin" }?.status == "D")

        await #expect(throws: RepositoryReadError.self) {
            try await RevisionComparison(runner: runner, base: "HEAD", target: target).changes()
        }
    }
}

// MARK: - Helpers

extension HistoryDetailsTests {
    /// 写入文件后提交全部改动。
    private func commit(_ fixture: TemporaryRepository, files: [String: String], message: String) async throws {
        for (path, content) in files {
            let url = fixture.directory.appendingPathComponent(path)
            try FileManager.default.createDirectory(
                at: url.deletingLastPathComponent(),
                withIntermediateDirectories: true
            )

            try Data(content.utf8).write(to: url)
        }

        _ = try await fixture.runner.run(["add", "--all"])
        _ = try await fixture.runner.run(["commit", "-q", "-m", message])
    }
}
