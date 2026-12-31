import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - Pull Requests

extension RepositoryWindowController {
    /// ⌘4 与侧边栏：主视图换成请求列表与详情，第一次显示时读取。
    @objc
    func showPullRequests() {
        guard let repository = session.repository else {
            return
        }

        guard showsManager else {
            session.showPullRequests()
            return
        }

        session.activeView = .pullRequests
        display(repository)

        if !session.pullRequests.isLoaded {
            session.reloadPullRequests()
        }
    }

    /// Repository › Create Pull Request…：在请求视图里新建，源分支预选当前分支。
    @objc
    func createPullRequest() {
        showPullRequests()
        session.requestPullRequest(.create(sourceBranch: nil))
    }

    /// Repository › Publish Repository…：用托管账号新建远端仓库，添加为远端并推送全部本地分支与标签。
    @objc
    func publishRepository() {
        presentPullRequestRequest(.publish)
    }

    /// 请求动作的可用性，并按选中远端的服务把菜单项换成 Pull Request 或 Merge Request 的叫法；动作不属于本组时为 nil。
    func pullRequestAvailability(of item: any NSValidatedUserInterfaceItem, repositoryView: Bool) -> Bool? {
        switch item.action {
        case #selector(showPullRequests):
            (item as? NSMenuItem)?.title = session.pullRequestText("show.menu")
            return repositoryView

        case #selector(createPullRequest):
            (item as? NSMenuItem)?.title = session.pullRequestText("create.menu")
            return repositoryView && session.canCreatePullRequest

        case #selector(publishRepository):
            return repositoryView && session.canPublishRepository

        default:
            return nil
        }
    }

    /// 请求列表与详情分栏，尺寸按请求视图单独保存。
    func makePullRequestsSplit() -> NSSplitViewController {
        let split = makeInnerSplit(name: "Spooky.PullRequests")

        let list = NSHostingController(
            rootView: PullRequestListView(session: session)
                .environment(\.appSettings, session.engine.appSettings)
        )

        // 常规版式里列表最窄 50 pt，由分栏项决定；宿主不把内容的最小尺寸交给分栏，否则按 50 pt 宽量出的高度会撑高窗口
        list.sizingOptions = []
        let listItem = NSSplitViewItem(contentListWithViewController: list)
        listItem.minimumThickness = listMinimumThickness(50)
        listItem.holdingPriority = .init(475)
        listItem.canCollapse = false

        // 列表不延伸到工具栏下面，免得列表的底色与分隔线穿过工具栏上的项
        listItem.allowsFullHeightLayout = false

        let detail = NSHostingController(
            rootView: PullRequestDetailView(session: session)
                .environment(\.appSettings, session.engine.appSettings)
                .environment(\.readOnlyDiffCache, session.readOnlyDiffCache)
        )
        detail.sizingOptions = [.minSize]

        let detailItem = NSSplitViewItem(viewController: detail)
        detailItem.holdingPriority = .init(470)
        detailItem.canCollapse = false

        split.addSplitViewItem(listItem)
        split.addSplitViewItem(detailItem)
        return split
    }

    /// 呈现请求的对话框；对话框在操作开始后才关闭。
    func presentPullRequestRequest(_ request: PullRequestRequest) {
        guard let window, session.repository != nil, window.attachedSheet == nil else {
            return
        }

        // 新建请求的标题与说明写出服务名与目标项目，选中的远端对应不到账号时不打开
        if case .create = request, session.pullRequests.account == nil || session.pullRequests.project == nil {
            return
        }

        // 经对话框骨架的窗口呈现：显示期间内容变化引起的尺寸变化与内容同步
        DialogWindow.present(on: window) { [session] close in
            Self.pullRequestDialog(for: request, in: session, close: close)
        }
    }

    /// 在 “账号与身份” 设置页里添加、移除或重新认证账号后，请求视图随之更新。
    ///
    /// - Parameter previous: 上次看到的账号。
    func observeHostingAccounts(previous: [HostingAccount]) {
        let accounts = session.pullRequests.accounts

        withObservationTracking {
            _ = accounts.items
        } onChange: { [weak self] in
            // 变更通知早于新值写入，下一轮主线程再比较并重新订阅。
            Task { @MainActor in
                let current = accounts.items
                self?.session.accountsDidChange(from: previous, to: current)
                self?.observeHostingAccounts(previous: current)
            }
        }
    }

    /// 仓库里添加、移除远端或改了远端的设置后，请求视图随之更新。
    ///
    /// - Parameter previous: 上次看到的各远端设置的摘要；还没读到引用时为 nil。
    func observeRemotes(previous: [String: String]?) {
        let history = session.history

        withObservationTracking {
            _ = history.snapshot
        } onChange: { [weak self] in
            // 变更通知早于新值写入，下一轮主线程再比较并重新订阅。
            Task { @MainActor in
                let current = history.snapshot?.remoteSettingsDigests
                self?.session.remotesDidChange(from: previous, to: current)

                // 增减了远端时自动获取重新计时；仓库刚读出或换了仓库由显示仓库时处理
                if let previous, let current, Set(previous.keys) != Set(current.keys) {
                    self?.autoFetch.restart()
                }

                self?.observeRemotes(previous: current)
            }
        }
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 请求对应的 Pull Request 对话框。
    private static func pullRequestDialog(
        for request: PullRequestRequest,
        in session: RepositorySession,
        close: @escaping () -> Void
    ) -> AnyView {
        switch request {
        case .create(let branch):
            AnyView(PullRequestFormDialog(session: session, request: nil, preselectedBranch: branch, close: close))

        case .edit(let request):
            AnyView(PullRequestFormDialog(session: session, request: request, close: close))

        case .merge(let request):
            AnyView(MergePullRequestDialog(session: session, request: request, close: close))

        case .close(let request):
            AnyView(PullRequestTextDialog(session: session, request: request, kind: .close, close: close))

        case .comment(let request):
            AnyView(PullRequestTextDialog(session: session, request: request, kind: .comment, close: close))

        case .editComment(let request, let comment):
            AnyView(PullRequestTextDialog(
                session: session,
                request: request,
                kind: .editComment(comment),
                close: close
            ))

        case .replyToComment(let request, let comment):
            AnyView(PullRequestTextDialog(
                session: session,
                request: request,
                kind: .reply(comment),
                close: close
            ))

        case .deleteComment(let request, let comment):
            AnyView(PullRequestTextDialog(
                session: session,
                request: request,
                kind: .deleteComment(comment),
                close: close
            ))

        case .editDescription(let request):
            AnyView(PullRequestTextDialog(
                session: session,
                request: request,
                kind: .editDescription,
                close: close
            ))

        case .editTitle(let request):
            AnyView(PullRequestTextDialog(
                session: session,
                request: request,
                kind: .editTitle,
                close: close
            ))

        case .createLabel(let request):
            AnyView(PullRequestLabelDialog(session: session, request: request, close: close))

        case .checkout(let request):
            AnyView(PullRequestTextDialog(session: session, request: request, kind: .checkout, close: close))

        case .associate(let remote, let url):
            AnyView(AssociateRemoteDialog(session: session, remote: remote, url: url, close: close))

        case .publish:
            AnyView(PublishRepositoryDialog(session: session, close: close))
        }
    }
}
