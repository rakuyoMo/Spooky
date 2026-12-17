import Foundation
import SpookyCoreBindings

// MARK: - RustRegexValidator

/// 使用 Rust POSIX 正则引擎试编译历史搜索条件。
package struct RustRegexValidator: RegexValidator {
    /// 创建 Rust 正则校验器。
    package init() { }

    /// 基本与扩展正则均转交 Rust 跨平台正则引擎校验。
    package func accepts(_ pattern: String, extended: Bool) -> Bool {
        historyValidatePosixRegex(pattern: pattern, extended: extended)
    }
}

// MARK: - HistorySearchCondition

/// 历史搜索的一个条件：按提交信息、作者、提交人、文件、哈希或日期筛选。
///
/// 同类条件之间是 “或”，不同类条件之间是 “且”；说明、作者与提交人按仓库配置的写法匹配、忽略大小写，
/// 文件按字面匹配，空条件不参与筛选。
public struct HistorySearchCondition: Sendable, Equatable, Identifiable {
    /// 条件的种类。
    public enum Kind: String, Sendable, CaseIterable {
        /// 匹配提交信息的正则。
        case message

        /// 匹配作者姓名或邮箱的正则。
        case author

        /// 匹配提交人姓名或邮箱的正则。
        case committer

        /// 仓库内的路径，按字面匹配文件或目录。
        case file

        /// 提交哈希的前缀，至少 4 位十六进制。
        case hash

        /// 提交人日期。
        case date

        /// 键入的日期，从那一天的 0 点起；解析不出日期时不筛选。
        case sinceDate

        /// 键入的日期，到那一天的 23:59:59 为止；解析不出日期时不筛选。
        case untilDate
    }

    /// 日期条件与所选日期的关系，按本地日历的整天比较。
    public enum DateRelation: String, Sendable, CaseIterable {
        /// 从所选那一天起，包含这一天。
        case after

        /// 到所选那一天为止，包含这一天。
        case before

        /// 两个日期之间，包含两端的那一天。
        case range
    }

    /// 界面里一行条件的身份，修改内容时保持不变。
    public let id: UUID

    /// 条件的种类。
    public var kind: Kind

    /// 文字条件的内容；日期条件忽略它。
    public var text: String

    /// 日期条件的关系。
    public var relation: DateRelation

    /// 日期条件的日期；区间时是起始日。
    public var date: Date

    /// 区间的结束日。
    public var endDate: Date

    /// 去掉首尾空白后的文字。
    public var trimmedText: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// 是否参与筛选：日期条件总是生效，文字条件需要非空内容。
    public var isActive: Bool { kind == .date || !trimmedText.isEmpty }

    /// 创建一个条件；日期默认是今天。
    public init(
        kind: Kind,
        text: String = "",
        relation: DateRelation = .after,
        date: Date = Date(),
        endDate: Date = Date()
    ) {
        id = UUID()
        self.kind = kind
        self.text = text
        self.relation = relation
        self.date = date
        self.endDate = endDate
    }

    /// 日期条件换算成提交人日期的上下限，单位为 Unix 秒，两端都包含在内。
    ///
    /// 所选那一天总在结果里：“之后” 从这一天的 0 点开始，“之前” 截止到这一天结束，区间从起始日开始、到结束日结束。
    /// 一天的长短按日历计算，夏令时切换的那天是 23 或 25 小时。
    package func bounds(in calendar: Calendar) -> (since: Int64?, until: Int64?) {
        guard kind == .date else { return typedBounds(in: calendar) }

        let start = calendar.startOfDay(for: date)
        let next = calendar.date(byAdding: .day, value: 1, to: start) ?? start

        switch relation {
        case .after:
            return (Int64(start.timeIntervalSince1970), nil)

        case .before:
            return (nil, Int64(next.timeIntervalSince1970) - 1)

        case .range:
            // 结束日早于起始日时交换两端
            let end = calendar.startOfDay(for: endDate)
            let lower = min(start, end)
            let upper = calendar.date(byAdding: .day, value: 1, to: max(start, end)) ?? max(start, end)

            return (Int64(lower.timeIntervalSince1970), Int64(upper.timeIntervalSince1970) - 1)
        }
    }
}

// MARK: - Typed Dates

