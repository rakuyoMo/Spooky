import AppKit
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - List

extension BranchesReviewTests {
    /// 列表的规则：行变化后没有仍在列表里的选中时选第一行；读屏的超前 / 落后一个提交时用单数；
    /// 基准菜单先列当前基准、分隔线，再列其它分支，过滤只留匹配的分支；轻扫删除对当前分支只发提示音。
    func checkListRules(session: RepositorySession) throws {
        let review = session.branchesReview
        let ids = review.items(
            conditions: [:],
            order: BranchesReviewOrder(filter: .all, sort: .name, ascending: true),
            staleMonths: 3
        )
        .map(\.id)

        try #require(ids.count == 3)

        // 自动选中：没有选中时选第一行，仍有选中的行在列表里时不动
        review.selectedIDs = []
        review.selectFirstIfNeeded(in: ids)
        #expect(review.selectedIDs == [ids[0]])

        review.selectedIDs = [ids[1]]
        review.selectFirstIfNeeded(in: ids)
        #expect(review.selectedIDs == [ids[1]])

        // 所选的行不在新的行里（如它成了基准）时改选新的第一行
        review.selectFirstIfNeeded(in: Array(ids.dropFirst(2)))
        #expect(review.selectedIDs == [ids[2]])

        // 读屏文字：一个提交用单数键，其它用复数键
        #expect(
            BranchesReviewRow.countsLabel(ReferenceDivergence(ahead: 1, behind: 2))
                == AppLocalization.text(
                    "review.counts",
                    AppLocalization.text("review.ahead.one"),
                    AppLocalization.text("review.behind", 2)
                )
        )

        try checkBaseMenu(session: session)
        try checkSwipeDelete(session: session)
    }
}

// MARK: - Helpers

extension BranchesReviewTests {
    /// 基准菜单：顶部过滤框，当前基准、分隔线、本地分支、分隔线、远端分支；某组无剩余项时不生成多余分隔线；过滤与恢复正常。
    private func checkBaseMenu(session: RepositorySession) throws {
        let branches = session.history.branches.filter(\.isLocal)
        let base = try #require(session.branchesReview.base)
        let menu = ReferenceFilterMenu()
        let localEntries = branches.map { ReferenceFilterMenu.Entry(id: $0.id, title: $0.name) }
        let remoteEntries = [
            ReferenceFilterMenu.Entry(id: "refs/remotes/origin/main", title: "origin/main"),
            ReferenceFilterMenu.Entry(id: "refs/remotes/origin/feature", title: "origin/feature"),
        ]
        let baseEntry = ReferenceFilterMenu.Entry(id: base.id, title: base.name)

        // 单组（Reflog 等调用路径）
        menu.rebuild(groups: [localEntries], current: baseEntry, emptyTitle: "")
        #expect(menu.menu.items.first?.view != nil)
        #expect(
            menu.menu.items.dropFirst().map { $0.isSeparatorItem ? "|" : $0.title }
                == [base.name, "|"] + branches.filter { $0.id != base.id }.map(\.name)
        )

        // 双组：搜索、选中分支、分隔线、本地分支、分隔线、远端分支
        let otherLocals = branches.filter { $0.id != base.id }.map(\.name)
        menu.rebuild(groups: [localEntries, remoteEntries], current: baseEntry, emptyTitle: "")
        #expect(
            menu.menu.items.dropFirst().map { $0.isSeparatorItem ? "|" : $0.title }
                == [base.name, "|"] + otherLocals + ["|", "origin/main", "origin/feature"]
        )

        menu.filter("CON")
        #expect(menu.menu.items.dropFirst().filter { !$0.isHidden }.map(\.title) == ["conflict"])

        menu.filter("")
        #expect(menu.menu.items.allSatisfy { !$0.isHidden })

        // 某组仅剩当前选中项或为空时，不产生连续或悬空分隔线
        menu.rebuild(groups: [[baseEntry], remoteEntries], current: baseEntry, emptyTitle: "")
        #expect(
            menu.menu.items.dropFirst().map { $0.isSeparatorItem ? "|" : $0.title }
                == [base.name, "|", "origin/main", "origin/feature"]
        )

        menu.rebuild(groups: [[baseEntry], []], current: baseEntry, emptyTitle: "")
        #expect(menu.menu.items.dropFirst().map { $0.isSeparatorItem ? "|" : $0.title } == [base.name])
    }

    /// 轻扫删除：当前分支不打开删除确认，其它分支打开与右键删除相同的确认。
    private func checkSwipeDelete(session: RepositorySession) throws {
        var targets: [[String]] = []
        session.onReferenceRequest = { request in
            if case .deleteBranches(let references) = request {
                targets.append(references.map(\.name))
            }
        }

        let list = BranchesReviewListView(session: session) { _ in }
        let head = try #require(session.headBranch)
        let conflict = try #require(session.history.branches.first { $0.name == "conflict" })

        list.deleteBySwipe(head)
        list.deleteBySwipe(conflict)

        #expect(targets == [["conflict"]])
    }
}
