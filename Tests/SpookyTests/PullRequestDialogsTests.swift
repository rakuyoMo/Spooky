import AppKit
import Foundation
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PullRequestDialogsTests

/// 合并请求与关联远端的对话框，以及多账号空状态下的账号选择排版。
@MainActor
struct PullRequestDialogsTests {
    /// GitHub 与 GitLab：标题写出服务名，说明写出编号，主按钮按服务叫 Merge Pull Request 或 Merge Merge Request；
    /// 仓库允许上次用的方式时预选它，不允许、没有记录或记录认不出时选仓库允许的第一种。
    @Test("合并对话框的文字与预选的合并方式")
    func merge() async throws {
        let github = MergePullRequestDialog.texts(for: Self.request(on: .github), in: RepositorySession())

        #expect(github.title == AppLocalization.text("pr.accept.title", "GitHub"))
        #expect(github.message == AppLocalization.text("pr.accept.message", "#4"))
        #expect(github.submit == AppLocalization.text("pr.accept.submit"))

        // 远端对应私有部署 GitLab 的账号时改叫 Merge Request，服务名写 GitLab Self-Managed
        let fixture = try await PullRequestCommentRulesTests.Fixture.make()
        defer { fixture.close() }

        let service = AppLocalization.text("accounts.kind.gitlabSelfManaged")
        let request = try PullRequestCommentRulesTests.request(author: "bob")
        let gitlab = MergePullRequestDialog.texts(for: request, in: fixture.session)

        #expect(gitlab.title == AppLocalization.text("mr.accept.title", service))
        #expect(gitlab.message == AppLocalization.text("mr.accept.message", "!4"))
        #expect(gitlab.submit == AppLocalization.text("mr.accept.submit"))

        // 预选的合并方式
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-merge-method-" + UUID().uuidString)

        let defaults = try #require(UserDefaults(suiteName: directory.appending(path: "defaults").path))
        defer { try? FileManager.default.removeItem(at: directory) }

        let all: [PullRequestMergeMethod] = [.merge, .rebase, .squash]

        #expect(MergePullRequestDialog.preselectedMethod(in: all, defaults: defaults) == .merge)

        defaults.set("squash", forKey: MergePullRequestDialog.methodKey)

        #expect(MergePullRequestDialog.preselectedMethod(in: all, defaults: defaults) == .squash)
        #expect(MergePullRequestDialog.preselectedMethod(in: [.rebase, .merge], defaults: defaults) == .rebase)

        defaults.set("octopus", forKey: MergePullRequestDialog.methodKey)

        #expect(MergePullRequestDialog.preselectedMethod(in: [.squash], defaults: defaults) == .squash)
    }

    /// 用户名与私有部署实例域名很长时，关联远端对话框不超出默认宽度 480，列表窄栏里的多账号选择也不撑宽容器。
    @Test("长账号名与长域名下关联对话框与多账号选择不超出宽度")
    func longAccountKeepsDialogAndChoiceWidth() async throws {
        let host = "gitlab.internal-enterprise-engineering-platform.example.com"
        let remoteURL = "https://" + host + "/group/project.git"
        let instance = try #require(HostingInstance.gitlab(address: "https://" + host))

        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let defaultsDirectory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-pr-picker-width-" + UUID().uuidString)

        let defaults = try #require(UserDefaults(suiteName: defaultsDirectory.appending(path: "defaults").path))
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        // 准备同一长域名实例下的两个账号，其中包含超长用户名
        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        _ = try await runner.run(["remote", "add", "origin", remoteURL])

        let accounts = HostingAccounts(defaults: defaults, credentials: MemoryCredentials())

        try accounts.save(
            HostingUser(username: "very-long-enterprise-service-account-username-for-testing-overflow", name: nil),
            on: instance,
            authentication: .personalAccessToken,
            token: "t1"
        )

        try accounts.save(
            HostingUser(username: "another-account", name: nil),
            on: instance,
            authentication: .personalAccessToken,
            token: "t2"
        )

        let session = RepositorySession(makeRunner: { _ in runner })
        session.pullRequests.accounts = accounts
        session.pullRequests.persistence = UserDefaultsPersistence(defaults: defaults)
        session.pullRequests.readRemotes(runner: runner)

        await until { session.pullRequests.hasReadRemotes }

        let choosesAccount = if case .chooseAccount = session.pullRequests.target { true } else { false }
        #expect(choosesAccount)

        // 关联远端对话框挂成 sheet 后，长账号与长域名不把窗口撑宽过默认 480
        let parent = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1000, height: 700),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )

        parent.isReleasedWhenClosed = false
        parent.orderFront(nil)
        defer { parent.close() }

        DialogWindow.present(on: parent) { close in
            AssociateRemoteDialog(
                session: session,
                remote: "origin",
                url: remoteURL,
                close: close
            )
        }

        let sheet = try await PromptDialogTests.attachedSheet(of: parent)

        // 等 SwiftUI 完成几何回传，确认尺寸跟随没有把窗口撑宽
        await runLoopTurns(2) { sheet.contentView?.layoutSubtreeIfNeeded() }

        #expect(sheet.contentRect(forFrameRect: sheet.frame).width == 480)

        parent.endSheet(sheet)
        await until { parent.attachedSheet == nil }

        // 列表栏窄宽度下，多账号选择的下拉菜单不把视图撑宽过容器
        let listSize = NSHostingController(rootView: PullRequestListView(session: session))
            .sizeThatFits(in: CGSize(width: 260, height: 400))

        #expect(listSize.width <= 260)
    }
}

// MARK: - Helpers

extension PullRequestDialogsTests {
    /// 实例上 `group/project` 的请求 `4`，从 `feature` 合进 `main`。
    private static func request(on instance: HostingInstance) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: instance, project: "group/project", number: 4),
            title: "t",
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "me", name: nil),
            createdAt: Date(timeIntervalSince1970: 0),
            updatedAt: Date(timeIntervalSince1970: 0),
            source: PullRequestBranch(project: "group/project", branch: "feature", sha: ""),
            target: PullRequestBranch(project: "group/project", branch: "main", sha: "")
        )
    }
}