extension HistorySearchCondition {
    /// 键入的日期依次按短、中、长三种日期样式解析，不带时间，用日历自身的区域；取第一个解析成功的。
    ///
    /// - Parameter calendar: 解析与换算整天所用的日历。
    package func typedDate(in calendar: Calendar) -> Date? {
        let formatter = DateFormatter()

        formatter.calendar = calendar
        formatter.locale = calendar.locale ?? .current
        formatter.timeZone = calendar.timeZone
        formatter.timeStyle = .none

        for style in [DateFormatter.Style.short, .medium, .long] {
            formatter.dateStyle = style

            if let date = formatter.date(from: trimmedText) {
                return date
            }
        }

        return nil
    }

    /// 键入日期的上下限：起点取那一天的 0 点，终点取那一天的 23:59:59；解析不出日期时没有上下限。
    private func typedBounds(in calendar: Calendar) -> (since: Int64?, until: Int64?) {
        guard let typed = typedDate(in: calendar) else { return (nil, nil) }

        let start = calendar.startOfDay(for: typed)

        guard kind == .untilDate else { return (Int64(start.timeIntervalSince1970), nil) }

        let next = calendar.date(byAdding: .day, value: 1, to: start) ?? start
        return (nil, Int64(next.timeIntervalSince1970) - 1)
    }
}

// MARK: - HistoryQuery

/// 历史列表的查询：搜索条件、排序方式与是否只沿第一父提交。
public struct HistoryQuery: Sendable, Equatable {
    /// 提交的排列方式。
    public enum Order: Sendable, Equatable {
        /// Git 默认的提交人日期倒序，不保证子提交先于父提交。
        case `default`

        /// 子提交总在父提交之前，同一分支上的提交尽量相邻。
        case topological

        /// 子提交总在父提交之前，其余按提交人日期倒序。
        case date
    }

    /// 说明、作者与提交人条件的写法，原始值是 Git 配置 `grep.patternType` 的取值。
    package enum PatternType: String, Sendable, Equatable {
        /// 基本正则。
        case basic

        /// 扩展正则。
        case extended

        /// 按字面匹配。
        case fixed

        /// Perl 正则，要求 Git 编译时带上 PCRE。
        case perl

        /// 交给 Git 的参数。
        var argument: String {
            switch self {
            case .basic: "--basic-regexp"
            case .extended: "--extended-regexp"
            case .fixed: "--fixed-strings"
            case .perl: "--perl-regexp"
            }
        }

        /// 从 Rust FFI 正则写法枚举构造领域枚举。
        package init(ffi: FfiHistoryPatternType) {
            switch ffi {
            case .basic:
                self = .basic

            case .extended:
                self = .extended

            case .fixed:
                self = .fixed

            case .perl:
                self = .perl
            }
        }

        /// 转换为 Rust FFI 正则写法枚举。
        package var ffiValue: FfiHistoryPatternType {
            switch self {
            case .basic:
                .basic

            case .extended:
                .extended

            case .fixed:
                .fixed

            case .perl:
                .perl
            }
        }
    }

    /// 排列方式。
    public var order: Order

    /// 合并提交只沿第一父提交向前。
    public var firstParentOnly: Bool

    /// 搜索条件，按界面中的顺序。
    public var conditions: [HistorySearchCondition]

    /// 换算日期条件所用的日历。
    public var calendar: Calendar

    /// 说明、作者与提交人条件的写法，由历史读取按仓库生效的配置填写。
    package var patternType = PatternType.basic

    /// 是否有生效的搜索条件。
    public var isSearching: Bool { conditions.contains(where: \.isActive) }

    /// log 与 rev-list 共用的筛选参数：第一父、信息、作者、提交人与日期，不含路径。
    package var filterArguments: [String] {
        let active = conditions.filter(\.isActive)
        var arguments = firstParentOnly ? ["--first-parent"] : []

        // 说明、作者与提交人按 patternType 的写法匹配并忽略大小写；
        // 写法显式交给 Git：log 会读 grep.patternType 而 rev-list 不读，不写明时两者的结果对不上
        let patterns = active.compactMap { condition -> String? in
            switch condition.kind {
            case .message: "--grep=" + condition.trimmedText
            case .author: "--author=" + condition.trimmedText
            case .committer: "--committer=" + condition.trimmedText
            case .file, .hash, .date, .sinceDate, .untilDate: nil
            }
        }

        if !patterns.isEmpty {
            arguments += ["-i", patternType.argument] + patterns
        }

        // 多个日期条件取交集：下限取最晚的，上限取最早的
        let bounds = active
            .filter { [.date, .sinceDate, .untilDate].contains($0.kind) }
            .map { $0.bounds(in: calendar) }

        if let since = bounds.compactMap(\.since).max() {
            arguments.append("--since=@\(since)")
        }

        if let until = bounds.compactMap(\.until).min() {
            arguments.append("--until=@\(until)")
        }

        return arguments
    }

