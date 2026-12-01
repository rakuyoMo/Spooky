import Foundation
import SpookyDomain

// MARK: - GitLab

extension HostingClient {
    /// 一页 Merge Request；来自 Fork 的源项目路径另外读取，同一页里只读一次。
    ///
    /// 带上 `with_labels_details`（12.7 起），标签随之带颜色与说明；更早的版本不认这个参数，标签只有名称。
    ///
    /// - Parameter state: `opened` 或 `all`。
    func gitlabMergeRequests(
        in project: String,
        page: Int,
        state: String
    ) async throws -> (items: [PullRequest], nextPage: Int?) {
        let response: HostingResponse<[GitLabMergeRequest]> = try await send(
            "GET",
            Self.gitlabProject(project) + "/merge_requests",
            query: [
                URLQueryItem(name: "state", value: state),
                URLQueryItem(name: "with_labels_details", value: "true"),
                URLQueryItem(name: "per_page", value: "50"),
                URLQueryItem(name: "page", value: String(page)),
            ]
        )

        var paths: [Int: String?] = [:]

        for request in response.value
            where request.sourceProjectID != request.targetProjectID && paths[request.sourceProjectID] == nil
        {
            paths[request.sourceProjectID] = try await gitlabProjectPath(request.sourceProjectID)
        }

        let items = response.value.map { request in
            request.request(
                on: instance,
                project: project,
                sourceProject: request.sourceProjectID == request.targetProjectID
                    ? project
                    : paths[request.sourceProjectID] ?? nil
            )
        }

        return (items, response.nextPage)
    }

    /// 一个 Merge Request 的详情；有标签时另读一次带颜色与说明的标签。
    func gitlabMergeRequest(_ id: PullRequestID) async throws -> PullRequest {
        let response: HostingResponse<GitLabMergeRequest> = try await send(
            "GET",
            Self.gitlabProject(id.project) + "/merge_requests/\(id.number)"
        )

        let payload = response.value
        let source = payload.sourceProjectID == payload.targetProjectID
            ? id.project
            : try await gitlabProjectPath(payload.sourceProjectID)

        return payload.request(
            on: instance,
            project: id.project,
            sourceProject: source,
            labels: try await gitlabLabels(of: payload, in: id.project)
        )
    }

    /// Merge Request 的评论，逐页读完；系统记录（如推送了新提交）不列出。
    func gitlabNotes(on id: PullRequestID) async throws -> [PullRequestComment] {
        var notes: [PullRequestComment] = []
        var page: Int? = 1

        while let current = page {
            let response: HostingResponse<[GitLabNote]> = try await send(
                "GET",
                Self.gitlabProject(id.project) + "/merge_requests/\(id.number)/notes",
                query: [
                    URLQueryItem(name: "sort", value: "asc"),
                    URLQueryItem(name: "order_by", value: "created_at"),
                    URLQueryItem(name: "per_page", value: "100"),
                    URLQueryItem(name: "page", value: String(current)),
                ]
            )

            notes += response.value
                .filter { $0.system != true }
                .map {
                    PullRequestComment(
                        id: $0.id,
                        author: GitLabUserReference.user($0.author),
                        body: $0.body,
                        createdAt: $0.createdAt,
                        updatedAt: $0.updatedAt
                    )
                }

            page = response.nextPage
        }

        // 10.3 以前不认 sort 与 order_by：读完后在本机按发表时间排一次，时间相同的按编号
        return notes.sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
    }

