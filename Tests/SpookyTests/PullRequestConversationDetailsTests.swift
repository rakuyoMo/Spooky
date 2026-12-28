import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestConversationDetailsTests

/// 讨论区 `<details>` 折叠块的展开状态同步、行高重算、增量清理与跨 PR / 复用防串台测试。
@MainActor
struct PullRequestConversationDetailsTests {
    /// 验证在 `Coordinator` 中展开 / 收起 `<details>` 同步更新离屏行高、列宽变化重算保留展开态，
    /// 并且跨 PR 切换及切回后不发生展开态串台。
    @Test("讨论区展开 details 同步行高、列宽重算保活且切换 PR 复位不串台")
    func conversationDetailsUpdatesRowHeightResizesAndResetsAcrossPullRequests() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let body = Self.multilineDetailsMarkdown(anchor: "ANCHOR-DESC", summary: "Details", marker: "EXPANDED-BODY")
        let requestA = Self.makeRequest(number: 101, body: body)
        let requestB = Self.makeRequest(number: 102, body: body)

        let conversationA = Self.makeConversation(session: session, request: requestA)
        let coordinator = PullRequestConversationView.Coordinator(conversationA)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(conversationA)

        // 1. 定位 PR A 的描述行并量取初始收起高度，点击展开后验证行高显著增大
        let nodeA = try Self.node(for: .description, in: outline)
        let collapsedHeightA = coordinator.outlineView(outline, heightOfRowByItem: nodeA)

        let (windowA, cellA) = try Self.mountCell(
            for: nodeA,
            coordinator: coordinator,
            outline: outline,
            height: collapsedHeightA
        )
        defer { windowA.close() }

        try Self.clickDetailsBelow(anchor: "ANCHOR-DESC", in: cellA, window: windowA)
        let expandedHeightA = coordinator.outlineView(outline, heightOfRowByItem: nodeA)
        #expect(expandedHeightA > collapsedHeightA + 40)

        // 2. 列宽变化触发重算后，仍保留展开态（窄宽下高度不回落到收起态）
        let column = try #require(outline.tableColumns.first)
        column.width = 420
        coordinator.outlineViewColumnDidResize(Notification(name: NSTableView.columnDidResizeNotification))
        let resizedExpandedHeight = coordinator.outlineView(outline, heightOfRowByItem: nodeA)
        #expect(resizedExpandedHeight > collapsedHeightA + 40)

        column.width = 600
        coordinator.outlineViewColumnDidResize(Notification(name: NSTableView.columnDidResizeNotification))

        // 3. 再次点击收起，验证行高精确回落到收起态，然后重新展开为跨 PR 切换做准备
        try Self.clickDetailsBelow(anchor: "ANCHOR-DESC", in: cellA, window: windowA)
        let recollapsedHeightA = coordinator.outlineView(outline, heightOfRowByItem: nodeA)
        #expect(abs(recollapsedHeightA - collapsedHeightA) <= 1)

        try Self.clickDetailsBelow(anchor: "ANCHOR-DESC", in: cellA, window: windowA)
        #expect(coordinator.outlineView(outline, heightOfRowByItem: nodeA) > collapsedHeightA + 40)

        // 4. 切换到 PR B（同文案默认收起）及切回 PR A，均必须复位为收起态
        coordinator.update(Self.makeConversation(session: session, request: requestB))
        let nodeB = try Self.node(for: .description, in: outline)
        let heightB = coordinator.outlineView(outline, heightOfRowByItem: nodeB)
        #expect(abs(heightB - collapsedHeightA) <= 1)

        let (windowB, cellB) = try Self.mountCell(for: nodeB, coordinator: coordinator, outline: outline, height: heightB)
        defer { windowB.close() }
        #expect(!Self.descendantTextViews(in: cellB).contains { $0.string.contains("EXPANDED-BODY") })

