//! GitLab Merge Request、评论、讨论回复、标签与分支删除的 REST API 实现。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::runtime::CancelToken;

use super::client::{HostingClient, check_web_url, serialize_json};
use super::encoding::{encoded_segment, gitlab_project_path};
use super::error::HostingError;
use super::github::is_not_found_or_gone;
use super::iso8601::{serde_iso8601, serde_opt_iso8601};
use super::pull_request_types::{
    PullRequest, PullRequestBranch, PullRequestCodeLocation, PullRequestComment,
    PullRequestConflictStatus, PullRequestDiffSide, PullRequestDiscussion, PullRequestDraft,
    PullRequestEvent, PullRequestEventKind, PullRequestId, PullRequestLabel, PullRequestPage,
    PullRequestReviewThread, PullRequestState,
};
use super::types::{HostingInstance, HostingUser};

/// GitLab 回复讨论请求体。
#[derive(Serialize)]
struct GitLabReplyPayload<'a> {
    /// 回复 Markdown 内容。
    body: &'a str,
}

/// GitLab 新建 Merge Request 请求体。
#[derive(Serialize)]
struct GitLabCreateMergeRequestPayload<'a> {
    /// 源分支名。
    source_branch: &'a str,

    /// 目标分支名。
    target_branch: &'a str,

    /// 标题。
    title: &'a str,

    /// 描述。
    description: &'a str,

    /// 来自 Fork 时附加目标项目数字编号。
    #[serde(skip_serializing_if = "Option::is_none")]
    target_project_id: Option<i64>,
}

/// GitLab 新建标签请求体。
#[derive(Serialize)]
struct GitLabCreateLabelPayload<'a> {
    /// 标签名。
    name: &'a str,

    /// 带 `#` 前缀的 6 位十六进制颜色。
    color: &'a str,
}

/// GitLab 给 Merge Request 添加标签请求体。
#[derive(Serialize)]
struct GitLabAddLabelsPayload<'a> {
    /// 标签名。
    add_labels: &'a str,
}

/// GitLab 从 Merge Request 移除标签请求体。
#[derive(Serialize)]
struct GitLabRemoveLabelsPayload<'a> {
    /// 标签名。
    remove_labels: &'a str,
}

/// GitLab Merge Request 响应模型。
#[derive(Deserialize)]
pub(super) struct GitLabMergeRequest {
    /// 项目内编号。
    pub(super) iid: i64,

    /// 标题。
    pub(super) title: String,

    /// 描述。
    pub(super) description: Option<String>,

    /// `opened`、`closed`、`merged`、`locked` 或旧版 `reopened`。
    pub(super) state: String,

    /// 草稿标记（14.0+）。
    pub(super) draft: Option<bool>,

    /// 旧版草稿标记。
    pub(super) work_in_progress: Option<bool>,

    /// 作者。
    pub(super) author: Option<GitLabUserReference>,

    /// 创建时间。
    #[serde(with = "serde_iso8601")]
    pub(super) created_at: f64,

    /// 更新时间。
    #[serde(with = "serde_iso8601")]
    pub(super) updated_at: f64,

    /// 源分支名。
    pub(super) source_branch: String,

    /// 目标分支名。
    pub(super) target_branch: String,

    /// 源项目编号。
    pub(super) source_project_id: i64,

    /// 目标项目编号。
    pub(super) target_project_id: i64,

    /// 源分支提交哈希。
    pub(super) sha: Option<String>,

    /// 网页地址。
    pub(super) web_url: Option<String>,

    /// 指派用户列表（11.11+）。
    pub(super) assignees: Option<Vec<GitLabUserReference>>,

    /// 旧版单指派人字段（11.11 以前）。
    pub(super) assignee: Option<GitLabUserReference>,

    /// 标签列表。
    pub(super) labels: Option<Vec<GitLabLabel>>,

    /// 差异提交引用；列表接口通常省略。
    pub(super) diff_refs: Option<GitLabDiffReferences>,

    /// 新版详细合并状态（15.6+）。
    pub(super) detailed_merge_status: Option<String>,

    /// 当前账号权限（11.9+ 才含 `can_merge`）。
    pub(super) user: Option<GitLabUserPermissions>,

    /// 旧版合并状态。
    pub(super) merge_status: Option<String>,

    /// 是否有冲突（12.5+）。
    pub(super) has_conflicts: Option<bool>,

    /// 阻塞合并的讨论是否已全部解决（12.5+）。
    pub(super) blocking_discussions_resolved: Option<bool>,

    /// 服务端合并失败说明（11.6+）。
    pub(super) merge_error: Option<String>,

    /// 请求上勾选的合并后删除源分支。
    pub(super) force_remove_source_branch: Option<bool>,

    /// 请求上勾选的压缩提交（CE 11.0+）。
    pub(super) squash: Option<bool>,

    /// 合并提交哈希。
    pub(super) merge_commit_sha: Option<String>,

    /// 压缩提交哈希（12.5+）。
    pub(super) squash_commit_sha: Option<String>,
}

impl GitLabMergeRequest {
    /// 转换为通用 `PullRequest`。
    pub(super) fn into_domain(
        self,
        instance: &HostingInstance,
        project: &str,
        source_project: Option<String>,
        override_labels: Option<Vec<GitLabLabel>>,
    ) -> PullRequest {
        let status = match self.state.as_str() {
            "merged" => PullRequestState::Merged,
            "opened" | "reopened" => PullRequestState::Open,
            _ => PullRequestState::Closed,
        };

        let conflict_status = compute_gitlab_conflict_status(
            status,
            self.has_conflicts,
            self.detailed_merge_status.as_deref(),
            self.merge_status.as_deref(),
        );

        let raw_assignees = self
            .assignees
            .or_else(|| self.assignee.map(|single| vec![single]))
            .unwrap_or_default();
        let assignees = raw_assignees
            .into_iter()
            .map(GitLabUserReference::into_domain)
            .collect();

        let raw_labels = override_labels.or(self.labels).unwrap_or_default();
        let labels = raw_labels
            .into_iter()
            .map(GitLabLabel::into_domain)
            .collect();

        let (merge_base, head_sha, start_sha) = match self.diff_refs {
            Some(refs) => (refs.base_sha, refs.head_sha, refs.start_sha),
            None => (None, None, None),
        };

        PullRequest {
            id: PullRequestId {
                instance: instance.clone(),
                project: project.to_owned(),
                number: self.iid,
            },
            title: self.title,
            body: self.description.unwrap_or_default(),
            state: status,
            is_draft: self.draft.or(self.work_in_progress).unwrap_or(false),
            author: GitLabUserReference::into_domain_opt(self.author),
            created_at_epoch_secs: self.created_at,
            updated_at_epoch_secs: self.updated_at,
            source: PullRequestBranch {
                project: source_project,
                branch: self.source_branch,
                sha: head_sha.or(self.sha).unwrap_or_default(),
            },
            target: PullRequestBranch {
                project: Some(project.to_owned()),
                branch: self.target_branch,
                sha: start_sha.unwrap_or_default(),
            },
            assignees,
            labels,
            web_url: check_web_url(self.web_url.as_deref()),
            merge_base,
            conflict_status,
        }
    }
}

