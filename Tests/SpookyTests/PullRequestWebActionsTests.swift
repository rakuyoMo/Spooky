import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestWebActionsTests

/// Pull Request / Merge Request 网页链接校验、浏览器打开、剪贴板复制及讨论头部菜单规则测试。
@MainActor
struct PullRequestWebActionsTests {
    /// 核对合法与非法 `webURL` 的校验边界、浏览器打开回调以及唯一命名剪贴板的安全写入。
    @Test("网页链接校验、浏览器打开与安全剪贴板复制")
    func webURLValidationOpenAndCopy() throws {
        let httpsURL = try #require(URL(string: "https://github.com/owner/repo/pull/42"))
        let httpURL = try #require(URL(string: "http://gitlab.local:8080/group/project/-/merge_requests/7"))
        let upperSchemeURL = try #require(URL(string: "HTTPS://EXAMPLE.COM/owner/repo/pull/9"))

        // 合法的 http / https（含大写 scheme）均应通过校验
        for url in [httpsURL, httpURL, upperSchemeURL] {
            #expect(PullRequestWebActions.validURL(for: Self.request(author: "me", webURL: url)) == url)
        }

        // 缺失、非 http(s) 协议、无主机名与相对地址均应被拒绝
        let parsedInvalidURLs = try [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "ssh://git@github.com/owner/repo",
            "https:///missing-host",
            "https://:8080/no-host",
            "/relative/pull/1",
        ].map { try #require(URL(string: $0)) }
        let invalidURLs: [URL?] = [nil] + parsedInvalidURLs

        for invalid in invalidURLs {
            #expect(PullRequestWebActions.validURL(for: Self.request(author: "me", webURL: invalid)) == nil)
        }

        // openInBrowser 仅在地址合法时调用 opener 并透传返回值
        var opened: [URL] = []
        let validRequest = Self.request(author: "me", webURL: httpsURL)

        let openedTrue = PullRequestWebActions.openInBrowser(validRequest) {
            opened.append($0)
            return true
        }
        let openedFalse = PullRequestWebActions.openInBrowser(validRequest) {
            opened.append($0)
            return false
        }

        #expect(openedTrue)
        #expect(!openedFalse)
        #expect(opened == [httpsURL, httpsURL])

        var invalidOpenCount = 0

        for invalid in invalidURLs {
            let request = Self.request(author: "me", webURL: invalid)
            let result = PullRequestWebActions.openInBrowser(request) { _ in
                invalidOpenCount += 1
                return true
            }

            #expect(!result)
        }

        #expect(invalidOpenCount == 0)

        // copyURL 使用独立剪贴板验证：非法地址不改动既有内容，合法地址写入完整字符串
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }

        pasteboard.clearContents()
        #expect(pasteboard.setString("existing-content", forType: .string))

        for invalid in invalidURLs {
            let request = Self.request(author: "me", webURL: invalid)
            #expect(!PullRequestWebActions.copyURL(request, to: pasteboard))
            #expect(pasteboard.string(forType: .string) == "existing-content")
        }

        for url in [httpsURL, httpURL] {
            let request = Self.request(author: "me", webURL: url)
            #expect(PullRequestWebActions.copyURL(request, to: pasteboard))
            #expect(pasteboard.string(forType: .string) == url.absoluteString)
        }
    }

    /// 核对讨论头部右键菜单在作者本人 / 他人请求与合法 / 缺失链接组合下的菜单结构、启用状态与选区保留。
    @Test("讨论头部右键菜单与列表菜单启用规则")
    func conversationHeaderMenuAndListAvailability() async throws {
        let fixture = try await PullRequestCommentRulesTests.Fixture.make(service: .github)
        defer { fixture.close() }

        let validURL = try #require(URL(string: "https://github.com/group/project/pull/4"))
        let fileURL = try #require(URL(string: "file:///tmp/pull-4"))

        // 作者本人 + 合法链接：编辑标题、打开浏览器与复制链接全部启用
        let ownWithURL = Self.request(author: "me", webURL: validURL)
        #expect(Self.headerMenu(for: ownWithURL, in: fixture.session) == Self.expectedHeaderMenu(edit: true, web: true))
        #expect(fixture.session.canEditPullRequest(ownWithURL))
        #expect(PullRequestWebActions.validURL(for: ownWithURL) == validURL)

        // 作者本人 + 缺失或非法链接：编辑标题启用，网页操作禁用
        for invalidURL in [nil, fileURL] {
            let request = Self.request(author: "me", webURL: invalidURL)
            #expect(Self.headerMenu(for: request, in: fixture.session) == Self.expectedHeaderMenu(edit: true, web: false))
            #expect(PullRequestWebActions.validURL(for: request) == nil)
        }

        // 他人请求 + 合法链接：编辑标题禁用，但打开浏览器与复制链接仍保持启用
        let otherWithURL = Self.request(author: "other", webURL: validURL)
        #expect(Self.headerMenu(for: otherWithURL, in: fixture.session) == Self.expectedHeaderMenu(edit: false, web: true))
        #expect(!fixture.session.canEditPullRequest(otherWithURL))
        #expect(PullRequestWebActions.validURL(for: otherWithURL) == validURL)

        // 他人请求 + 缺失链接：全部菜单项禁用
        let otherWithoutURL = Self.request(author: "other", webURL: nil)
        #expect(Self.headerMenu(for: otherWithoutURL, in: fixture.session) == Self.expectedHeaderMenu(edit: false, web: false))

        // 已选中其他行时右键点击不可选中的头部行，仍按头部行生成菜单且不改选区
        let (coordinator, outline) = Self.makeConversationOutline(for: otherWithURL, in: fixture.session)
        let descriptionRow = try #require(
            (0 ..< outline.numberOfRows).first {
                (outline.item(atRow: $0) as? PullRequestConversationView.Node)?.item.key == .description
            }
        )