        coordinator.update(conversationA)
        let nodeAReturn = try Self.node(for: .description, in: outline)
        #expect(abs(coordinator.outlineView(outline, heightOfRowByItem: nodeAReturn) - collapsedHeightA) <= 1)
    }

    /// 验证无外部接管的独立 `NSHostingView` 复用 `PullRequestMarkdownView` 时，
    /// 切换不同内容默认收起或默认展开的 `<details>` 均自动复位为对应初始态。
    @Test("独立 NSHostingView 复用切换不同 details 内容时自动复位")
    func standaloneMarkdownDetailsResetsWhenReusedWithDifferentContent() async throws {
        NSApplication.shared.finishLaunching()

        let markdownA = Self.multilineDetailsMarkdown(anchor: "ANCHOR-A", summary: "First Details", marker: "FIRST-BODY")
        let markdownB = Self.multilineDetailsMarkdown(anchor: "ANCHOR-B", summary: "Second Details", marker: "SECOND-BODY")
        let openMarkdownC = Self.multilineDetailsMarkdown(
            anchor: "ANCHOR-C",
            summary: "Open Details",
            marker: "OPEN-BODY",
            isOpen: true
        )

        let host = NSHostingView(rootView: PullRequestMarkdownView(text: markdownA))
        let window = Self.hostInWindow(host, size: NSSize(width: 600, height: 320))
        defer { window.close() }

        // 1. 展开 A 后切换到同为默认收起的 B，必须自动复位为收起态
        #expect(!Self.descendantTextViews(in: host).contains { $0.string.contains("FIRST-BODY") })
        try Self.clickDetailsBelow(anchor: "ANCHOR-A", in: host, window: window)
        await Self.waitUntilTextVisible("FIRST-BODY", in: host, window: window)

        host.rootView = PullRequestMarkdownView(text: markdownB)
        await Self.waitUntilTextVisible("ANCHOR-B", in: host, window: window)
        #expect(!Self.descendantTextViews(in: host).contains { $0.string.contains("SECOND-BODY") })

        // 2. 切到默认展开的 C，再切回默认收起的 A，验证默认展开与复位双向对称
        host.rootView = PullRequestMarkdownView(text: openMarkdownC)
        await Self.waitUntilTextVisible("OPEN-BODY", in: host, window: window)

        host.rootView = PullRequestMarkdownView(text: markdownA)
        await Self.waitUntilTextVisible("ANCHOR-A", in: host, window: window)
        #expect(!Self.descendantTextViews(in: host).contains { $0.string.contains("FIRST-BODY") })
    }

    /// 验证同 PR 刷新时：新增无关评论保留展开态，编辑原评论复位该评论且不影响其他评论，删除评论清理旧键。
    @Test("同 PR 刷新保留未变动评论展开态并精准清理已编辑或已删除评论")
    func samePullRequestRefreshPreservesUnchangedAndPrunesEditedOrDeletedComments() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let now = Date(timeIntervalSince1970: 1_766_624_400)
        let request = Self.makeRequest(number: 201, body: "Overview")
        let comment1 = Self.makeComment(
            id: 1,
            body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-C1", summary: "C1", marker: "C1-BODY"),
            createdAt: now
        )
        let comment2 = Self.makeComment(
            id: 2,
            body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-C2", summary: "C2", marker: "C2-BODY"),
            createdAt: now.addingTimeInterval(60)
        )

        let initial = Self.makeConversation(session: session, request: request, comments: [comment1, comment2])
        let coordinator = PullRequestConversationView.Coordinator(initial)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(initial)

        let node1 = try Self.node(for: .comment(1), in: outline)
        let node2 = try Self.node(for: .comment(2), in: outline)
        let collapsed1 = coordinator.outlineView(outline, heightOfRowByItem: node1)
        let collapsed2 = coordinator.outlineView(outline, heightOfRowByItem: node2)

        // 1. 分别展开评论 1 与评论 2 的 `<details>`
        let (win1, cell1) = try Self.mountCell(for: node1, coordinator: coordinator, outline: outline, height: collapsed1)
        defer { win1.close() }
        try Self.clickDetailsBelow(anchor: "ANCHOR-C1", in: cell1, window: win1)

        let (win2, cell2) = try Self.mountCell(for: node2, coordinator: coordinator, outline: outline, height: collapsed2)
        defer { win2.close() }
        try Self.clickDetailsBelow(anchor: "ANCHOR-C2", in: cell2, window: win2)

        #expect(coordinator.outlineView(outline, heightOfRowByItem: node1) > collapsed1 + 40)
        #expect(coordinator.outlineView(outline, heightOfRowByItem: node2) > collapsed2 + 40)

        // 2. 新增无关评论 3 后刷新：评论 1 与评论 2 的展开态均完整保留
        let comment3 = Self.makeComment(id: 3, body: "Unrelated new comment", createdAt: now.addingTimeInterval(120))
        let withThird = Self.makeConversation(
            session: session,
            request: request,
            comments: [comment1, comment2, comment3]
        )
        coordinator.update(withThird)

        let keptHeight1 = try Self.rowHeight(for: .comment(1), coordinator: coordinator, outline: outline)
        let keptHeight2 = try Self.rowHeight(for: .comment(2), coordinator: coordinator, outline: outline)
        #expect(keptHeight1 > collapsed1 + 40)
        #expect(keptHeight2 > collapsed2 + 40)

        // 3. 编辑评论 1 正文后刷新：评论 1 自动复位收起，评论 2 仍保持展开
        let edited1 = Self.makeComment(
            id: 1,
            body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-C1", summary: "C1 Edited", marker: "C1-EDITED"),
            createdAt: now,
            updatedAt: now.addingTimeInterval(180)
        )
        let withEdit = Self.makeConversation(
            session: session,
            request: request,
            comments: [edited1, comment2, comment3]
        )
        coordinator.update(withEdit)

        let editedHeight1 = try Self.rowHeight(for: .comment(1), coordinator: coordinator, outline: outline)
        let stillExpanded2 = try Self.rowHeight(for: .comment(2), coordinator: coordinator, outline: outline)
        #expect(abs(editedHeight1 - collapsed1) <= 1)
        #expect(stillExpanded2 > collapsed2 + 40)

        // 4. 删除评论 2 后刷新：评论 2 的旧展开键必须被彻底清理
        coordinator.update(Self.makeConversation(session: session, request: request, comments: [edited1, comment3]))
        #expect(coordinator.expandedDetails.isEmpty)
    }
}

