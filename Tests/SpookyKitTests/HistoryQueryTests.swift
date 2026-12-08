import Foundation
import Subprocess
import Testing

@testable import SpookyMacAdapters

// MARK: - HistoryQueryTests

/// 真实 Git 验证历史搜索的条件组合、特殊路径、哈希前缀、日期、排序与第一父。
struct HistoryQueryTests {
    /// 测试仓库里的提交，按创建顺序。
    private struct Commits {
        /// Alice 在 2026-01-01 添加带空格、中文与方括号的路径。
        let initial: String

        /// Unicode 作者、提交人 Bob，在 2026-01-02 添加带引号、换行与通配符的路径。
        let fix: String

        /// side 分支上 Carol 的提交，2026-01-03。
        let side: String

        /// main 上的提交，2026-01-04。
        let main: String

        /// 合并 side 的提交，2026-01-05。
        let merge: String
    }

    /// 日期条件按 UTC 的整天换算，结果不随运行机器的时区变化。
    private static let calendar: Calendar = {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC") ?? .gmt
        return calendar
    }()

    /// 日期条件按所给日历的整天换算：同一时刻在不同时区落在不同的一天，夏令时开始的那天只有 23 小时；
    /// 键入的起止日期按三种日期样式解析，解析不出时不筛选；筛选看提交人日期，作者日期落在条件之外的提交照样在结果里。
    @Test("日期条件的日界、时区、夏令时与提交人日期")
    func dateBoundaries() async throws {
        // 同一时刻在上海已是 1 月 3 日，在洛杉矶还是 1 月 2 日
        let moment = try Self.instant("2026-01-03T02:00:00Z")
        let after = HistorySearchCondition(kind: .date, relation: .after, date: moment)

        let shanghai = after.bounds(in: Self.gregorian("Asia/Shanghai")).since
        let losAngeles = after.bounds(in: Self.gregorian("America/Los_Angeles")).since

        #expect(shanghai == Self.seconds(try Self.instant("2026-01-02T16:00:00Z")))
        #expect(losAngeles == Self.seconds(try Self.instant("2026-01-02T08:00:00Z")))

        // 纽约 2026 年 3 月 8 日开始夏令时：这一天从 05:00 UTC 到次日 04:00 UTC 之前
        let newYork = Self.gregorian("America/New_York")
        let springForward = try Self.instant("2026-03-08T17:00:00Z")
        let dayStart = Self.seconds(try Self.instant("2026-03-08T05:00:00Z"))
        let dayEnd = Self.seconds(try Self.instant("2026-03-09T04:00:00Z")) - 1

        let sameDay = HistorySearchCondition(
            kind: .date,
            relation: .range,
            date: springForward,
            endDate: springForward
        ).bounds(in: newYork)

        let until = HistorySearchCondition(kind: .date, relation: .before, date: springForward)

        #expect(sameDay.since == dayStart)
        #expect(sameDay.until == dayEnd)
        #expect(until.bounds(in: newYork).until == dayEnd)

        // 键入的日期：短、中、长三种样式都能解析，起点是那天 0 点、终点是那天 23:59:59；解析不出时不按日期筛选
        var typedCalendar = newYork
        typedCalendar.locale = Locale(identifier: "en_US")

        for text in ["3/8/26", " Mar 8, 2026 ", "March 8, 2026"] {
            let since = HistorySearchCondition(kind: .sinceDate, text: text)
            let typedUntil = HistorySearchCondition(kind: .untilDate, text: text)

            #expect(since.bounds(in: typedCalendar).since == dayStart, "\(text)")
            #expect(typedUntil.bounds(in: typedCalendar).until == dayEnd, "\(text)")
        }

        let unparsed = HistoryQuery(
            conditions: [HistorySearchCondition(kind: .sinceDate, text: "notadate")],
            calendar: typedCalendar
        )

        #expect(unparsed.isSearching && unparsed.filterArguments.isEmpty)

        // 提交人日期是 1 月 1 日，作者日期是 1 月 10 日
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        try Data("late\n".utf8).write(to: fixture.directory.appending(path: "late.txt"))

        let runner = Self.runner(in: fixture, day: 1)
        _ = try await runner.run(["add", "--", "late.txt"])
        _ = try await runner.run(["commit", "-q", "-m", "late author", "--date=2026-01-10T10:00:00Z"])

        let head = try await RepositoryReferences(runner: fixture.runner).resolve("HEAD")
        let history = RepositoryHistory(runner: fixture.runner)

        let matches = { (relation: HistorySearchCondition.DateRelation) in
            let condition = HistorySearchCondition(kind: .date, relation: relation, date: try Self.day(5))
            let query = HistoryQuery(conditions: [condition], calendar: Self.calendar)

            return try await history.page(roots: [head], query: query).commits.map(\.subject)
        }

        #expect(try await matches(.after).isEmpty)
        #expect(try await matches(.before) == ["late author"])
    }

