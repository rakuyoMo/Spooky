import Foundation
import Synchronization

// MARK: - CommitDateFormat

/// 提交日期的显示格式：Settings → General 的 “Date format for commits”。
///
/// 历史的提交行与日期分组、储藏列表、文件历史与 Reflog 都经这里格式化，改动设置后一起变化；只有 Reflog 的记录行带时间。
enum CommitDateFormat: String, CaseIterable {
    /// 按语言与区域的短日期，如 “10/26/26”。
    case absolute

    /// 今天、昨天写成 “Today” “Yesterday”，其余日子写完整日期，如 “October 26, 2026”。
    case relative

    /// 最近一次使用的日期环境与其格式化器，替换环境时一并丢弃旧文案。
    private struct FormatterCache {
        /// 本地化区域。
        let locale: Locale

        /// 日期日历，包含时区。
        let calendar: Calendar

        /// 系统首选的时钟周期。
        let hourCycle: Locale.HourCycle

        /// 不带时间的格式化器。
        private var dates: [CommitDateFormat: DateFormatter] = [:]

        /// 带时间的格式化器。
        private var datesWithTime: [CommitDateFormat: DateFormatter] = [:]

        /// 讨论区专用的绝对日期时间格式化器，固定包含时分秒且不使用相对日期。
        private var absoluteTimestampFormatter: DateFormatter? = nil

        /// 今天与昨天的本地化文案。
        private var relativeDays: [Int: String] = [:]

        /// 创建一个日期环境缓存。
        init(locale: Locale, calendar: Calendar) {
            self.locale = locale
            self.calendar = calendar
            hourCycle = locale.hourCycle
        }

        /// 当前缓存是否仍对应同一份日期环境。
        func matches(locale: Locale, calendar: Calendar) -> Bool {
            self.locale == locale
                && self.calendar == calendar
                && self.calendar.timeZone == calendar.timeZone
                && hourCycle == locale.hourCycle
        }

        /// 取出或创建指定日期格式的格式化器。
        mutating func formatted(
            _ date: Date,
            for format: CommitDateFormat,
            includesTime: Bool
        ) -> String {
            if let formatter = includesTime ? datesWithTime[format] : dates[format] {
                return formatter.string(from: date)
            }

            let formatter = DateFormatter()
            formatter.locale = locale
            formatter.calendar = calendar
            formatter.timeZone = calendar.timeZone
            formatter.dateStyle = format == .absolute ? .short : .long
            formatter.timeStyle = includesTime ? .short : .none
            formatter.doesRelativeDateFormatting = includesTime && format == .relative

            if includesTime {
                datesWithTime[format] = formatter
            } else {
                dates[format] = formatter
            }

            return formatter.string(from: date)
        }

        /// 取出或创建带时分秒的绝对时间格式化器。
        mutating func absoluteTimestamp(_ date: Date) -> String {
            if let formatter = absoluteTimestampFormatter {
                return formatter.string(from: date)
            }

            let formatter = DateFormatter()
            formatter.locale = locale
            formatter.calendar = calendar
            formatter.timeZone = calendar.timeZone
            formatter.dateStyle = .short
            formatter.timeStyle = .medium
            formatter.doesRelativeDateFormatting = false

            absoluteTimestampFormatter = formatter
            return formatter.string(from: date)
        }

        /// 取出或创建今天、昨天的本地化文案。
        mutating func relativeDay(_ daysAgo: Int) -> String {
            if let relativeDay = relativeDays[daysAgo] {
                return relativeDay
            }

            let formatter = RelativeDateTimeFormatter()
            formatter.locale = locale
            formatter.calendar = calendar
            formatter.dateTimeStyle = .named
            formatter.unitsStyle = .full
            formatter.formattingContext = .beginningOfSentence

            let relativeDay = formatter.localizedString(from: DateComponents(day: -daysAgo))
            relativeDays[daysAgo] = relativeDay
            return relativeDay
        }
    }

    /// 当前日期环境的缓存，访问与替换由互斥锁保护。
    private static let cache = Mutex<FormatterCache?>(nil)

    /// 偏好键。
    static let key = "commitDateFormat"

