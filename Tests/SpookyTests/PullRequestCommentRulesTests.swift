import AppKit
import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestCommentRulesTests

/// 讨论里的评论、描述与标题：只能修改与删除当前账号自己的、内容不为空的评论，只能修改自己的请求的描述与标题；
/// 托管服务支持时任何评论都能回复；账号需要重新认证或没有令牌时都不可用。右键菜单按同一组规则启用。
/// 请求本身只有当前账号自己的、源项目还在的才能修改。
@MainActor
struct PullRequestCommentRulesTests {
    /// 作者按用户名不分大小写认出当前账号；空评论不能修改；别人的请求与来自已删除 Fork 的请求不能整体修改，
    /// 来自已删除 Fork 的自己的请求仍可修改标题；右键菜单按同一组规则启用；重新认证与令牌缺失时全部不可用。
    @Test("评论、描述、标题与请求的可用条件和右键菜单")
    func availability() async throws {
        let fixture = try await Fixture.make()
        defer { fixture.close() }

        let session = fixture.session
        let own = Self.comment(id: 1, author: "ME", body: "看过了")
        let others = Self.comment(id: 2, author: "bob", body: "需要改")
        let deleted = Self.comment(id: 3, author: "me", body: "")
        let mine = try Self.request(author: "Me")
        let theirs = try Self.request(author: "bob")
        let deletedFork = Self.request(from: mine, sourceProject: nil)

        #expect(session.canModify(own))
        #expect(!session.canModify(others))
        #expect(!session.canModify(deleted))
        #expect(session.canReplyToComments)
        #expect(session.canEditDescription(of: mine))
        #expect(!session.canEditDescription(of: theirs))
        #expect(session.canEditTitle(of: mine))
        #expect(!session.canEditTitle(of: theirs))
        #expect(session.canEditTitle(of: deletedFork))
        #expect(session.canEditPullRequest(mine))
        #expect(!session.canEditPullRequest(theirs))
        #expect(!session.canEditPullRequest(deletedFork))

        // 右键菜单按同一组规则启用
        try expectMenus(in: fixture)

        // 账号被标记为需要重新认证
        fixture.accounts.markNeedsReauthentication(fixture.account)
        #expect(!session.canModify(own))
        #expect(!session.canReplyToComments)
        #expect(!session.canEditDescription(of: mine))
        #expect(!session.canEditTitle(of: mine))

        // 重新认证后恢复，令牌不在钥匙串里时又不可用
        _ = try fixture.accounts.save(
            HostingUser(username: "me", name: nil),
            on: fixture.account.instance,
            authentication: .personalAccessToken,
            token: "renewed"
        )
        #expect(session.canModify(own))

        fixture.credentials.removeToken(for: fixture.account)
        #expect(!session.canModify(own))
        #expect(!session.canReplyToComments)
        #expect(!session.canEditDescription(of: mine))
        #expect(!session.canEditTitle(of: mine))
        #expect(!session.canEditPullRequest(mine))
    }
}

// MARK: PullRequestCommentRulesTests.Fixture

extension PullRequestCommentRulesTests {
    /// 远端在私有部署 GitLab 上的临时仓库与已登录的账号 `me`；实例的端口不可达，读列表失败后远端仍对应这个账号。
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
        static func make() async throws -> Self {
            let directory = try FileViewsTests.temporaryDirectory()
            let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
            _ = try await runner.run(["remote", "add", "origin", "http://127.0.0.1:9/group/project.git"])

            let defaultsDirectory = FileManager.default.temporaryDirectory
                .appending(path: "spooky-comment-rules-" + UUID().uuidString)
            let defaults = try #require(UserDefaults(suiteName: defaultsDirectory.appending(path: "defaults").path))
            let credentials = MemoryCredentials()
            let accounts = HostingAccounts(defaults: defaults, credentials: credentials)
            let instance = try #require(HostingInstance.gitlab(address: "http://127.0.0.1:9"))

            let account = try accounts.save(
                HostingUser(username: "me", name: nil),
                on: instance,
                authentication: .personalAccessToken,
                token: "t"
            )

            let session = RepositorySession(makeRunner: { _ in runner })
            session.pullRequests.accounts = accounts
            session.pullRequests.load(runner: runner)

            // 端口不可达，列表很快失败；远端与账号的对应在读列表前就已定下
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

    /// 内容不为空或为空的评论。
    static func comment(id: Int, author: String, body: String) -> PullRequestComment {
        PullRequestComment(
            id: id,
            author: HostingUser(username: author, name: nil),
            body: body,
            createdAt: Date(timeIntervalSince1970: TimeInterval(id))
        )
    }

    /// 实例上 `group/project` 里的请求。
    static func request(author: String) throws -> PullRequest {
        let instance = try #require(HostingInstance.gitlab(address: "http://127.0.0.1:9"))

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

// MARK: - Private

extension PullRequestCommentRulesTests {
    /// 核对讨论的右键菜单：一条评论有修改、回复、分隔线与删除，按规则启用；两条评论没有菜单；
    /// 描述只有修改描述，头部只有修改标题，均按当前账号是否可改启用。
    private func expectMenus(in fixture: Fixture) throws {
        let comments = [
            Self.comment(id: 1, author: "me", body: "看过了"),
            Self.comment(id: 2, author: "bob", body: "需要改"),
        ]

        let view = PullRequestConversationView(
            session: fixture.session,
            request: try Self.request(author: "bob"),
            comments: comments,
            commits: nil,
            canComment: true
        )

        let coordinator = view.makeCoordinator()
        let outline = Self.outline(for: coordinator)
        coordinator.update(view)

        // 行依次是头部、标签行、描述、两条评论与发表评论
        #expect(Self.menu(of: coordinator, selecting: [0], in: outline) == ["pullRequests.editTitle.menu:off"])

        #expect(Self.menu(of: coordinator, selecting: [3], in: outline) == [
            "pullRequests.editComment.menu:on",
            "pullRequests.replyComment.menu:on",
            "-",
            "pullRequests.deleteComment.menu:on",
        ])

        #expect(Self.menu(of: coordinator, selecting: [4], in: outline) == [
            "pullRequests.editComment.menu:off",
            "pullRequests.replyComment.menu:on",
            "-",
            "pullRequests.deleteComment.menu:off",
        ])

        #expect(Self.menu(of: coordinator, selecting: [3, 4], in: outline).isEmpty)
        #expect(Self.menu(of: coordinator, selecting: [2], in: outline) == ["pullRequests.editDescription.menu:off"])

        // 换成当前账号自己的请求后，头部右键菜单中的修改标题变为可用
        let ownView = PullRequestConversationView(
            session: fixture.session,
            request: try Self.request(author: "Me"),
            comments: comments,
            commits: nil,
            canComment: true
        )

        coordinator.update(ownView)

        #expect(Self.menu(of: coordinator, selecting: [0], in: outline) == ["pullRequests.editTitle.menu:on"])
    }
}