    /// rev-list 每行一个哈希：空输出里没有位置，夹杂别的文字时拒绝，不把它当成找不到；计数不是整数时拒绝显示。
    @Test("rev-list 输出：提交位置的解析与损坏的计数")
    func revListOutput() async throws {
        let first = String(repeating: "a", count: 40)
        let second = String(repeating: "b", count: 64)
        let output = Data("\(first)\n\(second)\n".utf8)

        #expect(try RepositoryHistory.position(of: second, in: output) == 1)
        #expect(try RepositoryHistory.position(of: String(repeating: "c", count: 40), in: output) == nil)
        #expect(try RepositoryHistory.position(of: first, in: Data()) == nil)

        #expect(throws: RepositoryReadError.malformedOutput("rev-list")) {
            try RepositoryHistory.position(
                of: first,
                in: Data("\(first)\nwarning: refname is ambiguous\n".utf8)
            )
        }

        // 替身 Git 的计数输出不是整数
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let executable = fixture.directory.appending(path: "broken-git")
        try Data("#!/bin/sh\ncat > /dev/null\nprintf 'many\\n'\n".utf8).write(to: executable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)

        let runner = fixture.runner(at: fixture.directory.path, executable: executable.path)

        await #expect(throws: RepositoryReadError.malformedOutput("rev-list")) {
            try await RepositoryHistory(runner: runner).count(roots: [first], limit: 10)
        }
    }
}

// MARK: - Helpers

extension HistoryQueryTests {
    /// 2026 年 1 月某一天的正午（UTC）。
    private static func day(_ day: Int) throws -> Date {
        try #require(calendar.date(from: DateComponents(year: 2026, month: 1, day: day, hour: 12)))
    }

    /// ISO 8601 写法的时刻。
    private static func instant(_ text: String) throws -> Date {
        try #require(ISO8601DateFormatter().date(from: text))
    }

    /// 时刻的 Unix 秒。
    private static func seconds(_ date: Date) -> Int64 {
        Int64(date.timeIntervalSince1970)
    }

    /// 指定时区的公历。
    private static func gregorian(_ timeZone: String) -> Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: timeZone) ?? .gmt
        return calendar
    }

    /// 写入一个文件并提交，返回新提交的哈希。
    static func commit(
        in fixture: TemporaryRepository,
        file: String,
        message: String,
        author: String? = nil,
        committer: (name: String, email: String)? = nil,
        day: Int
    ) async throws -> String {
        let url = fixture.directory.appending(path: file)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(message.utf8).write(to: url)

        let runner = runner(in: fixture, day: day, committer: committer)
        _ = try await runner.run(["add", "--", file])
        _ = try await runner.run(["commit", "-q", "-m", message] + (author.map { ["--author=" + $0] } ?? []))

        return try await RepositoryReferences(runner: fixture.runner).resolve("HEAD")
    }

    /// 固定作者与提交人日期的隔离执行器；可以另指定提交人。
    private static func runner(
        in fixture: TemporaryRepository,
        day: Int,
        committer: (name: String, email: String)? = nil
    ) -> GitRunner {
        let date = String(format: "2026-01-%02dT10:00:00Z", day)
        var overrides: [Environment.Key: String?] = [
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_PARAMETERS": nil,
            "GIT_CONFIG_COUNT": nil,
            "GIT_ATTR_NOSYSTEM": "1",
            "GIT_AUTHOR_DATE": date,
            "GIT_COMMITTER_DATE": date,
        ]

        if let committer {
            overrides["GIT_COMMITTER_NAME"] = committer.name
            overrides["GIT_COMMITTER_EMAIL"] = committer.email
        }

        return GitRunner(
            location: .local(path: fixture.directory.path),
            environment: .inherit.updating(overrides)
        )
    }
}
