//! GitLab Merge Request 的合并选项推导、审批校验与合并执行实现。

use serde::{Deserialize, Deserializer, Serialize};

use crate::runtime::CancelToken;

use super::client::{HostingClient, serialize_json};
use super::encoding::gitlab_project_path;
use super::error::HostingError;
use super::gitlab::{GitLabMergeRequest, GitLabProject};
use super::pull_request_types::{
    PullRequest, PullRequestId, PullRequestMergeBlock, PullRequestMergeMethod,
    PullRequestMergeOptions, PullRequestMergeResult, PullRequestState,
};

/// 取消 Merge Request 压缩开关请求体。
#[derive(Serialize)]
struct ClearSquashPayload {
    /// 固定为 `false`。
    squash: bool,
}

/// GitLab 合并请求体。
#[derive(Serialize)]
struct GitLabMergePayload<'a> {
    /// 合并时是否压缩提交。
    squash: bool,

    /// 合并后是否删除源分支。
    should_remove_source_branch: bool,

    /// 源分支最新提交，存在时附带以防止并发推送覆盖未审阅代码。
    #[serde(skip_serializing_if = "Option::is_none")]
    sha: Option<&'a str>,
}

/// 单个 Merge Request 的详情：请求主体与最新流水线。
///
/// 必须区分响应中缺少流水线键（旧版 GitLab，无法判断）与键存在但值为 `null`（当前无流水线）。
#[derive(Deserialize)]
pub(super) struct GitLabMergeDetail {
    /// 请求主体字段。
    #[serde(flatten)]
    pub(super) request: GitLabMergeRequest,

    /// `head_pipeline` 字段：缺省为 `None`，`null` 为 `Some(None)`，对象为 `Some(Some(_))`。
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(super) head_pipeline: Option<Option<GitLabPipeline>>,

    /// 10.6 起单个请求上的 `pipeline` 字段。
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(super) pipeline: Option<Option<GitLabPipeline>>,
}

impl GitLabMergeDetail {
    /// 响应中是否至少包含 `head_pipeline` 或 `pipeline` 键之一。
    pub(super) fn reports_pipeline(&self) -> bool {
        self.head_pipeline.is_some() || self.pipeline.is_some()
    }

    /// 按 `head_pipeline` 键优先于 `pipeline` 键的原则返回最新流水线。
    pub(super) fn resolved_pipeline(&self) -> Option<&GitLabPipeline> {
        if let Some(slot) = &self.head_pipeline {
            slot.as_ref()
        } else if let Some(slot) = &self.pipeline {
            slot.as_ref()
        } else {
            None
        }
    }
}

/// GitLab 流水线摘要模型。
#[derive(Deserialize)]
pub(super) struct GitLabPipeline {
    /// 流水线编号。
    pub(super) id: Option<i64>,

    /// 流水线所在项目编号；来自 Fork 的请求可能位于源项目。
    pub(super) project_id: Option<i64>,

    /// 状态，如 `success`、`failed`、`running`。
    pub(super) status: Option<String>,
}

/// GitLab EE 审批响应模型。
#[derive(Deserialize)]
struct GitLabApprovals {
    /// 还差的审批数；仅 EE 返回。
    approvals_left: Option<i64>,
}

/// 反序列化区分“键缺失”与“键为 `null`”的双层 `Option`。
fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

