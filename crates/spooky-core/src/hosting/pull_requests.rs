//! `HostingClient` 的 Pull Request / Merge Request、评论、合并、标签与源分支删除公开入口。

use serde::Serialize;

use crate::runtime::CancelToken;

use super::client::{HostingClient, serialize_json};
use super::encoding::{github_repository_path, gitlab_project_path};
use super::error::HostingError;
use super::pull_request_types::{
    PullRequest, PullRequestComment, PullRequestDiscussion, PullRequestDraft, PullRequestId,
    PullRequestLabel, PullRequestMergeMethod, PullRequestMergeOptions, PullRequestMergeResult,
    PullRequestPage,
};
use super::types::HostingService;

/// 评论正文请求体。
#[derive(Serialize)]
struct CommentBodyPayload<'a> {
    /// 评论 Markdown 正文。
    body: &'a str,
}

/// GitHub 修改描述请求体。
#[derive(Serialize)]
struct GitHubBodyPayload<'a> {
    /// 新的描述正文。
    body: &'a str,
}

/// GitLab 修改描述请求体。
#[derive(Serialize)]
struct GitLabDescriptionPayload<'a> {
    /// 新的描述正文。
    description: &'a str,
}

/// 修改标题请求体。
#[derive(Serialize)]
struct TitlePayload<'a> {
    /// 新的标题。
    title: &'a str,
}

/// GitHub 整体更新 Pull Request 请求体。
#[derive(Serialize)]
struct GitHubUpdatePayload<'a> {
    /// 标题。
    title: &'a str,

    /// 描述。
    body: &'a str,

    /// 目标分支。
    base: &'a str,
}

/// GitLab 整体更新 Merge Request 请求体。
#[derive(Serialize)]
struct GitLabUpdatePayload<'a> {
    /// 标题。
    title: &'a str,

    /// 描述。
    description: &'a str,

    /// 目标分支。
    target_branch: &'a str,
}

/// GitHub 关闭 Pull Request 请求体。
#[derive(Serialize)]
struct GitHubClosePayload {
    /// 固定为 `"closed"`。
    state: &'static str,
}

/// GitLab 关闭 Merge Request 请求体。
#[derive(Serialize)]
struct GitLabClosePayload {
    /// 固定为 `"close"`。
    state_event: &'static str,
}

