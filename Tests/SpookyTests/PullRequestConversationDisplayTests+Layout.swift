import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Layout & Narrow Width Verification

extension PullRequestConversationDisplayTests {
    /// 验证 `PullRequestLabelFlow` 的超宽文本多行折行与 `.center` 垂直居中对齐。
    static func verifyLabelFlowWrappingAndCentering() throws {
        let longText = String(repeating: "long-label-event-description ", count: 12)
        let flowView = PullRequestLabelFlow(verticalAlignment: .center) {
            Text(longText)
                .font(.system(size: 12))

            PullRequestLabelChip(label: PullRequestLabel(name: "bug", color: "d73a4a"))
        }

        let flowController = NSHostingController(rootView: flowView)
        let narrowSize = flowController.sizeThatFits(
            in: NSSize(width: 180, height: CGFloat.greatestFiniteMagnitude)
        )
        let wideSize = flowController.sizeThatFits(
            in: NSSize(width: 900, height: CGFloat.greatestFiniteMagnitude)
        )

        #expect(
            narrowSize.height > wideSize.height * 2,
            "超宽文本未正确折行：narrow=\(narrowSize.height), wide=\(wideSize.height)"
        )

        let centeredHost = NSHostingView(
            rootView: PullRequestLabelFlow(verticalAlignment: .center) {
                FixedSizeProbeView(identifier: "short-item", size: CGSize(width: 40, height: 10))
                FixedSizeProbeView(identifier: "tall-item", size: CGSize(width: 40, height: 30))
            }
        )
        centeredHost.frame = NSRect(x: 0, y: 0, width: 200, height: 60)
        centeredHost.layoutSubtreeIfNeeded()

