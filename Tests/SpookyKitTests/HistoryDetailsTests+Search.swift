import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - Search

extension HistoryDetailsTests {
    /// 版本比较支持按提交信息、作者、提交人、文件、哈希前缀、日期、组合条件与非法正则搜索，
    /// 并读取比较范围内的原始作者与提交人，不混入基准提交及更早历史的提交。
    @Test("版本比较的条件搜索与范围贡献者读取")
    func comparisonSearchAndContributors() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let references = RepositoryReferences(runner: fixture.runner)

        // 在基准提交写入独立的作者、提交人与文件，验证不会混入比较范围
        try await commit(
            in: fixture,
            file: "base-only.txt",
            message: "base commit",
            author: "Base Author <base@example.invalid>",
            committer: ("Base Committer", "bcomm@example.invalid"),
            day: 1
        )
        let base = try await references.resolve("HEAD")

        let alpha = try await commit(
            in: fixture,
            file: "dir/target-a.txt",
            message: "feat: alpha search",
            author: "Alice <alice@example.invalid>",
            committer: ("Bob", "bob@example.invalid"),
            day: 2
        )
        let beta = try await commit(
            in: fixture,
            file: "dir/target-b.txt",
            message: "fix: beta detail",
            author: "Alice Old <alice@old.invalid>",
            committer: ("Carol", "carol@example.invalid"),
            day: 3
        )
        _ = try await commit(
            in: fixture,
            file: "other.txt",
            message: "chore: gamma cleanup",
            author: "Alice <alice@example.invalid>",
            committer: ("Bob", "bob@example.invalid"),
            day: 4
        )
        let target = try await references.resolve("HEAD")
        let comparison = RevisionComparison(runner: fixture.runner, base: base, target: target)

        try await verifyComparisonQueries(comparison, base: base, alpha: alpha, beta: beta)
        try await verifySearchContributors(comparison, in: fixture)
    }
}

// MARK: - Search Helpers

extension HistoryDetailsTests {
    /// 验证版本比较中的提交信息、作者、提交人、文件、哈希前缀、日期、组合条件与非法正则查询。
    private func verifyComparisonQueries(
        _ comparison: RevisionComparison,
        base: String,
        alpha: String,
        beta: String
    ) async throws {
        // 按提交信息、作者、提交人与路径分别筛选
        let byMessage = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .message, text: "beta")])
        )
        #expect(byMessage.commits.map(\.subject) == ["fix: beta detail"])

        let byAuthor = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .author, text: "alice@old")])
        )
        #expect(byAuthor.commits.map(\.id) == [beta])

        let byCommitter = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .committer, text: "carol")])
        )
        #expect(byCommitter.commits.map(\.id) == [beta])

        let byFile = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .file, text: "dir/target-a.txt")])
        )
        #expect(byFile.commits.map(\.id) == [alpha])

        let baseOnlyFile = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .file, text: "base-only.txt")])
        )
        #expect(baseOnlyFile.commits.isEmpty)

        // 哈希前缀在范围内命中、在基准及之前被排除，且继续套用其余条件
        let inRangeHash = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .hash, text: String(alpha.prefix(7)))])
        )
        #expect(inRangeHash.commits.map(\.id) == [alpha])

        let baseHash = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .hash, text: String(base.prefix(7)))])
        )
        #expect(baseHash.commits.isEmpty)

        let mismatchedHash = try await comparison.commits(
            query: HistoryQuery(conditions: [
                .init(kind: .hash, text: String(alpha.prefix(7))),
                .init(kind: .message, text: "beta"),
            ])
        )
        #expect(mismatchedHash.commits.isEmpty)

        try await verifyDateAndInvalidQueries(comparison)
    }

    /// 验证起止日期、多条件组合与非法正则查询。
    private func verifyDateAndInvalidQueries(_ comparison: RevisionComparison) async throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC") ?? .gmt
        calendar.locale = Locale(identifier: "en_US")

        let since = try await comparison.commits(
            query: HistoryQuery(
                conditions: [.init(kind: .sinceDate, text: "1/3/26")],
                calendar: calendar
            )
        )
        #expect(since.commits.map(\.subject) == ["chore: gamma cleanup", "fix: beta detail"])

        let until = try await comparison.commits(
            query: HistoryQuery(
                conditions: [.init(kind: .untilDate, text: "1/3/26")],
                calendar: calendar
            )
        )
        #expect(until.commits.map(\.subject) == ["fix: beta detail", "feat: alpha search"])

        let combined = try await comparison.commits(
            query: HistoryQuery(conditions: [
                .init(kind: .author, text: "alice@example.invalid"),
                .init(kind: .file, text: "other.txt"),
            ])
        )
        #expect(combined.commits.map(\.subject) == ["chore: gamma cleanup"])

        // 非法正则直接返回空页，不抛出错误
        let invalidRegex = try await comparison.commits(
            query: HistoryQuery(conditions: [.init(kind: .message, text: "x[")])
        )
        #expect(invalidRegex.commits.isEmpty)
        #expect(!invalidRegex.hasMore)
    }

    /// 验证版本比较范围内的原始作者与提交人读取，以及空范围结果。
    private func verifySearchContributors(
        _ comparison: RevisionComparison,
        in fixture: TemporaryRepository
    ) async throws {
        // 写入 .mailmap 验证 searchContributors 保留范围提交中的原始作者与提交人
        try Data("Alice <alice@example.invalid> Alice Old <alice@old.invalid>\n".utf8)
            .write(to: fixture.directory.appending(path: ".mailmap"))

        let contributors = try await comparison.searchContributors()
        #expect(contributors.authors == [
            FileContributor(name: "Alice", email: "alice@example.invalid", commitCount: 2),
            FileContributor(name: "Alice Old", email: "alice@old.invalid", commitCount: 1),
        ])
        #expect(contributors.committers == [
            FileContributor(name: "Bob", email: "bob@example.invalid", commitCount: 2),
            FileContributor(name: "Carol", email: "carol@example.invalid", commitCount: 1),
        ])

        // 反向比较没有范围提交时返回空贡献者集合
        let reversed = RevisionComparison(
            runner: fixture.runner,
            base: comparison.target,
            target: comparison.base
        )
        #expect(try await reversed.searchContributors() == RepositoryContributors())
    }

    /// 以固定作者、提交人与日期写入文件并提交，返回新提交哈希。
    @discardableResult
    private func commit(
        in fixture: TemporaryRepository,
        file: String,
        message: String,
        author: String,
        committer: (name: String, email: String),
        day: Int
    ) async throws -> String {
        let url = fixture.directory.appending(path: file)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(message.utf8).write(to: url)

        let date = String(format: "2026-01-%02dT10:00:00Z", day)
        let runner = GitRunner(
            location: .local(path: fixture.directory.path),
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
                "GIT_ATTR_NOSYSTEM": "1",
                "GIT_AUTHOR_DATE": date,
                "GIT_COMMITTER_DATE": date,
                "GIT_COMMITTER_NAME": committer.name,
                "GIT_COMMITTER_EMAIL": committer.email,
            ])
        )

        _ = try await runner.run(["add", "--", file])
        _ = try await runner.run(["commit", "-q", "-m", message, "--author=" + author])

        return try await RepositoryReferences(runner: fixture.runner).resolve("HEAD")
    }
}