        outline.selectRowIndexes(IndexSet(integer: descriptionRow), byExtendingSelection: false)
        outline.simulatedClickedRow = 0

        let menu = NSMenu()
        menu.autoenablesItems = false
        coordinator.menuNeedsUpdate(menu)

        #expect(Self.describe(menu) == Self.expectedHeaderMenu(edit: false, web: true))
        #expect(outline.selectedRowIndexes == IndexSet(integer: descriptionRow))
    }

    /// 核对经 `RequestServer` → Rust `HostingClient` / `check_web_url` → FFI → Swift `PullRequest.webURL` → `PullRequestWebActions` 的完整端到端链路。
    @Test("托管 API 响应经 Rust 校验与 FFI 桥接到网页操作的端到端链路")
    func endToEndHostingResponseToWebActions() async throws {
        let host = UUID().uuidString.lowercased() + RequestServer.domain
        let expectedURLString = "https://" + host + "/group/project/-/merge_requests/1"
        let (session, cleanup) = try await Self.loadHostingSession(
            host: host,
            entries: [
                RequestServer.Entry(
                    iid: 1,
                    state: "opened",
                    branch: "feature",
                    character: "a",
                    pipeline: nil,
                    webURL: expectedURLString
                ),
                RequestServer.Entry(
                    iid: 2,
                    state: "opened",
                    branch: "xss",
                    character: "b",
                    pipeline: nil,
                    webURL: "javascript:alert(1)"
                ),
                RequestServer.Entry(
                    iid: 3,
                    state: "opened",
                    branch: "spaces",
                    character: "c",
                    pipeline: nil,
                    webURL: "https://" + host + "/group/project/-/merge_requests/3?q=a b"
                ),
                RequestServer.Entry(
                    iid: 4,
                    state: "opened",
                    branch: "missing",
                    character: "d",
                    pipeline: nil,
                    webURL: nil
                ),
            ]
        )
        defer { cleanup() }

        let byNumber = Dictionary(uniqueKeysWithValues: session.pullRequests.items.map { ($0.id.number, $0) })

        // 合法 HTTPS 地址经 Rust `check_web_url` 与 FFI 完整送达 Swift 网页动作
        let validRequest = try #require(byNumber[1])
        let expectedURL = try #require(URL(string: expectedURLString))

        #expect(validRequest.webURL == expectedURL)
        #expect(PullRequestWebActions.validURL(for: validRequest) == expectedURL)

        var opened: [URL] = []

        #expect(
            PullRequestWebActions.openInBrowser(validRequest) {
                opened.append($0)
                return true
            }
        )
        #expect(opened == [expectedURL])

        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }

        #expect(PullRequestWebActions.copyURL(validRequest, to: pasteboard))
        #expect(pasteboard.string(forType: .string) == expectedURLString)

        // 非法协议、含未编码空格与缺失 `web_url` 的请求在 Rust 侧即被过滤为 nil，不触发打开或覆盖剪贴板
        for number in [2, 3, 4] {
            let blockedRequest = try #require(byNumber[number])

            #expect(blockedRequest.webURL == nil)
            #expect(PullRequestWebActions.validURL(for: blockedRequest) == nil)
            #expect(!PullRequestWebActions.openInBrowser(blockedRequest) { _ in true })
            #expect(!PullRequestWebActions.copyURL(blockedRequest, to: pasteboard))
            #expect(pasteboard.string(forType: .string) == expectedURLString)
        }
    }
}

// MARK: - Helpers

extension PullRequestWebActionsTests {
    /// 支持注入 `clickedRow` 的大纲列表子类，便于无窗口验证不可选中行的右键菜单。
    private final class ClickableOutlineView: NSOutlineView {
        /// 测试注入的右键点击行号。
        var simulatedClickedRow = -1

