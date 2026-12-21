//! GitHub Pull Request、评论、合并选项、标签与分支删除的 REST API 实现。

use serde::{Deserialize, Serialize};

use crate::runtime::CancelToken;

use super::client::{HostingClient, serialize_json};
use super::encoding::{encoded_segment, github_repository_path};
use super::error::HostingError;
use super::iso8601::{serde_iso8601, serde_opt_iso8601};
use super::pull_request_types::{
    PullRequest, PullRequestBranch, PullRequestComment, PullRequestDraft, PullRequestId,
    PullRequestLabel, PullRequestMergeBlock, PullRequestMergeMethod, PullRequestMergeOptions,
    PullRequestMergeResult, PullRequestPage, PullRequestState,
};
use super::types::{HostingInstance, HostingUser};

/// GitHub 新建 Pull Request 请求体。
#[derive(Serialize)]
struct CreateGitHubPullRequestPayload<'a> {
    /// 标题。
    title: &'a str,

    /// 描述。
    body: &'a str,

    /// 源分支（来自 Fork 时为 `owner:branch`）。
    head: &'a str,

    /// 目标分支。
    base: &'a str,
}

/// GitHub 合并请求体。
#[derive(Serialize)]
struct GitHubMergePayload<'a> {
    /// 合并方式（`merge`、`rebase`、`squash`）。
    merge_method: &'a str,

    /// 源分支最新提交，存在时附带以防止并发推送覆盖未审阅代码。
    #[serde(skip_serializing_if = "Option::is_none")]
    sha: Option<&'a str>,
}

/// GitHub 新建标签请求体。
#[derive(Serialize)]
struct GitHubCreateLabelPayload<'a> {
    /// 标签名。
    name: &'a str,

    /// 6 位十六进制颜色，不带 “#”。
    color: &'a str,
}

/// GitHub 给请求添加标签请求体。
#[derive(Serialize)]
struct GitHubAddLabelsPayload<'a> {
    /// 标签名列表。
    labels: [&'a str; 1],
}

/// GitHub Pull Request 响应模型。
#[derive(Deserialize)]
struct GitHubPullRequest {
    /// 编号。
    number: i64,

    /// 标题。
    title: String,

    /// 描述。
    body: Option<String>,

    /// `open` 或 `closed`。
    state: String,

    /// 是否草稿。
    draft: Option<bool>,

    /// 作者。
    user: Option<GitHubUserReference>,

    /// 创建时间。
    #[serde(with = "serde_iso8601")]
    created_at: f64,

    /// 更新时间。
    #[serde(with = "serde_iso8601")]
    updated_at: f64,

    /// 合并时间；未合并时为 `None`。
    #[serde(default, with = "serde_opt_iso8601")]
    merged_at: Option<f64>,

    /// 网页地址。
    html_url: Option<String>,

    /// 指派的用户。
    assignees: Option<Vec<GitHubUserReference>>,

    /// 标签列表。
    labels: Option<Vec<GitHubLabel>>,

    /// 源分支。
    head: GitHubPullBranch,

    /// 目标分支。
    base: GitHubPullBranch,

    /// 能否合并；后台计算中或列表接口可能为 `None`。
    mergeable: Option<bool>,

    /// 合并状态（如 `clean`、`dirty`、`blocked`）。
    mergeable_state: Option<String>,
}

impl GitHubPullRequest {
    /// 转换为通用 `PullRequest`。
    fn into_domain(self, instance: &HostingInstance, project: &str) -> PullRequest {
        let state = if self.merged_at.is_some() {
            PullRequestState::Merged
        } else if self.state == "open" {
            PullRequestState::Open
        } else {
            PullRequestState::Closed
        };

        let assignees = self
            .assignees
            .unwrap_or_default()
            .into_iter()
            .map(GitHubUserReference::into_domain)
            .collect();

        let labels = self
            .labels
            .unwrap_or_default()
            .into_iter()
            .map(GitHubLabel::into_domain)
            .collect();

        PullRequest {
            id: PullRequestId {
                instance: instance.clone(),
                project: project.to_owned(),
                number: self.number,
            },
            title: self.title,
            body: self.body.unwrap_or_default(),
            state,
            is_draft: self.draft.unwrap_or(false),
            author: GitHubUserReference::into_domain_opt(self.user),
            created_at_epoch_secs: self.created_at,
            updated_at_epoch_secs: self.updated_at,
            source: PullRequestBranch {
                project: self.head.repo.map(|repo| repo.full_name),
                branch: self.head.ref_name,
                sha: self.head.sha,
            },
            target: PullRequestBranch {
                project: Some(
                    self.base
                        .repo
                        .map_or_else(|| project.to_owned(), |repo| repo.full_name),
                ),
                branch: self.base.ref_name,
                sha: self.base.sha,
            },
            assignees,
            labels,
            web_url: self.html_url,
            merge_base: None,
        }
    }
}

