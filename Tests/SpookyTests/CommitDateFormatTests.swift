import Foundation
import Testing

@testable import Spooky

// MARK: - CommitDateFormatTests

/// 提交日期格式保留设置、区域与日历时区。
struct CommitDateFormatTests {
    /// 绝对与相对格式按设置改变，区域与时区仍交给系统日期格式化器决定。
    @Test("提交日期格式保留设置与区域时区")
    func preservesSettingsLocaleAndTimeZone() {
        let date = Date(timeIntervalSince1970: 1_766_620_800)

        var calendar = Calendar(identifier: .gregorian)
        calendar.locale = Locale(identifier: "en_US")

        guard let timeZone = TimeZone(secondsFromGMT: 8) else {
            return
        }

        calendar.timeZone = timeZone

        let expected = DateFormatter()
        expected.locale = calendar.locale
        expected.calendar = calendar
        expected.timeZone = calendar.timeZone
        expected.dateStyle = .short
        expected.timeStyle = .none

        #expect(
            CommitDateFormat.absolute.string(from: date, calendar: calendar)
                == expected.string(from: date)
        )

        var relativeCalendar = calendar
        relativeCalendar.locale = Locale(identifier: "zh_CN")

        #expect(
            CommitDateFormat.absolute.string(from: date, calendar: calendar)
                != CommitDateFormat.absolute.string(from: date, calendar: relativeCalendar)
        )

        guard let relativeDate = calendar.date(byAdding: .day, value: -3, to: date) else {
            return
        }

        #expect(
            CommitDateFormat.absolute.string(from: relativeDate, calendar: calendar)
                != CommitDateFormat.relative.string(from: relativeDate, calendar: calendar)
        )
    }

    /// 并发读取同一日期环境时复用缓存，不产生竞争或格式化结果漂移。
    @Test("提交日期格式缓存支持并发读取")
    func concurrentFormatting() async {
        let date = Date(timeIntervalSince1970: 1_766_620_800)
        var calendar = Calendar(identifier: .gregorian)
        calendar.locale = Locale(identifier: "en_US")

        guard let timeZone = TimeZone(secondsFromGMT: 8) else {
            return
        }

        calendar.timeZone = timeZone
        let formattingCalendar = calendar

        let results = await withTaskGroup(of: String.self, returning: [String].self) { group in
            for _ in 0 ..< 32 {
                group.addTask { [date, formattingCalendar] in
                    CommitDateFormat.absolute.string(from: date, calendar: formattingCalendar)
                }
            }

            var results: [String] = []

            for await result in group {
                results.append(result)
            }

            return results
        }

        #expect(Set(results).count == 1)
    }

    /// 讨论区专用绝对时间始终包含时分秒、忽略相对日期设置，并支持并发读取。
    @Test("讨论区绝对时间含时分秒、永不相对且支持并发读取")
    func absoluteTimestampIncludesSecondsAndSupportsConcurrency() async throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.locale = Locale(identifier: "en_US")
        calendar.timeZone = try #require(TimeZone(secondsFromGMT: 8 * 3600))

        // 使用 “今天” 的任意带秒时刻，验证不会退化为 Today 且精确包含秒
        let todayComponents = calendar.dateComponents([.year, .month, .day], from: Date())
        let components = DateComponents(
            year: todayComponents.year,
            month: todayComponents.month,
            day: todayComponents.day,
            hour: 14,
            minute: 5,
            second: 9
        )
        let date = try #require(calendar.date(from: components))

        let expected = DateFormatter()
        expected.locale = calendar.locale
        expected.calendar = calendar
        expected.timeZone = calendar.timeZone
        expected.dateStyle = .short
        expected.timeStyle = .medium
        expected.doesRelativeDateFormatting = false

        let expectedString = expected.string(from: date)
        let actual = CommitDateFormat.absoluteTimestamp(from: date, calendar: calendar)

        #expect(actual == expectedString)
        #expect(!actual.contains("Today"))
        #expect(actual.contains(":05:09"))

        // 验证 12 小时制与 24 小时制切换时缓存正常失效并输出各自制式
        var calendar12 = Calendar(identifier: .gregorian)
        calendar12.locale = Locale(identifier: "en_US@hours=h12")
        calendar12.timeZone = calendar.timeZone

        var calendar24 = Calendar(identifier: .gregorian)
        calendar24.locale = Locale(identifier: "en_US@hours=h23")
        calendar24.timeZone = calendar.timeZone

        let formatted12 = CommitDateFormat.absoluteTimestamp(from: date, calendar: calendar12)
        let formatted24 = CommitDateFormat.absoluteTimestamp(from: date, calendar: calendar24)

        let expected12 = DateFormatter()
        expected12.locale = calendar12.locale
        expected12.calendar = calendar12
        expected12.timeZone = calendar12.timeZone
        expected12.dateStyle = .short
        expected12.timeStyle = .medium
        expected12.doesRelativeDateFormatting = false

        let expected24 = DateFormatter()
        expected24.locale = calendar24.locale
        expected24.calendar = calendar24
        expected24.timeZone = calendar24.timeZone
        expected24.dateStyle = .short
        expected24.timeStyle = .medium
        expected24.doesRelativeDateFormatting = false

        #expect(formatted12 == expected12.string(from: date))
        #expect(formatted24 == expected24.string(from: date))
        #expect(formatted12 != formatted24)

        // 验证跨时区切换时缓存正常失效并输出对应时区的日期时间
        var otherTimeZoneCalendar = calendar24
        otherTimeZoneCalendar.timeZone = try #require(TimeZone(secondsFromGMT: -5 * 3600))

        let formattedOtherZone = CommitDateFormat.absoluteTimestamp(from: date, calendar: otherTimeZoneCalendar)

        let expectedOtherZone = DateFormatter()
        expectedOtherZone.locale = otherTimeZoneCalendar.locale
        expectedOtherZone.calendar = otherTimeZoneCalendar
        expectedOtherZone.timeZone = otherTimeZoneCalendar.timeZone
        expectedOtherZone.dateStyle = .short
        expectedOtherZone.timeStyle = .medium
        expectedOtherZone.doesRelativeDateFormatting = false

        #expect(formattedOtherZone == expectedOtherZone.string(from: date))
        #expect(formattedOtherZone != formatted24)

        let formattingCalendar = calendar

        let results = await withTaskGroup(of: String.self, returning: [String].self) { group in
            for _ in 0 ..< 32 {
                group.addTask { [date, formattingCalendar] in
                    CommitDateFormat.absoluteTimestamp(from: date, calendar: formattingCalendar)
                }
            }

            var collected: [String] = []

            for await result in group {
                collected.append(result)
            }

            return collected
        }

        #expect(Set(results) == [expectedString])
    }
}