/// GitLab `diff_refs` 字段。
#[derive(Deserialize)]
pub(super) struct GitLabDiffReferences {
    /// 合并基准提交。
    pub(super) base_sha: Option<String>,

    /// 源分支提交。
    pub(super) head_sha: Option<String>,

    /// 目标分支提交。
    pub(super) start_sha: Option<String>,
}

/// GitLab 当前账号权限子对象。
#[derive(Deserialize)]
pub(super) struct GitLabUserPermissions {
    /// 是否拥有合并权限。
    pub(super) can_merge: Option<bool>,
}

/// GitLab 标签响应模型：仅名称时为字符串，带 `with_labels_details` 时为对象。
#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum GitLabLabel {
    /// 仅名称字符串（旧版 GitLab 或单个 MR 详情接口）。
    Name(String),

    /// 带颜色与说明的对象。
    Detail {
        /// 标签名。
        name: String,

        /// 颜色（通常带 `#` 前缀）。
        color: Option<String>,

        /// 说明。
        description: Option<String>,
    },
}

impl GitLabLabel {
    /// 转换为通用标签。
    pub(super) fn into_domain(self) -> PullRequestLabel {
        match self {
            Self::Name(name) => PullRequestLabel::new(name, None, ""),

            Self::Detail {
                name,
                color,
                description,
            } => PullRequestLabel::new(name, color.as_deref(), description.unwrap_or_default()),
        }
    }
}

/// GitLab 引用的用户。
#[derive(Deserialize)]
pub(super) struct GitLabUserReference {
    /// 登录用户名。
    username: String,

    /// 显示名。
    name: Option<String>,

    /// 头像地址。
    avatar_url: Option<String>,
}

impl GitLabUserReference {
    /// 转换为通用用户。
    fn into_domain(self) -> HostingUser {
        HostingUser {
            username: self.username,
            name: self.name,
            avatar_url: self.avatar_url,
        }
    }

    /// 转换可选用户；字段缺失或为 `null` 时用户名为空。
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

/// GitLab 评论或系统记录。
#[derive(Deserialize)]
struct GitLabNote {
    /// 评论编号。
    id: i64,

    /// 正文。
    body: String,

    /// 作者。
    author: Option<GitLabUserReference>,

    /// 发表时间。
    #[serde(with = "serde_iso8601")]
    created_at: f64,

    /// 更新时间。
    #[serde(default, with = "serde_opt_iso8601")]
    updated_at: Option<f64>,

    /// 是否为系统自动生成的记录。
    system: Option<bool>,
}

/// GitLab 讨论项。
#[derive(Deserialize)]
struct GitLabDiscussion {
    /// 十六进制讨论编号。
    id: String,

    /// 讨论下的各条评论详情。
    notes: Vec<GitLabDiscussionNote>,
}

/// GitLab 讨论中单条评论的完整模型。
#[derive(Deserialize)]
struct GitLabDiscussionNote {
    /// 评论编号。
    id: i64,

    /// 正文。
    #[serde(default)]
    body: String,

    /// 作者。
    author: Option<GitLabUserReference>,

    /// 发表时间。
    #[serde(default)]
    created_at: Option<String>,

    /// 更新时间。
    #[serde(default, with = "serde_opt_iso8601")]
    updated_at: Option<f64>,

    /// 是否为系统自动生成的记录。
    system: Option<bool>,

    /// 是否支持标记已解决。
    resolvable: Option<bool>,

    /// 是否已解决。
    resolved: Option<bool>,

    /// Diff 位置信息（`DiffNote` 携带）。
    position: Option<GitLabDiffPosition>,
}

/// GitLab `DiffNote` 位置模型。
#[derive(Deserialize)]
struct GitLabDiffPosition {
    /// 变更前文件路径。
    old_path: Option<String>,

    /// 变更后文件路径。
    new_path: Option<String>,

    /// 位置类型：`text`、`image` 或 `file`。
    position_type: Option<String>,

    /// 单行评论在旧文件中的行号。
    old_line: Option<i64>,

    /// 单行评论在新文件中的行号。
    new_line: Option<i64>,

    /// 多行评论范围（12.10+）。
    line_range: Option<GitLabLineRange>,
}

/// GitLab 多行代码评论范围。
#[derive(Deserialize)]
struct GitLabLineRange {
    /// 起始行位置。
    start: Option<GitLabLinePosition>,

    /// 结束行位置。
    end: Option<GitLabLinePosition>,
}

/// GitLab 多行范围单端位置。
#[derive(Deserialize)]
struct GitLabLinePosition {
    /// 行类型：`old`、`new` 或空（上下文行）。
    #[serde(rename = "type")]
    line_type: Option<String>,

    /// 旧文件行号。
    old_line: Option<i64>,

    /// 新文件行号。
    new_line: Option<i64>,
}

/// GitLab 资源标签事件（`resource_label_events`）。
#[derive(Deserialize)]
struct GitLabResourceLabelEvent {
    /// 事件编号。
    id: i64,

    /// 触发用户。
    user: Option<GitLabUserReference>,

    /// 发生时间。
    #[serde(with = "serde_iso8601")]
    created_at: f64,

    /// 操作类型：`add` 或 `remove`。
    action: String,

