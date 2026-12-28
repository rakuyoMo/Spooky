//! GitHub Pull Request、评论、合并选项、标签与分支删除的 REST API 实现。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::runtime::CancelToken;

use super::client::{HostingClient, check_web_url, serialize_json};
use super::encoding::{encoded_segment, github_repository_path};
use super::error::HostingError;
use super::gitlab_diff::trim_diff_hunk;
use super::iso8601::{serde_iso8601, serde_opt_iso8601};
use super::pull_request_types::{
    PullRequest, PullRequestBranch, PullRequestCodeLocation, PullRequestComment,
    PullRequestConflictStatus, PullRequestDiffSide, PullRequestDiscussion, PullRequestDraft,
    PullRequestEvent, PullRequestEventKind, PullRequestId, PullRequestLabel, PullRequestMergeBlock,
    PullRequestMergeMethod, PullRequestMergeOptions, PullRequestMergeResult, PullRequestPage,
    PullRequestReviewState, PullRequestReviewThread, PullRequestState,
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

/// GitHub 回复行内代码评审评论请求体。
#[derive(Serialize)]
struct GitHubCommentBodyPayload<'a> {
    /// 评论 Markdown 正文。
    body: &'a str,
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
    fn into_domain(
        self,
        instance: &HostingInstance,
        project: &str,
        is_detail: bool,
    ) -> PullRequest {
        let state = if self.merged_at.is_some() {
            PullRequestState::Merged
        } else if self.state == "open" {
            PullRequestState::Open
        } else {
            PullRequestState::Closed
        };

        let conflict_status = compute_github_conflict_status(
            state,
            self.mergeable,
            self.mergeable_state.as_deref(),
            is_detail,
        );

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
            web_url: check_web_url(self.html_url.as_deref()),
            merge_base: None,
            conflict_status,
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

/// GitHub 里程碑摘要。
#[derive(Deserialize)]
struct GitHubMilestone {
    /// 里程碑标题。
    title: String,
}

/// GitHub 团队评审人摘要。
#[derive(Deserialize)]
struct GitHubTeam {
    /// 团队名称。
    name: Option<String>,

    /// 团队 slug 标识。
    slug: Option<String>,
}

/// GitHub 标题变更记录。
#[derive(Deserialize)]
struct GitHubRename {
    /// 原标题。
    from: String,

    /// 新标题。
    to: String,
}

/// GitHub Issue / Pull Request 时间线事件响应模型。
#[derive(Deserialize)]
struct GitHubTimelineEvent {
    /// 事件编号（数字或字符串；`committed` 等条目可能缺失）。
    id: Option<serde_json::Value>,

    /// 事件名称。
    event: Option<String>,

    /// 触发事件的用户。
    actor: Option<GitHubUserReference>,

    /// 发生时刻。
    #[serde(default, with = "serde_opt_iso8601")]
    created_at: Option<f64>,

    /// 关联标签（`labeled` / `unlabeled`）。
    label: Option<GitHubLabel>,

    /// 关联里程碑（`milestoned` / `demilestoned`）。
    milestone: Option<GitHubMilestone>,

    /// 指派的用户（`assigned` / `unassigned`）。
    assignee: Option<GitHubUserReference>,

    /// 请求评审的用户（`review_requested` / `review_request_removed`）。
    requested_reviewer: Option<GitHubUserReference>,

    /// 请求评审的团队。
    requested_team: Option<GitHubTeam>,

    /// 标题修改详情（`renamed`）。
    rename: Option<GitHubRename>,

    /// 锁定原因（`locked`）。
    lock_reason: Option<String>,

    /// 目标分支修改前的分支名（部分版本或事件附带）。
    previous_base_ref: Option<String>,

    /// 目标分支修改后的分支名（部分版本或事件附带）。
    current_base_ref: Option<String>,
}

/// GitHub 代码评审（Review）响应模型。
#[derive(Deserialize)]
struct GitHubReview {
    /// 评审编号。
    id: i64,

    /// 提交评审的用户。
    user: Option<GitHubUserReference>,

    /// 评审总结正文。
    body: Option<String>,

    /// 状态：`APPROVED`、`CHANGES_REQUESTED`、`COMMENTED`、`DISMISSED` 或 `PENDING`。
    state: String,

    /// 提交时刻。
    #[serde(default, with = "serde_opt_iso8601")]
    submitted_at: Option<f64>,
}

/// GitHub 行内代码评审评论响应模型。
#[derive(Deserialize)]
struct GitHubReviewComment {
    /// 评论编号。
    id: i64,

    /// 回复的父评论编号。
    in_reply_to_id: Option<i64>,

    /// 作者。
    user: Option<GitHubUserReference>,

    /// 评论 Markdown 正文。
    body: Option<String>,

    /// 发表时刻。
    #[serde(with = "serde_iso8601")]
    created_at: f64,

    /// 更新时刻。
    #[serde(default, with = "serde_opt_iso8601")]
    updated_at: Option<f64>,

    /// 文件路径。
    path: String,

    /// 评论粒度：`file` 或 `line`。
    subject_type: Option<String>,

    /// 目标行侧别：`LEFT` 或 `RIGHT`。
    side: Option<String>,

    /// 多行评论起始行侧别：`LEFT` 或 `RIGHT`。
    start_side: Option<String>,

    /// 当前目标行号；过时评论为 `None`。
    line: Option<i64>,

    /// 当前多行起始行号。
    start_line: Option<i64>,

    /// 原始目标行号。
    original_line: Option<i64>,

    /// 原始多行起始行号。
    original_start_line: Option<i64>,

    /// 统一 Diff 片段上下文。
    diff_hunk: Option<String>,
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
            .map(|item| item.into_domain(&self.instance, project, false))
            .collect();

        Ok(PullRequestPage { items, next_page })
    }

    /// 按源与目标分支查找已存在且处于打开状态的 GitHub Pull Request。
    pub(super) async fn github_find_open_pull_request(
        &self,
        source_project: &str,
        source_branch: &str,
        target_project: &str,
        target_branch: &str,
        cancel: CancelToken,
    ) -> Result<Option<PullRequest>, HostingError> {
        let owner = source_project.split('/').next().unwrap_or("");
        let head = format!("{owner}:{source_branch}");
        let path = format!("{}/pulls", github_repository_path(target_project));
        let query = vec![
            ("state".to_owned(), "open".to_owned()),
            ("head".to_owned(), head),
            ("base".to_owned(), target_branch.to_owned()),
            ("per_page".to_owned(), "10".to_owned()),
        ];

        let (items, _) = self
            .send_json::<Vec<GitHubPullRequest>>("GET", &path, &query, None, cancel)
            .await?;

        let matched = items
            .into_iter()
            .map(|item| item.into_domain(&self.instance, target_project, false))
            .find(|pr| {
                pr.state == PullRequestState::Open
                    && pr.source.branch == source_branch
                    && pr.target.branch == target_branch
                    && pr
                        .source
                        .project
                        .as_deref()
                        .is_none_or(|proj| proj.eq_ignore_ascii_case(source_project))
            });

        Ok(matched)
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

        Ok(detail.into_domain(&self.instance, &id.project, true))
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
                    is_review_comment: false,
                    discussion_id: None,
                });
            }

            page = next;
        }

        Ok(comments)
    }

    /// 并发拉取 GitHub Pull Request 的普通评论、时间线事件、行内代码评审线程与评审记录。
    pub(super) async fn github_discussion(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<PullRequestDiscussion, HostingError> {
        let (comments, timeline_events, review_threads, review_events) = tokio::try_join!(
            self.github_comments(id, cancel.clone()),
            self.github_timeline_events(id, cancel.clone()),
            self.github_review_threads(id, cancel.clone()),
            self.github_review_events(id, cancel),
        )?;

        let mut events = Vec::with_capacity(timeline_events.len() + review_events.len());
        events.extend(timeline_events);
        events.extend(review_events);
        events.sort_by(|left, right| {
            left.created_at_epoch_secs
                .total_cmp(&right.created_at_epoch_secs)
                .then_with(|| left.id.cmp(&right.id))
        });

        Ok(PullRequestDiscussion {
            comments,
            events,
            review_threads,
        })
    }

    /// 修改 GitHub 行内代码评审评论正文。
    pub(super) async fn github_edit_review_comment(
        &self,
        comment_id: i64,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let payload = serialize_json(&GitHubCommentBodyPayload { body })?;
        let path = format!(
            "{}/pulls/comments/{comment_id}",
            github_repository_path(&id.project)
        );

        self.perform_no_body("PATCH", &path, Some(payload), cancel)
            .await
    }

    /// 删除 GitHub 行内代码评审评论。
    pub(super) async fn github_delete_review_comment(
        &self,
        comment_id: i64,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = format!(
            "{}/pulls/comments/{comment_id}",
            github_repository_path(&id.project)
        );

        self.perform_no_body("DELETE", &path, None, cancel).await
    }

    /// 回复 GitHub 行内代码评审评论。
    pub(super) async fn github_reply_to_review_comment(
        &self,
        comment_id: i64,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let payload = serialize_json(&GitHubCommentBodyPayload { body })?;
        let path = format!(
            "{}/pulls/{}/comments/{comment_id}/replies",
            github_repository_path(&id.project),
            id.number
        );

        self.perform_no_body("POST", &path, Some(payload), cancel)
            .await
    }

    /// 逐页拉取 GitHub 时间线事件；遇 404 / 410 时优雅降级为空列表。
    async fn github_timeline_events(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestEvent>, HostingError> {
        let path = format!(
            "{}/issues/{}/timeline",
            github_repository_path(&id.project),
            id.number
        );
        let mut events = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            match self
                .send_json::<Vec<GitHubTimelineEvent>>("GET", &path, &query, None, cancel.clone())
                .await
            {
                Ok((items, next)) => {
                    for item in items {
                        if let Some(mapped) = item.into_domain() {
                            events.push(mapped);
                        }
                    }

                    page = next;
                }

                Err(err) if is_not_found_or_gone(&err) => return Ok(Vec::new()),
                Err(err) => return Err(err),
            }
        }

        Ok(events)
    }

    /// 逐页拉取 GitHub 代码评审记录并转为事件；遇 404 / 410 时优雅降级为空列表。
    async fn github_review_events(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestEvent>, HostingError> {
        let path = format!(
            "{}/pulls/{}/reviews",
            github_repository_path(&id.project),
            id.number
        );
        let mut events = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            match self
                .send_json::<Vec<GitHubReview>>("GET", &path, &query, None, cancel.clone())
                .await
            {
                Ok((items, next)) => {
                    for item in items {
                        if let Some(mapped) = item.into_domain() {
                            events.push(mapped);
                        }
                    }

                    page = next;
                }

                Err(err) if is_not_found_or_gone(&err) => return Ok(Vec::new()),
                Err(err) => return Err(err),
            }
        }

        Ok(events)
    }

    /// 逐页拉取 GitHub 行内代码评审评论并按 `in_reply_to_id` 组装线程；遇 404 / 410 时降级为空列表。
    async fn github_review_threads(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestReviewThread>, HostingError> {
        let path = format!(
            "{}/pulls/{}/comments",
            github_repository_path(&id.project),
            id.number
        );
        let mut raw_comments = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            match self
                .send_json::<Vec<GitHubReviewComment>>("GET", &path, &query, None, cancel.clone())
                .await
            {
                Ok((items, next)) => {
                    raw_comments.extend(items);
                    page = next;
                }

                Err(err) if is_not_found_or_gone(&err) => return Ok(Vec::new()),
                Err(err) => return Err(err),
            }
        }

        Ok(build_github_review_threads(raw_comments))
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

        Ok(created.into_domain(&self.instance, &draft.target_project, true))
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

/// 根据 GitHub PR 状态与合并字段计算代码冲突状态。
fn compute_github_conflict_status(
    state: PullRequestState,
    mergeable: Option<bool>,
    mergeable_state: Option<&str>,
    is_detail: bool,
) -> PullRequestConflictStatus {
    if state != PullRequestState::Open {
        return PullRequestConflictStatus::Unknown;
    }

    if mergeable_state == Some("dirty") {
        return PullRequestConflictStatus::Conflicts;
    }

    if mergeable == Some(true) {
        return PullRequestConflictStatus::Clean;
    }

    if mergeable == Some(false) {
        return match mergeable_state {
            Some("blocked" | "behind" | "unstable" | "has_hooks") => {
                PullRequestConflictStatus::Clean
            }

            _ => PullRequestConflictStatus::Conflicts,
        };
    }

    if mergeable_state == Some("unknown") || (is_detail && mergeable.is_none()) {
        return PullRequestConflictStatus::Checking;
    }

    PullRequestConflictStatus::Unknown
}

/// 判断错误是否属于可选接口的 404 / 410 降级场景。
pub(super) fn is_not_found_or_gone(error: &HostingError) -> bool {
    matches!(
        error,
        HostingError::NotFound(_) | HostingError::Rejected { status: 410, .. }
    )
}

impl GitHubTimelineEvent {
    /// 将 GitHub 时间线事件转为通用 `PullRequestEvent`；需要忽略或字段不完整时返回 `None`。
    fn into_domain(self) -> Option<PullRequestEvent> {
        let created_at = self.created_at?;
        let event_name = self.event?;

        let kind = match event_name.as_str() {
            "commented" | "committed" | "reviewed" => return None,

            "labeled" => PullRequestEventKind::Labeled(self.label?.into_domain()),
            "unlabeled" => PullRequestEventKind::Unlabeled(self.label?.into_domain()),
            "milestoned" => PullRequestEventKind::Milestoned(self.milestone?.title),
            "demilestoned" => PullRequestEventKind::Demilestoned(self.milestone?.title),
            "assigned" => PullRequestEventKind::Assigned(self.assignee?.into_domain()),
            "unassigned" => PullRequestEventKind::Unassigned(self.assignee?.into_domain()),

            "review_requested" => {
                let target = self
                    .requested_reviewer
                    .map(|user| user.login)
                    .or_else(|| self.requested_team.and_then(|team| team.name.or(team.slug)))?;

                PullRequestEventKind::ReviewRequested(target)
            }

            "review_request_removed" => {
                let target = self
                    .requested_reviewer
                    .map(|user| user.login)
                    .or_else(|| self.requested_team.and_then(|team| team.name.or(team.slug)))?;

                PullRequestEventKind::ReviewRequestRemoved(target)
            }

            "renamed" => {
                let rename = self.rename?;
                PullRequestEventKind::Renamed {
                    from: rename.from,
                    to: rename.to,
                }
            }

            "closed" => PullRequestEventKind::Closed,
            "reopened" => PullRequestEventKind::Reopened,
            "merged" => PullRequestEventKind::Merged,
            "convert_to_draft" => PullRequestEventKind::MarkedDraft,
            "ready_for_review" => PullRequestEventKind::MarkedReady,

            "base_ref_changed" => PullRequestEventKind::TargetBranchChanged {
                from: self.previous_base_ref,
                to: self.current_base_ref,
            },

            "head_ref_force_pushed" => PullRequestEventKind::ForcePushed,
            "head_ref_deleted" => PullRequestEventKind::SourceBranchDeleted,
            "head_ref_restored" => PullRequestEventKind::SourceBranchRestored,

            "locked" => PullRequestEventKind::Locked {
                reason: self.lock_reason,
            },

            "unlocked" => PullRequestEventKind::Unlocked,
            _ => return None,
        };

        let id = match self.id {
            Some(serde_json::Value::Number(num)) => format!("timeline-{num}"),
            Some(serde_json::Value::String(text)) => text,
            _ => format!("timeline-{event_name}-{created_at}"),
        };

        Some(PullRequestEvent {
            id,
            actor: self.actor.map(GitHubUserReference::into_domain),
            created_at_epoch_secs: created_at,
            kind,
        })
    }
}

impl GitHubReview {
    /// 将已提交的 GitHub Review 转为通用评审提交事件；无实质内容的单纯评论或草稿返回 `None`。
    fn into_domain(self) -> Option<PullRequestEvent> {
        let created_at = self.submitted_at?;
        let body = self.body.unwrap_or_default();

        let state = match self.state.as_str() {
            "APPROVED" => PullRequestReviewState::Approved,
            "CHANGES_REQUESTED" => PullRequestReviewState::ChangesRequested,
            "DISMISSED" => PullRequestReviewState::Dismissed,
            "COMMENTED" if !body.trim().is_empty() => PullRequestReviewState::Commented,
            _ => return None,
        };

        Some(PullRequestEvent {
            id: format!("review-{}", self.id),
            actor: self.user.map(GitHubUserReference::into_domain),
            created_at_epoch_secs: created_at,
            kind: PullRequestEventKind::ReviewSubmitted { state, body },
        })
    }
}

/// 将 GitHub 行内代码评审评论按 `in_reply_to_id` 归组为线程并裁剪过长的 `diff_hunk`。
fn build_github_review_threads(raw: Vec<GitHubReviewComment>) -> Vec<PullRequestReviewThread> {
    let parent_by_id: HashMap<i64, i64> = raw
        .iter()
        .filter_map(|comment| comment.in_reply_to_id.map(|parent| (comment.id, parent)))
        .collect();

    let mut grouped: HashMap<i64, Vec<GitHubReviewComment>> = HashMap::new();

    for comment in raw {
        let root_id = resolve_thread_root(comment.id, &parent_by_id);
        grouped.entry(root_id).or_default().push(comment);
    }

    let mut threads = Vec::with_capacity(grouped.len());

    for (root_id, mut group) in grouped {
        group.sort_by(|left, right| {
            left.created_at
                .total_cmp(&right.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });

        let Some(root) = group.first() else {
            continue;
        };

        let is_file_level = root.subject_type.as_deref() == Some("file");
        let side = parse_github_diff_side(root.side.as_deref());
        let start_side = root
            .start_side
            .as_deref()
            .map(|value| parse_github_diff_side(Some(value)));

        let (start_line, end_line, is_outdated) = if is_file_level {
            (None, None, false)
        } else if root.line.is_none() && root.original_line.is_some() {
            (root.original_start_line, root.original_line, true)
        } else {
            (root.start_line, root.line, false)
        };

        let diff_hunk = root
            .diff_hunk
            .as_deref()
            .map(|hunk| trim_diff_hunk(hunk, 12))
            .unwrap_or_default();

        let location = PullRequestCodeLocation {
            path: root.path.clone(),
            original_path: None,
            start_line,
            end_line,
            side,
            start_side,
            diff_hunk,
            is_outdated,
            is_file_level,
        };

        let comments = group
            .into_iter()
            .map(|item| PullRequestComment {
                id: item.id,
                author: GitHubUserReference::into_domain_opt(item.user),
                body: item.body.unwrap_or_default(),
                created_at_epoch_secs: item.created_at,
                updated_at_epoch_secs: item.updated_at,
                is_review_comment: true,
                discussion_id: None,
            })
            .collect();

        threads.push(PullRequestReviewThread {
            id: root_id.to_string(),
            location,
            is_resolved: false,
            comments,
        });
    }

    threads.sort_by(|left, right| {
        let left_first = left.comments.first();
        let right_first = right.comments.first();

        match (left_first, right_first) {
            (Some(l), Some(r)) => l
                .created_at_epoch_secs
                .total_cmp(&r.created_at_epoch_secs)
                .then_with(|| l.id.cmp(&r.id)),
            _ => left.id.cmp(&right.id),
        }
    });

    threads
}

/// 沿着 `in_reply_to_id` 向上追溯线程根评论编号，使用有限步数防止环路死循环。
fn resolve_thread_root(comment_id: i64, parent_by_id: &HashMap<i64, i64>) -> i64 {
    let mut current = comment_id;

    for _ in 0..=parent_by_id.len() {
        let Some(&parent) = parent_by_id.get(&current) else {
            break;
        };

        if parent == current {
            break;
        }

        current = parent;
    }

    current
}

/// 解析 GitHub 行内评论的 Diff 侧别字段，缺省视为右侧新文件。
fn parse_github_diff_side(raw: Option<&str>) -> PullRequestDiffSide {
    match raw {
        Some("LEFT") => PullRequestDiffSide::Left,
        _ => PullRequestDiffSide::Right,
    }
}