    /// 生效的说明、作者与提交人条件，按 patternType 的写法交给 Git；有它们时才需要按仓库的配置定下写法。
    package var patternConditions: [HistorySearchCondition] {
        conditions.filter { $0.isActive && [.message, .author, .committer].contains($0.kind) }
    }

    /// 排序参数；两项都要求时 Git 以后出现的 `--date-order` 为准。
    package var orderArguments: [String] {
        switch order {
        case .default: []
        case .topological: ["--topo-order"]
        case .date: ["--date-order"]
        }
    }

    /// 文件条件的路径，放在 `--` 之后按字面匹配。
    package var paths: [String] {
        conditions.filter { $0.kind == .file && $0.isActive }.map(\.trimmedText)
    }

    /// 哈希条件的前缀，统一为小写；不是十六进制的输入保留原样，查不到任何提交。
    package var hashPrefixes: [String] {
        conditions.filter { $0.kind == .hash && $0.isActive }.map { $0.trimmedText.lowercased() }
    }

    /// 使用当前平台的 Rust POSIX 正则校验器判断是否存在无法编译的搜索条件。
    package var hasInvalidPattern: Bool {
        hasInvalidPattern(using: RustRegexValidator())
    }

    /// 创建查询，默认按拓扑序、不筛选。
    public init(
        order: Order = .topological,
        firstParentOnly: Bool = false,
        conditions: [HistorySearchCondition] = [],
        calendar: Calendar = .current
    ) {
        self.order = order
        self.firstParentOnly = firstParentOnly
        self.conditions = conditions
        self.calendar = calendar
    }

    /// 将查询条件与本地日历换算的时间边界打包为 Rust FFI 查询结构。
    package func toFfiQuery() -> FfiHistoryQuery {
        let ffiOrder: FfiHistoryOrder =
            switch order {
            case .default:
                .default

            case .topological:
                .topological

            case .date:
                .date
            }

        // 无筛选条件时跳过多次闭包过滤，直接构造空条件结构。
        guard !conditions.isEmpty else {
            return FfiHistoryQuery(
                order: ffiOrder,
                firstParentOnly: firstParentOnly,
                messages: [],
                authors: [],
                committers: [],
                since: nil,
                until: nil,
                paths: [],
                hashPrefixes: [],
                patternType: patternType.ffiValue
            )
        }

        let active = conditions.filter(\.isActive)

        let messages = active
            .filter { $0.kind == .message }
            .map(\.trimmedText)

        let authors = active
            .filter { $0.kind == .author }
            .map(\.trimmedText)

        let committers = active
            .filter { $0.kind == .committer }
            .map(\.trimmedText)

        // 多个日期条件取交集：下限取最晚的，上限取最早的。
        let bounds = active
            .filter { [.date, .sinceDate, .untilDate].contains($0.kind) }
            .map { $0.bounds(in: calendar) }

        return FfiHistoryQuery(
            order: ffiOrder,
            firstParentOnly: firstParentOnly,
            messages: messages,
            authors: authors,
            committers: committers,
            since: bounds.compactMap(\.since).max(),
            until: bounds.compactMap(\.until).min(),
            paths: paths,
            hashPrefixes: hashPrefixes,
            patternType: patternType.ffiValue
        )
    }

    /// 只有依赖 POSIX 正则的条件需要调用平台校验器，Perl 由仓库上的 Git 校验。
    package func hasInvalidPattern(using validator: some RegexValidator) -> Bool {
        switch patternType {
        case .basic, .extended:
            patternConditions.contains {
                !validator.accepts($0.trimmedText, extended: patternType == .extended)
            }

        case .fixed, .perl:
            false
        }
    }

    /// 两个查询是否读出同样的提交：只比较交给 Git 的参数，空条件与条件的身份不算差别。
    public func hasSameResults(as other: Self) -> Bool {
        orderArguments == other.orderArguments
            && filterArguments == other.filterArguments
            && paths == other.paths
            && hashPrefixes == other.hashPrefixes
    }
}