        let frames = probeFrames(in: centeredHost)
        let shortFrame = try #require(frames["short-item"])
        let tallFrame = try #require(frames["tall-item"])
        #expect(abs(shortFrame.midY - tallFrame.midY) <= 1.0, "垂直居中未对齐：short=\(shortFrame), tall=\(tallFrame)")
    }

    /// 验证 `PullRequestLabelFlow` 在零宽、无界、未指定与极窄宽度下的稳定性，以及宿主复用同分段数不同内容时的高度更新。
    static func verifyLabelFlowEdgeWidthsAndReuse() throws {
        let label = PullRequestLabel(name: "documentation", color: "0075ca")
        let flow = PullRequestLabelFlow(verticalAlignment: .center) {
            Text("alice added")
                .font(.system(size: 12))

            PullRequestLabelChip(label: label)

            Text("label")
                .font(.system(size: 12))
        }

        let controller = NSHostingController(rootView: flow)

        // 核对 width == 0、.infinity、nil（unspecified）与极窄宽度均返回有限非负尺寸
        let zeroSize = controller.sizeThatFits(in: NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude))
        let infiniteSize = controller.sizeThatFits(
            in: NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        )
        let unspecifiedSize = controller.sizeThatFits(in: NSSize(width: -1, height: -1))
        let ultraNarrowSize = controller.sizeThatFits(in: NSSize(width: 40, height: CGFloat.greatestFiniteMagnitude))

        #expect(zeroSize.width.isFinite && zeroSize.height.isFinite && zeroSize.height > 0)
        #expect(infiniteSize.width.isFinite && infiniteSize.height.isFinite && infiniteSize.height > 0)
        #expect(unspecifiedSize.width.isFinite && unspecifiedSize.height.isFinite && unspecifiedSize.height > 0)
        #expect(ultraNarrowSize.height > infiniteSize.height)

        // 复用同一 `NSHostingController` 切换同为 3 分段但内容长短不同的标签事件，验证高度同步重算
        let session = makeSession()
        defer { session.close() }

        let now = Date()
        let request = makeRequest(createdAt: now)
        let shortEvent = PullRequestEvent(
            id: "ev-short",
            actor: HostingUser(username: "a", name: nil),
            createdAt: now,
            kind: .labeled(PullRequestLabel(name: "ui", color: "0075ca"))
        )
        let longEvent = PullRequestEvent(
            id: "ev-long",
            actor: HostingUser(username: String(repeating: "long_contributor_", count: 3), name: nil),
            createdAt: now,
            kind: .labeled(PullRequestLabel(name: "needs-extra-architecture-review", color: "d73a4a"))
        )

        let shortGroup = try #require(PullRequestTimelineEventGroup.group([shortEvent]).first)
        let longGroup = try #require(PullRequestTimelineEventGroup.group([longEvent]).first)

        let reuseController = NSHostingController(
            rootView: PullRequestConversationEventRow(session: session, request: request, group: shortGroup)
        )
        let shortHeight = reuseController.sizeThatFits(
            in: NSSize(width: 340, height: CGFloat.greatestFiniteMagnitude)
        ).height

        reuseController.rootView = PullRequestConversationEventRow(
            session: session,
            request: request,
            group: longGroup
        )
        let longHeight = reuseController.sizeThatFits(
            in: NSSize(width: 340, height: CGFloat.greatestFiniteMagnitude)
        ).height

        #expect(
            longHeight > shortHeight + 10,
            "宿主复用同分段数更长标签事件后高度未增长：short=\(shortHeight), long=\(longHeight)"
        )
    }

    /// 验证事件行内嵌 `systemNote` 与 `reviewSubmitted` 多行 Markdown 列表在 720 pt 下利用可用宽度不卡 360 pt。
    static func verifySystemNoteAndReviewSubmittedWidth() throws {
        let session = makeSession()
        defer { session.close() }

        let now = Date()
        let request = makeRequest(createdAt: now)
        let noteBody = """
            - 这是一条很长的系统说明事件列表内容，用于验证在移除多余 Spacer 并为 contentArea 补齐横向撑满约束后，事件行中的 Markdown 文本不会提前在 360 pt 处换行。
            """

        let noteEvent = PullRequestEvent(
            id: "ev-note-wide",
            actor: HostingUser(username: "alice", name: nil),
            createdAt: now,
            kind: .systemNote(noteBody)
        )
        let noteGroup = try #require(PullRequestTimelineEventGroup.group([noteEvent]).first)

        let noteHost = NSHostingView(
            rootView: PullRequestConversationEventRow(session: session, request: request, group: noteGroup)
        )
        noteHost.frame = NSRect(x: 0, y: 0, width: 720, height: 240)
        noteHost.layoutSubtreeIfNeeded()

        let textViews = descendantTextViews(in: noteHost)
        let noteTextView = try #require(textViews.first { $0.string.contains("移除多余 Spacer") })
        #expect(noteTextView.frame.width >= 470, "系统说明事件行文本宽度过窄：\(noteTextView.frame.width)")

        // 验证 `reviewSubmitted` 附带多行 Markdown 列表正文时同样展开至全宽
        let reviewBody = """
            - 评审总评第一项：检查时间线事件行在 720 pt 桌面宽度下的 Markdown 列表排版是否充分利用右侧空间而不在 360 pt 处提前折行。
            - 评审总评第二项：确认第二条列表项同样继承外层容器宽度并保持行高测算稳定准确。
            """
        let reviewEvent = PullRequestEvent(
            id: "ev-review-wide",
            actor: HostingUser(username: "bob", name: nil),
            createdAt: now,
            kind: .reviewSubmitted(state: .commented, body: reviewBody)
        )
        let reviewGroup = try #require(PullRequestTimelineEventGroup.group([reviewEvent]).first)

        let reviewHost = NSHostingView(
            rootView: PullRequestConversationEventRow(session: session, request: request, group: reviewGroup)
        )
        reviewHost.frame = NSRect(x: 0, y: 0, width: 720, height: 280)
        reviewHost.layoutSubtreeIfNeeded()

        let reviewViews = descendantTextViews(in: reviewHost)
        let firstItem = try #require(reviewViews.first { $0.string.contains("评审总评第一项") })
        let secondItem = try #require(reviewViews.first { $0.string.contains("评审总评第二项") })

        #expect(firstItem.frame.width >= 580, "评审正文首项宽度过窄：\(firstItem.frame.width)")
        #expect(secondItem.frame.width >= 580, "评审正文次项宽度过窄：\(secondItem.frame.width)")
    }

    /// 验证事件行操作者用户名为空、纯空白或含首尾空白时的兜底与裁剪行为。
    static func verifyActorNameFallback() throws {
        let session = makeSession()
        defer { session.close() }

        let now = Date()
        let request = makeRequest(createdAt: now)
        let someone = AppLocalization.text("pullRequests.event.someone")

        let cases: [(String?, String)] = [
            (nil, someone),
            ("", someone),
            ("   \t\n ", someone),
            ("  alice  ", "alice"),
        ]

        for (index, item) in cases.enumerated() {
            let actor = item.0.map { HostingUser(username: $0, name: nil) }
            let event = PullRequestEvent(
                id: "ev-actor-\(index)",
                actor: actor,
                createdAt: now,
                kind: .closed
            )
            let group = try #require(PullRequestTimelineEventGroup.group([event]).first)
            let row = PullRequestConversationEventRow(session: session, request: request, group: group)

            #expect(row.actorName == item.1)
        }
    }

    /// 验证 524 pt 窄宽下评审线程带超长用户名与全部操作按钮时，带秒时间戳保持完整宽度不被压缩截断。
    static func verifyNarrowReviewThreadTimestampNotTruncated() async throws {
        let longUsername = "super_long_code_reviewer_account_name_for_narrow_window_truncation_test"
        let (session, cleanup) = try await makeAuthenticatedSession(username: longUsername)
        defer { cleanup() }

        let now = Date(timeIntervalSince1970: 1_766_624_409)
        let request = makeRequest(createdAt: now)
        let comment = PullRequestComment(
            id: 99,
            author: HostingUser(username: longUsername, name: nil),
            body: "Please keep the full timestamp visible even on narrow widths.",
            createdAt: now,
            isReviewComment: true,
            discussionID: "disc-narrow"
        )

        // 确认 Edit / Delete / Reply 全部按钮处于启用状态，与超长用户名共同挤压时间戳
        #expect(session.canModify(comment))
        #expect(session.canReply(to: comment))

        let thread = PullRequestReviewThread(
            id: "rt-narrow",
            location: PullRequestCodeLocation(
                path: "Sources/Spooky/PullRequests/PullRequestReviewThreadRow.swift",
                endLine: 170,
                side: .right,
                diffHunk: "@@ -168,3 +168,4 @@\n ctx\n+new"
            ),
            isResolved: false,
            comments: [comment]
        )

        let row = PullRequestReviewThreadRow(
            session: session,
            request: request,
            thread: thread,
            showsDiffSnippet: false
        )
        let expectedTimestamp = row.commentTimestamp(comment)

        let host = NSHostingView(rootView: row)
        host.frame = NSRect(x: 0, y: 0, width: 524, height: 140)
        host.layoutSubtreeIfNeeded()

        if let rep = host.bitmapImageRepForCachingDisplay(in: host.bounds) {
            host.cacheDisplay(in: host.bounds, to: rep)
        }

        let expectedWidth = NSAttributedString(
            string: expectedTimestamp,
            attributes: [.font: NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .regular)]
        ).size().width

        // 定位评论正文 `NSTextView` 与左侧头像，在评论顶栏水平带上核对时间戳图层宽度不被截断
        let bodyView = try #require(
            descendantTextViews(in: host).first { $0.string.contains("full timestamp visible") }
        )
        let bodyFrame = bodyView.convert(bodyView.bounds, to: host)
        let headerBandFrames = drawingLayerFrames(in: host)
            .filter { frame in
                // 评论顶栏位于正文上方且在卡片顶栏（30 pt）之下，文本高度约 12–18 pt
                let inHeaderBand = host.isFlipped
                    ? (frame.maxY <= bodyFrame.minY + 2 && frame.minY >= 38)
                    : (frame.minY >= bodyFrame.maxY - 2 && frame.maxY <= host.bounds.height - 38)
                return inHeaderBand && frame.height >= 11 && frame.height <= 19 && frame.minX >= 95
            }
            .sorted { $0.minX < $1.minX }

        #expect(headerBandFrames.count >= 2, "未定位到评论顶栏用户名与时间戳图层：\(headerBandFrames)")

        let usernameFrame = headerBandFrames[0]
        let timestampFrame = headerBandFrames[1]
        let fullUsernameWidth = NSAttributedString(
            string: longUsername,
            attributes: [.font: NSFont.systemFont(ofSize: 12, weight: .semibold)]
        ).size().width

        #expect(usernameFrame.width < fullUsernameWidth * 0.6, "超长用户名应优先截断：\(usernameFrame.width)")
        #expect(
            timestampFrame.width >= floor(expectedWidth),
            "524 pt 窄宽下评审时间戳被压缩截断：actual=\(timestampFrame.width), expected>=\(expectedWidth)"
        )
    }

    /// 构造绑定指定 GitHub 登录用户的隔离网络会话与清理闭包。
    private static func makeAuthenticatedSession(
        username: String
    ) async throws -> (RepositorySession, () -> Void) {
        let directory = try FileViewsTests.temporaryDirectory()
        let defaultsDirectory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-narrow-review-" + UUID().uuidString)

        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        _ = try await runner.run(["remote", "add", "origin", "https://github.com/group/project.git"])

        let defaults = try #require(UserDefaults(suiteName: defaultsDirectory.appending(path: "defaults").path))
        let accounts = HostingAccounts(
            defaults: defaults,
            credentials: MemoryCredentials(),
            session: OfflineURLProtocol.session()
        )
        _ = try accounts.save(
            HostingUser(username: username, name: nil),
            on: .github,
            authentication: .personalAccessToken,
            token: "t"
        )

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.pullRequests.accounts = accounts
        session.pullRequests.load(runner: runner)
        await until { session.pullRequests.isLoaded }

        let cleanup = {
            session.close()
            try? FileManager.default.removeItem(at: defaultsDirectory)
            try? FileManager.default.removeItem(at: directory)
        }

        return (session, cleanup)
    }

    /// 递归收集视图树中所有 `FixedSizeProbeNSView` 换算到宿主坐标系中的布局框。
    private static func probeFrames(in host: NSView) -> [String: NSRect] {
        var frames: [String: NSRect] = [:]

        func visit(_ view: NSView) {
            if let probe = view as? FixedSizeProbeNSView {
                frames[probe.probeIdentifier] = probe.convert(probe.bounds, to: host)
            }

            for subview in view.subviews {
                visit(subview)
            }
        }

        visit(host)
        return frames
    }

    /// 递归收集视图树中的所有 `NSTextView`。
    private static func descendantTextViews(in root: NSView) -> [NSTextView] {
        var result: [NSTextView] = []

        if let textView = root as? NSTextView {
            result.append(textView)
        }

        for subview in root.subviews {
            result.append(contentsOf: descendantTextViews(in: subview))
        }

        return result
    }

    /// 递归收集宿主视图图层树中所有叶子绘制图层并换算到宿主坐标系。
    private static func drawingLayerFrames(in host: NSView) -> [NSRect] {
        guard let rootLayer = host.layer else {
            return []
        }

        var frames: [NSRect] = []

        func visit(_ layer: CALayer) {
            let children = layer.sublayers ?? []

            if children.isEmpty {
                let converted = rootLayer.convert(layer.bounds, from: layer)

                if converted.width > 0, converted.height > 0 {
                    frames.append(converted)
                }

                return
            }

            for child in children {
                visit(child)
            }
        }

        visit(rootLayer)
        return frames
    }
}

