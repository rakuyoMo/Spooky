import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Pull Requests

extension HostingClient {
    /// 一页请求：GitHub 的 Pull Request 或 GitLab 的 Merge Request，按创建时间从新到旧。
    ///
    /// - Parameters:
    ///   - project: 目标项目的路径。
    ///   - page: 页码，从 1 开始。
    ///   - includesClosed: 连同已关闭与已合并的一起列出；否则只列打开着的。
    /// - Returns: 这一页的请求与下一页的页码。
    public func pullRequests(
        in project: String,
        page: Int = 1,
        includesClosed: Bool = false
    ) async throws -> (items: [PullRequest], nextPage: Int?) {
        let result = try await invoke { client, cancel in
            try await client.pullRequests(
                project: project,
                page: Int64(page),
                includesClosed: includesClosed,
                cancelToken: cancel
            )
        }

        return (
            items: result.items.map(PullRequest.init(ffi:)),
            nextPage: result.nextPage.map(Int.init)
        )
    }

    /// 读取一个请求的详情。
    public func pullRequest(_ id: PullRequestID) async throws -> PullRequest {
        let ffiID = id.ffi

        let item = try await invoke { client, cancel in
            try await client.pullRequest(id: ffiID, cancelToken: cancel)
        }

        return PullRequest(ffi: item)
    }

    /// 请求下的全部评论，按时间从早到晚。
    public func comments(on id: PullRequestID) async throws -> [PullRequestComment] {
        let ffiID = id.ffi

        let items = try await invoke { client, cancel in
            try await client.comments(id: ffiID, cancelToken: cancel)
        }

        return items.map(PullRequestComment.init(ffi:))
    }

    /// 发表一条评论。
    ///
    /// - Parameters:
    ///   - body: 评论内容，Markdown。
    ///   - id: 请求。
    public func addComment(_ body: String, to id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.addComment(body: body, id: ffiID, cancelToken: cancel)
        }
    }

    /// 修改一条评论的内容。
    ///
    /// - Parameters:
    ///   - commentID: 托管服务上的评论编号。
    ///   - body: 新的内容，Markdown。
    ///   - id: 评论所在的请求。
    public func editComment(_ commentID: Int, body: String, on id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.editComment(
                // swiftformat:disable:next acronyms
                commentId: Int64(commentID),
                body: body,
                id: ffiID,
                cancelToken: cancel
            )
        }
    }

    /// 删除一条评论。
    ///
    /// - Parameters:
    ///   - commentID: 托管服务上的评论编号。
    ///   - id: 评论所在的请求。
    public func deleteComment(_ commentID: Int, on id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.deleteComment(
                // swiftformat:disable:next acronyms
                commentId: Int64(commentID),
                id: ffiID,
                cancelToken: cancel
            )
        }
    }

    /// 回复一条评论；只有 ``HostingService/supportsCommentReplies`` 为真的服务可用。
    ///
    /// - Parameters:
    ///   - commentID: 被回复的评论编号。
    ///   - body: 回复的内容，Markdown。
    ///   - id: 评论所在的请求。
    public func replyToComment(_ commentID: Int, body: String, on id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.replyToComment(
                // swiftformat:disable:next acronyms
                commentId: Int64(commentID),
                body: body,
                id: ffiID,
                cancelToken: cancel
            )
        }
    }

    /// 只修改描述，标题与目标分支不变。
    public func updateDescription(_ body: String, of id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.updateDescription(body: body, id: ffiID, cancelToken: cancel)
        }
    }

    /// 只修改标题，描述与目标分支不变。
    public func updateTitle(_ title: String, of id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.updateTitle(title: title, id: ffiID, cancelToken: cancel)
        }
    }

    /// 新建请求：GitHub 建在目标仓库里，GitLab 建在源项目里并指向目标项目。
    public func createPullRequest(_ draft: PullRequestDraft) async throws -> PullRequest {
        let ffiDraft = draft.ffi

        let item = try await invoke { client, cancel in
            try await client.createPullRequest(draft: ffiDraft, cancelToken: cancel)
        }

        return PullRequest(ffi: item)
    }

    /// 修改标题、描述与目标分支。
    public func updatePullRequest(
        _ id: PullRequestID,
        title: String,
        body: String,
        targetBranch: String
    ) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.updatePullRequest(
                id: ffiID,
                title: title,
                body: body,
                targetBranch: targetBranch,
                cancelToken: cancel
            )
        }
    }

    /// 关闭请求，不合并。
    public func closePullRequest(_ id: PullRequestID) async throws {
        let ffiID = id.ffi

        try await invoke { client, cancel in
            try await client.closePullRequest(id: ffiID, cancelToken: cancel)
        }
    }

    /// 合并选项：GitHub 按仓库允许的合并方式与当前账号的写权限，GitLab 按项目的合并策略、压缩设置与当前账号能否合并。
    public func mergeOptions(for request: PullRequest) async throws -> PullRequestMergeOptions {
        let ffiRequest = request.ffi

        let options = try await invoke { client, cancel in
            try await client.mergeOptions(request: ffiRequest, cancelToken: cancel)
        }

        return PullRequestMergeOptions(ffi: options)
    }

    /// 在托管服务上合并请求；源分支变了时服务端拒绝，免得合并进没有看过的提交。
    ///
    /// - Parameters:
    ///   - request: 要合并的请求，用它的源分支提交核对。
    ///   - method: 合并方式；GitLab 用 `squash` 表示合并时压缩。
    ///   - deletesSourceBranch: 合并后删除源分支。
    public func merge(
        _ request: PullRequest,
        method: PullRequestMergeMethod,
        deletesSourceBranch: Bool
    ) async throws -> PullRequestMergeResult {
        let ffiRequest = request.ffi
        let ffiMethod = method.ffi

        let result = try await invoke { client, cancel in
            try await client.merge(
                request: ffiRequest,
                method: ffiMethod,
                deletesSourceBranch: deletesSourceBranch,
                cancelToken: cancel
            )
        }

        return PullRequestMergeResult(ffi: result)
    }

    /// 查询请求源分支是否允许删除；服务不支持或查询失败时抛出错误。
    public func canDeleteSourceBranch(of request: PullRequest) async throws -> Bool {
        let ffiRequest = request.ffi

        return try await invoke { client, cancel in
            try await client.canDeleteSourceBranch(request: ffiRequest, cancelToken: cancel)
        }
    }
}
