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

    /// 日期格式化器的键，包含影响系统日期输出的区域与日历设置。
    private struct CacheKey: Hashable, Sendable {
        /// 日期格式。
        let format: CommitDateFormat

        /// 本地化区域。
        let locale: String

        /// 系统首选的时钟周期。
        let hourCycle: String

        /// 日历类型与周设置。
        let calendar: String

        /// 日历时区。
        let timeZone: String

        /// 是否包含时间。
        let includesTime: Bool
    }

    /// 相邻日期文案的键。
    private struct RelativeDayKey: Hashable, Sendable {
        /// 今天或昨天的偏移量。
        let daysAgo: Int

        /// 本地化区域。
        let locale: String

        /// 系统首选的时钟周期。
        let hourCycle: String

        /// 日历类型。
        let calendar: String

        /// 日历时区。
        let timeZone: String
    }

    /// 格式化器缓存由互斥锁保护，格式化过程也在锁内完成。
    private static let cache = Mutex<[CacheKey: DateFormatter]>([:])

    /// 缓存覆盖支持的 8 种语言、两种日期格式与是否含时间两种场景。
    private static let cacheCapacity = 32

    /// 今天与昨天文案的缓存。
    private static let relativeDayCache = Mutex<[RelativeDayKey: String]>([:])

    /// 偏好键。
    static let key = "commitDateFormat"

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

        let key = CacheKey(
            format: self,
            locale: locale.identifier,
            hourCycle: String(describing: locale.hourCycle),
            calendar: Self.calendarKey(calendar),
            timeZone: calendar.timeZone.identifier,
            includesTime: false
        )

        return Self.formatted(date, with: key, format: self, locale: locale, calendar: calendar)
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
        let key = CacheKey(
            format: self,
            locale: locale.identifier,
            hourCycle: String(describing: locale.hourCycle),
            calendar: Self.calendarKey(calendar),
            timeZone: calendar.timeZone.identifier,
            includesTime: true
        )

        return Self.formatted(date, with: key, format: self, locale: locale, calendar: calendar)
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
        let key = RelativeDayKey(
            daysAgo: days,
            locale: locale.identifier,
            hourCycle: String(describing: locale.hourCycle),
            calendar: calendarKey(calendar),
            timeZone: calendar.timeZone.identifier
        )

        if let cached = relativeDayCache.withLock({ $0[key] }) {
            return cached
        }

        let formatter = RelativeDateTimeFormatter()
        formatter.locale = locale
        formatter.calendar = calendar
        formatter.dateTimeStyle = .named
        formatter.unitsStyle = .full
        formatter.formattingContext = .beginningOfSentence

        let result = formatter.localizedString(from: DateComponents(day: -days))
        relativeDayCache.withLock { $0[key] = result }
        return result
    }

    /// 日历的类型与周设置共同决定本地化日期的结果。
    private static func calendarKey(_ calendar: Calendar) -> String {
        "\(calendar.identifier)-\(calendar.firstWeekday)-\(calendar.minimumDaysInFirstWeek)"
    }

    /// 从缓存读取格式化器，创建与使用都在锁内完成以保持 `DateFormatter` 的并发安全。
    private static func formatted(
        _ date: Date,
        with key: CacheKey,
        format: CommitDateFormat,
        locale: Locale,
        calendar: Calendar
    ) -> String {
        cache.withLock { formatters in
            let formatter: DateFormatter

            if let cached = formatters[key] {
                formatter = cached
            } else {
                let created = DateFormatter()
                created.locale = locale
                created.calendar = calendar
                created.timeZone = calendar.timeZone
                created.dateStyle = format == .absolute ? .short : .long
                created.timeStyle = key.includesTime ? .short : .none
                created.doesRelativeDateFormatting = key.includesTime && format == .relative

                if formatters.count >= cacheCapacity {
                    formatters.remove(at: formatters.startIndex)
                }

                formatters[key] = created
                formatter = created
            }

            return formatter.string(from: date)
        }
    }
}