// MARK: - Review Thread, Nested & Timeline Event Tests

extension PullRequestConversationDetailsTests {
    /// 验证同一评审线程内两条评论各自 `<details>` 独立互不干扰，且编辑其中一条仅复位该条评论。
    @Test("同一评审线程内多条评论的 details 命名空间独立且单条编辑精准复位")
    func reviewThreadCommentsHaveIsolatedDetailsNamespaces() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let now = Date(timeIntervalSince1970: 1_766_624_400)
        let request = Self.makeRequest(number: 301, body: "Overview")
        let reply1 = Self.makeComment(
            id: 11,
            body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-R1", summary: "R1 Details", marker: "R1-SECRET"),
            createdAt: now,
            isReviewComment: true
        )
        let reply2 = Self.makeComment(
            id: 12,
            body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-R2", summary: "R2 Details", marker: "R2-SECRET"),
            createdAt: now.addingTimeInterval(60),
            isReviewComment: true
        )

        let thread = Self.makeReviewThread(id: "rt-iso", comments: [reply1, reply2])
        let conversation = Self.makeConversation(session: session, request: request, reviewThreads: [thread])
        let coordinator = PullRequestConversationView.Coordinator(conversation)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(conversation)

        let threadNode = try Self.node(for: .reviewThread("rt-iso"), in: outline)
        let collapsedHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)

        // 1. 仅展开第一条评审评论中的 `<details>`，行高增大且仅第一条展开正文可见
        let (win1, cell1) = try Self.mountCell(
            for: threadNode,
            coordinator: coordinator,
            outline: outline,
            height: collapsedHeight
        )
        defer { win1.close() }
        try Self.clickDetailsBelow(anchor: "ANCHOR-R1", in: cell1, window: win1)

        let afterFirstHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)
        #expect(afterFirstHeight > collapsedHeight + 40)

        let (win2, cell2) = try Self.mountCell(
            for: threadNode,
            coordinator: coordinator,
            outline: outline,
            height: afterFirstHeight
        )
        defer { win2.close() }
        let textsAfterFirst = Self.descendantTextViews(in: cell2).map(\.string)
        #expect(textsAfterFirst.contains { $0.contains("R1-SECRET") })
        #expect(!textsAfterFirst.contains { $0.contains("R2-SECRET") })

        // 2. 再展开第二条评审评论中的 `<details>`，行高继续增大且两条正文均可见
        try Self.clickDetailsBelow(anchor: "ANCHOR-R2", in: cell2, window: win2)
        let afterSecondHeight = coordinator.outlineView(outline, heightOfRowByItem: threadNode)
        #expect(afterSecondHeight > afterFirstHeight + 40)

        // 3. 编辑第一条评审评论后刷新：仅第一条复位，第二条仍保持展开态
        let editedReply1 = Self.makeComment(
            id: 11,
            body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-R1", summary: "R1 Updated", marker: "R1-NEW"),
            createdAt: now,
            updatedAt: now.addingTimeInterval(120),
            isReviewComment: true
        )
        let updatedThread = Self.makeReviewThread(id: "rt-iso", comments: [editedReply1, reply2])
        coordinator.update(Self.makeConversation(session: session, request: request, reviewThreads: [updatedThread]))

        let updatedNode = try Self.node(for: .reviewThread("rt-iso"), in: outline)
        let heightAfterEdit = coordinator.outlineView(outline, heightOfRowByItem: updatedNode)
        #expect(heightAfterEdit > collapsedHeight + 40)
        #expect(heightAfterEdit < afterSecondHeight - 40)

        let (win3, cell3) = try Self.mountCell(
            for: updatedNode,
            coordinator: coordinator,
            outline: outline,
            height: heightAfterEdit
        )
        defer { win3.close() }
        let textsAfterEdit = Self.descendantTextViews(in: cell3).map(\.string)
        #expect(!textsAfterEdit.contains { $0.contains("R1-NEW") })
        #expect(textsAfterEdit.contains { $0.contains("R2-SECRET") })
    }

    /// 验证嵌套 `<details>` 外层与内层可逐级独立展开并同步更新行高。
    @Test("嵌套 details 逐级独立展开并同步更新行高")
    func nestedDetailsExpandIndependentlyWithHeightSync() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let nestedBody = """
            ANCHOR-OUTER

            <details>
            <summary>Outer Details</summary>

            ANCHOR-INNER

            <details>
            <summary>Inner Details</summary>

            INNER-DEEP-LINE 1

            INNER-DEEP-LINE 2

            INNER-DEEP-LINE 3

            INNER-DEEP-LINE 4

            </details>

            </details>
            """

        let request = Self.makeRequest(number: 401, body: nestedBody)
        let conversation = Self.makeConversation(session: session, request: request)
        let coordinator = PullRequestConversationView.Coordinator(conversation)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(conversation)

        let descNode = try Self.node(for: .description, in: outline)
        let descCollapsed = coordinator.outlineView(outline, heightOfRowByItem: descNode)

        // 1. 先展开外层：行高增长但内层折叠块仍保持收起
        let (winOuter, cellOuter) = try Self.mountCell(
            for: descNode,
            coordinator: coordinator,
            outline: outline,
            height: descCollapsed
        )
        defer { winOuter.close() }

        try Self.clickDetailsBelow(anchor: "ANCHOR-OUTER", in: cellOuter, window: winOuter)
        let descOuterExpanded = coordinator.outlineView(outline, heightOfRowByItem: descNode)
        #expect(descOuterExpanded > descCollapsed + 20)

        let (winInner, cellInner) = try Self.mountCell(
            for: descNode,
            coordinator: coordinator,
            outline: outline,
            height: descOuterExpanded
        )
        defer { winInner.close() }
        #expect(!Self.descendantTextViews(in: cellInner).contains { $0.string.contains("INNER-DEEP-LINE") })

        // 2. 再展开内层：行高进一步增大且内层正文完整渲染
        try Self.clickDetailsBelow(anchor: "ANCHOR-INNER", in: cellInner, window: winInner)
        let descBothExpanded = coordinator.outlineView(outline, heightOfRowByItem: descNode)
        #expect(descBothExpanded > descOuterExpanded + 40)
    }

    /// 验证 `reviewSubmitted` 与 `systemNote` 事件行内的 `<details>` 均独立工作、同步行高且编辑精准复位。
    @Test("reviewSubmitted 与 systemNote 事件行 details 独立工作且编辑精准复位")
    func timelineEventsReviewSubmittedAndSystemNoteDetailsSyncHeights() throws {
        NSApplication.shared.finishLaunching()

        let session = PullRequestConversationDisplayTests.makeSession()
        defer { session.close() }

        let now = Date(timeIntervalSince1970: 1_766_624_400)
        let request = Self.makeRequest(number: 402, body: "Overview")
        let reviewEvent = PullRequestEvent(
            id: "ev-review-details",
            actor: HostingUser(username: "bob", name: nil),
            createdAt: now,
            kind: .reviewSubmitted(
                state: .commented,
                body: Self.multilineDetailsMarkdown(anchor: "ANCHOR-EV-REV", summary: "Review Details", marker: "REV-BODY")
            )
        )
        let systemNoteEvent = PullRequestEvent(
            id: "ev-note-details",
            actor: HostingUser(username: "alice", name: nil),
            createdAt: now.addingTimeInterval(60),
            kind: .systemNote(
                Self.multilineDetailsMarkdown(anchor: "ANCHOR-EV-NOTE", summary: "Note Details", marker: "NOTE-BODY")
            )
        )

        let conversation = Self.makeConversation(session: session, request: request, events: [reviewEvent, systemNoteEvent])
        let coordinator = PullRequestConversationView.Coordinator(conversation)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(conversation)

        let reviewNode = try Self.node(for: .event("ev-review-details"), in: outline)
        let noteNode = try Self.node(for: .event("ev-note-details"), in: outline)
        let reviewCollapsed = coordinator.outlineView(outline, heightOfRowByItem: reviewNode)
        let noteCollapsed = coordinator.outlineView(outline, heightOfRowByItem: noteNode)

        // 1. 分别展开两类事件行中的 `<details>`，各自高度独立增大
        let (winRev, cellRev) = try Self.mountCell(
            for: reviewNode,
            coordinator: coordinator,
            outline: outline,
            height: reviewCollapsed
        )
        defer { winRev.close() }
        try Self.clickDetailsBelow(anchor: "ANCHOR-EV-REV", in: cellRev, window: winRev)
        #expect(coordinator.outlineView(outline, heightOfRowByItem: reviewNode) > reviewCollapsed + 40)

        let (winNote, cellNote) = try Self.mountCell(
            for: noteNode,
            coordinator: coordinator,
            outline: outline,
            height: noteCollapsed
        )
        defer { winNote.close() }
        try Self.clickDetailsBelow(anchor: "ANCHOR-EV-NOTE", in: cellNote, window: winNote)
        #expect(coordinator.outlineView(outline, heightOfRowByItem: noteNode) > noteCollapsed + 40)

        // 2. 更新 `systemNote` 正文后该事件行复位收起，而 `reviewSubmitted` 展开态完整保留
        let editedNote = PullRequestEvent(
            id: "ev-note-details",
            actor: HostingUser(username: "alice", name: nil),
            createdAt: now.addingTimeInterval(60),
            kind: .systemNote(
                Self.multilineDetailsMarkdown(anchor: "ANCHOR-EV-NOTE", summary: "Note Updated", marker: "NOTE-NEW")
            )
        )
        let updated = Self.makeConversation(session: session, request: request, events: [reviewEvent, editedNote])
        coordinator.update(updated)

        let keptReviewHeight = try Self.rowHeight(for: .event("ev-review-details"), coordinator: coordinator, outline: outline)
        let resetNoteHeight = try Self.rowHeight(for: .event("ev-note-details"), coordinator: coordinator, outline: outline)
        #expect(keptReviewHeight > reviewCollapsed + 40)
        #expect(abs(resetNoteHeight - noteCollapsed) <= 1)
    }
}

