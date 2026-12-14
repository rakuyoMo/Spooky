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
}