    /// 关联标签详情；标签已被删除时为 `null`。
    label: Option<GitLabResourceLabel>,
}

/// GitLab 资源标签事件内嵌的标签对象。
#[derive(Deserialize)]
struct GitLabResourceLabel {
    /// 标签名称。
    name: String,

    /// 颜色（带 `#` 前缀）。
    color: Option<String>,

    /// 标签说明。
    description: Option<String>,
}

/// GitLab 资源里程碑事件（`resource_milestone_events`）。
#[derive(Deserialize)]
struct GitLabResourceMilestoneEvent {
    /// 事件编号。
    id: i64,

    /// 触发用户。
    user: Option<GitLabUserReference>,

    /// 发生时间。
    #[serde(with = "serde_iso8601")]
    created_at: f64,

    /// 操作类型：`add` 或 `remove`。
    action: String,

    /// 里程碑对象；里程碑已被删除时为 `null`。
    milestone: Option<GitLabMilestone>,
}

/// GitLab 里程碑摘要。
#[derive(Deserialize)]
struct GitLabMilestone {
    /// 里程碑标题。
    title: String,
}

/// GitLab 资源状态事件（`resource_state_events`）。
#[derive(Deserialize)]
struct GitLabResourceStateEvent {
    /// 事件编号。
    id: i64,

    /// 触发用户。
    user: Option<GitLabUserReference>,

    /// 发生时间。
    #[serde(with = "serde_iso8601")]
    created_at: f64,

    /// 目标状态：`closed`、`reopened`、`merged` 或 `locked`。
    state: String,
}

/// GitLab 项目详情响应模型。
#[derive(Deserialize)]
pub(super) struct GitLabProject {
    /// 项目数字编号。
    pub(super) id: i64,

    /// 含命名空间的完整路径。
    pub(super) path_with_namespace: Option<String>,

    /// 项目合并策略（`merge`、`rebase_merge`、`ff`）。
    pub(super) merge_method: Option<String>,

    /// 项目压缩策略（`never`、`always`、`default_on`、`default_off`）。
    pub(super) squash_option: Option<String>,

    /// 合并后默认删除源分支。
    pub(super) remove_source_branch_after_merge: Option<bool>,

    /// 仅当流水线通过时允许合并。
    pub(super) only_allow_merge_if_pipeline_succeeds: Option<bool>,

    /// 仅当所有讨论均已解决时允许合并。
    pub(super) only_allow_merge_if_all_discussions_are_resolved: Option<bool>,
}

/// GitLab 分支删除检查所需的分支响应模型。
#[derive(Deserialize)]
struct GitLabBranchDeletion {
    /// 分支是否受保护。
    protected: bool,

    /// 是否为项目默认分支。
    #[serde(rename = "default")]
    is_default: bool,

    /// 当前账号是否有推送权限。
    can_push: bool,
}

impl HostingClient {
    /// 拉取一页 GitLab Merge Request；来自 Fork 的源项目路径按出现顺序去重读取一次。
    pub(super) async fn gitlab_merge_requests(
        &self,
        project: &str,
        page: i64,
        state: &str,
        cancel: CancelToken,
    ) -> Result<PullRequestPage, HostingError> {
        let path = format!("{}/merge_requests", gitlab_project_path(project));
        let query = vec![
            ("state".to_owned(), state.to_owned()),
            ("with_labels_details".to_owned(), "true".to_owned()),
            ("per_page".to_owned(), "50".to_owned()),
            ("page".to_owned(), page.to_string()),
        ];

        let (raw_items, next_page) = self
            .send_json::<Vec<GitLabMergeRequest>>("GET", &path, &query, None, cancel.clone())
            .await?;

        let mut paths: HashMap<i64, Option<String>> = HashMap::new();

        for item in &raw_items {
            if item.source_project_id != item.target_project_id
                && !paths.contains_key(&item.source_project_id)
            {
                let resolved = self
                    .gitlab_project_path_by_id(item.source_project_id, cancel.clone())
                    .await?;
                paths.insert(item.source_project_id, resolved);
            }
        }

        let items = raw_items
            .into_iter()
            .map(|item| {
                let source_project = if item.source_project_id == item.target_project_id {
                    Some(project.to_owned())
                } else {
                    paths.get(&item.source_project_id).cloned().flatten()
                };

                item.into_domain(&self.instance, project, source_project, None)
            })
            .collect();

        Ok(PullRequestPage { items, next_page })
    }

    /// 按源与目标分支查找已存在且处于打开状态的 GitLab Merge Request。
    pub(super) async fn gitlab_find_open_pull_request(
        &self,
        source_project: &str,
        source_branch: &str,
        target_project: &str,
        target_branch: &str,
        cancel: CancelToken,
    ) -> Result<Option<PullRequest>, HostingError> {
        let path = format!("{}/merge_requests", gitlab_project_path(target_project));
        let query = vec![
            ("state".to_owned(), "opened".to_owned()),
            ("source_branch".to_owned(), source_branch.to_owned()),
            ("target_branch".to_owned(), target_branch.to_owned()),
            ("per_page".to_owned(), "20".to_owned()),
        ];

        let (raw_items, _) = self
            .send_json::<Vec<GitLabMergeRequest>>("GET", &path, &query, None, cancel.clone())
            .await?;

        let mut paths: HashMap<i64, Option<String>> = HashMap::new();

        for item in &raw_items {
            if item.source_project_id != item.target_project_id
                && !paths.contains_key(&item.source_project_id)
            {
                let resolved = self
                    .gitlab_project_path_by_id(item.source_project_id, cancel.clone())
                    .await?;
                paths.insert(item.source_project_id, resolved);
            }
        }

        let matched = raw_items
            .into_iter()
            .map(|item| {
                let resolved_source = if item.source_project_id == item.target_project_id {
                    Some(target_project.to_owned())
                } else {
                    paths.get(&item.source_project_id).cloned().flatten()
                };

                item.into_domain(&self.instance, target_project, resolved_source, None)
            })
            .find(|mr| {
                mr.state == PullRequestState::Open
                    && mr.source.branch == source_branch
                    && mr.target.branch == target_branch
                    && mr
                        .source
                        .project
                        .as_deref()
                        .is_some_and(|proj| proj.eq_ignore_ascii_case(source_project))
            });

        Ok(matched)
    }