/// GitHub Pull Request 的一侧分支。
#[derive(Deserialize)]
struct GitHubPullBranch {
    /// 分支名。
    #[serde(rename = "ref")]
    ref_name: String,

    /// 分支当前提交。
    sha: String,

    /// 所在仓库；Fork 被删除后为 `None`。
    repo: Option<GitHubBranchRepo>,
}

/// GitHub 分支所在的仓库引用。
#[derive(Deserialize)]
struct GitHubBranchRepo {
    /// `owner/repo` 完整路径。
    full_name: String,
}

/// GitHub 标签响应模型。
#[derive(Deserialize)]
pub(super) struct GitHubLabel {
    /// 标签名称。
    pub(super) name: String,

    /// 6 位十六进制颜色。
    pub(super) color: Option<String>,

    /// 标签说明。
    pub(super) description: Option<String>,
}

impl GitHubLabel {
    /// 转换为通用标签。
    pub(super) fn into_domain(self) -> PullRequestLabel {
        PullRequestLabel::new(
            self.name,
            self.color.as_deref(),
            self.description.unwrap_or_default(),
        )
    }
}

/// GitHub 引用的用户（PR 作者、指派人、评论作者）。
#[derive(Deserialize)]
struct GitHubUserReference {
    /// 登录用户名。
    login: String,

    /// 头像地址。
    avatar_url: Option<String>,
}

impl GitHubUserReference {
    /// 转换为通用用户。
    fn into_domain(self) -> HostingUser {
        HostingUser {
            username: self.login,
            name: None,
            avatar_url: self.avatar_url,
        }
    }

    /// 转换可选用户；用户已注销导致字段为 `null` 时用户名为空。
    fn into_domain_opt(reference: Option<Self>) -> HostingUser {
        match reference {
            Some(user) => user.into_domain(),
            None => HostingUser {
                username: String::new(),
                name: None,
                avatar_url: None,
            },
        }
    }
}

/// GitHub 对话评论响应模型。
#[derive(Deserialize)]
struct GitHubComment {
    /// 评论编号。
    id: i64,

    /// 作者。
    user: Option<GitHubUserReference>,

    /// 内容正文。
    body: Option<String>,

    /// 发表时间。
    #[serde(with = "serde_iso8601")]
    created_at: f64,

    /// 更新时间。
    #[serde(default, with = "serde_opt_iso8601")]
    updated_at: Option<f64>,
}

/// GitHub 仓库合并配置与当前账号权限。
#[derive(Deserialize)]
struct GitHubRepository {
    /// 允许合并提交。
    allow_merge_commit: Option<bool>,

    /// 允许压缩合并。
    allow_squash_merge: Option<bool>,

    /// 允许变基合并。
    allow_rebase_merge: Option<bool>,

    /// 合并后自动删除源分支。
    delete_branch_on_merge: Option<bool>,

    /// 当前账号权限。
    permissions: Option<GitHubPermissions>,
}

/// GitHub 仓库权限子对象。
#[derive(Deserialize)]
struct GitHubPermissions {
    /// 是否拥有推送与合并权限。
    push: Option<bool>,
}

/// GitHub 合并响应模型。
#[derive(Deserialize)]
struct GitHubMergeResult {
    /// 合并提交哈希。
    sha: Option<String>,

    /// 服务端返回说明。
    message: Option<String>,
}

/// GitHub 分支删除权限检查所需的仓库响应字段。
#[derive(Deserialize)]
struct GitHubBranchDeletionRepo {
    /// 仓库默认分支名。
    default_branch: Option<String>,

    /// 当前账号权限。
    permissions: Option<GitHubPermissions>,
}

/// GitHub 分支删除权限检查所需的分支响应字段。
#[derive(Deserialize)]
struct GitHubBranchDeletionBranch {
    /// 分支是否受保护。
    protected: Option<bool>,
}

impl HostingClient {
    /// 拉取一页 GitHub Pull Request。
    pub(super) async fn github_pull_requests(
        &self,
        project: &str,
        page: i64,
        state: &str,
        cancel: CancelToken,
    ) -> Result<PullRequestPage, HostingError> {
        let path = format!("{}/pulls", github_repository_path(project));
        let query = vec![
            ("state".to_owned(), state.to_owned()),
            ("per_page".to_owned(), "50".to_owned()),
            ("page".to_owned(), page.to_string()),
        ];

        let (raw_items, next_page) = self
            .send_json::<Vec<GitHubPullRequest>>("GET", &path, &query, None, cancel)
            .await?;

        let items = raw_items
            .into_iter()
            .map(|item| item.into_domain(&self.instance, project))
            .collect();

        Ok(PullRequestPage { items, next_page })
    }