    /// 回复一条评论：先找到评论所在的讨论，再在讨论里加一条；单条评论回复后同样成为一个讨论。
    func replyToGitLabNote(_ noteID: Int, body: String, on id: PullRequestID) async throws {
        let request = Self.gitlabProject(id.project) + "/merge_requests/\(id.number)"
        var page: Int? = 1

        // 评论接口的响应里没有讨论编号，逐页读讨论找到含这条评论的一个
        while let current = page {
            let response: HostingResponse<[GitLabDiscussion]> = try await send(
                "GET",
                request + "/discussions",
                query: [
                    URLQueryItem(name: "per_page", value: "100"),
                    URLQueryItem(name: "page", value: String(current)),
                ]
            )

            if let discussion = response.value.first(where: { $0.notes.contains { $0.id == noteID } }) {
                let payload = try JSONEncoder().encode(["body": body])

                try await perform(
                    "POST",
                    request + "/discussions/" + Self.encodedSegment(discussion.id) + "/notes",
                    body: payload
                )

                return
            }

            page = response.nextPage
        }

        // 读完都没有这条评论：它已在别处被删除
        throw HostingError.notFound("")
    }

    /// 新建 Merge Request：建在源项目里，来自 Fork 时带上目标项目的编号。
    func createGitLabMergeRequest(_ draft: PullRequestDraft) async throws -> PullRequest {
        var fields: [String: GitLabValue] = [
            "source_branch": .text(draft.sourceBranch),
            "target_branch": .text(draft.targetBranch),
            "title": .text(draft.title),
            "description": .text(draft.body),
        ]

        if draft.sourceProject != draft.targetProject {
            let target: HostingResponse<GitLabProject> = try await send("GET", Self.gitlabProject(draft.targetProject))
            fields["target_project_id"] = .number(target.value.id)
        }

        let response: HostingResponse<GitLabMergeRequest> = try await send(
            "POST",
            Self.gitlabProject(draft.sourceProject) + "/merge_requests",
            body: try JSONEncoder().encode(fields)
        )

        return response.value.request(on: instance, project: draft.targetProject, sourceProject: draft.sourceProject)
    }

    /// 项目编号对应的路径；项目已删除或看不到时为 nil。
    private func gitlabProjectPath(_ id: Int) async throws -> String? {
        do {
            let response: HostingResponse<GitLabProject> = try await send("GET", "projects/\(id)")
            return response.value.pathWithNamespace
        } catch HostingError.notFound {
            return nil
        }
    }

    /// 请求的标签，带颜色与说明：单个请求的接口只给名称，有标签时按编号再列一次这个请求；列不到时沿用只有名称的标签。
    private func gitlabLabels(of payload: GitLabMergeRequest, in project: String) async throws -> [GitLabLabel] {
        guard let names = payload.labels, !names.isEmpty else {
            return []
        }

        let response: HostingResponse<[GitLabMergeRequest]> = try await send(
            "GET",
            Self.gitlabProject(project) + "/merge_requests",
            query: [
                URLQueryItem(name: "iids[]", value: String(payload.iid)),
                URLQueryItem(name: "with_labels_details", value: "true"),
            ]
        )

        return response.value.first { $0.iid == payload.iid }?.labels ?? names
    }
}

// MARK: - GitLabMergeRequest

/// GitLab 的 Merge Request。
struct GitLabMergeRequest: Decodable, Sendable {
    /// 合并基准、源分支与目标分支的提交。
    struct DiffReferences: Decodable, Sendable {
        /// 合并基准。
        let baseSha: String?

        /// 源分支的提交。
        let headSha: String?

        /// 目标分支的提交。
        let startSha: String?
    }

    /// 当前账号对这个请求的权限。
    struct UserPermissions: Decodable, Sendable {
        /// 可以合并。
        let canMerge: Bool?
    }

    /// 字段名：解码器先把蛇形字段转成驼峰，`source_project_id` 转成 `sourceProjectId`。
    private enum CodingKeys: String, CodingKey {
        case iid, title, description, state, draft, workInProgress, author, createdAt, updatedAt
        case sourceBranch, targetBranch, sha, assignees, assignee, labels, diffRefs, detailedMergeStatus, user
        case mergeStatus, hasConflicts, blockingDiscussionsResolved, mergeError
        case forceRemoveSourceBranch, squash, mergeCommitSha, squashCommitSha
        case sourceProjectID = "sourceProjectId"
        case targetProjectID = "targetProjectId"
        case webURL = "webUrl"
    }

