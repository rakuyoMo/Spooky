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
struct PullRequestCommentRulesTests { }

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
