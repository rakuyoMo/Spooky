import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - HistoryQueryTests

/// 历史查询的 Swift 日期边界换算、`FfiHistoryQuery` 打包、Rust 正则校验与错误映射。
struct HistoryQueryTests {
    /// 日期条件按所给日历的整天换算：同一时刻在不同时区落在不同的一天，夏令时开始的那天只有 23 小时；
    /// 键入的起止日期按三种日期样式解析，解析不出时不筛选；`toFfiQuery()` 与 `filterArguments` 保持一致。
    @Test("日期条件的日界、时区、夏令时、typedDate 与 FFI 打包")
    func dateBoundaries() async throws {
        // 同一时刻在上海已是 1 月 3 日，在洛杉矶还是 1 月 2 日。
        let moment = try Self.instant("2026-01-03T02:00:00Z")
        let after = HistorySearchCondition(kind: .date, relation: .after, date: moment)

        let shanghai = after.bounds(in: Self.gregorian("Asia/Shanghai")).since
        let losAngeles = after.bounds(in: Self.gregorian("America/Los_Angeles")).since

        #expect(shanghai == Self.seconds(try Self.instant("2026-01-02T16:00:00Z")))
        #expect(losAngeles == Self.seconds(try Self.instant("2026-01-02T08:00:00Z")))

        // 纽约 2026 年 3 月 8 日开始夏令时：这一天从 05:00 UTC 到次日 04:00 UTC 之前。
        let newYork = Self.gregorian("America/New_York")
        let springForward = try Self.instant("2026-03-08T17:00:00Z")
        let dayStart = Self.seconds(try Self.instant("2026-03-08T05:00:00Z"))
        let dayEnd = Self.seconds(try Self.instant("2026-03-09T04:00:00Z")) - 1

        let sameDay = HistorySearchCondition(
            kind: .date,
            relation: .range,
            date: springForward,
            endDate: springForward
        )
        .bounds(in: newYork)

        let until = HistorySearchCondition(kind: .date, relation: .before, date: springForward)

        #expect(sameDay.since == dayStart)
        #expect(sameDay.until == dayEnd)
        #expect(until.bounds(in: newYork).until == dayEnd)

        // 键入的日期：短、中、长三种样式都能解析，起点是那天 0 点、终点是那天 23:59:59；解析不出时不按日期筛选。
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
        #expect(unparsed.toFfiQuery().since == nil)

        // 验证 `toFfiQuery()` 与 `filterArguments` 对常规条件的映射。
        var query = HistoryQuery(
            order: .date,
            firstParentOnly: true,
            conditions: [
                HistorySearchCondition(kind: .message, text: " fix "),
                HistorySearchCondition(kind: .author, text: "Alice"),
                HistorySearchCondition(kind: .committer, text: "Bob"),
                HistorySearchCondition(kind: .file, text: "src/main.swift"),
                HistorySearchCondition(kind: .hash, text: "ABCD1234"),
                HistorySearchCondition(kind: .sinceDate, text: "3/8/26"),
            ],
            calendar: typedCalendar
        )
        query.patternType = .extended

        let ffi = query.toFfiQuery()

        #expect(ffi.order == .date)
        #expect(ffi.firstParentOnly)
        #expect(ffi.messages == ["fix"])
        #expect(ffi.authors == ["Alice"])
        #expect(ffi.committers == ["Bob"])
        #expect(ffi.since == dayStart)
        #expect(ffi.paths == ["src/main.swift"])
        #expect(ffi.hashPrefixes == ["abcd1234"])
        #expect(ffi.patternType == .extended)
        #expect(query.filterArguments == [
            "--first-parent",
            "-i",
            "--extended-regexp",
            "--grep=fix",
            "--author=Alice",
            "--committer=Bob",
            "--since=@\(dayStart)",
        ])
    }

    /// 验证 `RustRegexValidator` / `HistoryQuery.hasInvalidPattern` 经 FFI 往返校验，
    /// 以及 `RepositoryHistory.position` 的 `malformedOutput` 与 `GitError` 透传映射。
    @Test("Rust 正则校验 FFI 往返与历史读取错误映射")
    func validationAndErrorMapping() async throws {
        // 基本与扩展 POSIX 正则经 Rust 引擎校验。
        let validator = RustRegexValidator()

        #expect(validator.accepts("a.c", extended: false))
        #expect(!validator.accepts("x[", extended: false))
        #expect(validator.accepts("a|b", extended: true))
        #expect(!validator.accepts("(x", extended: true))

        // 独立词边界断言 `[[:<:]]` 与 `[[:>:]]` 在 BRE / ERE 下均通过，内嵌或取反的非法方括号表达式被拒绝。
        #expect(validator.accepts("[[:<:]]fix[[:>:]]", extended: false))
        #expect(validator.accepts("[[:<:]]fix[[:>:]]", extended: true))
        #expect(!validator.accepts("[[:<:]a]", extended: false))
        #expect(!validator.accepts("[[:<:]a]", extended: true))
        #expect(!validator.accepts("[^[:<:]]", extended: false))
        #expect(!validator.accepts("[^[:<:]]", extended: true))

        #expect(!HistoryQuery(conditions: [.init(kind: .message, text: "a.c")]).hasInvalidPattern)
        #expect(HistoryQuery(conditions: [.init(kind: .message, text: "x[")]).hasInvalidPattern)

        var fixed = HistoryQuery(conditions: [.init(kind: .message, text: "x[")])
        fixed.patternType = .fixed
        #expect(!fixed.hasInvalidPattern)

        // `RepositoryHistory.position` 的畸形输出映射为 `RepositoryReadError.malformedOutput`。
        let first = String(repeating: "a", count: 40)

        #expect(throws: RepositoryReadError.malformedOutput("rev-list")) {
            try RepositoryHistory.position(
                of: first,
                in: Data("\(first)\nwarning: refname is ambiguous\n".utf8)
            )
        }

        // 不存在的完整对象哈希触发真实 Git 报错并透传为 `GitError`。
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let missing = String(repeating: "0", count: 40)

        await #expect(throws: GitError.self) {
            try await RepositoryHistory(runner: fixture.runner).page(roots: [missing])
        }
    }
}

// MARK: - Helpers

extension HistoryQueryTests {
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
}