    /// 项目内编号。
    let iid: Int

    /// 标题。
    let title: String

    /// 描述。
    let description: String?

    /// `opened`、`closed`、`merged` 或 `locked`；9.4 及以前另有 `reopened`。
    let state: String

    /// 草稿；14.0 起的字段。
    let draft: Bool?

    /// 草稿；旧版本的字段。
    let workInProgress: Bool?

    /// 作者。
    let author: GitLabUserReference?

    /// 创建时间。
    let createdAt: Date

    /// 更新时间。
    let updatedAt: Date

    /// 源分支。
    let sourceBranch: String

    /// 目标分支。
    let targetBranch: String

    /// 源项目编号。
    let sourceProjectID: Int

    /// 目标项目编号。
    let targetProjectID: Int

    /// 源分支的提交。
    let sha: String?

    /// 网页地址。
    let webURL: URL?

    /// 指派的用户；11.11 起的字段。
    let assignees: [GitLabUserReference]?

    /// 指派的一个用户；11.11 以前只有这个字段。
    let assignee: GitLabUserReference?

    /// 标签。
    let labels: [GitLabLabel]?

    /// 提交引用；列表里没有。
    let diffRefs: DiffReferences?

    /// 合并状态，如 `mergeable`、`conflict`；15.6 起的字段，列表里可能没有。
    let detailedMergeStatus: String?

    /// 当前账号的权限；只在详情里有，11.9 起才有 `can_merge`。
    let user: UserPermissions?

    /// 旧的合并状态：`unchecked`、`checking`、`can_be_merged`、`cannot_be_merged` 或 `cannot_be_merged_recheck`。
    let mergeStatus: String?

    /// 源分支与目标分支有冲突；12.5 起的字段。
    let hasConflicts: Bool?

    /// 挡住合并的讨论都已解决；12.5 起的字段。
    let blockingDiscussionsResolved: Bool?

    /// 服务端合并失败的原因；11.6 起的字段。
    let mergeError: String?

    /// 请求设置了合并后删除源分支。
    let forceRemoveSourceBranch: Bool?

    /// 请求设置了合并时压缩；CE 11.0 起的字段。
    let squash: Bool?

    /// 合并提交。
    let mergeCommitSha: String?

    /// 压缩后的提交；12.5 起的字段。
    let squashCommitSha: String?

    /// 换成通用的请求。
    ///
    /// - Parameters:
    ///   - instance: 所在的实例。
    ///   - project: 目标项目路径。
    ///   - sourceProject: 源项目路径；Fork 删除后为 nil。
    ///   - labels: 另外读到的带颜色与说明的标签；省略时用响应里的标签。
    func request(
        on instance: HostingInstance,
        project: String,
        sourceProject: String?,
        labels: [GitLabLabel]? = nil
    ) -> PullRequest {
        let status: PullRequestState =
            switch state {
            case "merged": .merged
            case "opened", "reopened": .open
            default: .closed
            }

        return PullRequest(
            id: PullRequestID(instance: instance, project: project, number: iid),
            title: title,
            body: description ?? "",
            state: status,
            isDraft: draft ?? workInProgress ?? false,
            author: GitLabUserReference.user(author),
            createdAt: createdAt,
            updatedAt: updatedAt,
            source: PullRequestBranch(project: sourceProject, branch: sourceBranch, sha: diffRefs?.headSha ?? sha ?? ""),
            target: PullRequestBranch(project: project, branch: targetBranch, sha: diffRefs?.startSha ?? ""),
            assignees: (assignees ?? assignee.map { [$0] } ?? []).map { GitLabUserReference.user($0) },
            labels: (labels ?? self.labels ?? []).map {
                PullRequestLabel(name: $0.name, color: $0.color, description: $0.description ?? "")
            },
            webURL: webURL,
            mergeBase: diffRefs?.baseSha
        )
    }
}

// MARK: - GitLabLabel