    /// 讨论区专用的绝对时间字符串：始终为短日期加带秒的时间，不受相对日期偏好影响。
    ///
    /// - Parameters:
    ///   - date: 要写出的时刻。
    ///   - calendar: 划分日子的日历；它的时区与语言区域决定写出的样子。
    static func absoluteTimestamp(from date: Date, calendar: Calendar = .current) -> String {
        let locale = calendar.locale ?? .current

        return cache.withLock { stored in
            var cache = stored.flatMap {
                $0.matches(locale: locale, calendar: calendar) ? $0 : nil
            } ?? FormatterCache(locale: locale, calendar: calendar)

            let result = cache.absoluteTimestamp(date)
            stored = cache
            return result
        }
    }

    /// 一个提交或储藏的日期，不带时间。
    ///
    /// - Parameters:
    ///   - date: 要写出的时刻。
    ///   - now: 判断今天、昨天时的当前时刻。
    ///   - calendar: 划分日子的日历；它的时区与语言区域也决定写出的样子。
    func string(from date: Date, now: Date = Date(), calendar: Calendar = .current) -> String {
        let locale = calendar.locale ?? .current

        // 相对写法只在今天、昨天用系统按语言给出的说法，以后的日子与更早的日子都写完整日期
        if self == .relative {
            let days = calendar.dateComponents(
                [.day],
                from: calendar.startOfDay(for: date),
                to: calendar.startOfDay(for: now)
            ).day

            if let days, days == 0 || days == 1 {
                return Self.dayName(daysAgo: days, locale: locale, calendar: calendar)
            }
        }

        return Self.formatted(
            date,
            format: self,
            includesTime: false,
            locale: locale,
            calendar: calendar
        )
    }

    /// 一个时刻连同系统的短时间，用于 Reflog 的记录行。
    ///
    /// 绝对写法是短日期加短时间，如 “11/13/26, 3:03 AM”；相对写法由系统的相对日期给出，
    /// 今天、昨天这类相邻的日子写说法，其余写完整日期，日期与时间之间的连接也由系统按语言给出，
    /// 如 “Today at 3:03 AM” “November 10, 2026 at 3:03 AM”。
    ///
    /// - Parameters:
    ///   - date: 要写出的时刻。
    ///   - calendar: 划分日子的日历；它的时区与语言区域也决定写出的样子。
    func stringWithTime(from date: Date, calendar: Calendar = .current) -> String {
        let locale = calendar.locale ?? .current

        return Self.formatted(
            date,
            format: self,
            includesTime: true,
            locale: locale,
            calendar: calendar
        )
    }

    /// 按天分组时一组的标题：绝对格式写出完整日期，相对格式写 “today” “yesterday” 这类说法。
    func dayTitle(_ day: Date, now: Date = Date(), calendar: Calendar = .current) -> String {
        switch self {
        case .absolute:
            return day.formatted(date: .long, time: .omitted)

        case .relative:
            // 两端都取当天零点，比较的是相差的整天
            let today = calendar.startOfDay(for: now)
            return Self.relativeFormatter.localizedString(for: calendar.startOfDay(for: day), relativeTo: today)
        }
    }
}

// MARK: - Private

extension CommitDateFormat {
    /// 相对时间用完整单位名，相邻的日子写作 “yesterday” “today”。
    private static var relativeFormatter: RelativeDateTimeFormatter {
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .full
        formatter.dateTimeStyle = .named
        return formatter
    }

    /// 今天或昨天按语言给出的说法，首字母按句首大写，如 “Today” “Yesterday”。
    ///
    /// - Parameters:
    ///   - daysAgo: 离今天的天数，0 是今天，1 是昨天。
    ///   - locale: 写出的语言与区域。
    ///   - calendar: 划分日子的日历。
    private static func dayName(daysAgo days: Int, locale: Locale, calendar: Calendar) -> String {
        cache.withLock { stored in
            var cache = stored.flatMap {
                $0.matches(locale: locale, calendar: calendar) ? $0 : nil
            } ?? FormatterCache(locale: locale, calendar: calendar)

            let result = cache.relativeDay(days)
            stored = cache
            return result
        }
    }

    /// 从缓存读取并使用格式化器，格式化器不离开互斥锁。
    private static func formatted(
        _ date: Date,
        format: CommitDateFormat,
        includesTime: Bool,
        locale: Locale,
        calendar: Calendar
    ) -> String {
        cache.withLock { stored in
            var cache = stored.flatMap {
                $0.matches(locale: locale, calendar: calendar) ? $0 : nil
            } ?? FormatterCache(locale: locale, calendar: calendar)

            let result = cache.formatted(date, for: format, includesTime: includesTime)
            stored = cache
            return result
        }
    }
}