// MARK: - OfflineURLProtocol

/// 立即返回不可达错误的本地 `URLProtocol` 桩，避免测试触网。
private final class OfflineURLProtocol: URLProtocol {
    /// 生成仅经本协议的临时会话。
    static func session() -> URLSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [Self.self]
        return URLSession(configuration: configuration)
    }

    /// 拦截所有测试会话请求。
    override class func canInit(with _: URLRequest) -> Bool { true }

    /// 原样透传请求。
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    /// 同步回报网络不可达错误。
    override func startLoading() {
        client?.urlProtocol(self, didFailWithError: URLError(.cannotConnectToHost))
    }

    /// 无需清理取消状态。
    override func stopLoading() { }
}

// MARK: - FixedSizeProbeView

/// 供 `PullRequestLabelFlow` 布局几何校验使用的固定尺寸 AppKit 探针视图。
private struct FixedSizeProbeView: NSViewRepresentable {
    /// 探针标识。
    let identifier: String

    /// 期望固定尺寸。
    let size: CGSize

    /// 创建承载标识与尺寸的 AppKit 视图。
    func makeNSView(context _: Context) -> FixedSizeProbeNSView {
        FixedSizeProbeNSView(probeIdentifier: identifier, preferredSize: size)
    }

    /// 尺寸与标识为静态值，无需额外更新。
    func updateNSView(_: FixedSizeProbeNSView, context _: Context) { }

    /// 始终报告固定尺寸。
    func sizeThatFits(_: ProposedViewSize, nsView _: FixedSizeProbeNSView, context _: Context) -> CGSize? {
        size
    }
}

// MARK: - FixedSizeProbeNSView

/// 记录自身探针标识的最小 `NSView`。
private final class FixedSizeProbeNSView: NSView {
    /// 探针标识。
    let probeIdentifier: String

    /// 固有尺寸。
    private let preferredSize: CGSize

    /// 报告固定固有尺寸。
    override var intrinsicContentSize: NSSize { preferredSize }

    /// 初始化探针视图。
    init(probeIdentifier: String, preferredSize: CGSize) {
        self.probeIdentifier = probeIdentifier
        self.preferredSize = preferredSize
        super.init(frame: NSRect(origin: .zero, size: preferredSize))
    }

    /// 探针视图由代码创建。
    @available(*, unavailable)
    required init?(coder _: NSCoder) {
        fatalError("FixedSizeProbeNSView 不从归档恢复")
    }
}