/// GitLab 请求上的标签：默认只有名称，带 `with_labels_details` 时另有颜色与说明。
struct GitLabLabel: Decodable, Sendable {
    /// 带颜色与说明时的字段名。
    private enum CodingKeys: String, CodingKey {
        case name, color, description
    }

    /// 名称。
    let name: String

    /// 底色，“#” 加十六进制；只有名称时为 nil。
    let color: String?

    /// 说明；没有说明或只有名称时为 nil。
    let description: String?

    /// 只有名称时标签是一个字符串，带颜色与说明时是一个对象。
    init(from decoder: any Decoder) throws {
        if let name = try? decoder.singleValueContainer().decode(String.self) {
            self.name = name
            color = nil
            description = nil
            return
        }

        let container = try decoder.container(keyedBy: CodingKeys.self)
        name = try container.decode(String.self, forKey: .name)
        color = try container.decodeIfPresent(String.self, forKey: .color)
        description = try container.decodeIfPresent(String.self, forKey: .description)
    }
}

// MARK: - GitLabUserReference

/// GitLab 里引用的用户。
struct GitLabUserReference: Decodable, Sendable {
    /// 字段名：解码器先把蛇形字段转成驼峰，`avatar_url` 转成 `avatarUrl`。
    private enum CodingKeys: String, CodingKey {
        case username, name
        case avatarURL = "avatarUrl"
    }

    /// 用户名。
    let username: String

    /// 显示名。
    let name: String?

    /// 头像地址；没有头像时为 null。
    let avatarURL: URL?

    /// 换成通用的用户；用户已删除、字段为 null 时用户名为空。
    static func user(_ reference: Self?) -> HostingUser {
        HostingUser(username: reference?.username ?? "", name: reference?.name, avatarURL: reference?.avatarURL)
    }
}

// MARK: - GitLabNote

/// GitLab 的评论或系统记录。
private struct GitLabNote: Decodable, Sendable {
    /// 编号。
    let id: Int

    /// 内容。
    let body: String

    /// 作者。
    let author: GitLabUserReference?

    /// 发表时间。
    let createdAt: Date

    /// 更新时间。
    let updatedAt: Date?

    /// 是系统记录。
    let system: Bool?
}

// MARK: - GitLabDiscussion

/// GitLab Merge Request 上的一个讨论：单条评论也自成一个讨论。
private struct GitLabDiscussion: Decodable, Sendable {
    /// 讨论里的一条评论，只取编号。
    struct Note: Decodable, Sendable {
        /// 评论编号。
        let id: Int
    }

    /// 讨论编号，十六进制的字符串。
    let id: String

    /// 讨论里的评论，按时间排列。
    let notes: [Note]
}

// MARK: - GitLabProject

/// GitLab 项目里与合并有关的设置。
struct GitLabProject: Decodable, Sendable {
    /// 项目编号。
    let id: Int

    /// 完整路径。
    let pathWithNamespace: String?

    /// 合并策略：`merge`、`rebase_merge` 或 `ff`；10.7 起的字段。
    let mergeMethod: String?

    /// 压缩设置：`never`、`always`、`default_on` 或 `default_off`；14.0 起的字段。
    let squashOption: String?

    /// 合并后默认删除源分支；12.5 起的字段。
    let removeSourceBranchAfterMerge: Bool?

    /// 只有流水线通过才能合并。
    let onlyAllowMergeIfPipelineSucceeds: Bool?

    /// 只有讨论都解决了才能合并。
    let onlyAllowMergeIfAllDiscussionsAreResolved: Bool?
}

// MARK: - GitLabValue

/// GitLab 请求体里的值：文字、数字或布尔。
enum GitLabValue: Encodable {
    /// 文字。
    case text(String)

    /// 数字。
    case number(Int)

    /// 布尔。
    case flag(Bool)

    /// 按种类编码成 JSON 值。
    func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()

        switch self {
        case .text(let value): try container.encode(value)
        case .number(let value): try container.encode(value)
        case .flag(let value): try container.encode(value)
        }
    }
}