impl HostingClient {
    /// 并发读取 GitLab 项目配置与 Merge Request 详情，得出合并选项与阻塞原因。
    pub(super) async fn gitlab_merge_options(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<PullRequestMergeOptions, HostingError> {
        let project_path = gitlab_project_path(&request.id.project);
        let detail_path = format!("{project_path}/merge_requests/{}", request.id.number);

        let ((project, _), (detail, _)) = tokio::try_join!(
            self.send_json::<GitLabProject>("GET", &project_path, &[], None, cancel.clone()),
            self.send_json::<GitLabMergeDetail>("GET", &detail_path, &[], None, cancel.clone())
        )?;

        let block = self
            .gitlab_block(&detail, &project, request, cancel)
            .await?;

        let payload = &detail.request;

        // 请求缺少 `squash` 字段（CE 11.0 以前）时视为不支持压缩。
        let squash = if payload.squash.is_none() {
            "never"
        } else {
            project.squash_option.as_deref().unwrap_or("default_off")
        };

        let methods = vec![if squash == "always" {
            PullRequestMergeMethod::Squash
        } else {
            PullRequestMergeMethod::Merge
        }];

        Ok(PullRequestMergeOptions {
            methods,
            allows_squash_option: squash != "never",
            squashes_by_default: squash == "always"
                || squash == "default_on"
                || payload.squash.unwrap_or(false),
            requires_squash: squash == "always",
            deletes_source_branch_by_default: payload
                .force_remove_source_branch
                .or(project.remove_source_branch_after_merge)
                .unwrap_or(false),
            can_delete_source_branch: !request.is_from_fork(),
            project_merge_method: Some(project.merge_method.unwrap_or_else(|| "merge".to_owned())),
            block,
        })
    }

    /// 合并 GitLab Merge Request；未勾选压缩时先按需取消请求上的压缩设置，再执行合并并分类失败。
    pub(super) async fn merge_gitlab_merge_request(
        &self,
        request: &PullRequest,
        squash: bool,
        deletes_source_branch: bool,
        cancel: CancelToken,
    ) -> Result<PullRequestMergeResult, HostingError> {
        let path = format!(
            "{}/merge_requests/{}",
            gitlab_project_path(&request.id.project),
            request.id.number
        );

        if !squash {
            self.clear_gitlab_squash(&path, cancel.clone()).await?;
        }

        let payload = serialize_json(&GitLabMergePayload {
            squash,
            should_remove_source_branch: deletes_source_branch,
            sha: (!request.source.sha.is_empty()).then_some(request.source.sha.as_str()),
        })?;

        let merge_path = format!("{path}/merge");
        let merged = match self
            .send_json::<GitLabMergeRequest>("PUT", &merge_path, &[], Some(payload), cancel.clone())
            .await
        {
            Ok((mr, _)) => mr,
            Err(err) => return Err(self.gitlab_merge_failure(err, cancel).await),
        };

        // 服务端合并失败时仍可能返回 200，请求保持打开状态，具体原因在 `merge_error` 中。
        if merged.state != "merged" {
            return Err(HostingError::MergeFailed(
                merged.merge_error.unwrap_or_default(),
            ));
        }

        Ok(PullRequestMergeResult {
            sha: merged
                .merge_commit_sha
                .or(merged.squash_commit_sha)
                .or(merged.sha),
            message: merged.state,
        })
    }

    /// 计算 GitLab 不能合并的原因；无 `detailed_merge_status` 时退回旧字段并追加 EE 审批检查。
    async fn gitlab_block(
        &self,
        detail: &GitLabMergeDetail,
        project: &GitLabProject,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<Option<PullRequestMergeBlock>, HostingError> {
        if request.state != PullRequestState::Open {
            return Ok(Some(PullRequestMergeBlock::NotOpen));
        }

        // 11.9 以前没有 `can_merge`，不预先拦截，交给合并接口裁决。
        if !detail
            .request
            .user
            .as_ref()
            .and_then(|perm| perm.can_merge)
            .unwrap_or(true)
        {
            return Ok(Some(PullRequestMergeBlock::Permission));
        }

        if let Some(status) = detail.request.detailed_merge_status.as_deref() {
            return Ok(gitlab_detailed_block(status));
        }

        if let Some(block) = legacy_gitlab_block(detail, project) {
            return Ok(Some(block));
        }

        let approvals_left = self.gitlab_approvals_left(&request.id, cancel).await?;

        Ok((approvals_left > 0).then(|| PullRequestMergeBlock::Policy("not_approved".to_owned())))
    }

    /// 读取 EE 审批接口剩余审批数；CE 返回 404 或缺失 `approvals_left` 时按无审批限制处理。
    async fn gitlab_approvals_left(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<i64, HostingError> {
        let path = format!(
            "{}/merge_requests/{}/approvals",
            gitlab_project_path(&id.project),
            id.number
        );

        match self
            .send_json::<GitLabApprovals>("GET", &path, &[], None, cancel)
            .await
        {
            Ok((approvals, _)) => Ok(approvals.approvals_left.unwrap_or(0)),
            Err(HostingError::NotFound(_)) => Ok(0),
            Err(err) => Err(err),
        }
    }

    /// 请求上已勾选压缩而本次不压缩时先发送 `PUT {"squash": false}` 清除请求设置。
    async fn clear_gitlab_squash(
        &self,
        path: &str,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let (current, _) = self
            .send_json::<GitLabMergeRequest>("GET", path, &[], None, cancel.clone())
            .await?;

        if !current.squash.unwrap_or(false) {
            return Ok(());
        }

        let payload = serialize_json(&ClearSquashPayload { squash: false })?;
        self.perform_no_body("PUT", path, Some(payload), cancel)
            .await
    }

    /// 将 GitLab 合并接口的 HTTP 失败按协议语义重分类：401 探测当前用户区分无权限与令牌失效，405/406/422 归为合并冲突。
    async fn gitlab_merge_failure(&self, error: HostingError, cancel: CancelToken) -> HostingError {
        match error {
            HostingError::Unauthorized(ref message) => {
                if self.current_user(cancel).await.is_ok() {
                    HostingError::Forbidden(message.clone())
                } else {
                    error
                }
            }

            HostingError::Rejected {
                status: 405 | 406 | 422,
                message,
            } => HostingError::MergeConflict(message),

            other => other,
        }
    }
}

/// 将 GitLab 15.6+ 的 `detailed_merge_status` 映射为阻塞原因。
fn gitlab_detailed_block(status: &str) -> Option<PullRequestMergeBlock> {
    match status {
        "mergeable" => None,
        "conflict" | "broken_status" => Some(PullRequestMergeBlock::Conflicts),
        "draft_status" => Some(PullRequestMergeBlock::Draft),
        "not_open" => Some(PullRequestMergeBlock::NotOpen),
        "checking" | "unchecked" | "preparing" | "approvals_syncing" => {
            Some(PullRequestMergeBlock::Checking)
        }
        other => Some(PullRequestMergeBlock::Policy(other.to_owned())),
    }
}

/// 使用旧版 GitLab 字段推导合并阻塞原因，缺省的旧字段对应条件不作拦截。
fn legacy_gitlab_block(
    detail: &GitLabMergeDetail,
    project: &GitLabProject,
) -> Option<PullRequestMergeBlock> {
    let payload = &detail.request;

    if payload.draft.or(payload.work_in_progress).unwrap_or(false) {
        return Some(PullRequestMergeBlock::Draft);
    }

    if matches!(
        payload.merge_status.as_deref(),
        Some("unchecked" | "checking" | "cannot_be_merged_recheck")
    ) {
        return Some(PullRequestMergeBlock::Checking);
    }

    if payload.has_conflicts.unwrap_or(false)
        || payload.merge_status.as_deref() == Some("cannot_be_merged")
    {
        return Some(PullRequestMergeBlock::Conflicts);
    }

    if project
        .only_allow_merge_if_all_discussions_are_resolved
        .unwrap_or(false)
        && !payload.blocking_discussions_resolved.unwrap_or(true)
    {
        return Some(PullRequestMergeBlock::Policy(
            "discussions_not_resolved".to_owned(),
        ));
    }

    if project
        .only_allow_merge_if_pipeline_succeeds
        .unwrap_or(false)
        && detail.reports_pipeline()
        && detail
            .resolved_pipeline()
            .and_then(|pipeline| pipeline.status.as_deref())
            != Some("success")
    {
        return Some(PullRequestMergeBlock::Policy("ci_must_pass".to_owned()));
    }

    None
}
