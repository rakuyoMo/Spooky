import AppKit
import Foundation
import SpookyDomain
import SpookyMacAdapters
import SwiftUI
import Testing

@testable import Spooky

// MARK: - PullRequestConversationDisplayTests

/// 讨论区事件行底色、标签流式排版、标签多语言分段与全操作绝对时间展示测试。
@MainActor
struct PullRequestConversationDisplayTests {
    /// 核对各类讨论行在 `rowViewForItem` 中返回的行底样式：事件行与提交组统一使用 `.eventGroup`。
    @Test("讨论区事件行与提交组共享交替底色样式")
    func conversationRowViewStyles() throws {
        _ = NSApplication.shared

        let session = Self.makeSession()
        defer { session.close() }

        let baseDate = Date(timeIntervalSince1970: 1_766_624_400)
        let conversation = Self.makeFullConversation(session: session, baseDate: baseDate)
        let coordinator = PullRequestConversationView.Coordinator(conversation)
        let outline = PullRequestCommentRulesTests.outline(for: coordinator)
        coordinator.update(conversation)

        var seenEventCount = 0
        var seenTypes: Set<String> = []

        for row in 0 ..< outline.numberOfRows {
            let node = try #require(outline.item(atRow: row) as? PullRequestConversationView.Node)
            let rowView = try #require(
                coordinator.outlineView(outline, rowViewForItem: node) as? PullRequestConversationRowView
            )

            switch node.item {
            case .header, .labels, .reviewThread:
                seenTypes.insert("plain")
                #expect(rowView.style == .plain)

            case .description, .comment, .addComment:
                seenTypes.insert("separated")
                #expect(rowView.style == .separated)

            case .group:
                seenTypes.insert("group")
                #expect(rowView.style == .eventGroup)

            case .event:
                seenEventCount += 1
                #expect(rowView.style == .eventGroup)

            case .commit, .spacer:
                seenTypes.insert("commitOrSpacer")
                #expect(rowView.style == .event)
            }
        }

        #expect(seenEventCount == 5)
        #expect(seenTypes == ["plain", "separated", "group", "commitOrSpacer"])
    }

    /// 核对讨论区在相对日期设置下仍显示含时分秒的绝对时间，且午夜 `00:00:01` 提交的分组标题不跨日。
    @Test("讨论区全操作在相对日期设置下仍显示含时分秒的绝对时间且午夜提交组不跨日")
    func conversationUsesAbsoluteTimestampsIgnoringRelativeSetting() throws {
        _ = NSApplication.shared

        let defaults = UserDefaults.standard
        let previousFormat = defaults.object(forKey: CommitDateFormat.key)
        defaults.set(CommitDateFormat.relative.rawValue, forKey: CommitDateFormat.key)

        defer {
            if let previousFormat {
                defaults.set(previousFormat, forKey: CommitDateFormat.key)
            } else {
                defaults.removeObject(forKey: CommitDateFormat.key)
            }
        }

        try Self.verifyAbsoluteTimestampsAndMidnightGroup()
    }

    /// 核对标签变动 5 种组合、同名标签先加后删、含占位符的用户名防注入以及全部 8 种语言资源展开。
    @Test("标签变动单行分段覆盖五种组合、防占位符注入与八种语言")
    func labelEventSegmentsCombinationsSecurityAndAllLanguages() throws {
        try Self.verifyEnglishLabelEventSegments()
        try Self.verifyAllLanguagesLabelEventSegments()
    }

    /// 核对 `PullRequestLabelFlow` 的垂直居中对齐、边界宽度、复用失效、系统说明与评审正文宽排版及空操作者兜底。
    @Test("标签流居中对齐与边界宽度复用、事件宽排版、空操作者兜底与窄窗评审时间戳")
    func labelFlowAlignmentWrappingAndSystemNoteWidth() async throws {
        _ = NSApplication.shared

        try Self.verifyLabelFlowWrappingAndCentering()
        try Self.verifyLabelFlowEdgeWidthsAndReuse()
        try Self.verifySystemNoteAndReviewSubmittedWidth()
        try Self.verifyActorNameFallback()
        try await Self.verifyNarrowReviewThreadTimestampNotTruncated()
    }
}

// MARK: - Verification Steps

