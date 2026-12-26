import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestCommentRulesTests

/// 讨论里的评论、描述与标题：只能修改与删除当前账号自己的、内容不为空的评论，只能修改自己的请求的描述与标题；
/// 普通评论仅在托管服务支持时允许回复，而代码评审评论在 GitHub 与 GitLab 上均允许回复；账号需要重新认证或没有令牌时都不可用。
@MainActor
struct PullRequestCommentRulesTests {
    /// 核对普通评论与代码评审评论在 GitHub / GitLab 上的回复、修改权限及重新认证拦截规则。
    @Test("GitHub 与 GitLab 评论及代码评审评论回复与编辑权限")
    func commentAndReviewReplyRules() async throws {
        // GitLab 普通评论与代码评审评论均支持回复
        let gitlab = try await Fixture.make(service: .gitlab)
        defer { gitlab.close() }

        let ownRegular = Self.comment(id: 1, author: "me", body: "own")
        let otherRegular = Self.comment(id: 2, author: "other", body: "other")
        let emptyOwn = Self.comment(id: 3, author: "me", body: "")
        let ownReview = Self.comment(id: 4, author: "me", body: "nit", isReviewComment: true, discussionID: "disc-1")
        let otherReview = Self.comment(
            id: 5,
            author: "other",
            body: "fix",
            isReviewComment: true,
            discussionID: "disc-2"
        )

        #expect(gitlab.session.canReplyToComments)
        #expect(gitlab.session.canReply(to: ownRegular))
        #expect(gitlab.session.canReply(to: otherRegular))
        #expect(gitlab.session.canReply(to: ownReview))
        #expect(gitlab.session.canReply(to: otherReview))
        #expect(gitlab.session.canModify(ownRegular))
        #expect(gitlab.session.canModify(ownReview))
        #expect(!gitlab.session.canModify(otherRegular))
        #expect(!gitlab.session.canModify(emptyOwn))

        // GitHub 普通评论不支持回复，但代码评审评论支持回复
        let github = try await Fixture.make(service: .github)
        defer { github.close() }

        #expect(!github.session.canReplyToComments)
        #expect(!github.session.canReply(to: ownRegular))
        #expect(!github.session.canReply(to: otherRegular))
        #expect(github.session.canReply(to: ownReview))
        #expect(github.session.canReply(to: otherReview))
        #expect(github.session.canModify(ownReview))

        // 右键菜单按相同规则启用或禁用 Reply 项
        let glRequest = try Self.request(author: "me", service: .gitlab)
        let glConversation = PullRequestConversationView(
            session: gitlab.session,
            request: glRequest,
            comments: [otherRegular],
            commits: [],
            canComment: true
        )
        let glCoordinator = PullRequestConversationView.Coordinator(glConversation)
        let glOutline = Self.outline(for: glCoordinator)
        glCoordinator.update(glConversation)
        let glMenu = Self.menu(of: glCoordinator, selecting: IndexSet(integer: 3), in: glOutline)
        #expect(glMenu.contains("pullRequests.replyComment.menu:on"))

        let ghRequest = try Self.request(author: "me", service: .github)
        let ghConversation = PullRequestConversationView(
            session: github.session,
            request: ghRequest,
            comments: [otherRegular],
            commits: [],
            canComment: true
        )
        let ghCoordinator = PullRequestConversationView.Coordinator(ghConversation)
        let ghOutline = Self.outline(for: ghCoordinator)
        ghCoordinator.update(ghConversation)
        let ghMenu = Self.menu(of: ghCoordinator, selecting: IndexSet(integer: 3), in: ghOutline)
        #expect(!ghMenu.contains { $0.hasPrefix("pullRequests.replyComment.menu") })

        // 账号需要重新认证时，普通评论与代码评审评论均不可修改或回复
        github.accounts.markNeedsReauthentication(github.account)
        #expect(!github.session.canReply(to: ownReview))
        #expect(!github.session.canModify(ownReview))

        // 缺少源项目时不可编辑请求
        #expect(gitlab.session.canEditPullRequest(glRequest))
        #expect(!gitlab.session.canEditPullRequest(Self.request(from: glRequest, sourceProject: nil)))
    }
}

// MARK: PullRequestCommentRulesTests.Fixture

extension PullRequestCommentRulesTests {
    /// 隔离网络的临时仓库与已登录账号 `me`；所有请求即时失败，远端仍对应这个账号。
    @MainActor
    struct Fixture {
        /// 临时仓库所在的目录。
        let directory: URL

        /// 偏好域所在的临时目录。
        let defaultsDirectory: URL

        /// 只在内存里的令牌。
        let credentials: MemoryCredentials

        /// 测试用的账号列表。
        let accounts: HostingAccounts

        /// 已登录的账号。
        let account: HostingAccount

        /// 仓库的会话，远端已对应到账号。
        let session: RepositorySession

