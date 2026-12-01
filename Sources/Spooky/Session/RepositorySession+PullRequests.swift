import AppKit
import SpookyKit

// MARK: - Terminology

extension RepositorySession {
    /// 发布仓库前的托管服务查询。
    var publishService: PublishRepositoryService {
        PublishRepositoryService(
            accounts: pullRequests.accounts,
            activities: activities,
            repository: repository
        )
    }

    /// 选中远端对应 GitLab 时界面叫 Merge Request，其余叫 Pull Request。
    var usesMergeRequests: Bool {
        pullRequests.service(in: repository) == .gitlab
    }

    /// 按选中远端的服务取 Pull Request 或 Merge Request 的文案：资源键分别以 `pr.` 与 `mr.` 开头。
    ///
    /// - Parameters:
    ///   - key: `pr.` 之后的资源键。
    ///   - arguments: 格式参数。
    func pullRequestText(_ key: String, _ arguments: any CVarArg...) -> String {
        AppLocalization.text((usesMergeRequests ? "mr." : "pr.") + key, arguments: arguments)
    }
}

// MARK: - Navigation

extension RepositorySession {
    /// 在主视图显示请求；第一次显示时读取远端与列表。
    func showPullRequests() {
        history.showsCommitPage = false
        activeView = .pullRequests
        onActiveViewChange?()

        if !pullRequests.isLoaded {
            reloadPullRequests()
        }
    }

    /// 重新读取远端、列表与所选请求的详情。
    func reloadPullRequests() {
        guard let runner else { return }

        pullRequests.load(runner: runner)
        pullRequests.reloadDetail(runner: runner)
    }

    /// 交给窗口呈现请求的对话框。
    func requestPullRequest(_ request: PullRequestRequest) {
        pullRequests.onRequest?(request)
    }

    /// 本地或远端分支已有打开着的请求时返回它；只看已读到的列表。
    func pullRequest(forBranch branch: String) -> PullRequest? {
        let project = pullRequests.project

        return pullRequests.items.first {
            $0.state == .open && $0.source.branch == branch && $0.source.project == project
        }
    }
}

// MARK: - Accounts

extension RepositorySession {
    /// 账号的变化是否要重新读取请求：有账号加入或移除，或者有账号的重新认证标记被清掉。
    ///
    /// - Parameters:
    ///   - previous: 变化前的账号。
    ///   - current: 变化后的账号。
    static func accountsChangeReloadsPullRequests(
        from previous: [HostingAccount],
        to current: [HostingAccount]
    ) -> Bool {
        guard Set(previous.map(\.id)) == Set(current.map(\.id)) else {
            return true
        }

        return current.contains { account in
            !account.needsReauthentication
                && previous.contains { $0.id == account.id && $0.needsReauthentication }
        }
    }

    /// 账号变化后，已读过的请求视图重新找远端对应的账号并读取。
    ///
    /// 只在添加、移除或重新认证账号时读取；令牌被拒时自动加上的重新认证标记不触发，以免同一个失败再读一次。
    ///
    /// - Parameters:
    ///   - previous: 变化前的账号。
    ///   - current: 变化后的账号。
    func accountsDidChange(from previous: [HostingAccount], to current: [HostingAccount]) {
        // 请求视图还没读过时只重新对应账号，新建请求的对话框随之取到服务名与项目
        guard pullRequests.isLoaded else {
            pullRequests.resolveTarget()
            return
        }

        guard Self.accountsChangeReloadsPullRequests(from: previous, to: current) else {
            return
        }

        reloadPullRequests()
    }
}

// MARK: - Remotes

extension RepositorySession {
    /// 远端加入、移除或设置变了之后，已读过的请求视图重新读出远端并读取请求；还没读到引用时不比较。
    ///
    /// 请求视图还没读过时只读出远端，新建请求的可用性要用到各远端的地址；仓库刚读出引用时也读一次。
    ///
    /// - Parameters:
    ///   - previous: 变化前各远端设置的摘要，以远端名为键。
    ///   - current: 变化后各远端设置的摘要，以远端名为键。
    func remotesDidChange(from previous: [String: String]?, to current: [String: String]?) {
        guard let current, previous != current, let runner else {
            return
        }

        guard pullRequests.isLoaded else {
            pullRequests.readRemotes(runner: runner)
            return
        }

        guard previous != nil else { return }

        reloadPullRequests()
    }
}

// MARK: - Hosting Actions

extension RepositorySession {
    /// 在托管服务上新建请求，成功后重新读取并选中它；Activity 的标题与新建对话框的标题相同。
    func createPullRequest(_ draft: PullRequestDraft) -> Bool {
        let service = pullRequests.account.map { AccountsSettingsView.serviceTitle($0.instance) } ?? ""

        return performHosting(title: pullRequestText("create.title", service)) { [weak self] client in
            let created = try await client.createPullRequest(draft)

            await MainActor.run {
                guard let self, let runner = self.runner else { return }
                self.pullRequests.select(created.id, runner: runner)
            }

            return created.webURL?.absoluteString
        }
    }