    /// 读取单个 GitLab Merge Request 详情；存在标签时另按编号查询带颜色与说明的标签详情。
    pub(super) async fn gitlab_merge_request(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<PullRequest, HostingError> {
        let path = format!(
            "{}/merge_requests/{}",
            gitlab_project_path(&id.project),
            id.number
        );
        let (payload, _) = self
            .send_json::<GitLabMergeRequest>("GET", &path, &[], None, cancel.clone())
            .await?;

        let source_project = if payload.source_project_id == payload.target_project_id {
            Some(id.project.clone())
        } else {
            self.gitlab_project_path_by_id(payload.source_project_id, cancel.clone())
                .await?
        };

        let labels = self.gitlab_labels_of(&payload, &id.project, cancel).await?;

        Ok(payload.into_domain(&self.instance, &id.project, source_project, Some(labels)))
    }

    /// 逐页读取 GitLab Merge Request 下的全部用户评论，过滤系统记录并按发表时间与编号排序。
    pub(super) async fn gitlab_notes(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestComment>, HostingError> {
        let path = format!(
            "{}/merge_requests/{}/notes",
            gitlab_project_path(&id.project),
            id.number
        );
        let mut notes = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("sort".to_owned(), "asc".to_owned()),
                ("order_by".to_owned(), "created_at".to_owned()),
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (items, next) = self
                .send_json::<Vec<GitLabNote>>("GET", &path, &query, None, cancel.clone())
                .await?;

            for note in items {
                if note.system == Some(true) {
                    continue;
                }

                notes.push(PullRequestComment {
                    id: note.id,
                    author: GitLabUserReference::into_domain_opt(note.author),
                    body: note.body,
                    created_at_epoch_secs: note.created_at,
                    updated_at_epoch_secs: note.updated_at,
                    is_review_comment: false,
                    discussion_id: None,
                });
            }

            page = next;
        }

        // GitLab 10.3 以前不识别 sort 与 order_by 参数，读完所有页后在本机按发表时间及编号排序。
        notes.sort_by(|left, right| {
            left.created_at_epoch_secs
                .total_cmp(&right.created_at_epoch_secs)
                .then_with(|| left.id.cmp(&right.id))
        });

        Ok(notes)
    }

    /// 回复 GitLab 评论：逐页扫描讨论列表找到目标评论所属讨论，再向该讨论追加一条评论。
    pub(super) async fn reply_to_gitlab_note(
        &self,
        note_id: i64,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let request_path = format!(
            "{}/merge_requests/{}",
            gitlab_project_path(&id.project),
            id.number
        );
        let discussions_path = format!("{request_path}/discussions");
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (discussions, next) = self
                .send_json::<Vec<GitLabDiscussion>>(
                    "GET",
                    &discussions_path,
                    &query,
                    None,
                    cancel.clone(),
                )
                .await?;

            if let Some(discussion) = discussions
                .into_iter()
                .find(|item| item.notes.iter().any(|note| note.id == note_id))
            {
                let payload = serialize_json(&GitLabReplyPayload { body })?;
                let reply_path = format!(
                    "{request_path}/discussions/{}/notes",
                    encoded_segment(&discussion.id)
                );

                return self
                    .perform_no_body("POST", &reply_path, Some(payload), cancel)
                    .await;
            }

            page = next;
        }

        Err(HostingError::NotFound(String::new()))
    }

