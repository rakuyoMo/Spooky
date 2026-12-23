import Foundation
import SpookyMacAdapters

// MARK: - Comment Availability

extension RepositorySession {
    /// 能回复评论：有可用的账号，且托管服务支持回复；任何人的评论都能回复。
    var canReplyToComments: Bool {
        discussionAccount?.instance.service.supportsCommentReplies ?? false
    }

    /// 能回复指定评论：有可用的账号时，代码评审评论在 GitHub 与 GitLab 均允许回复；其余评论沿用服务能力。
    func canReply(to comment: PullRequestComment) -> Bool {
        guard discussionAccount != nil else {
            return false
        }

        return comment.isReviewComment || canReplyToComments
    }

    /// 能修改或删除这条评论：评论的作者是当前账号，且内容不为空。
    ///
    /// 这一组规则由右键菜单、评论上的动作条、双击与回车共用。
    func canModify(_ comment: PullRequestComment) -> Bool {
        guard let account = discussionAccount, !comment.body.isEmpty else {
            return false
        }

        return Self.isAccount(account, comment.author)
    }

    /// 能修改请求的描述：请求的作者是当前账号。
    func canEditDescription(of request: PullRequest) -> Bool {
        guard let account = discussionAccount else {
            return false
        }

        return Self.isAccount(account, request.author)
    }

    /// 能修改请求的标题：请求的作者是当前账号。
    func canEditTitle(of request: PullRequest) -> Bool {
        guard let account = discussionAccount else {
            return false
        }

        return Self.isAccount(account, request.author)
    }
}

// MARK: - Request Availability

extension RepositorySession {
    /// 能增删请求的标签：有可用的账号；账号在项目里的权限由托管服务核对。
    var canEditLabels: Bool {
        discussionAccount != nil
    }

    /// 能修改请求的标题、描述与目标分支：请求的作者是当前账号，且源分支所在的项目还在。
    ///
    /// 请求列表的右键菜单与双击共用这条规则。
    func canEditPullRequest(_ request: PullRequest) -> Bool {
        guard let account = discussionAccount, request.source.project != nil else {
            return false
        }

        return Self.isAccount(account, request.author)
    }

    /// 能检出请求：有选中的远端且仓库可写；跟踪源分支的本地分支有未推送的提交，或它就是当前分支且已在请求的提交上时不能。
    ///
    /// 请求列表的右键菜单与详情底栏共用这条规则。来自 Fork 的请求检出时不设上游，只看前两条。
    func canCheckOutPullRequest(_ request: PullRequest) -> Bool {
        guard canWrite, let remote = pullRequests.remote else {
            return false
        }

        // 检出同一项目的请求时，新建的分支跟踪的就是这个远端分支
        let tracking = "refs/remotes/" + remote + "/" + request.source.branch

        guard
            !request.isFromFork,
            let branch = history.branches.first(where: { $0.isLocal && $0.upstream == tracking })
        else {
            return true
        }

        if let divergence = history.divergence[branch.id], divergence.ahead > 0 {
            return false
        }

        // 源分支提交未知时不算已在请求的提交上
        let source = request.source.sha.lowercased()
        let isCurrent = status?.branch.head == branch.name

        return !(isCurrent && !source.isEmpty && branch.objectID.lowercased() == source)
    }
}

// MARK: - Comment Actions

extension RepositorySession {
    /// 修改一条普通评论或代码评审评论。
    func editComment(_ comment: PullRequestComment, body: String, on request: PullRequest) -> Bool {
        performHosting(operation: .hosting(.pullRequest(.editComment, service: pullRequestService))) { client in
            if comment.isReviewComment {
                try await client.editReviewComment(comment.id, body: body, on: request.id)
            } else {
                try await client.editComment(comment.id, body: body, on: request.id)
            }

            return nil
        }
    }

    /// 回复一条普通评论或代码评审线程中的评论。
    func replyToComment(_ comment: PullRequestComment, body: String, on request: PullRequest) -> Bool {
        performHosting(operation: .hosting(.pullRequest(.replyComment, service: pullRequestService))) { client in
            if comment.isReviewComment {
                try await client.replyToReviewComment(
                    comment.id,
                    discussionID: comment.discussionID,
                    body: body,
                    on: request.id
                )
            } else {
                try await client.replyToComment(comment.id, body: body, on: request.id)
            }

            return nil
        }
    }

