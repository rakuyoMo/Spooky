import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Edge Case & In-Place Update Tests

extension PullRequestConversationDetailsTests {
    /// 验证同 PR 刷新包含重复 `comment.id` 与重复 `event.id` 时，
    /// 已展开 `.description` / `.comment` / `.event` `<details>` 的清理路径不会崩溃。
    @Test("同 PR 刷新含重复评论与事件 ID 时清理 details 不崩溃")
    func samePullRequestRefreshWithDuplicateIDsDoesNotCrash() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let now = Date(timeIntervalSince1970: 1_766_624_400)
        let descBody = Self.multilineDetailsMarkdown(anchor: "ANCHOR-DUP-DESC", summary: "Desc", marker: "DUP-DESC")
        let commentBody = Self.multilineDetailsMarkdown(anchor: "ANCHOR-DUP-C1", summary: "Comment", marker: "DUP-C1")
        let eventBody = Self.multilineDetailsMarkdown(anchor: "ANCHOR-DUP-EV", summary: "Event", marker: "DUP-EV")

        let request = Self.makeRequest(number: 501, body: descBody)
        let comment = Self.makeComment(id: 77, body: commentBody, createdAt: now)
        let event = PullRequestEvent(
            id: "ev-dup",
            actor: HostingUser(username: "alice", name: nil),
            createdAt: now.addingTimeInterval(30),
            kind: .systemNote(eventBody)
        )

        let initial = Self.makeConversation(session: session, request: request, comments: [comment], events: [event])
        let coordinator = PullRequestConversationView.Coordinator(initial)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(initial)
        #expect(outline.numberOfRows > 0)

        // 1. 同时展开描述、评论与事件行上的 `<details>`，确保三种行类型索引均参与清理
        coordinator.toggleDetails(for: .description, path: "b.1", defaultOpen: false)
        coordinator.toggleDetails(for: .comment(77), path: "b.1", defaultOpen: false)
        coordinator.toggleDetails(for: .event("ev-dup"), path: "b.1", defaultOpen: false)
        #expect(coordinator.expandedDetails.count == 3)

        // 2. 构造含重复 comment.id 与重复 event.id 的同 PR 刷新，必须正常完成且不崩溃
        let duplicateComment = Self.makeComment(id: 77, body: "Duplicate comment", createdAt: now.addingTimeInterval(10))
        let duplicateEvent = PullRequestEvent(
            id: "ev-dup",
            actor: HostingUser(username: "bob", name: nil),
            createdAt: now.addingTimeInterval(40),
            kind: .systemNote("Duplicate note")
        )

        let refreshed = Self.makeConversation(
            session: session,
            request: request,
            comments: [comment, duplicateComment],
            events: [event, duplicateEvent]
        )
        coordinator.update(refreshed)

        // 3. 再次以重复旧快照刷新到编辑后的正文，验证新旧字典均安全处理重复键
        let editedComment = Self.makeComment(
            id: 77,
            body: "Edited comment",
            createdAt: now,
            updatedAt: now.addingTimeInterval(90)
        )
        let secondRefresh = Self.makeConversation(
            session: session,
            request: request,
            comments: [editedComment, duplicateComment],
            events: [event, duplicateEvent]
        )
        coordinator.update(secondRefresh)