    /// 并发拉取 GitLab Merge Request 的讨论线程、结构化资源事件与按需获取的 Diff 片段。
    pub(super) async fn gitlab_discussion(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<PullRequestDiscussion, HostingError> {
        let (
            (mut comments, system_notes, mut review_threads),
            (label_events, has_label_events),
            (milestone_events, has_milestone_events),
            (state_events, has_state_events),
        ) = tokio::try_join!(
            self.fetch_gitlab_discussions_or_notes(id, cancel.clone()),
            self.gitlab_resource_label_events(id, cancel.clone()),
            self.gitlab_resource_milestone_events(id, cancel.clone()),
            self.gitlab_resource_state_events(id, cancel.clone()),
        )?;

        let mut events = Vec::with_capacity(
            label_events.len() + milestone_events.len() + state_events.len() + system_notes.len(),
        );
        events.extend(label_events);
        events.extend(milestone_events);
        events.extend(state_events);

        for note in system_notes {
            if let Some(event) = parse_gitlab_system_note(
                note,
                has_label_events,
                has_milestone_events,
                has_state_events,
            ) {
                events.push(event);
            }
        }

        if !review_threads.is_empty() {
            self.populate_gitlab_diff_hunks(id, &mut review_threads, cancel)
                .await;
        }

        comments.sort_by(|left, right| {
            left.created_at_epoch_secs
                .total_cmp(&right.created_at_epoch_secs)
                .then_with(|| left.id.cmp(&right.id))
        });

        events.sort_by(|left, right| {
            left.created_at_epoch_secs
                .total_cmp(&right.created_at_epoch_secs)
                .then_with(|| left.id.cmp(&right.id))
        });

        review_threads.sort_by(|left, right| {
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

        Ok(PullRequestDiscussion {
            comments,
            events,
            review_threads,
        })
    }

    /// 回复 GitLab 代码评审评论：提供 `discussion_id` 时直接发往该讨论，否则退回按 `comment_id` 查找讨论。
    pub(super) async fn reply_to_gitlab_review_comment(
        &self,
        comment_id: i64,
        discussion_id: Option<&str>,
        body: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        if let Some(disc_id) = discussion_id {
            let payload = serialize_json(&GitLabReplyPayload { body })?;
            let path = format!(
                "{}/merge_requests/{}/discussions/{}/notes",
                gitlab_project_path(&id.project),
                id.number,
                encoded_segment(disc_id)
            );

            return self
                .perform_no_body("POST", &path, Some(payload), cancel)
                .await;
        }

        self.reply_to_gitlab_note(comment_id, body, id, cancel)
            .await
    }

    /// 读取 GitLab `/discussions` 并拆分为普通评论、系统事件和代码评审线程；404 时降级读取旧版 `/notes`。
    async fn fetch_gitlab_discussions_or_notes(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<
        (
            Vec<PullRequestComment>,
            Vec<GitLabSystemNoteInput>,
            Vec<PullRequestReviewThread>,
        ),
        HostingError,
    > {
        let path = format!(
            "{}/merge_requests/{}/discussions",
            gitlab_project_path(&id.project),
            id.number
        );
        let mut discussions = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            match self
                .send_json::<Vec<GitLabDiscussion>>("GET", &path, &query, None, cancel.clone())
                .await
            {
                Ok((items, next)) => {
                    discussions.extend(items);
                    page = next;
                }

                Err(err) if is_not_found_or_gone(&err) => {
                    return self.fetch_gitlab_notes_fallback(id, cancel).await;
                }

                Err(err) => return Err(err),
            }
        }

        let mut comments = Vec::new();
        let mut system_notes = Vec::new();
        let mut review_threads = Vec::new();

        for discussion in discussions {
            classify_gitlab_discussion(
                discussion,
                &mut comments,
                &mut system_notes,
                &mut review_threads,
            );
        }

        Ok((comments, system_notes, review_threads))
    }

    /// 当 `/discussions` 接口不可用时降级读取 `/notes`，区分普通评论与系统记录。
    async fn fetch_gitlab_notes_fallback(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<
        (
            Vec<PullRequestComment>,
            Vec<GitLabSystemNoteInput>,
            Vec<PullRequestReviewThread>,
        ),
        HostingError,
    > {
        let path = format!(
            "{}/merge_requests/{}/notes",
            gitlab_project_path(&id.project),
            id.number
        );
        let mut comments = Vec::new();
        let mut system_notes = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("sort".to_owned(), "asc".to_owned()),
                ("order_by".to_owned(), "created_at".to_owned()),
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (items, next) = self
                .send_json::<Vec<GitLabNote>>("GET", &path, &query, None, cancel.clone())
                .await?;

            for note in items {
                if note.system == Some(true) {
                    system_notes.push(GitLabSystemNoteInput {
                        id: note.id,
                        actor: note.author.map(GitLabUserReference::into_domain),
                        created_at: note.created_at,
                        body: note.body,
                    });
                } else {
                    comments.push(PullRequestComment {
                        id: note.id,
                        author: GitLabUserReference::into_domain_opt(note.author),
                        body: note.body,
                        created_at_epoch_secs: note.created_at,
                        updated_at_epoch_secs: note.updated_at,
                        is_review_comment: false,
                        discussion_id: None,
                    });
                }
            }

            page = next;
        }

        Ok((comments, system_notes, Vec::new()))
    }

    /// 逐页拉取 GitLab 标签变更结构化事件；404 时返回 `(空, false)` 以便回退解析 system note。
    async fn gitlab_resource_label_events(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(Vec<PullRequestEvent>, bool), HostingError> {
        let path = format!(
            "{}/merge_requests/{}/resource_label_events",
            gitlab_project_path(&id.project),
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
                .send_json::<Vec<GitLabResourceLabelEvent>>(
                    "GET",
                    &path,
                    &query,
                    None,
                    cancel.clone(),
                )
                .await
            {
                Ok((items, next)) => {
                    for item in items {
                        let Some(label) = item.label else {
                            continue;
                        };

                        let domain_label = PullRequestLabel::new(
                            label.name,
                            label.color.as_deref(),
                            label.description.unwrap_or_default(),
                        );

                        let kind = match item.action.as_str() {
                            "add" => PullRequestEventKind::Labeled(domain_label),
                            "remove" => PullRequestEventKind::Unlabeled(domain_label),
                            _ => continue,
                        };

                        events.push(PullRequestEvent {
                            id: format!("label-event-{}", item.id),
                            actor: item.user.map(GitLabUserReference::into_domain),
                            created_at_epoch_secs: item.created_at,
                            kind,
                        });
                    }

                    page = next;
                }

                Err(HostingError::NotFound(_)) => return Ok((Vec::new(), false)),
                Err(err) => return Err(err),
            }
        }

        Ok((events, true))
    }

    /// 逐页拉取 GitLab 里程碑变更结构化事件；404 时返回 `(空, false)`。
    async fn gitlab_resource_milestone_events(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(Vec<PullRequestEvent>, bool), HostingError> {
        let path = format!(
            "{}/merge_requests/{}/resource_milestone_events",
            gitlab_project_path(&id.project),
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
                .send_json::<Vec<GitLabResourceMilestoneEvent>>(
                    "GET",
                    &path,
                    &query,
                    None,
                    cancel.clone(),
                )
                .await
            {
                Ok((items, next)) => {
                    for item in items {
                        let Some(milestone) = item.milestone else {
                            continue;
                        };

                        let kind = match item.action.as_str() {
                            "add" => PullRequestEventKind::Milestoned(milestone.title),
                            "remove" => PullRequestEventKind::Demilestoned(milestone.title),
                            _ => continue,
                        };

                        events.push(PullRequestEvent {
                            id: format!("milestone-event-{}", item.id),
                            actor: item.user.map(GitLabUserReference::into_domain),
                            created_at_epoch_secs: item.created_at,
                            kind,
                        });
                    }

                    page = next;
                }

                Err(HostingError::NotFound(_)) => return Ok((Vec::new(), false)),
                Err(err) => return Err(err),
            }
        }

        Ok((events, true))
    }

    /// 逐页拉取 GitLab 状态变更结构化事件；404 时返回 `(空, false)`。
    async fn gitlab_resource_state_events(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(Vec<PullRequestEvent>, bool), HostingError> {
        let path = format!(
            "{}/merge_requests/{}/resource_state_events",
            gitlab_project_path(&id.project),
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
                .send_json::<Vec<GitLabResourceStateEvent>>(
                    "GET",
                    &path,
                    &query,
                    None,
                    cancel.clone(),
                )
                .await
            {
                Ok((items, next)) => {
                    for item in items {
                        let kind = match item.state.as_str() {
                            "closed" => PullRequestEventKind::Closed,
                            "reopened" => PullRequestEventKind::Reopened,
                            "merged" => PullRequestEventKind::Merged,
                            "locked" => PullRequestEventKind::Locked { reason: None },
                            _ => continue,
                        };

                        events.push(PullRequestEvent {
                            id: format!("state-event-{}", item.id),
                            actor: item.user.map(GitLabUserReference::into_domain),
                            created_at_epoch_secs: item.created_at,
                            kind,
                        });
                    }

                    page = next;
                }

                Err(HostingError::NotFound(_)) => return Ok((Vec::new(), false)),
                Err(err) => return Err(err),
            }
        }

        Ok((events, true))
    }

    /// 新建 GitLab Merge Request：建在源项目下，来自 Fork 时附加目标项目数字编号。
    pub(super) async fn create_gitlab_merge_request(
        &self,
        draft: &PullRequestDraft,
        cancel: CancelToken,
    ) -> Result<PullRequest, HostingError> {
        let target_project_id = if draft.source_project != draft.target_project {
            let target_path = gitlab_project_path(&draft.target_project);
            let (target, _) = self
                .send_json::<GitLabProject>("GET", &target_path, &[], None, cancel.clone())
                .await?;
            Some(target.id)
        } else {
            None
        };

        let payload = serialize_json(&GitLabCreateMergeRequestPayload {
            source_branch: &draft.source_branch,
            target_branch: &draft.target_branch,
            title: &draft.title,
            description: &draft.body,
            target_project_id,
        })?;

        let path = format!(
            "{}/merge_requests",
            gitlab_project_path(&draft.source_project)
        );
        let (created, _) = self
            .send_json::<GitLabMergeRequest>("POST", &path, &[], Some(payload), cancel)
            .await?;

        Ok(created.into_domain(
            &self.instance,
            &draft.target_project,
            Some(draft.source_project.clone()),
            None,
        ))
    }

    /// 查询 GitLab 分支删除权限。
    pub(super) async fn gitlab_can_delete_source_branch(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<bool, HostingError> {
        let project = request
            .source
            .project
            .as_deref()
            .unwrap_or(&request.id.project);
        let path = format!(
            "{}/repository/branches/{}",
            gitlab_project_path(project),
            encoded_segment(&request.source.branch)
        );

        let (branch, _) = self
            .send_json::<GitLabBranchDeletion>("GET", &path, &[], None, cancel)
            .await?;

        Ok(branch.can_push && !branch.is_default && !branch.protected)
    }

    /// 逐页列出 GitLab 项目及上级群组中的全部标签。
    pub(super) async fn gitlab_labels(
        &self,
        project: &str,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestLabel>, HostingError> {
        let path = format!("{}/labels", gitlab_project_path(project));
        let mut labels = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (items, next) = self
                .send_json::<Vec<GitLabLabel>>("GET", &path, &query, None, cancel.clone())
                .await?;

            labels.extend(items.into_iter().map(GitLabLabel::into_domain));
            page = next;
        }

        Ok(labels)
    }

    /// 在 GitLab 项目中新建标签（颜色带 `#` 前缀）。
    pub(super) async fn gitlab_create_label(
        &self,
        name: &str,
        color: &str,
        project: &str,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = format!("{}/labels", gitlab_project_path(project));
        let prefixed = format!("#{color}");
        let payload = serialize_json(&GitLabCreateLabelPayload {
            name,
            color: &prefixed,
        })?;

        self.perform_no_body("POST", &path, Some(payload), cancel)
            .await
    }

    /// 给 GitLab Merge Request 添加标签。
    pub(super) async fn gitlab_add_label(
        &self,
        name: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = format!(
            "{}/merge_requests/{}",
            gitlab_project_path(&id.project),
            id.number
        );
        let payload = serialize_json(&GitLabAddLabelsPayload { add_labels: name })?;

        self.perform_no_body("PUT", &path, Some(payload), cancel)
            .await
    }

    /// 从 GitLab Merge Request 移除标签。
    pub(super) async fn gitlab_remove_label(
        &self,
        name: &str,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<(), HostingError> {
        let path = format!(
            "{}/merge_requests/{}",
            gitlab_project_path(&id.project),
            id.number
        );
        let payload = serialize_json(&GitLabRemoveLabelsPayload {
            remove_labels: name,
        })?;

        self.perform_no_body("PUT", &path, Some(payload), cancel)
            .await
    }

    /// 按数字编号解析项目完整路径；项目已删除或不可见（404）时返回 `None`。
    async fn gitlab_project_path_by_id(
        &self,
        id: i64,
        cancel: CancelToken,
    ) -> Result<Option<String>, HostingError> {
        let path = format!("projects/{id}");

        match self
            .send_json::<GitLabProject>("GET", &path, &[], None, cancel)
            .await
        {
            Ok((project, _)) => Ok(project.path_with_namespace),
            Err(HostingError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 获取 Merge Request 的带颜色与说明的标签列表；未查到时回退使用详情响应里的名称标签。
    async fn gitlab_labels_of(
        &self,
        payload: &GitLabMergeRequest,
        project: &str,
        cancel: CancelToken,
    ) -> Result<Vec<GitLabLabel>, HostingError> {
        let Some(names) = payload.labels.as_ref().filter(|items| !items.is_empty()) else {
            return Ok(Vec::new());
        };

        let path = format!("{}/merge_requests", gitlab_project_path(project));
        let query = vec![
            ("iids[]".to_owned(), payload.iid.to_string()),
            ("with_labels_details".to_owned(), "true".to_owned()),
        ];

        let (listed, _) = self
            .send_json::<Vec<GitLabMergeRequest>>("GET", &path, &query, None, cancel)
            .await?;

        Ok(listed
            .into_iter()
            .find(|item| item.iid == payload.iid)
            .and_then(|item| item.labels)
            .unwrap_or_else(|| names.clone()))
    }
}

/// 待解析的 GitLab 系统自动记录输入。
struct GitLabSystemNoteInput {
    /// 评论编号。
    id: i64,

    /// 触发用户。
    actor: Option<HostingUser>,

    /// 发表时刻的 Unix 纪元秒数。
    created_at: f64,

    /// 原始 Markdown 正文。
    body: String,
}

/// 计算 GitLab Merge Request 与目标分支合并时的代码冲突状态。
fn compute_gitlab_conflict_status(
    state: PullRequestState,
    has_conflicts: Option<bool>,
    detailed_merge_status: Option<&str>,
    merge_status: Option<&str>,
) -> PullRequestConflictStatus {
    if state != PullRequestState::Open {
        return PullRequestConflictStatus::Unknown;
    }

    if has_conflicts == Some(true)
        || matches!(detailed_merge_status, Some("conflict" | "broken_status"))
        || matches!(
            merge_status,
            Some("cannot_be_merged" | "cannot_be_merged_recheck")
        )
    {
        return PullRequestConflictStatus::Conflicts;
    }

    if matches!(
        detailed_merge_status,
        Some("checking" | "unchecked" | "preparing" | "approvals_syncing")
    ) || matches!(merge_status, Some("checking" | "unchecked"))
    {
        return PullRequestConflictStatus::Checking;
    }

    if has_conflicts == Some(false)
        || detailed_merge_status == Some("mergeable")
        || merge_status == Some("can_be_merged")
    {
        return PullRequestConflictStatus::Clean;
    }

    PullRequestConflictStatus::Unknown
}

/// 将单条 GitLab `Discussion` 按是否携带 `position` 及是否为系统记录分流至对应集合。
fn classify_gitlab_discussion(
    discussion: GitLabDiscussion,
    comments: &mut Vec<PullRequestComment>,
    system_notes: &mut Vec<GitLabSystemNoteInput>,
    review_threads: &mut Vec<PullRequestReviewThread>,
) {
    let discussion_id = discussion.id;
    let mut user_notes = Vec::new();

    for note in discussion.notes {
        let created_at = note
            .created_at
            .as_deref()
            .and_then(super::iso8601::parse_iso8601_epoch_secs)
            .unwrap_or(0.0);

        if note.system == Some(true) {
            system_notes.push(GitLabSystemNoteInput {
                id: note.id,
                actor: note.author.map(GitLabUserReference::into_domain),
                created_at,
                body: note.body,
            });
        } else {
            user_notes.push((note, created_at));
        }
    }

    if user_notes.is_empty() {
        return;
    }

    user_notes.sort_by(|left, right| {
        left.1
            .total_cmp(&right.1)
            .then_with(|| left.0.id.cmp(&right.0.id))
    });

    if let Some((first_with_pos, _)) = user_notes.iter().find(|(n, _)| n.position.is_some())
        && let Some(position) = first_with_pos.position.as_ref()
    {
        let location = build_gitlab_code_location(position);
        let resolvable: Vec<_> = user_notes
            .iter()
            .filter(|(n, _)| n.resolvable == Some(true))
            .collect();
        let is_resolved =
            !resolvable.is_empty() && resolvable.iter().all(|(n, _)| n.resolved == Some(true));

        let thread_comments = user_notes
            .into_iter()
            .map(|(note, created_at)| PullRequestComment {
                id: note.id,
                author: GitLabUserReference::into_domain_opt(note.author),
                body: note.body,
                created_at_epoch_secs: created_at,
                updated_at_epoch_secs: note.updated_at,
                is_review_comment: true,
                discussion_id: Some(discussion_id.clone()),
            })
            .collect();

        review_threads.push(PullRequestReviewThread {
            id: discussion_id,
            location,
            is_resolved,
            comments: thread_comments,
        });
    } else {
        for (note, created_at) in user_notes {
            comments.push(PullRequestComment {
                id: note.id,
                author: GitLabUserReference::into_domain_opt(note.author),
                body: note.body,
                created_at_epoch_secs: created_at,
                updated_at_epoch_secs: note.updated_at,
                is_review_comment: false,
                discussion_id: Some(discussion_id.clone()),
            });
        }
    }
}

/// 从 GitLab `DiffPosition` 构造代码位置描述（暂不含 `diff_hunk`，后续按需填充）。
fn build_gitlab_code_location(position: &GitLabDiffPosition) -> PullRequestCodeLocation {
    let path = position
        .new_path
        .clone()
        .or_else(|| position.old_path.clone())
        .unwrap_or_default();

    let original_path = position.old_path.clone().filter(|old| old != &path);

    let is_file_level = position.position_type.as_deref() == Some("file")
        || (position.old_line.is_none()
            && position.new_line.is_none()
            && position.line_range.is_none());

    let (start_line, end_line, side, start_side) = if is_file_level {
        (None, None, PullRequestDiffSide::Right, None)
    } else if let Some(range) = position.line_range.as_ref()
        && let (Some(start_pos), Some(end_pos)) = (range.start.as_ref(), range.end.as_ref())
    {
        let (s_side, s_line) = parse_gitlab_line_position(start_pos);
        let (e_side, e_line) = parse_gitlab_line_position(end_pos);
        (s_line, e_line, e_side, s_line.map(|_| s_side))
    } else if position.new_line.is_some() {
        (None, position.new_line, PullRequestDiffSide::Right, None)
    } else if position.old_line.is_some() {
        (None, position.old_line, PullRequestDiffSide::Left, None)
    } else {
        (None, None, PullRequestDiffSide::Right, None)
    };

    PullRequestCodeLocation {
        path,
        original_path,
        start_line,
        end_line,
        side,
        start_side,
        diff_hunk: String::new(),
        is_outdated: false,
        is_file_level,
    }
}

/// 解析 GitLab `line_range` 单端位置的行号与 Diff 侧别。
fn parse_gitlab_line_position(pos: &GitLabLinePosition) -> (PullRequestDiffSide, Option<i64>) {
    if pos.line_type.as_deref() == Some("old") || (pos.new_line.is_none() && pos.old_line.is_some())
    {
        (PullRequestDiffSide::Left, pos.old_line)
    } else {
        (PullRequestDiffSide::Right, pos.new_line)
    }
}

/// 解析 GitLab `system == true` 的记录：按结构化事件开关去重后，映射常见事件或保留为 `SystemNote`。
fn parse_gitlab_system_note(
    note: GitLabSystemNoteInput,
    has_label_events: bool,
    has_milestone_events: bool,
    has_state_events: bool,
) -> Option<PullRequestEvent> {
    let trimmed = note.body.trim();

    if trimmed.is_empty() || is_gitlab_commit_push_note(trimmed) {
        return None;
    }

    if has_label_events && is_gitlab_label_note(trimmed) {
        return None;
    }

    if has_milestone_events && is_gitlab_milestone_note(trimmed) {
        return None;
    }

    if has_state_events && is_gitlab_state_note(trimmed) {
        return None;
    }

    let kind = if let Some((from, to)) = parse_gitlab_title_change(trimmed) {
        PullRequestEventKind::Renamed { from, to }
    } else if let Some(user) = parse_single_handle_note(trimmed, "assigned to @") {
        PullRequestEventKind::Assigned(HostingUser {
            username: user,
            name: None,
            avatar_url: None,
        })
    } else if let Some(user) = parse_single_handle_note(trimmed, "unassigned @") {
        PullRequestEventKind::Unassigned(HostingUser {
            username: user,
            name: None,
            avatar_url: None,
        })
    } else if let Some(user) = parse_single_handle_note(trimmed, "requested review from @") {
        PullRequestEventKind::ReviewRequested(user)
    } else if let Some(user) = parse_single_handle_note(trimmed, "removed review request for @") {
        PullRequestEventKind::ReviewRequestRemoved(user)
    } else if matches!(
        trimmed,
        "marked this merge request as **draft**"
            | "marked this merge request as draft"
            | "marked as a **Work In Progress**"
    ) {
        PullRequestEventKind::MarkedDraft
    } else if matches!(
        trimmed,
        "marked this merge request as **ready**"
            | "marked this merge request as ready"
            | "unmarked as a **Work In Progress**"
    ) {
        PullRequestEventKind::MarkedReady
    } else if let Some((from, to)) = parse_gitlab_target_branch_change(trimmed) {
        PullRequestEventKind::TargetBranchChanged {
            from: Some(from),
            to: Some(to),
        }
    } else if matches!(
        trimmed,
        "locked" | "locked this merge request" | "locked the discussion in this merge request"
    ) {
        PullRequestEventKind::Locked { reason: None }
    } else if matches!(
        trimmed,
        "unlocked"
            | "unlocked this merge request"
            | "unlocked the discussion in this merge request"
    ) {
        PullRequestEventKind::Unlocked
    } else {
        PullRequestEventKind::SystemNote(note.body)
    };

    Some(PullRequestEvent {
        id: format!("system-note-{}", note.id),
        actor: note.actor,
        created_at_epoch_secs: note.created_at,
        kind,
    })
}

/// 判断是否为 `added <N> commit(s)` 推送记录。
fn is_gitlab_commit_push_note(trimmed: &str) -> bool {
    let first_line = trimmed.lines().next().unwrap_or("");
    let Some(rest) = first_line.strip_prefix("added ") else {
        return false;
    };

    let digits_end = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();

    if digits_end == 0 {
        return false;
    }

    let suffix = &rest[digits_end..];
    suffix == " commit"
        || suffix == " commits"
        || suffix.starts_with(" commit ")
        || suffix.starts_with(" commits ")
}

/// 判断是否为标签变更系统记录。
fn is_gitlab_label_note(trimmed: &str) -> bool {
    let first_line = trimmed.lines().next().unwrap_or("");
    (first_line.starts_with("added ") || first_line.starts_with("removed "))
        && (first_line.ends_with(" label") || first_line.ends_with(" labels"))
}

/// 判断是否为里程碑变更系统记录。
fn is_gitlab_milestone_note(trimmed: &str) -> bool {
    let first_line = trimmed.lines().next().unwrap_or("");
    first_line.starts_with("changed milestone to ") || first_line.starts_with("removed milestone")
}

/// 判断是否为状态变更系统记录。
fn is_gitlab_state_note(trimmed: &str) -> bool {
    let first_line = trimmed.lines().next().unwrap_or("");
    matches!(first_line, "closed" | "reopened" | "merged")
        || first_line.starts_with("closed via ")
        || first_line.starts_with("merged via ")
}

/// 解析 GitLab 标题修改记录，兼容 `**old** to **new**`、`{-old-} to {+new+}` 与行内 diff 标记。
fn parse_gitlab_title_change(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix("changed title from ")?;

    let (raw_from, raw_to) = rest
        .split_once("** to **")
        .map(|(left, right)| (left.trim_start_matches("**"), right.trim_end_matches("**")))
        .or_else(|| {
            rest.split_once("-} to {+").map(|(left, right)| {
                let l = left.strip_prefix("{-").unwrap_or(left);
                let r = right.strip_suffix("+}").unwrap_or(right);
                (l, r)
            })
        })
        .or_else(|| rest.split_once(" to "))?;

    let from = clean_gitlab_title_diff(raw_from, true);
    let to = clean_gitlab_title_diff(raw_to, false);

    Some((from, to))
}

/// 剥离 GitLab 标题变更文本中的外层加粗及 `{-...-}` / `{+...+}` 差异标记。
fn clean_gitlab_title_diff(raw: &str, is_old: bool) -> String {
    let unbolded = raw
        .strip_prefix("**")
        .and_then(|s| s.strip_suffix("**"))
        .unwrap_or(raw);

    if is_old {
        unbolded.replace("{-", "").replace("-}", "")
    } else {
        unbolded.replace("{+", "").replace("+}", "")
    }
}

/// 解析单用户 `@handle` 操作记录（如 `assigned to @alice`）。
fn parse_single_handle_note(trimmed: &str, prefix: &str) -> Option<String> {
    let rest = trimmed.strip_prefix(prefix)?.trim();

    if rest.is_empty() || rest.contains(char::is_whitespace) {
        return None;
    }

    Some(rest.to_owned())
}

/// 解析目标分支变更记录，如 ``changed target branch from `main` to `dev` ``。
fn parse_gitlab_target_branch_change(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix("changed target branch from ")?;

    let (raw_from, raw_to) = rest
        .split_once("` to `")
        .map(|(left, right)| (left.trim_start_matches('`'), right.trim_end_matches('`')))
        .or_else(|| {
            rest.split_once("** to **")
                .map(|(left, right)| (left.trim_start_matches("**"), right.trim_end_matches("**")))
        })
        .or_else(|| rest.split_once(" to "))?;

    let from = raw_from.trim_matches(['`', ' ']).to_owned();
    let to = raw_to.trim_matches(['`', ' ']).to_owned();

    if from.is_empty() || to.is_empty() {
        return None;
    }

    Some((from, to))
}