impl HostingClient {
    /// 一页请求：GitHub 的 Pull Request 或 GitLab 的 Merge Request，按创建时间从新到旧。
    pub async fn pull_requests(
        &self,
        project: &str,
        page: i64,
        includes_closed: bool,
        cancel: CancelToken,
    ) -> Result<PullRequestPage, HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let state = if includes_closed { "all" } else { "open" };
                self.github_pull_requests(project, page, state, cancel)
                    .await
            }

            HostingService::GitLab => {
                let state = if includes_closed { "all" } else { "opened" };
                self.gitlab_merge_requests(project, page, state, cancel)
                    .await
            }
        }
    }

    /// 读取一个请求的详情。
    pub async fn pull_request(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<PullRequest, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_pull_request(id, cancel).await,
            HostingService::GitLab => self.gitlab_merge_request(id, cancel).await,
        }
    }

    /// 查找同源分支和目标分支下已存在且处于打开状态的 Pull Request / Merge Request。
    pub async fn find_open_pull_request(
        &self,
        source_project: &str,
        source_branch: &str,
        target_project: &str,
        target_branch: &str,
        cancel: CancelToken,
    ) -> Result<Option<PullRequest>, HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                self.github_find_open_pull_request(
                    source_project,
                    source_branch,
                    target_project,
                    target_branch,
                    cancel,
                )
                .await
            }

            HostingService::GitLab => {
                self.gitlab_find_open_pull_request(
                    source_project,
                    source_branch,
                    target_project,
                    target_branch,
                    cancel,
                )
                .await
            }
        }
    }

    /// 请求下的全部评论，按时间从早到晚。
    pub async fn comments(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestComment>, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_comments(id, cancel).await,
            HostingService::GitLab => self.gitlab_notes(id, cancel).await,
        }
    }

    /// 请求下的完整讨论区：普通评论、时间线事件与代码评审线程。
    pub async fn discussion(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<PullRequestDiscussion, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_discussion(id, cancel).await,
            HostingService::GitLab => self.gitlab_discussion(id, cancel).await,
        }
    }

    /// 发表一条评论。
    pub async fn add_comment(
        &self,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let payload = serialize_json(&CommentBodyPayload { body })?;

        let path = match self.instance.service {
            HostingService::GitHub => {
                format!(
                    "{}/issues/{}/comments",
                    github_repository_path(&id.project),
                    id.number
                )
            }

            HostingService::GitLab => {
                format!(
                    "{}/merge_requests/{}/notes",
                    gitlab_project_path(&id.project),
                    id.number
                )
            }
        };

        self.perform_no_body("POST", &path, Some(payload), cancel)
            .await
    }

    /// 修改一条评论的内容。
    pub async fn edit_comment(
        &self,
        comment_id: i64,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let payload = serialize_json(&CommentBodyPayload { body })?;

        match self.instance.service {
            HostingService::GitHub => {
                let path = format!(
                    "{}/issues/comments/{comment_id}",
                    github_repository_path(&id.project)
                );
                self.perform_no_body("PATCH", &path, Some(payload), cancel)
                    .await
            }

            HostingService::GitLab => {
                let path = format!(
                    "{}/merge_requests/{}/notes/{comment_id}",
                    gitlab_project_path(&id.project),
                    id.number
                );
                self.perform_no_body("PUT", &path, Some(payload), cancel)
                    .await
            }
        }
    }

    /// 删除一条评论。
    pub async fn delete_comment(
        &self,
        comment_id: i64,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = match self.instance.service {
            HostingService::GitHub => {
                format!(
                    "{}/issues/comments/{comment_id}",
                    github_repository_path(&id.project)
                )
            }

            HostingService::GitLab => {
                format!(
                    "{}/merge_requests/{}/notes/{comment_id}",
                    gitlab_project_path(&id.project),
                    id.number
                )
            }
        };

        self.perform_no_body("DELETE", &path, None, cancel).await
    }

    /// 回复一条评论；只有 `supports_comment_replies()` 为真的服务可用。
    pub async fn reply_to_comment(
        &self,
        comment_id: i64,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        if !self.instance.service.supports_comment_replies() {
            return Err(HostingError::Incompatible(self.instance.display_name()));
        }

        self.reply_to_gitlab_note(comment_id, body, id, cancel)
            .await
    }

    /// 修改一条代码评审评论的正文。
    pub async fn edit_review_comment(
        &self,
        comment_id: i64,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                self.github_edit_review_comment(comment_id, body, id, cancel)
                    .await
            }

            HostingService::GitLab => {
                let payload = serialize_json(&CommentBodyPayload { body })?;
                let path = format!(
                    "{}/merge_requests/{}/notes/{comment_id}",
                    gitlab_project_path(&id.project),
                    id.number
                );
                self.perform_no_body("PUT", &path, Some(payload), cancel)
                    .await
            }
        }
    }

    /// 删除一条代码评审评论。
    pub async fn delete_review_comment(
        &self,
        comment_id: i64,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                self.github_delete_review_comment(comment_id, id, cancel)
                    .await
            }

            HostingService::GitLab => {
                let path = format!(
                    "{}/merge_requests/{}/notes/{comment_id}",
                    gitlab_project_path(&id.project),
                    id.number
                );
                self.perform_no_body("DELETE", &path, None, cancel).await
            }
        }
    }

    /// 回复一条代码评审评论（或指定讨论线程）；GitLab 优先使用 `discussion_id`，缺失时按 `comment_id` 查找。
    pub async fn reply_to_review_comment(
        &self,
        comment_id: i64,
        discussion_id: Option<&str>,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                self.github_reply_to_review_comment(comment_id, body, id, cancel)
                    .await
            }

            HostingService::GitLab => {
                self.reply_to_gitlab_review_comment(comment_id, discussion_id, body, id, cancel)
                    .await
            }
        }
    }

    /// 只修改描述，标题与目标分支不变。
    pub async fn update_description(
        &self,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let payload = serialize_json(&GitHubBodyPayload { body })?;
                let path = format!(
                    "{}/pulls/{}",
                    github_repository_path(&id.project),
                    id.number
                );
                self.perform_no_body("PATCH", &path, Some(payload), cancel)
                    .await
            }

            HostingService::GitLab => {
                let payload = serialize_json(&GitLabDescriptionPayload { description: body })?;
                let path = format!(
                    "{}/merge_requests/{}",
                    gitlab_project_path(&id.project),
                    id.number
                );
                self.perform_no_body("PUT", &path, Some(payload), cancel)
                    .await
            }
        }
    }

    /// 只修改标题，描述与目标分支不变。
    pub async fn update_title(
        &self,
        title: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let payload = serialize_json(&TitlePayload { title })?;

        match self.instance.service {
            HostingService::GitHub => {
                let path = format!(
                    "{}/pulls/{}",
                    github_repository_path(&id.project),
                    id.number
                );
                self.perform_no_body("PATCH", &path, Some(payload), cancel)
                    .await
            }

            HostingService::GitLab => {
                let path = format!(
                    "{}/merge_requests/{}",
                    gitlab_project_path(&id.project),
                    id.number
                );
                self.perform_no_body("PUT", &path, Some(payload), cancel)
                    .await
            }
        }
    }

    /// 新建请求：GitHub 建在目标仓库里，GitLab 建在源项目里并指向目标项目。
    pub async fn create_pull_request(
        &self,
        draft: &PullRequestDraft,
        cancel: CancelToken,
    ) -> Result<PullRequest, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.create_github_pull_request(draft, cancel).await,
            HostingService::GitLab => self.create_gitlab_merge_request(draft, cancel).await,
        }
    }

    /// 修改标题、描述与目标分支。
    pub async fn update_pull_request(
        &self,
        id: &PullRequestId,
        title: &str,
        body: &str,
        target_branch: &str,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let payload = serialize_json(&GitHubUpdatePayload {
                    title,
                    body,
                    base: target_branch,
                })?;
                let path = format!(
                    "{}/pulls/{}",
                    github_repository_path(&id.project),
                    id.number
                );
                self.perform_no_body("PATCH", &path, Some(payload), cancel)
                    .await
            }

            HostingService::GitLab => {
                let payload = serialize_json(&GitLabUpdatePayload {
                    title,
                    description: body,
                    target_branch,
                })?;
                let path = format!(
                    "{}/merge_requests/{}",
                    gitlab_project_path(&id.project),
                    id.number
                );
                self.perform_no_body("PUT", &path, Some(payload), cancel)
                    .await
            }
        }
    }

    /// 关闭请求，不合并。
    pub async fn close_pull_request(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                let payload = serialize_json(&GitHubClosePayload { state: "closed" })?;
                let path = format!(
                    "{}/pulls/{}",
                    github_repository_path(&id.project),
                    id.number
                );
                self.perform_no_body("PATCH", &path, Some(payload), cancel)
                    .await
            }

            HostingService::GitLab => {
                let payload = serialize_json(&GitLabClosePayload {
                    state_event: "close",
                })?;
                let path = format!(
                    "{}/merge_requests/{}",
                    gitlab_project_path(&id.project),
                    id.number
                );
                self.perform_no_body("PUT", &path, Some(payload), cancel)
                    .await
            }
        }
    }

    /// 合并选项：GitHub 按仓库允许的合并方式与当前账号写权限，GitLab 按项目合并策略、压缩设置与当前账号权限。
    pub async fn merge_options(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<PullRequestMergeOptions, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_merge_options(request, cancel).await,
            HostingService::GitLab => self.gitlab_merge_options(request, cancel).await,
        }
    }

    /// 在托管服务上合并请求；源分支变更时服务端拒绝。
    pub async fn merge(
        &self,
        request: &PullRequest,
        method: PullRequestMergeMethod,
        deletes_source_branch: bool,
        cancel: CancelToken,
    ) -> Result<PullRequestMergeResult, HostingError> {
        match self.instance.service {
            HostingService::GitHub => {
                self.merge_github_pull_request(request, method, deletes_source_branch, cancel)
                    .await
            }

            HostingService::GitLab => {
                self.merge_gitlab_merge_request(
                    request,
                    method == PullRequestMergeMethod::Squash,
                    deletes_source_branch,
                    cancel,
                )
                .await
            }
        }
    }

    /// 项目里能用的全部标签，逐页读完；GitLab 连上级群组的标签一起列出。
    pub async fn labels(
        &self,
        project: &str,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestLabel>, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_labels(project, cancel).await,
            HostingService::GitLab => self.gitlab_labels(project, cancel).await,
        }
    }

    /// 在项目里新建一个标签；`color` 为 6 位十六进制且不带 “#”。
    pub async fn create_label(
        &self,
        name: &str,
        color: &str,
        project: &str,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_create_label(name, color, project, cancel).await,
            HostingService::GitLab => self.gitlab_create_label(name, color, project, cancel).await,
        }
    }

    /// 给请求加上项目里已有的一个标签；GitHub 经同号 Issue 的接口。
    pub async fn add_label(
        &self,
        name: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_add_label(name, id, cancel).await,
            HostingService::GitLab => self.gitlab_add_label(name, id, cancel).await,
        }
    }

    /// 从请求上去掉一个标签；GitHub 经同号 Issue 的接口。
    pub async fn remove_label(
        &self,
        name: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_remove_label(name, id, cancel).await,
            HostingService::GitLab => self.gitlab_remove_label(name, id, cancel).await,
        }
    }

    /// 查询请求源分支是否允许删除。
    pub async fn can_delete_source_branch(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<bool, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_can_delete_source_branch(request, cancel).await,
            HostingService::GitLab => self.gitlab_can_delete_source_branch(request, cancel).await,
        }
    }
}
