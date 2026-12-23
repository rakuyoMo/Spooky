import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - Pull Requests

/// Pull Request / Merge Request、评论、合并选项、分支删除与标签薄桥接往返测试；与 ``HostingClientTests`` 同属一组依次执行。
extension HostingClientTests {
    /// 验证 GitHub 的请求列表、详情、新建/更新/关闭、合并与分支删除权限薄桥接往返。
    @Test("GitHub PR 核心与合并接口经 Rust FFI 薄桥接往返")
    func githubPullRequestsBridgeRoundTrip() async throws {
        let client = HostingClient(
            instance: .github,
            token: "t",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let id = PullRequestID(instance: .github, project: "o/r", number: 7)
        let link = #"<https://api.github.com/repos/o/r/pulls?per_page=50&page=3>; rel="next""#

        let detailJSON = Self.githubPRJSON(mergeable: "true", state: "clean")

        let requests = HostingStub.respond { request in
            switch (request.httpMethod, request.url?.path()) {
            case ("GET", "/repos/o/r/pulls"):
                (200, ["Link": link], Data("[\(detailJSON)]".utf8))

            case ("GET", "/repos/o/r/pulls/7"), ("POST", "/repos/o/r/pulls"):
                (200, [:], Data(detailJSON.utf8))

            case ("GET", "/repos/o/r"), ("GET", "/repos/alice/r"):
                (
                    200,
                    [:],
                    Data(
                        #"{"default_branch":"main","allow_rebase_merge":false,"delete_branch_on_merge":true,"permissions":{"push":true}}"#
                            .utf8
                    )
                )

            case ("GET", "/repos/alice/r/branches/feature%2Fx"):
                (200, [:], Data(#"{"protected":false}"#.utf8))

            case ("PUT", "/repos/o/r/pulls/7/merge"):
                (200, [:], Data(#"{"sha":"ccc","merged":true,"message":"merged"}"#.utf8))

            case ("DELETE", _):
                (204, [:], Data())

            default:
                (200, [:], Data("{}".utf8))
            }
        }

        let (items, next) = try await client.pullRequests(in: "o/r", page: 1, includesClosed: true)
        let fetched = try await client.pullRequest(id)

        #expect(next == 3 && items.count == 1 && fetched.id == id && fetched.isFromFork)
        #expect(fetched.conflictStatus == .clean)

        let draft = PullRequestDraft(
            sourceProject: "alice/r",
            sourceBranch: "feature/x",
            targetProject: "o/r",
            targetBranch: "main",
            title: "标题",
            body: "描述"
        )
        let created = try await client.createPullRequest(draft)

        #expect(created.id == id)

        try await client.updatePullRequest(id, title: "改标题", body: "改描述", targetBranch: "main")
        try await client.updateDescription("只改描述", of: id)
        try await client.updateTitle("只改标题", of: id)
        try await client.closePullRequest(id)

        let options = try await client.mergeOptions(for: fetched)

        #expect(options.methods == [.merge, .squash] && options.block == nil)
        #expect(try await client.canDeleteSourceBranch(of: fetched))

        let merged = try await client.merge(fetched, method: .squash, deletesSourceBranch: true)

        #expect(merged == PullRequestMergeResult(sha: "ccc", message: "merged"))
        #expect(requests.withLock { !$0.isEmpty })
    }

    /// 验证 GitHub 评论与标签接口的薄桥接往返，以及不支持评论回复时的本地拒绝。
    @Test("GitHub 评论与标签接口经 Rust FFI 薄桥接往返")
    func githubCommentsAndLabelsBridgeRoundTrip() async throws {
        let client = HostingClient(
            instance: .github,
            token: "t",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let id = PullRequestID(instance: .github, project: "o/r", number: 7)
        let commentJSON = """
            [{"id":1,"body":"看过了","user":{"login":"bob","avatar_url":"https://example.com/b.png"},
              "created_at":"2026-10-03T00:00:00Z","updated_at":"2026-10-04T00:00:00Z"}]
            """
        let labelJSON = #"[{"name":"bug","color":"D73A4A","description":"出错了"}]"#

        let requests = HostingStub.respond { request in
            switch (request.httpMethod, request.url?.path()) {
            case ("GET", "/repos/o/r/issues/7/comments"):
                (200, [:], Data(commentJSON.utf8))

            case ("GET", "/repos/o/r/labels"):
                (200, [:], Data(labelJSON.utf8))

            case ("DELETE", _):
                (204, [:], Data())

            default:
                (200, [:], Data("{}".utf8))
            }
        }

        let comments = try await client.comments(on: id)

        #expect(comments.map(\.id) == [1] && comments.first?.author.username == "bob")

        try await client.addComment("新评论", to: id)
        try await client.editComment(5, body: "修改", on: id)
        try await client.deleteComment(5, on: id)

        await #expect(throws: HostingError.self) {
            try await client.replyToComment(5, body: "回复", on: id)
        }

        let labels = try await client.labels(in: "o/r")

        #expect(labels == [PullRequestLabel(name: "bug", color: "d73a4a", description: "出错了")])

        try await client.createLabel("review", color: "fbca04", in: "o/r")
        try await client.addLabel("review", to: id)
        try await client.removeLabel("review/2", from: id)

        #expect(requests.withLock { $0.count } == 8)
    }

    /// 验证 GitLab 的 MR 列表、详情、新建/更新/关闭、合并与分支删除权限薄桥接往返。
    @Test("GitLab MR 核心与合并接口经 Rust FFI 薄桥接往返")
    func gitlabMergeRequestsBridgeRoundTrip() async throws {
        let client = HostingClient(
            instance: .gitlabCom,
            token: "t",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let id = PullRequestID(instance: .gitlabCom, project: "group/project", number: 3)
        let openedJSON = Self.gitlabMRJSON(state: "opened")
        let mergedJSON = Self.gitlabMRJSON(state: "merged")

        HostingStub.respond { request in
            let path = request.url?.path() ?? ""

            switch (request.httpMethod, path) {
            case ("GET", "/api/v4/projects/group%2Fproject/merge_requests"),
                 ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3"),
                 ("POST", "/api/v4/projects/alice%2Fproject/merge_requests"):
                let payload = path.hasSuffix("/merge_requests") && request.httpMethod == "GET"
                    ? "[\(openedJSON)]"
                    : openedJSON
                return (200, [:], Data(payload.utf8))

            case ("GET", "/api/v4/projects/group%2Fproject"):
                return (200, [:], Data(#"{"id":1,"merge_method":"ff","squash_option":"always"}"#.utf8))

            case ("GET", "/api/v4/projects/group%2Fproject/repository/branches/feature"):
                return (200, [:], Data(#"{"protected":false,"default":false,"can_push":true}"#.utf8))

            case ("PUT", "/api/v4/projects/group%2Fproject/merge_requests/3/merge"):
                return (200, [:], Data(mergedJSON.utf8))

            default:
                return (200, [:], Data("{}".utf8))
            }
        }

        let (items, next) = try await client.pullRequests(in: "group/project")
        let detail = try await client.pullRequest(id)

        #expect(next == nil && items.map(\.id.reference) == ["!3"] && detail.mergeBase == "mmm")
        #expect(detail.conflictStatus == .clean)

        let draft = PullRequestDraft(
            sourceProject: "alice/project",
            sourceBranch: "feature",
            targetProject: "group/project",
            targetBranch: "main",
            title: "标题",
            body: "描述"
        )
        let created = try await client.createPullRequest(draft)

        #expect(created.id.number == 3)

        try await client.updatePullRequest(id, title: "新标题", body: "新描述", targetBranch: "main")
        try await client.updateDescription("改描述", of: id)
        try await client.updateTitle("改标题", of: id)
        try await client.closePullRequest(id)

        let options = try await client.mergeOptions(for: detail)

        #expect(options.methods == [.squash] && options.requiresSquash && options.projectMergeMethod == "ff")
        #expect(try await client.canDeleteSourceBranch(of: detail))

        let merged = try await client.merge(detail, method: .squash, deletesSourceBranch: false)

        #expect(merged == PullRequestMergeResult(sha: "ccc", message: "merged"))
    }

    /// 验证 GitLab 评论、讨论回复与标签接口的薄桥接往返。
    @Test("GitLab 评论、回复与标签接口经 Rust FFI 薄桥接往返")
    func gitlabCommentsAndLabelsBridgeRoundTrip() async throws {
        let client = HostingClient(
            instance: .gitlabCom,
            token: "t",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let id = PullRequestID(instance: .gitlabCom, project: "group/project", number: 3)
        let noteJSON = """
            [{"id":9,"body":"不错","author":{"username":"carol","name":"Carol"},
              "created_at":"2026-10-03T00:00:00Z","system":false}]
            """
        let discussionsJSON = #"[{"id":"d1","individual_note":false,"notes":[{"id":9}]}]"#
        let labelJSON = ##"[{"id":1,"name":"bug","color":"#d73a4a","description":null}]"##

        let requests = HostingStub.respond { request in
            switch (request.httpMethod, request.url?.path()) {
            case ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3/notes"):
                (200, [:], Data(noteJSON.utf8))

            case ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3/discussions"):
                (200, [:], Data(discussionsJSON.utf8))

            case ("GET", "/api/v4/projects/group%2Fproject/labels"):
                (200, [:], Data(labelJSON.utf8))

            case ("DELETE", _):
                (204, [:], Data())

            default:
                (200, [:], Data("{}".utf8))
            }
        }

        let notes = try await client.comments(on: id)

        #expect(notes.map(\.id) == [9] && notes.first?.updatedAt == nil)

        try await client.addComment("评论", to: id)
        try await client.editComment(9, body: "改过", on: id)
        try await client.deleteComment(9, on: id)
        try await client.replyToComment(9, body: "回复", on: id)

        let labels = try await client.labels(in: "group/project")

        #expect(labels == [PullRequestLabel(name: "bug", color: "d73a4a")])

        try await client.createLabel("review", color: "fbca04", in: "group/project")
        try await client.addLabel("review", to: id)
        try await client.removeLabel("bug", from: id)

        #expect(requests.withLock { $0.count } == 10)
    }

    /// 验证 `conflictStatus` 映射、`findOpenPullRequest`、GitHub 讨论区时间线与评审评论增删改回复往返。
    @Test("GitHub PR 冲突状态、查询、讨论区与评审评论经 Rust FFI 往返")
    func githubConflictFindDiscussionAndReviewCommentsRoundTrip() async throws {
        let client = HostingClient(
            instance: .github,
            token: "t",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let id = PullRequestID(instance: .github, project: "o/r", number: 7)
        let conflictPR = Self.githubPRJSON(mergeable: "false", state: "dirty")
        let checkingPR = Self.githubPRJSON(mergeable: "null", state: "unknown")

        let requests = HostingStub.respond { request in
            Self.githubDiscussionStubResponse(
                request: request,
                conflictPR: conflictPR,
                checkingPR: checkingPR
            )
        }

        // 核对冲突状态与查找打开中请求
        let conflicted = try await client.pullRequest(id)
        let checking = try await client.pullRequest(PullRequestID(instance: .github, project: "o/r", number: 8))
        let matched = try await client.findOpenPullRequest(
            sourceProject: "alice/r",
            sourceBranch: "feature/x",
            targetProject: "o/r",
            targetBranch: "main"
        )
        let missing = try await client.findOpenPullRequest(
            sourceProject: "alice/r",
            sourceBranch: "other",
            targetProject: "o/r",
            targetBranch: "main"
        )

        #expect(conflicted.conflictStatus == .conflicts)
        #expect(checking.conflictStatus == .checking)
        #expect(matched?.id.number == 7)
        #expect(missing == nil)

        // 核对讨论区普通评论、时间线事件与代码评审线程
        let discussion = try await client.discussion(of: id)

        #expect(discussion.comments.count == 1 && !discussion.comments[0].isReviewComment)
        #expect(discussion.events.count == 5)
        #expect(discussion.events.contains {
            if case .labeled(let label) = $0.kind {
                return label.name == "bug"
            }

            return false
        })
        #expect(discussion.events.contains {
            if case .reviewSubmitted(let state, let body) = $0.kind {
                return state == .approved && body == "LGTM"
            }

            return false
        })
        #expect(discussion.reviewThreads.count == 2)

        let inlineThread = discussion.reviewThreads[0]
        let fileThread = discussion.reviewThreads[1]

        #expect(inlineThread.id == "301" && inlineThread.comments.map(\.id) == [301, 302])
        #expect(inlineThread.comments.allSatisfy { $0.isReviewComment })
        #expect(inlineThread.location.startLine == 13 && inlineThread.location.endLine == 14)
        #expect(inlineThread.location.startSide == .left && inlineThread.location.side == .right)
        #expect(inlineThread.createdAt == inlineThread.comments.first?.createdAt)
        #expect(fileThread.location.isFileLevel && !fileThread.location.isOutdated)

        // 核对评审评论编辑、删除与回复
        try await client.editReviewComment(301, body: "已修改", on: id)
        try await client.deleteReviewComment(301, on: id)
        try await client.replyToReviewComment(301, discussionID: nil, body: "已回复", on: id)

        let reviewMutations = requests.withLock { $0.suffix(3) }

        #expect(reviewMutations.map(\.httpMethod) == ["PATCH", "DELETE", "POST"])
    }

    /// 验证 GitLab 冲突状态、`findOpenPullRequest`、讨论区事件/线程与评审评论增删改回复往返。
    @Test("GitLab MR 冲突状态、查询、讨论区与评审评论经 Rust FFI 往返")
    func gitlabConflictFindDiscussionAndReviewCommentsRoundTrip() async throws {
        let client = HostingClient(
            instance: .gitlabCom,
            token: "t",
            runtime: HostingRuntime(session: HostingStub.session())
        )
        let id = PullRequestID(instance: .gitlabCom, project: "group/project", number: 3)

        let requests = HostingStub.respond { request in
            Self.gitlabDiscussionStubResponse(request: request)
        }

        let detail = try await client.pullRequest(id)
        let found = try await client.findOpenPullRequest(
            sourceProject: "group/project",
            sourceBranch: "feature",
            targetProject: "group/project",
            targetBranch: "main"
        )

        #expect(detail.conflictStatus == .conflicts)
        #expect(found?.id.number == 3)

        let discussion = try await client.discussion(of: id)

        #expect(discussion.comments.count == 1 && discussion.comments[0].discussionID == "disc-plain")
        #expect(discussion.reviewThreads.count == 1)
        #expect(discussion.reviewThreads[0].isResolved)
        #expect(discussion.reviewThreads[0].comments.allSatisfy {
            $0.isReviewComment && $0.discussionID == "disc-diff-1"
        })
        #expect(discussion.events.contains {
            if case .targetBranchChanged(let from, let to) = $0.kind {
                return from == "main" && to == "release"
            }

            return false
        })

        try await client.editReviewComment(11, body: "编辑", on: id)
        try await client.deleteReviewComment(11, on: id)
        try await client.replyToReviewComment(11, discussionID: "disc-diff-1", body: "回复", on: id)

        let reviewMutations = requests.withLock { $0.suffix(3) }

        #expect(reviewMutations.map(\.httpMethod) == ["PUT", "DELETE", "POST"])
    }
}

// MARK: - Fixtures

extension HostingClientTests {
    /// 为 GitHub 讨论区与评审评论测试提供桩响应。
    private static func githubDiscussionStubResponse(
        request: URLRequest,
        conflictPR: String,
        checkingPR: String
    ) -> (Int, [String: String], Data) {
        let path = request.url?.path() ?? ""

        switch (request.httpMethod, path) {
        case ("GET", "/repos/o/r/pulls"):
            return (200, [:], Data("[\(conflictPR)]".utf8))

        case ("GET", "/repos/o/r/pulls/7"):
            return (200, [:], Data(conflictPR.utf8))

        case ("GET", "/repos/o/r/pulls/8"):
            return (200, [:], Data(checkingPR.utf8))

        case ("GET", "/repos/o/r/issues/7/comments"):
            let json = """
                [{"id":1,"user":{"login":"alice"},"body":"总体不错","created_at":"2026-10-01T01:00:00Z"}]
                """
            return (200, [:], Data(json.utf8))

        case ("GET", "/repos/o/r/issues/7/timeline"):
            let json = """
                [{"id":102,"event":"labeled","actor":{"login":"bob"},"created_at":"2026-10-01T02:00:00Z",
                  "label":{"name":"bug","color":"D73A4A","description":"Bug"}},
                 {"id":110,"event":"renamed","created_at":"2026-10-01T02:08:00Z",
                  "rename":{"from":"Old","to":"New"}},
                 {"id":119,"event":"closed","created_at":"2026-10-01T02:17:00Z"},
                 {"id":121,"event":"merged","created_at":"2026-10-01T02:19:00Z"}]
                """
            return (200, [:], Data(json.utf8))

        case ("GET", "/repos/o/r/pulls/7/reviews"):
            let json = """
                [{"id":201,"user":{"login":"bob"},"body":"LGTM","state":"APPROVED","submitted_at":"2026-10-01T03:00:00Z"}]
                """
            return (200, [:], Data(json.utf8))

        case ("GET", "/repos/o/r/pulls/7/comments"):
            let json = """
                [{"id":301,"user":{"login":"bob"},"body":"检查这里","created_at":"2026-10-01T04:00:00Z",
                  "path":"src/main.swift","subject_type":"line","side":"RIGHT","start_side":"LEFT",
                  "start_line":13,"line":14,"diff_hunk":"@@ -12,3 +12,4 @@\\n-old\\n+new"},
                 {"id":302,"in_reply_to_id":301,"user":{"login":"alice"},"body":"已修正",
                  "created_at":"2026-10-01T04:05:00Z","path":"src/main.swift","side":"RIGHT","line":14,
                  "diff_hunk":"@@ -12,3 +12,4 @@\\n-old\\n+new"},
                 {"id":304,"user":{"login":"dave"},"body":"文件说明","created_at":"2026-10-01T04:20:00Z",
                  "path":"README.md","subject_type":"file"}]
                """
            return (200, [:], Data(json.utf8))

        case ("DELETE", _):
            return (204, [:], Data())

        default:
            return (200, [:], Data("{}".utf8))
        }
    }

    /// 为 GitLab 讨论区与评审评论测试提供桩响应。
    private static func gitlabDiscussionStubResponse(request: URLRequest) -> (Int, [String: String], Data) {
        let path = request.url?.path() ?? ""
        let conflictMR = Self.gitlabMRJSON(state: "opened", detailedMergeStatus: "conflict")

        switch (request.httpMethod, path) {
        case ("GET", "/api/v4/projects/group%2Fproject/merge_requests"):
            return (200, [:], Data("[\(conflictMR)]".utf8))

        case ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3"):
            return (200, [:], Data(conflictMR.utf8))

        case ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3/discussions"):
            let json = """
                [{"id":"disc-plain","notes":[{"id":10,"body":"普通讨论","author":{"username":"alice"},
                  "created_at":"2026-10-01T01:00:00Z","system":false}]},
                 {"id":"disc-diff-1","notes":[{"id":11,"body":"行内评论","author":{"username":"bob"},
                  "created_at":"2026-10-01T01:10:00Z","system":false,"resolvable":true,"resolved":true,
                  "position":{"old_path":"src/lib.rs","new_path":"src/lib.rs","position_type":"text","new_line":12}}]},
                 {"id":"disc-sys","notes":[{"id":31,"body":"changed target branch from `main` to `release`",
                  "created_at":"2026-10-01T02:11:00Z","system":true}]}]
                """
            return (200, [:], Data(json.utf8))

        case ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3/resource_label_events"),
             ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3/resource_milestone_events"),
             ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3/resource_state_events"),
             ("GET", "/api/v4/projects/group%2Fproject/merge_requests/3/diffs"):
            return (200, [:], Data("[]".utf8))

        case ("DELETE", _):
            return (204, [:], Data())

        default:
            return (200, [:], Data("{}".utf8))
        }
    }

    /// 生成 GitHub 请求测试用 JSON。
    private static func githubPRJSON(mergeable: String, state: String) -> String {
        """
        {"number":7,"title":"修复","body":"","state":"open","draft":false,
         "user":{"login":"alice","avatar_url":"https://example.com/a.png"},
         "created_at":"2026-10-01T00:00:00Z","updated_at":"2026-10-02T00:00:00Z","merged_at":null,
         "html_url":"https://github.com/o/r/pull/7",
         "head":{"ref":"feature/x","sha":"aaa","repo":{"full_name":"alice/r"}},
         "base":{"ref":"main","sha":"bbb","repo":{"full_name":"o/r"}},
         "mergeable":\(mergeable),"mergeable_state":"\(state)"}
        """
    }

    /// 生成 GitLab 请求测试用 JSON。
    private static func gitlabMRJSON(state: String, detailedMergeStatus: String = "mergeable") -> String {
        """
        {"iid":3,"title":"t","description":"d","state":"\(state)","draft":false,"author":{"username":"alice"},
         "created_at":"2026-10-01T00:00:00Z","updated_at":"2026-10-02T00:00:00Z",
         "source_branch":"feature","target_branch":"main","source_project_id":1,"target_project_id":1,
         "sha":"aaa","merge_commit_sha":"ccc","web_url":"https://gitlab.com/group/project/-/merge_requests/3",
         "diff_refs":{"base_sha":"mmm","head_sha":"aaa","start_sha":"bbb"},
         "detailed_merge_status":"\(detailedMergeStatus)","user":{"can_merge":true},"squash":false}
        """
    }
}