extension PullRequestConversationDisplayTests {
    /// 构造覆盖全部讨论行类型（头部、标签、描述、评论、五类事件、评审线程、提交组与提交）的视图模型。
    private static func makeFullConversation(
        session: RepositorySession,
        baseDate: Date
    ) -> PullRequestConversationView {
        let request = makeRequest(createdAt: Date(timeIntervalSince1970: 1_766_620_800))
        let alice = HostingUser(username: "alice", name: nil)
        let bob = HostingUser(username: "bob", name: nil)

        let events: [PullRequestEvent] = [
            PullRequestEvent(
                id: "ev-label",
                actor: alice,
                createdAt: baseDate,
                kind: .labeled(PullRequestLabel(name: "bug", color: "d73a4a"))
            ),
            PullRequestEvent(
                id: "ev-merged",
                actor: bob,
                createdAt: baseDate.addingTimeInterval(60),
                kind: .merged
            ),
            PullRequestEvent(
                id: "ev-closed",
                actor: alice,
                createdAt: baseDate.addingTimeInterval(120),
                kind: .closed
            ),
            PullRequestEvent(
                id: "ev-review",
                actor: bob,
                createdAt: baseDate.addingTimeInterval(180),
                kind: .reviewSubmitted(state: .approved, body: "LGTM")
            ),
            PullRequestEvent(
                id: "ev-note",
                actor: alice,
                createdAt: baseDate.addingTimeInterval(240),
                kind: .systemNote("changed the description")
            ),
        ]

        let comments = [
            PullRequestComment(
                id: 1,
                author: alice,
                body: "First comment",
                createdAt: baseDate.addingTimeInterval(300)
            ),
        ]

        let reviewThreads = [
            PullRequestReviewThread(
                id: "rt-1",
                location: PullRequestCodeLocation(
                    path: "Sources/App.swift",
                    endLine: 10,
                    side: .right,
                    diffHunk: "@@ -8,3 +8,4 @@\n ctx\n+new"
                ),
                isResolved: false,
                comments: [
                    PullRequestComment(
                        id: 2,
                        author: bob,
                        body: "Nit",
                        createdAt: baseDate.addingTimeInterval(360)
                    ),
                ]
            ),
        ]

        let commits = [
            makeCommit(
                id: "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
                date: baseDate.addingTimeInterval(420)
            ),
        ]

        return PullRequestConversationView(
            session: session,
            request: request,
            comments: comments,
            events: events,
            reviewThreads: reviewThreads,
            commits: commits,
            canComment: true
        )
    }