    /// 读取单个 GitHub Pull Request 详情。
    pub(super) async fn github_pull_request(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<PullRequest, HostingError> {
        let path = format!(
            "{}/pulls/{}",
            github_repository_path(&id.project),
            id.number
        );
        let (detail, _) = self
            .send_json::<GitHubPullRequest>("GET", &path, &[], None, cancel)
            .await?;

        Ok(detail.into_domain(&self.instance, &id.project))
    }

    /// 逐页读取 GitHub Pull Request 下的全部对话评论。
    pub(super) async fn github_comments(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestComment>, HostingError> {
        let path = format!(
            "{}/issues/{}/comments",
            github_repository_path(&id.project),
            id.number
        );
        let mut comments = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (items, next) = self
                .send_json::<Vec<GitHubComment>>("GET", &path, &query, None, cancel.clone())
                .await?;

            for item in items {
                comments.push(PullRequestComment {
                    id: item.id,
                    author: GitHubUserReference::into_domain_opt(item.user),
                    body: item.body.unwrap_or_default(),
                    created_at_epoch_secs: item.created_at,
                    updated_at_epoch_secs: item.updated_at,
                });
            }

            page = next;
        }

        Ok(comments)
    }

    /// 新建 GitHub Pull Request：来自 Fork 时 `head` 写成 `owner:branch`。
    pub(super) async fn create_github_pull_request(
        &self,
        draft: &PullRequestDraft,
        cancel: CancelToken,
    ) -> Result<PullRequest, HostingError> {
        let owner = draft.source_project.split('/').next().unwrap_or("");
        let head = if draft.source_project == draft.target_project {
            draft.source_branch.clone()
        } else {
            format!("{owner}:{}", draft.source_branch)
        };

        let payload = serialize_json(&CreateGitHubPullRequestPayload {
            title: &draft.title,
            body: &draft.body,
            head: &head,
            base: &draft.target_branch,
        })?;

        let path = format!("{}/pulls", github_repository_path(&draft.target_project));
        let (created, _) = self
            .send_json::<GitHubPullRequest>("POST", &path, &[], Some(payload), cancel)
            .await?;

        Ok(created.into_domain(&self.instance, &draft.target_project))
    }

    /// 并发读取 GitHub 仓库合并配置与 PR 详情，生成合并选项与阻塞原因。
    pub(super) async fn github_merge_options(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<PullRequestMergeOptions, HostingError> {
        let repo_path = github_repository_path(&request.id.project);
        let detail_path = format!("{repo_path}/pulls/{}", request.id.number);

        let ((repository, _), (detail, _)) = tokio::try_join!(
            self.send_json::<GitHubRepository>("GET", &repo_path, &[], None, cancel.clone()),
            self.send_json::<GitHubPullRequest>("GET", &detail_path, &[], None, cancel)
        )?;

        // 仓库缺省设置时按 GitHub 默认值三种方式均允许，固定顺序为 Merge、Rebase、Squash。
        let allowed = [
            (PullRequestMergeMethod::Merge, repository.allow_merge_commit),
            (
                PullRequestMergeMethod::Rebase,
                repository.allow_rebase_merge,
            ),
            (
                PullRequestMergeMethod::Squash,
                repository.allow_squash_merge,
            ),
        ];

        let methods = allowed
            .into_iter()
            .filter(|(_, flag)| flag.unwrap_or(true))
            .map(|(method, _)| method)
            .collect();

        let can_push = repository
            .permissions
            .and_then(|perm| perm.push)
            .unwrap_or(false);

        Ok(PullRequestMergeOptions {
            methods,
            allows_squash_option: false,
            squashes_by_default: false,
            requires_squash: false,
            deletes_source_branch_by_default: repository.delete_branch_on_merge.unwrap_or(false),
            can_delete_source_branch: !request.is_from_fork(),
            project_merge_method: None,
            block: github_block(&detail, request, can_push),
        })
    }

    /// 合并 GitHub Pull Request；非 Fork 且要求删除源分支时，随后删除远端分支引用。
    pub(super) async fn merge_github_pull_request(
        &self,
        request: &PullRequest,
        method: PullRequestMergeMethod,
        deletes_source_branch: bool,
        cancel: CancelToken,
    ) -> Result<PullRequestMergeResult, HostingError> {
        let repo_path = github_repository_path(&request.id.project);
        let merge_path = format!("{repo_path}/pulls/{}/merge", request.id.number);

        let payload = serialize_json(&GitHubMergePayload {
            merge_method: method.as_str(),
            sha: (!request.source.sha.is_empty()).then_some(request.source.sha.as_str()),
        })?;

        let (result, _) = self
            .send_json::<GitHubMergeResult>("PUT", &merge_path, &[], Some(payload), cancel.clone())
            .await?;

        if deletes_source_branch && !request.is_from_fork() {
            let encoded_branch: String = request
                .source
                .branch
                .split('/')
                .map(encoded_segment)
                .collect::<Vec<_>>()
                .join("/");

            let ref_path = format!("{repo_path}/git/refs/heads/{encoded_branch}");
            self.perform_no_body("DELETE", &ref_path, None, cancel)
                .await?;
        }

        Ok(PullRequestMergeResult {
            sha: result.sha,
            message: result.message.unwrap_or_default(),
        })
    }

    /// 并发查询 GitHub 仓库与源分支信息，判断当前账号是否允许删除源分支。
    pub(super) async fn github_can_delete_source_branch(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<bool, HostingError> {
        let project = request
            .source
            .project
            .as_deref()
            .unwrap_or(&request.id.project);
        let repo_path = github_repository_path(project);
        let branch_path = format!(
            "{repo_path}/branches/{}",
            encoded_segment(&request.source.branch)
        );

        let ((repo, _), (branch, _)) = tokio::try_join!(
            self.send_json::<GitHubBranchDeletionRepo>(
                "GET",
                &repo_path,
                &[],
                None,
                cancel.clone()
            ),
            self.send_json::<GitHubBranchDeletionBranch>("GET", &branch_path, &[], None, cancel)
        )?;

        let can_push = repo.permissions.and_then(|perm| perm.push).unwrap_or(false);
        let is_default = repo.default_branch.as_deref() == Some(request.source.branch.as_str());
        let is_protected = branch.protected.unwrap_or(true);

        Ok(can_push && !is_default && !is_protected)
    }

    /// 逐页列出 GitHub 仓库中的全部标签。
    pub(super) async fn github_labels(
        &self,
        project: &str,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestLabel>, HostingError> {
        let path = format!("{}/labels", github_repository_path(project));
        let mut labels = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (items, next) = self
                .send_json::<Vec<GitHubLabel>>("GET", &path, &query, None, cancel.clone())
                .await?;

            labels.extend(items.into_iter().map(GitHubLabel::into_domain));
            page = next;
        }

        Ok(labels)
    }

    /// 在 GitHub 仓库中新建标签（颜色不带 “#”）。
    pub(super) async fn github_create_label(
        &self,
        name: &str,
        color: &str,
        project: &str,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = format!("{}/labels", github_repository_path(project));
        let payload = serialize_json(&GitHubCreateLabelPayload { name, color })?;

        self.perform_no_body("POST", &path, Some(payload), cancel)
            .await
    }

    /// 经同号 Issue 接口给 Pull Request 添加标签。
    pub(super) async fn github_add_label(
        &self,
        name: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = format!(
            "{}/issues/{}/labels",
            github_repository_path(&id.project),
            id.number
        );
        let payload = serialize_json(&GitHubAddLabelsPayload { labels: [name] })?;

        self.perform_no_body("POST", &path, Some(payload), cancel)
            .await
    }

    /// 经同号 Issue 接口从 Pull Request 移除标签。
    pub(super) async fn github_remove_label(
        &self,
        name: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = format!(
            "{}/issues/{}/labels/{}",
            github_repository_path(&id.project),
            id.number,
            encoded_segment(name)
        );

        self.perform_no_body("DELETE", &path, None, cancel).await
    }
}

/// 计算 GitHub Pull Request 当前不能合并的原因。
fn github_block(
    detail: &GitHubPullRequest,
    request: &PullRequest,
    can_push: bool,
) -> Option<PullRequestMergeBlock> {
    if request.state != PullRequestState::Open {
        return Some(PullRequestMergeBlock::NotOpen);
    }

    if !can_push {
        return Some(PullRequestMergeBlock::Permission);
    }

    if detail.draft.unwrap_or(false) {
        return Some(PullRequestMergeBlock::Draft);
    }

    // `mergeable` 为 `null` 时说明 GitHub 仍在后台异步计算合并性。
    let Some(mergeable) = detail.mergeable else {
        return Some(PullRequestMergeBlock::Checking);
    };

    match detail.mergeable_state.as_deref() {
        Some("dirty") => Some(PullRequestMergeBlock::Conflicts),
        Some("draft") => Some(PullRequestMergeBlock::Draft),
        Some("unknown") => Some(PullRequestMergeBlock::Checking),
        Some(state @ ("blocked" | "behind")) => {
            Some(PullRequestMergeBlock::Policy(state.to_owned()))
        }
        other => {
            if mergeable {
                None
            } else {
                Some(PullRequestMergeBlock::Policy(
                    other.unwrap_or_default().to_owned(),
                ))
            }
        }
    }
}