        #expect(coordinator.expandedDetails.count == 2)
        #expect(coordinator.expandedDetails[.init(itemKey: .comment(77), path: "b.1")] == nil)
        #expect(try #require(coordinator.expandedDetails[.init(itemKey: .description, path: "b.1")] as Bool?))
        #expect(try #require(coordinator.expandedDetails[.init(itemKey: .event("ev-dup"), path: "b.1")] as Bool?))
    }

    /// 验证将真实 `outline` 挂入离屏窗口并选中目标行后触发 `toggleDetails`，
    /// 在屏 `NSHostingView` 原地更新未销毁重建、选中状态不丢失且行高同步增长。
    @Test("真实挂窗 outline 原地刷新保留 NSHostingView 实例与行选区并更新行高")
    func windowedOutlineInPlaceTogglePreservesHostingViewSelectionAndUpdatesHeight() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let now = Date(timeIntervalSince1970: 1_766_624_400)
        let descBody = Self.multilineDetailsMarkdown(anchor: "ANCHOR-INPLACE", summary: "Details", marker: "INPLACE-BODY")
        let eventBody = Self.multilineDetailsMarkdown(anchor: "ANCHOR-EV-INPLACE", summary: "Ev", marker: "EV-INPLACE")
        let reviewBody = Self.multilineDetailsMarkdown(anchor: "ANCHOR-RT-INPLACE", summary: "Rt", marker: "RT-INPLACE")

        let request = Self.makeRequest(number: 502, body: descBody)
        let event = PullRequestEvent(
            id: "ev-inplace",
            actor: HostingUser(username: "alice", name: nil),
            createdAt: now,
            kind: .systemNote(eventBody)
        )
        let thread = Self.makeReviewThread(
            id: "rt-inplace",
            comments: [Self.makeComment(id: 51, body: reviewBody, createdAt: now.addingTimeInterval(30), isReviewComment: true)]
        )

        let conversation = Self.makeConversation(
            session: session,
            request: request,
            events: [event],
            reviewThreads: [thread]
        )
        let coordinator = PullRequestConversationView.Coordinator(conversation)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)

        let scrollView = NSScrollView(frame: NSRect(x: 0, y: 0, width: 600, height: 1200))
        scrollView.documentView = outline
        let window = Self.hostInWindow(scrollView, size: NSSize(width: 600, height: 1200))
        defer { window.close() }

        coordinator.update(conversation)
        window.layoutIfNeeded()
        window.displayIfNeeded()

        // 1. 选中描述行并记录在屏 NSHostingView 实例与初始行高
        let descNode = try Self.node(for: .description, in: outline)
        let descRow = outline.row(forItem: descNode)
        #expect(descRow >= 0)

        outline.selectRowIndexes(IndexSet(integer: descRow), byExtendingSelection: false)
        let descHostBefore = try #require(
            outline.view(atColumn: 0, row: descRow, makeIfNecessary: false)
                as? NSHostingView<PullRequestConversationTextRow>
        )
        let descHeightBefore = outline.rect(ofRow: descRow).height

        // 2. 触发 toggleDetails 展开描述行，断言 NSHostingView 指针一致、选区保留且行高同步增长
        coordinator.toggleDetails(for: .description, path: "b.1", defaultOpen: false)
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let descHostAfter = try #require(
            outline.view(atColumn: 0, row: descRow, makeIfNecessary: false)
                as? NSHostingView<PullRequestConversationTextRow>
        )
        #expect(descHostAfter === descHostBefore)
        #expect(outline.selectedRowIndexes == IndexSet(integer: descRow))
        #expect(outline.rect(ofRow: descRow).height > descHeightBefore + 40)

        // 3. 验证事件行与评审线程行同样原地更新在屏 NSHostingView 而不重建
        let eventRow = outline.row(forItem: try Self.node(for: .event("ev-inplace"), in: outline))
        let eventHostBefore = try #require(
            outline.view(atColumn: 0, row: eventRow, makeIfNecessary: false)
                as? NSHostingView<PullRequestConversationEventRow>
        )
        let eventHeightBefore = outline.rect(ofRow: eventRow).height

        coordinator.toggleDetails(for: .event("ev-inplace"), path: "b.1", defaultOpen: false)
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let eventHostAfter = outline.view(atColumn: 0, row: eventRow, makeIfNecessary: false)
        #expect(eventHostAfter === eventHostBefore)
        #expect(outline.rect(ofRow: eventRow).height > eventHeightBefore + 40)

        let threadRow = outline.row(forItem: try Self.node(for: .reviewThread("rt-inplace"), in: outline))
        let threadHostBefore = try #require(
            outline.view(atColumn: 0, row: threadRow, makeIfNecessary: false)
                as? NSHostingView<PullRequestReviewThreadRow>
        )
        let threadHeightBefore = outline.rect(ofRow: threadRow).height

        coordinator.toggleDetails(for: .reviewThread("rt-inplace"), path: "c51/b.1", defaultOpen: false)
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let threadHostAfter = outline.view(atColumn: 0, row: threadRow, makeIfNecessary: false)
        #expect(threadHostAfter === threadHostBefore)
        #expect(outline.rect(ofRow: threadRow).height > threadHeightBefore + 40)
    }

    /// 验证已解决评审线程执行 Show → 展开线程内评论 `<details>` → Hide → Show 后，
    /// `<details>` 保持展开态且行高恢复为展开高度。
    @Test("已解决评审线程 Show / 展开 details / Hide / Show 往返保留展开态与行高")
    func resolvedReviewThreadRoundTripPreservesDetailsExpansionAndHeight() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let now = Date(timeIntervalSince1970: 1_766_624_400)
        let request = Self.makeRequest(number: 503, body: "Overview")
        let reply = Self.makeComment(
            id: 61,
            body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-RES-RT", summary: "Resolved Details", marker: "RES-SECRET"),
            createdAt: now,
            isReviewComment: true
        )
        let thread = Self.makeReviewThread(id: "rt-resolved", comments: [reply], isResolved: true)

        let conversation = Self.makeConversation(session: session, request: request, reviewThreads: [thread])
        let coordinator = PullRequestConversationView.Coordinator(conversation)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)

        let scrollView = NSScrollView(frame: NSRect(x: 0, y: 0, width: 600, height: 900))
        scrollView.documentView = outline
        let window = Self.hostInWindow(scrollView, size: NSSize(width: 600, height: 900))
        defer { window.close() }

        coordinator.update(conversation)
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let threadNode = try Self.node(for: .reviewThread("rt-resolved"), in: outline)
        let threadRow = outline.row(forItem: threadNode)
        let hiddenHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)

        let host = try #require(
            outline.view(atColumn: 0, row: threadRow, makeIfNecessary: false)
                as? NSHostingView<PullRequestReviewThreadRow>
        )

        // 1. 触发 Show 展开已解决评审线程，行高增大但 `<details>` 仍处于收起态
        let showAction = try #require(host.rootView.onToggleExpanded)
        showAction()
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let shownHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)
        #expect(shownHeight > hiddenHeight + 20)
        #expect(!Self.descendantTextViews(in: host).contains { $0.string.contains("RES-SECRET") })

        // 2. 展开线程内评论的 `<details>`，验证行高进一步增大且展开正文可见
        try Self.clickDetailsBelow(anchor: "ANCHOR-RES-RT", in: host, window: window)
        let expandedDetailsHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)
        #expect(expandedDetailsHeight > shownHeight + 40)
        #expect(Self.descendantTextViews(in: host).contains { $0.string.contains("RES-SECRET") })

        // 3. 触发 Hide 收起已解决线程，行高精确回到收起态
        let hideAction = try #require(host.rootView.onToggleExpanded)
        hideAction()
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let rehiddenHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)
        #expect(abs(rehiddenHeight - hiddenHeight) <= 1)

        // 4. 再次触发 Show 展开线程：`<details>` 必须仍保持展开、行高恢复为展开高度且宿主未重建
        let reshowAction = try #require(host.rootView.onToggleExpanded)
        reshowAction()
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let reshownHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)
        #expect(abs(reshownHeight - expandedDetailsHeight) <= 1)
        #expect(Self.descendantTextViews(in: host).contains { $0.string.contains("RES-SECRET") })
        #expect(outline.view(atColumn: 0, row: threadRow, makeIfNecessary: false) === host)
    }

    /// 验证 `Coordinator` 模式下 `<details open>` 收起写入 `false`、重展回收字典条目，
    /// 再次收起后切换 PR 清空展开覆盖字典。
    @Test("Coordinator 模式 details open 收起写入 false、重展回收条目且切 PR 清空")
    func coordinatorDetailsOpenSymmetricCollapseReopenAndSwitchReset() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let openBody = Self.multilineDetailsMarkdown(
            anchor: "ANCHOR-OPEN-E",
            summary: "Default Open",
            marker: "OPEN-E-BODY",
            isOpen: true
        )
        let requestA = Self.makeRequest(number: 504, body: openBody)
        let requestB = Self.makeRequest(number: 505, body: openBody)

        let conversationA = Self.makeConversation(session: session, request: requestA)
        let coordinator = PullRequestConversationView.Coordinator(conversationA)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(conversationA)

        let nodeA = try Self.node(for: .description, in: outline)
        let initialOpenHeight = coordinator.outlineView(outline, heightOfRowByItem: nodeA)
        #expect(coordinator.expandedDetails.isEmpty)

        let (windowA, cellA) = try Self.mountCell(
            for: nodeA,
            coordinator: coordinator,
            outline: outline,
            height: initialOpenHeight
        )
        defer { windowA.close() }
        #expect(Self.descendantTextViews(in: cellA).contains { $0.string.contains("OPEN-E-BODY") })

        // 1. 点击收起默认展开的 `<details open>`：字典写入 `false` 且行高显著减小
        try Self.clickDetailsBelow(anchor: "ANCHOR-OPEN-E", in: cellA, window: windowA)
        let collapsedHeight = coordinator.outlineView(outline, heightOfRowByItem: nodeA)
        #expect(coordinator.expandedDetails.count == 1)
        #expect(try !#require(coordinator.expandedDetails.values.first as Bool?))
        #expect(collapsedHeight < initialOpenHeight - 40)

        // 2. 再次点击重新展开：回到文档默认态时回收字典条目，行高恢复到初始展开高度
        try Self.clickDetailsBelow(anchor: "ANCHOR-OPEN-E", in: cellA, window: windowA)
        let reopenedHeight = coordinator.outlineView(outline, heightOfRowByItem: nodeA)
        #expect(coordinator.expandedDetails.isEmpty)
        #expect(abs(reopenedHeight - initialOpenHeight) <= 1)

        // 3. 再次收起后切换到 PR B：覆盖字典清空且 PR B 恢复默认展开高度
        try Self.clickDetailsBelow(anchor: "ANCHOR-OPEN-E", in: cellA, window: windowA)
        #expect(try !#require(coordinator.expandedDetails.values.first as Bool?))

        coordinator.update(Self.makeConversation(session: session, request: requestB))
        #expect(coordinator.expandedDetails.isEmpty)

        let heightB = try Self.rowHeight(for: .description, coordinator: coordinator, outline: outline)
        #expect(abs(heightB - initialOpenHeight) <= 1)
    }
}