    /// 验证讨论区 6 类行的时间文案与排版高度，以及午夜 `00:00:01` 提交组标题不跨日。
    private static func verifyAbsoluteTimestampsAndMidnightGroup() throws {
        // 构造本地时区今天 00:00:01 的时间点：同时验证相对日期屏蔽与 -2s 跨日边界
        let calendar = Calendar.current
        let todayStart = calendar.startOfDay(for: Date())
        let midnightPlusOne = todayStart.addingTimeInterval(1)
        let editedTime = midnightPlusOne.addingTimeInterval(3661)

        let expectedDay = CommitDateFormat.absolute.string(from: todayStart, calendar: calendar)
        let yesterday = try #require(calendar.date(byAdding: .day, value: -1, to: todayStart))
        let yesterdayDay = CommitDateFormat.absolute.string(from: yesterday, calendar: calendar)

        let commit = makeCommit(id: "1122334455667788990011223344556677889900", date: midnightPlusOne)
        let commitGroup = try #require(PullRequestCommitGroup.groups(of: [commit], calendar: calendar).first)

        // 提交组标题始终使用当天绝对日期，不受 -2s 排序偏移跨日影响
        let groupTitle = commitGroup.title(calendar: calendar)
        #expect(groupTitle.contains(expectedDay), "提交组标题未使用当天绝对日期：\(groupTitle)")
        #expect(!groupTitle.contains(yesterdayDay), "提交组标题误显示前一天：\(groupTitle)")

        let expectedTimestamp = CommitDateFormat.absoluteTimestamp(from: midnightPlusOne, calendar: calendar)
        let expectedEditedTimestamp = CommitDateFormat.absoluteTimestamp(from: editedTime, calendar: calendar)

        let session = makeSession()
        defer { session.close() }

        let request = makeRequest(createdAt: midnightPlusOne)
        let alice = HostingUser(username: "alice", name: nil)
        let comment = PullRequestComment(id: 10, author: alice, body: "Check", createdAt: midnightPlusOne)
        let editedComment = PullRequestComment(
            id: 11,
            author: alice,
            body: "Edited",
            createdAt: midnightPlusOne,
            updatedAt: editedTime
        )

        let event = PullRequestEvent(id: "ev-ts", actor: alice, createdAt: midnightPlusOne, kind: .closed)
        let eventGroup = try #require(PullRequestTimelineEventGroup.group([event]).first)
        let reviewThread = PullRequestReviewThread(
            id: "rt-ts",
            location: PullRequestCodeLocation(
                path: "Sources/App.swift",
                endLine: 12,
                side: .right,
                diffHunk: "@@ -10,2 +10,3 @@\n ctx\n+line"
            ),
            isResolved: false,
            comments: [comment, editedComment]
        )

        let descriptionRow = PullRequestConversationTextRow(session: session, request: request, item: .description)
        let commentRow = PullRequestConversationTextRow(session: session, request: request, item: .comment(comment))
        let editedRow = PullRequestConversationTextRow(
            session: session,
            request: request,
            item: .comment(editedComment)
        )
        let eventRow = PullRequestConversationEventRow(session: session, request: request, group: eventGroup)
        let reviewRow = PullRequestReviewThreadRow(session: session, request: request, thread: reviewThread)
        let commitRow = PullRequestConversationCommitRow(commit: commit, signatures: session.signatures)
        let groupRow = PullRequestCommitGroupRow(group: commitGroup)

        #expect(descriptionRow.title.contains(expectedTimestamp))
        #expect(commentRow.title.contains(expectedTimestamp))
        #expect(editedRow.title.contains(expectedEditedTimestamp))
        #expect(eventRow.timestampText == expectedTimestamp)
        #expect(reviewRow.commentTimestamp(comment) == expectedTimestamp)
        #expect(reviewRow.commentTimestamp(editedComment) == expectedEditedTimestamp)
        #expect(commitRow.timestampText == expectedTimestamp)

        // 确认 6 类行在 `NSHostingView` 中都能正常完成排版且高度非零
        #expect(layoutHeight(of: descriptionRow) > 0)
        #expect(layoutHeight(of: commentRow) > 0)
        #expect(layoutHeight(of: eventRow) > 0)
        #expect(layoutHeight(of: reviewRow) > 0)
        #expect(layoutHeight(of: commitRow) > 0)
        #expect(layoutHeight(of: groupRow) > 0)
    }

    /// 验证英文下的 5 种标签增删组合、同名标签先加后删、空数组与防占位符注入。
    private static func verifyEnglishLabelEventSegments() throws {
        let bug = PullRequestLabel(name: "bug", color: "d73a4a")
        let ui = PullRequestLabel(name: "ui", color: "0075ca")
        let wontfix = PullRequestLabel(name: "wontfix", color: "ffffff")

        let en = try strings(for: "en")
        let enProvider: (String) -> String = { en[$0] ?? "" }

        // 单加与多加
        #expect(
            PullRequestConversationEventRow.labelEventSegments(
                actor: "alice",
                added: [bug],
                removed: [],
                formatProvider: enProvider
            ) == [.text("alice added"), .label(bug), .text("label")]
        )
        #expect(
            PullRequestConversationEventRow.labelEventSegments(
                actor: "alice",
                added: [bug, ui],
                removed: [],
                formatProvider: enProvider
            ) == [.text("alice added"), .label(bug), .label(ui), .text("labels")]
        )

        // 单删与多删
        #expect(
            PullRequestConversationEventRow.labelEventSegments(
                actor: "alice",
                added: [],
                removed: [wontfix],
                formatProvider: enProvider
            ) == [.text("alice removed"), .label(wontfix), .text("label")]
        )
        #expect(
            PullRequestConversationEventRow.labelEventSegments(
                actor: "alice",
                added: [],
                removed: [bug, wontfix],
                formatProvider: enProvider
            ) == [.text("alice removed"), .label(bug), .label(wontfix), .text("labels")]
        )

        // 同名标签先加后删、空数组及含占位符用户名防注入
        #expect(
            PullRequestConversationEventRow.labelEventSegments(
                actor: "alice",
                added: [bug],
                removed: [bug],
                formatProvider: enProvider
            ) == [.text("alice added"), .label(bug), .text("label and removed"), .label(bug), .text("label")]
        )
        #expect(
            PullRequestConversationEventRow.labelEventSegments(
                actor: "alice",
                added: [],
                removed: [],
                formatProvider: enProvider
            ).isEmpty
        )

        let maliciousActor = "%2$@ %1$@ %@ %%"
        #expect(
            PullRequestConversationEventRow.labelEventSegments(
                actor: maliciousActor,
                added: [bug],
                removed: [wontfix],
                formatProvider: enProvider
            ) == [
                .text("\(maliciousActor) added"),
                .label(bug),
                .text("label and removed"),
                .label(wontfix),
                .text("label"),
            ]
        )
    }

    /// 验证全部 8 种语言资源在 5 种组合下均无未展开占位符且完整保留操作者与标签胶囊。
    private static func verifyAllLanguagesLabelEventSegments() throws {
        let bug = PullRequestLabel(name: "bug", color: "d73a4a")
        let ui = PullRequestLabel(name: "ui", color: "0075ca")
        let wontfix = PullRequestLabel(name: "wontfix", color: "ffffff")

        let combinations: [([PullRequestLabel], [PullRequestLabel])] = [
            ([bug], []),
            ([bug, ui], []),
            ([], [wontfix]),
            ([], [bug, wontfix]),
            ([bug, ui], [wontfix]),
        ]

        for language in AppLocalization.languages {
            let table = try strings(for: language)
            let provider: (String) -> String = { table[$0] ?? "" }

            for (added, removed) in combinations {
                let segments = PullRequestConversationEventRow.labelEventSegments(
                    actor: "alice",
                    added: added,
                    removed: removed,
                    formatProvider: provider
                )

                let labels = segments.compactMap { segment -> PullRequestLabel? in
                    guard case .label(let label) = segment else { return nil }
                    return label
                }

                let textParts = segments.compactMap { segment -> String? in
                    guard case .text(let value) = segment else { return nil }
                    return value
                }

                let joinedText = textParts.joined(separator: " ")

                #expect(labels == added + removed, "标签胶囊缺失或错序：\(language)")
                #expect(joinedText.contains("alice"), "操作者名称缺失：\(language)")
                #expect(
                    !joinedText.contains("%@") && !joinedText.contains("$@"),
                    "存在未展开占位符：\(language) / \(joinedText)"
                )
            }
        }
    }
}