        /// 返回测试注入的点击行号。
        override var clickedRow: Int { simulatedClickedRow }
    }

    /// 头部右键菜单涉及的资源键列表。
    private static let headerMenuKeys = [
        "pullRequests.editTitle.menu",
        "pullRequests.openInBrowser",
        "pullRequests.copyURL",
    ]

    /// 构造指定作者与网页地址的 GitHub 测试请求。
    private static func request(author: String, webURL: URL?) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "group/project", number: 4),
            title: "t",
            body: "描述",
            state: .open,
            isDraft: false,
            author: HostingUser(username: author, name: nil),
            createdAt: Date(timeIntervalSince1970: 0),
            updatedAt: Date(timeIntervalSince1970: 0),
            source: PullRequestBranch(project: "group/project", branch: "feature", sha: ""),
            target: PullRequestBranch(project: "group/project", branch: "main", sha: ""),
            webURL: webURL
        )
    }

    /// 生成期望的头部菜单语言无关描述。
    private static func expectedHeaderMenu(edit: Bool, web: Bool) -> [String] {
        let editState = edit ? "on" : "off"
        let webState = web ? "on" : "off"

        return [
            "pullRequests.editTitle.menu:\(editState)",
            "-",
            "pullRequests.openInBrowser:\(webState)",
            "pullRequests.copyURL:\(webState)",
        ]
    }

    /// 创建并加载讨论视图协调器与可点击大纲列表。
    private static func makeConversationOutline(
        for request: PullRequest,
        in session: RepositorySession
    ) -> (PullRequestConversationView.Coordinator, ClickableOutlineView) {
        let conversation = PullRequestConversationView(
            session: session,
            request: request,
            comments: [],
            commits: [],
            canComment: true
        )
        let coordinator = PullRequestConversationView.Coordinator(conversation)

        let frame = NSRect(x: 0, y: 0, width: 600, height: 800)
        let outline = ClickableOutlineView(frame: frame)
        outline.allowsMultipleSelection = true

        let column = NSTableColumn(identifier: .init("conversation"))
        column.width = frame.width
        outline.addTableColumn(column)
        outline.outlineTableColumn = column

        outline.delegate = coordinator
        outline.dataSource = coordinator
        coordinator.outline = outline
        coordinator.update(conversation)

        return (coordinator, outline)
    }

    /// 在指定请求的讨论头部行触发 `menuNeedsUpdate(_:)` 并返回描述数组。
    private static func headerMenu(for request: PullRequest, in session: RepositorySession) -> [String] {
        let (coordinator, outline) = makeConversationOutline(for: request, in: session)
        outline.simulatedClickedRow = 0

        let menu = NSMenu()
        menu.autoenablesItems = false
        coordinator.menuNeedsUpdate(menu)
        return describe(menu)
    }

    /// 将菜单项转换为 “资源键:on/off” 或 “-” 的语言无关表示。
    private static func describe(_ menu: NSMenu) -> [String] {
        menu.items.map { item in
            guard !item.isSeparatorItem else {
                return "-"
            }

            let key = headerMenuKeys.first { AppLocalization.text($0) == item.title } ?? item.title
            return key + (item.isEnabled ? ":on" : ":off")
        }
    }

    /// 搭建绑定到 `RequestServer` 的临时仓库与会话，并等待 Merge Request 列表加载完成。
    private static func loadHostingSession(
        host: String,
        entries: [RequestServer.Entry]
    ) async throws -> (session: RepositorySession, cleanup: () -> Void) {
        let instance = try #require(HostingInstance.gitlab(address: "https://" + host))
        RequestServer.install(host, entries: entries)

        let directory = try FileViewsTests.temporaryDirectory()
        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        _ = try await runner.run(["remote", "add", "origin", "https://" + host + "/group/project.git"])

        let defaultsDirectory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-pr-web-e2e-" + UUID().uuidString)
        let defaults = try #require(UserDefaults(suiteName: defaultsDirectory.appending(path: "defaults").path))

        let accounts = HostingAccounts(
            defaults: defaults,
            credentials: MemoryCredentials(),
            session: RequestServer.session()
        )

        try accounts.save(
            HostingUser(username: "me", name: nil),
            on: instance,
            authentication: .personalAccessToken,
            token: "t"
        )

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.pullRequests.accounts = accounts
        session.pullRequests.persistence = UserDefaultsPersistence(defaults: defaults)
        session.pullRequests.load(runner: runner)

        await until { session.pullRequests.isLoaded }
        #expect(session.pullRequests.failure == nil)

        let cleanup = {
            session.close()
            RequestServer.remove(host)
            try? FileManager.default.removeItem(at: defaultsDirectory)
            try? FileManager.default.removeItem(at: directory)
        }

        return (session, cleanup)
    }
}