// MARK: - Fixtures & Helpers

extension PullRequestConversationDetailsTests {
    /// 生成带定位锚点与多行正文的 `<details>` Markdown 文本，使展开与收起有明显高度差。
    static func multilineDetailsMarkdown(
        anchor: String,
        summary: String,
        marker: String,
        isOpen: Bool = false
    ) -> String {
        let openAttr = isOpen ? " open" : ""

        return """
            \(anchor)

            <details\(openAttr)>
            <summary>\(summary)</summary>

            \(marker) line 1

            \(marker) line 2

            \(marker) line 3

            \(marker) line 4

            </details>
            """
    }

    /// 构造指定编号与正文的最小请求模型。
    static func makeRequest(number: Int, body: String) -> PullRequest {
        let now = Date(timeIntervalSince1970: 1_766_624_400)

        return PullRequest(
            id: PullRequestID(instance: .github, project: "owner/repo", number: number),
            title: "PR #\(number)",
            body: body,
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: now,
            updatedAt: now,
            source: PullRequestBranch(project: "owner/repo", branch: "feat-\(number)", sha: "aaa"),
            target: PullRequestBranch(project: "owner/repo", branch: "main", sha: "bbb")
        )
    }

    /// 构造最小讨论评论模型。
    static func makeComment(
        id: Int,
        body: String,
        createdAt: Date,
        updatedAt: Date? = nil,
        isReviewComment: Bool = false
    ) -> PullRequestComment {
        PullRequestComment(
            id: id,
            author: HostingUser(username: "alice", name: nil),
            body: body,
            createdAt: createdAt,
            updatedAt: updatedAt,
            isReviewComment: isReviewComment
        )
    }

