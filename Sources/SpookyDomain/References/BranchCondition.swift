import Foundation

// MARK: - BranchCondition

/// 一个本地分支的整理状态：最后更新时间、跟踪错误与是否为基准分支。
///
/// 全部来自引用快照：时间取 for-each-ref 的 `creatordate`，跟踪错误取 `%(upstream)` 与快照里是否还有这个引用。
/// 侧边栏的注记与分支整理视图共用它。
public struct BranchCondition: Sendable, Equatable {
    /// 本地分支的完整引用名。
    public let reference: String

    /// 顶端提交的提交时间；读不到时为 nil。
    public let lastUpdated: Date?

    /// 配置了上游、但上游引用已不存在时（Git 记作 gone）为上游的完整引用名，否则为 nil。
    public let missingUpstream: String?

    /// 分支本身是不是基准分支；基准分支不显示陈旧标记。
    public let isBase: Bool

    /// 是否有跟踪错误。
    public var hasTrackingError: Bool { missingUpstream != nil }

    /// 创建分支整理状态。
    public init(reference: String, lastUpdated: Date?, missingUpstream: String?, isBase: Bool) {
        self.reference = reference
        self.lastUpdated = lastUpdated
        self.missingUpstream = missingUpstream
        self.isBase = isBase
    }

    /// 最后更新早于 `months` 个月前即为陈旧；恰好落在阈值上不算，读不到时间的分支与基准分支也不算。
    ///
    /// - Parameters:
    ///   - months: 陈旧阈值的月数，按日历月计算。
    ///   - now: 判断时刻，测试传入固定时间。
    ///   - calendar: 计算月份所用的日历。
    public func isStale(months: Int, now: Date = Date(), calendar: Calendar = .current) -> Bool {
        guard
            !isBase,
            months > 0,
            let lastUpdated,
            let threshold = calendar.date(byAdding: .month, value: -months, to: now)
        else {
            return false
        }

        return lastUpdated < threshold
    }
}