// MARK: - Helpers

extension PullRequestConversationDisplayTests {
    /// 创建一个不触碰真实 Git 进程的空会话。
    static func makeSession() -> RepositorySession {
        RepositorySession(engine: SpookyEngine(fileWatcher: NoopFileWatcher()))
    }

    /// 构造用于讨论区展示测试的最小请求模型。
    static func makeRequest(createdAt: Date) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "owner/repo", number: 294),
            title: "Improve PR display",
            body: "Description body",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "alice", name: nil),
            createdAt: createdAt,
            updatedAt: createdAt,
            source: PullRequestBranch(project: "owner/repo", branch: "fix", sha: "aaa"),
            target: PullRequestBranch(project: "owner/repo", branch: "main", sha: "bbb"),
            labels: [PullRequestLabel(name: "bug", color: "d73a4a")]
        )
    }

    /// 构造用于讨论区展示测试的提交模型。
    private static func makeCommit(id: String, date: Date) -> HistoryCommit {
        HistoryCommit(
            id: id,
            tree: String(repeating: "0", count: 40),
            parents: [],
            author: "Alice",
            authorEmail: "alice@example.com",
            authorDate: date,
            committer: "Alice",
            committerEmail: "alice@example.com",
            commitDate: date,
            message: "Fix timeline display"
        )
    }

    /// 读取指定语言的 `Localizable.strings` 字典。
    private static func strings(for language: String) throws -> [String: String] {
        let resources = try #require(AppLocalization.bundle.resourceURL)
        let directories = try FileManager.default.contentsOfDirectory(at: resources, includingPropertiesForKeys: nil)

        let directory = try #require(
            directories.first { $0.lastPathComponent.caseInsensitiveCompare(language + ".lproj") == .orderedSame }
        )

        let url = directory.appending(path: "Localizable.strings")
        let data = try Data(contentsOf: url)
        let values = try PropertyListSerialization.propertyList(from: data, options: [], format: nil)

        return try #require(values as? [String: String])
    }

    /// 测算 SwiftUI 视图在 720 pt 宽度下的拟合高度。
    private static func layoutHeight(of view: some View) -> CGFloat {
        let controller = NSHostingController(rootView: view)
        return controller.sizeThatFits(in: NSSize(width: 720, height: CGFloat.greatestFiniteMagnitude)).height
    }
}