        /// 建好仓库与账号，读一次远端与列表。
        static func make(service: HostingService = .gitlab) async throws -> Self {
            let directory = try FileViewsTests.temporaryDirectory()
            let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
            let remoteURL = service == .github
                ? "https://github.com/group/project.git"
                : "http://127.0.0.1:9/group/project.git"

            _ = try await runner.run(["remote", "add", "origin", remoteURL])

            let defaultsDirectory = FileManager.default.temporaryDirectory
                .appending(path: "spooky-comment-rules-" + UUID().uuidString)
            let defaults = try #require(UserDefaults(suiteName: defaultsDirectory.appending(path: "defaults").path))
            let credentials = MemoryCredentials()
            let accounts = HostingAccounts(
                defaults: defaults,
                credentials: credentials,
                session: OfflineProtocol.session()
            )
            let instance: HostingInstance =
                switch service {
                case .github: .github
                case .gitlab: try #require(HostingInstance.gitlab(address: "http://127.0.0.1:9"))
                }

            let account = try accounts.save(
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
            session.pullRequests.load(runner: runner)

            // 隔离网络请求即时失败，远端与账号的对应在读列表前就已定下
            await until { session.pullRequests.isLoaded }
            #expect(session.pullRequests.account == account)

            return Self(
                directory: directory,
                defaultsDirectory: defaultsDirectory,
                credentials: credentials,
                accounts: accounts,
                account: account,
                session: session
            )
        }

        /// 删除仓库与偏好域。
        func close() {
            session.close()
            try? FileManager.default.removeItem(at: defaultsDirectory)
            try? FileManager.default.removeItem(at: directory)
        }
    }

    /// 立即返回不可达错误的本地 `URLProtocol` 桩，避免测试触网。
    private final class OfflineProtocol: URLProtocol {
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

        /// 没有挂起的异步传输。
        override func stopLoading() { }
    }
}

// MARK: - Helpers

extension PullRequestCommentRulesTests {
    /// 评论、描述与标题的菜单项的资源键。
    static let menuKeys = [
        "pullRequests.editComment.menu",
        "pullRequests.replyComment.menu",
        "pullRequests.deleteComment.menu",
        "pullRequests.editDescription.menu",
        "pullRequests.editTitle.menu",
    ]

    /// 内容不为空或为空的普通或代码评审评论。
    static func comment(
        id: Int,
        author: String,
        body: String,
        isReviewComment: Bool = false,
        discussionID: String? = nil
    ) -> PullRequestComment {
        PullRequestComment(
            id: id,
            author: HostingUser(username: author, name: nil),
            body: body,
            createdAt: Date(timeIntervalSince1970: TimeInterval(id)),
            isReviewComment: isReviewComment,
            discussionID: discussionID
        )
    }

    /// 指定托管服务上 `group/project` 里的请求。
    static func request(author: String, service: HostingService = .gitlab) throws -> PullRequest {
        let instance: HostingInstance =
            switch service {
            case .github: .github
            case .gitlab: try #require(HostingInstance.gitlab(address: "http://127.0.0.1:9"))
            }

        return PullRequest(
            id: PullRequestID(instance: instance, project: "group/project", number: 4),
            title: "t",
            body: "描述",
            state: .open,
            isDraft: false,
            author: HostingUser(username: author, name: nil),
            createdAt: Date(timeIntervalSince1970: 0),
            updatedAt: Date(timeIntervalSince1970: 0),
            source: PullRequestBranch(project: "group/project", branch: "feature", sha: ""),
            target: PullRequestBranch(project: "group/project", branch: "main", sha: "")
        )
    }

    /// 换掉源分支所在项目的同一个请求。
    static func request(from request: PullRequest, sourceProject: String?) -> PullRequest {
        PullRequest(
            id: request.id,
            title: request.title,
            body: request.body,
            state: request.state,
            isDraft: request.isDraft,
            author: request.author,
            createdAt: request.createdAt,
            updatedAt: request.updatedAt,
            source: PullRequestBranch(project: sourceProject, branch: request.source.branch, sha: request.source.sha),
            target: request.target
        )
    }

    /// 与讨论相同设置的大纲列表，交给桥接器。
    static func outline(for coordinator: PullRequestConversationView.Coordinator) -> NSOutlineView {
        let frame = NSRect(x: 0, y: 0, width: 600, height: 800)
        let outline = PullRequestConversationView.ConversationOutlineView(frame: frame)
        outline.allowsMultipleSelection = true

        let column = NSTableColumn(identifier: .init("conversation"))
        column.width = frame.width
        outline.addTableColumn(column)
        outline.outlineTableColumn = column

        outline.delegate = coordinator
        outline.dataSource = coordinator
        coordinator.outline = outline
        return outline
    }

    /// 选中几行后的右键菜单：每项写成资源键加 “:on” 或 “:off”，分隔线写成 “-”。
    static func menu(
        of coordinator: PullRequestConversationView.Coordinator,
        selecting rows: IndexSet,
        in outline: NSOutlineView
    ) -> [String] {
        outline.selectRowIndexes(rows, byExtendingSelection: false)

        let menu = NSMenu()
        menu.autoenablesItems = false
        coordinator.menuNeedsUpdate(menu)

        return menu.items.map { item in
            guard !item.isSeparatorItem else {
                return "-"
            }

            // 标题换回资源键，测试不随界面语言变化
            let key = menuKeys.first { AppLocalization.text($0) == item.title } ?? item.title
            return key + (item.isEnabled ? ":on" : ":off")
        }
    }
}
