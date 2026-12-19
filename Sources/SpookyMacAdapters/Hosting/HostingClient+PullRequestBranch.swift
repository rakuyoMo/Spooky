import Foundation
import SpookyDomain

// MARK: - Pull Request Branch

extension HostingClient {
    /// 查询请求源分支是否允许删除；服务不支持或查询失败时抛出错误。
    public func canDeleteSourceBranch(of request: PullRequest) async throws -> Bool {
        let project = request.source.project ?? request.id.project
        let branch = Self.encodedSegment(request.source.branch)

        switch instance.service {
        case .github:
            async let repositoryResponse: HostingResponse<GitHubBranchDeletion> = send(
                "GET",
                Self.githubRepository(project)
            )
            async let branchResponse: HostingResponse<GitHubBranchDeletion> = send(
                "GET",
                Self.githubRepository(project) + "/branches/" + branch
            )

            let repository = try await repositoryResponse.value
            let source = try await branchResponse.value

            return (repository.permissions?.push ?? false)
                && repository.defaultBranch != request.source.branch
                && !(source.protected ?? true)

        case .gitlab:
            let response: HostingResponse<GitLabBranchDeletion> = try await send(
                "GET",
                Self.gitlabProject(project) + "/repository/branches/" + branch
            )

            return response.value.canPush && !response.value.default && !response.value.protected
        }
    }
}

// MARK: - GitHubBranchDeletion

/// 托管服务分支删除判断需要的字段。
private struct GitHubBranchDeletion: Decodable {
    /// GitHub 仓库权限字段。
    struct Permissions: Decodable {
        /// 当前账号是否有推送权限。
        let push: Bool?
    }

    /// API 字段名映射。
    enum CodingKeys: String, CodingKey {
        case protected
        case defaultBranch
        case permissions
    }

    /// 分支是否受保护。
    let protected: Bool?

    /// 仓库默认分支名。
    let defaultBranch: String?

    /// 当前账号在仓库的权限。
    let permissions: Permissions?

}

// MARK: - GitLabBranchDeletion

/// GitLab 分支删除判断需要的字段。
private struct GitLabBranchDeletion: Decodable {
    /// API 字段名映射。
    enum CodingKeys: String, CodingKey {
        case protected
        case `default`
        case canPush
    }

    /// 分支是否受保护，包括通配规则匹配结果。
    let protected: Bool

    /// 分支是否为项目默认分支。
    let `default`: Bool

    /// 当前账号是否有推送权限。
    let canPush: Bool

}