    /// 修改标题、描述与目标分支；Activity 的标题与修改对话框的标题相同。
    func updatePullRequest(_ request: PullRequest, title: String, body: String, targetBranch: String) -> Bool {
        let service = AccountsSettingsView.serviceTitle(request.id.instance)

        return performHosting(title: pullRequestText("edit.title", service, request.id.reference)) { client in
            try await client.updatePullRequest(request.id, title: title, body: body, targetBranch: targetBranch)
            return nil
        }
    }

    /// 发表评论。
    func addComment(_ body: String, to request: PullRequest) -> Bool {
        let service = AccountsSettingsView.serviceTitle(request.id.instance)

        return performHosting(title: pullRequestText("comment.title", service)) { client in
            try await client.addComment(body, to: request.id)
            return nil
        }
    }

    /// 关闭请求；Activity 的标题与关闭对话框的标题相同。
    func closePullRequest(_ request: PullRequest) -> Bool {
        let service = AccountsSettingsView.serviceTitle(request.id.instance)

        return performHosting(title: pullRequestText("close.title", service)) { client in
            try await client.closePullRequest(request.id)
            return nil
        }
    }

    /// 在托管服务上合并，成功后在仓库所在的机器上获取目标远端，让远端分支跟上合并结果；Activity 的标题与合并对话框的标题相同。
    func mergePullRequest(_ request: PullRequest, method: PullRequestMergeMethod, deletesSourceBranch: Bool) -> Bool {
        let remote = pullRequests.remote
        let service = AccountsSettingsView.serviceTitle(request.id.instance)

        return performHosting(title: pullRequestText("accept.title", service)) { [weak self] client in
            let result = try await client.merge(request, method: method, deletesSourceBranch: deletesSourceBranch)

            await MainActor.run {
                guard let self, let remote else { return }
                self.quickFetch(remote: remote)
            }

            return [result.message, result.sha].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: "\n")
        }
    }
}

// MARK: - Git Actions

extension RepositorySession {
    /// 取回请求的源分支提交，之后比较提交与改动；与获取一样不进撤销记录。
    func fetchPullRequestHead(_ request: PullRequest) {
        guard let remote = pullRequests.remote else { return }

        performGit(
            { runner, output in
                try await RepositoryPullRequests(runner: runner).fetchHead(of: request.id, from: remote, onOutput: output.receive)
            },
            title: pullRequestText("fetchHead.title", request.id.reference),
            target: .fetch(remote),
            touchesWorkingCopy: false,
            undo: .unrecorded,
            success: { [weak self] in
                guard let self, let runner else { return }
                pullRequests.reloadDetail(runner: runner)
            }
        )
    }

    /// 把请求检出成本地分支；有本地修改时按设置先询问是否储藏。
    @discardableResult
    func checkoutPullRequest(_ request: PullRequest, as name: String) -> Bool {
        guard let remote = pullRequests.remote else { return false }

        return performCheckout(
            { runner, output in
                try await RepositoryPullRequests(runner: runner).checkout(
                    request,
                    remote: remote,
                    as: name,
                    onOutput: output.receive
                )
            },
            title: pullRequestText("checkout.title"),
            progress: AppLocalization.text("workspaceProgress.checkoutBranch", name),
            target: .pull(remote),
            available: { $0.canCheckOutPullRequest(request) }
        )
    }
}

// MARK: - Hosting Writes

extension RepositorySession {
    /// 在托管服务上执行一次写操作：记进 Activity 的 Service 页，原文写进日志；完成后重新读取请求，失败时弹出错误。
    ///
    /// - Parameters:
    ///   - title: Activity 的标题。
    ///   - client: 账号的客户端；省略时用选中远端对应的账号。
    ///   - completion: 写操作结束、重新读取开始之后调用。
    ///   - action: 用账号的客户端执行写操作，返回要写进日志的服务端结果。
    /// - Returns: 是否已开始执行；没有可用的账号时为 false。
    @discardableResult
    func performHosting(
        title: String,
        client: HostingClient? = nil,
        completion: (() -> Void)? = nil,
        _ action: @escaping @Sendable (HostingClient) async throws -> String?
    ) -> Bool {
        guard let client = client ?? pullRequests.client, let repository else {
            return false
        }

        let activities = activities

        Task { [weak self] in
            do {
                _ = try await activities.recordHosting(
                    title: title,
                    repository: repository,
                    log: { $0 }
                ) {
                    try await action(client)
                }
            } catch {
                self?.onFailure?(AppFailure(error: error, opening: false, location: repository))
            }

            self?.reloadPullRequests()
            completion?()
        }

        return true
    }
}