    /// 删除一条普通评论或代码评审评论。
    func deleteComment(_ comment: PullRequestComment, on request: PullRequest) -> Bool {
        let operation = OperationDescriptor.hosting(
            .pullRequest(.deleteComment(instance: request.id.instance), service: pullRequestService)
        )

        return performHosting(operation: operation) { client in
            if comment.isReviewComment {
                try await client.deleteReviewComment(comment.id, on: request.id)
            } else {
                try await client.deleteComment(comment.id, on: request.id)
            }

            return nil
        }
    }

    /// 只修改描述。
    func updateDescription(_ body: String, of request: PullRequest) -> Bool {
        performHosting(operation: .hosting(.pullRequest(.editDescription, service: pullRequestService))) { client in
            try await client.updateDescription(body, of: request.id)
            return nil
        }
    }

    /// 只修改标题；空白标题或与原标题相同时不发起请求。
    @discardableResult
    func updateTitle(_ title: String, of request: PullRequest) -> Bool {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)

        guard !trimmed.isEmpty, trimmed != request.title else {
            return false
        }

        return performHosting(operation: .hosting(.pullRequest(.editTitle, service: pullRequestService))) { client in
            try await client.updateTitle(trimmed, of: request.id)
            return nil
        }
    }
}

// MARK: - Mention Completion

extension RepositorySession {
    /// 评论里 `@` 补全的候选：请求的参与者与项目成员里，用户名或显示名包含查询的；成员读不到时只有参与者。
    ///
    /// - Parameters:
    ///   - query: `@` 之后的查询。
    ///   - request: 正在评论的请求。
    func mentionCompletions(matching query: String, in request: PullRequest) async -> [CommitCompletion] {
        let members = await pullRequests.members(of: request.id.project)
        let users = MentionCompletion.candidates(for: request, comments: pullRequests.comments, members: members)

        return MentionCompletion.matches(query, in: users)
    }
}

// MARK: - Label Actions

extension RepositorySession {
    /// 给请求加上项目里已有的一个标签。
    @discardableResult
    func addLabel(_ name: String, to request: PullRequest) -> Bool {
        editLabels(operation: .hosting(.addLabel(name))) { client in
            try await client.addLabel(name, to: request.id)
        }
    }

    /// 从请求上去掉一个标签。
    @discardableResult
    func removeLabel(_ name: String, from request: PullRequest) -> Bool {
        editLabels(operation: .hosting(.removeLabel(name))) { client in
            try await client.removeLabel(name, from: request.id)
        }
    }

    /// 在请求所在的项目里新建一个标签，再把它加到请求上。
    ///
    /// - Parameters:
    ///   - name: 标签的名称。
    ///   - color: 底色，6 位十六进制，不带 “#”。
    ///   - request: 要加上这个标签的请求。
    func createLabel(_ name: String, color: String, for request: PullRequest) -> Bool {
        editLabels(operation: .hosting(.createLabel)) { client in
            try await client.createLabel(name, color: color, in: request.id.project)
            try await client.addLabel(name, to: request.id)
        }
    }

    /// 执行一次标签的增删：上一次还没写完时不开始；从开始到重新读取开始，请求视图记着正在增删。
    private func editLabels(
        operation: OperationDescriptor,
        _ edit: @escaping @Sendable (HostingClient) async throws -> Void
    ) -> Bool {
        let state = pullRequests

        guard !state.isEditingLabels else {
            return false
        }

        let started = performHosting(operation: operation, completion: { state.isEditingLabels = false }) { client in
            try await edit(client)
            return nil
        }

        state.isEditingLabels = started
        return started
    }
}

// MARK: - Private

extension RepositorySession {
    /// 讨论与修改请求所用的账号：选中远端对应的账号，有接口客户端且不需要重新认证；否则为 nil。
    private var discussionAccount: HostingAccount? {
        guard
            let account = pullRequests.account,
            pullRequests.client != nil,
            let current = pullRequests.accounts.items.first(where: { $0.id == account.id }),
            !current.needsReauthentication
        else {
            return nil
        }

        return account
    }

    /// 托管用户就是这个账号：用户名不分大小写相同。
    private static func isAccount(_ account: HostingAccount, _ user: HostingUser) -> Bool {
        user.username.caseInsensitiveCompare(account.username) == .orderedSame
    }
}