    /// 构造最小代码评审线程模型。
    static func makeReviewThread(
        id: String,
        comments: [PullRequestComment],
        isResolved: Bool = false
    ) -> PullRequestReviewThread {
        PullRequestReviewThread(
            id: id,
            location: PullRequestCodeLocation(
                path: "Sources/App.swift",
                endLine: 10,
                side: .right,
                diffHunk: "@@ -8,2 +8,3 @@\n ctx\n+new"
            ),
            isResolved: isResolved,
            comments: comments
        )
    }

    /// 构造讨论区视图模型。
    static func makeConversation(
        session: RepositorySession,
        request: PullRequest,
        comments: [PullRequestComment] = [],
        events: [PullRequestEvent] = [],
        reviewThreads: [PullRequestReviewThread] = []
    ) -> PullRequestConversationView {
        PullRequestConversationView(
            session: session,
            request: request,
            comments: comments,
            events: events,
            reviewThreads: reviewThreads,
            commits: [],
            canComment: false
        )
    }

    /// 在大纲列表中按行身份键查找节点。
    static func node(
        for key: PullRequestConversationItem.Key,
        in outline: NSOutlineView
    ) throws -> PullRequestConversationView.Node {
        for row in 0 ..< outline.numberOfRows {
            if let node = outline.item(atRow: row) as? PullRequestConversationView.Node, node.item.key == key {
                return node
            }
        }

        throw NSError(domain: "PullRequestConversationDetailsTests", code: 1)
    }

