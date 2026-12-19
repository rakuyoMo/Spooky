import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - BranchConditionTests

/// 分支的陈旧阈值按日历月计算，并区分无时间和基准分支。
struct BranchConditionTests {
    /// 陈旧按日历月比较：恰好在阈值上不算，早一秒就算；基准分支与读不到时间的分支从不陈旧。
    @Test("陈旧阈值的边界")
    func staleBoundary() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try #require(TimeZone(identifier: "UTC"))
        let now = try #require(calendar.date(from: DateComponents(year: 2026, month: 5, day: 31, hour: 12)))
        let threshold = try #require(calendar.date(byAdding: .month, value: -3, to: now))

        let onThreshold = condition(lastUpdated: threshold)
        #expect(!onThreshold.isStale(months: 3, now: now, calendar: calendar))

        let earlier = condition(lastUpdated: threshold.addingTimeInterval(-1))
        #expect(earlier.isStale(months: 3, now: now, calendar: calendar))
        #expect(!earlier.isStale(months: 4, now: now, calendar: calendar))
        #expect(!earlier.isStale(months: 0, now: now, calendar: calendar))

        #expect(!condition(lastUpdated: .distantPast, isBase: true).isStale(months: 1, now: now, calendar: calendar))
        #expect(!condition(lastUpdated: nil).isStale(months: 1, now: now, calendar: calendar))
    }

    /// 按快照顺序处理 Git 字节不同、Swift 视为同一键的两个引用。
    @Test("整理状态兼容 Unicode 等价的引用键")
    func equivalentReferenceNames() throws {
        let names = ["refs/heads/caf\u{e9}", "refs/heads/cafe\u{301}"]
        let snapshot = ReferenceSnapshot(
            references: names.map {
                RepositoryReference(
                    id: $0,
                    objectID: "",
                    objectType: "commit",
                    upstream: nil,
                    upstreamRemote: nil,
                    upstreamBranch: nil,
                    symbolicTarget: nil
                )
            },
            remotes: []
        )

        // Rust 按字节认定第二条是唯一的基准，Swift 合并等价键时保留其状态。
        let conditions = RepositoryReferences.conditions(in: snapshot, bases: [names[1]])
        #expect(conditions.count == 1)
        let equivalent = try #require(conditions[names[0]])
        #expect(equivalent.isBase)
    }

}

// MARK: - Helpers

extension BranchConditionTests {
    /// 只关心时间与是否为基准的分支状态。
    private func condition(lastUpdated: Date?, isBase: Bool = false) -> BranchCondition {
        BranchCondition(
            reference: "refs/heads/topic",
            lastUpdated: lastUpdated,
            missingUpstream: nil,
            isBase: isBase
        )
    }
}