    /// 按行身份键查出当前节点对应的测算行高。
    static func rowHeight(
        for key: PullRequestConversationItem.Key,
        coordinator: PullRequestConversationView.Coordinator,
        outline: NSOutlineView
    ) throws -> CGFloat {
        coordinator.outlineView(outline, heightOfRowByItem: try node(for: key, in: outline))
    }

    /// 将视图挂载到屏外透明测试窗口并完成排版绘制。
    static func hostInWindow(_ view: NSView, size: NSSize) -> NSWindow {
        let window = NSWindow(
            contentRect: NSRect(origin: NSPoint(x: -3000, y: -3000), size: size),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        view.frame = NSRect(origin: .zero, size: size)
        window.contentView = view
        window.orderFront(nil)
        window.layoutIfNeeded()
        window.displayIfNeeded()
        return window
    }

    /// 取出指定节点的单元格视图并挂载到屏外窗口完成排版。
    static func mountCell(
        for node: PullRequestConversationView.Node,
        coordinator: PullRequestConversationView.Coordinator,
        outline: NSOutlineView,
        height: CGFloat
    ) throws -> (NSWindow, NSView) {
        let column = try #require(outline.tableColumns.first)
        let cell = try #require(coordinator.outlineView(outline, viewFor: column, item: node))
        let window = hostInWindow(cell, size: NSSize(width: column.width, height: max(height, 140)))
        return (window, cell)
    }

    /// 等待指定文案出现在宿主视图树的 `NSTextView` 中（纯事件驱动，无固定延时）。
    private static func waitUntilTextVisible(_ needle: String, in root: NSView, window: NSWindow) async {
        await until {
            window.layoutIfNeeded()
            window.displayIfNeeded()
            return descendantTextViews(in: root).contains { $0.string.contains(needle) }
        }
    }

    /// 定位锚点段落文本视图，并在其正下方的 `<details>` 摘要行处发送原生左键点击事件。
    static func clickDetailsBelow(
        anchor: String,
        in root: NSView,
        window: NSWindow,
        offsetY: CGFloat = 18
    ) throws {
        window.layoutIfNeeded()
        window.displayIfNeeded()

        let anchorView = try #require(
            descendantTextViews(in: root).first { $0.string.contains(anchor) },
            "未找到定位锚点段落 “\(anchor)”"
        )
        let anchorRectInWindow = anchorView.convert(anchorView.bounds, to: nil)
        let clickPoint = NSPoint(x: anchorRectInWindow.minX + 24, y: anchorRectInWindow.minY - offsetY)

        let down = try #require(
            NSEvent.mouseEvent(
                with: .leftMouseDown,
                location: clickPoint,
                modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber,
                context: nil,
                eventNumber: 1,
                clickCount: 1,
                pressure: 1
            )
        )
        let up = try #require(
            NSEvent.mouseEvent(
                with: .leftMouseUp,
                location: clickPoint,
                modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber,
                context: nil,
                eventNumber: 2,
                clickCount: 1,
                pressure: 0
            )
        )

        window.sendEvent(down)
        window.sendEvent(up)
        window.layoutIfNeeded()
        window.displayIfNeeded()
    }

    /// 递归收集视图树中的所有 `NSTextView`。
    static func descendantTextViews(in root: NSView) -> [NSTextView] {
        var result: [NSTextView] = []

        if let textView = root as? NSTextView {
            result.append(textView)
        }

        for subview in root.subviews {
            result.append(contentsOf: descendantTextViews(in: subview))
        }

        return result
    }
}
