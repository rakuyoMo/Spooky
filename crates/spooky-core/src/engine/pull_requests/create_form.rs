//! 新建 / 编辑 Pull Request 表单无头状态机：唯一提交预填、本地合并冲突预览与同方向打开中请求查重。

use std::sync::{Arc, Mutex};

use crate::git::GitRunner;
use crate::history::{HistoryQuerySpec, RevisionComparison};
use crate::hosting::{HostingClient, HostingError, PullRequest, preview_merge};
use crate::references::comparison::MergePreview;
use crate::references::snapshot::RepositoryReference;
use crate::runtime::CancelToken;

use super::combine_cancel_tokens;

/// 新建请求时源分支并入目标分支的本地冲突预览状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeConflictPreviewState {
    /// 空闲或条件未满足，尚未触发冲突预览。
    Idle,

    /// 正在计算合并冲突预览。
    Checking,

    /// 可以干净合并，没有代码冲突。
    Clean,

    /// 源分支相对目标分支没有需要合并的新增改动。
    Unchanged,

    /// 检测到代码冲突，附带冲突文件路径列表。
    Conflicts(Vec<String>),

    /// 仓库不可读或检查失败，不阻断创建且不显示噪音错误。
    Unavailable,
}

/// 新建请求时检查 “源 → 目标” 是否已存在打开中请求的查重状态。
#[derive(Debug, Clone, PartialEq)]
pub enum DuplicatePullRequestState {
    /// 空闲或条件未满足，尚未开始查重。
    Idle,

    /// 正在查询托管服务是否存在重复请求。
    Checking,

    /// 已存在匹配当前源分支与目标分支的打开中请求。
    Found(Box<PullRequest>),

    /// 确认不存在重复的打开中请求。
    Absent,

    /// 查重请求失败，不阻断创建，交由服务端在提交时兜底。
    Failed,
}

/// 更新新建 / 编辑请求表单源与目标分支时的输入参数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreatePullRequestBranchInput {
    /// 源远端名。
    pub source_remote: String,

    /// 源分支短名。
    pub source_branch: String,

    /// 源远端对应的托管项目路径。
    pub source_project: String,

    /// 源分支远端跟踪引用对应的提交哈希（不可解析时为空串）。
    pub source_oid: String,

    /// 目标远端名。
    pub target_remote: String,

    /// 目标分支短名。
    pub target_branch: String,

    /// 目标远端对应的托管项目路径。
    pub target_project: String,

    /// 目标分支远端跟踪引用对应的提交哈希（不可解析时为空串）。
    pub target_oid: String,
}

/// 单次提交预填与冲突预览任务的不可变票据。
#[derive(Debug, Clone)]
pub struct CreatePullRequestComparisonTicket {
    /// 比较任务单调代次。
    pub generation: u64,

    /// 触发本次任务时的 `commit_comparison_key`。
    pub comparison_key: String,

    /// 源分支提交对象哈希。
    pub source_oid: String,

    /// 目标分支提交对象哈希。
    pub target_oid: String,

    /// 本次任务专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 单次同方向打开中请求查重任务的不可变票据。
#[derive(Debug, Clone)]
pub struct CreatePullRequestDuplicateTicket {
    /// 查重任务单调代次。
    pub generation: u64,

    /// 触发本次任务时的 `duplicate_check_key`。
    pub duplicate_key: String,

    /// 源项目路径。
    pub source_project: String,

    /// 源分支短名。
    pub source_branch: String,

    /// 目标项目路径。
    pub target_project: String,

    /// 目标分支短名。
    pub target_branch: String,

    /// 本次任务专属取消令牌。
    pub cancel: Arc<CancelToken>,
}

/// 调用 `update_branches` 后返回的异步任务规划结果。
#[derive(Debug, Clone)]
pub struct CreatePullRequestBranchUpdateOutcome {
    /// 若需要发起唯一提交预填与冲突预览，返回本轮票据；否则为 `None`。
    pub comparison_ticket: Option<CreatePullRequestComparisonTicket>,

    /// 若需要发起同方向打开中请求查重，返回本轮票据；否则为 `None`。
    pub duplicate_ticket: Option<CreatePullRequestDuplicateTicket>,
}

/// 新建 / 编辑请求表单的只读快照。
#[derive(Debug, Clone, PartialEq)]
pub struct CreatePullRequestFormSnapshot {
    /// 是否处于编辑既有请求模式。
    pub is_editing: bool,

    /// 源远端名。
    pub source_remote: String,

    /// 源分支短名。
    pub source_branch: String,

    /// 源项目路径。
    pub source_project: String,

    /// 目标远端名。
    pub target_remote: String,

    /// 目标分支短名。
    pub target_branch: String,

    /// 目标项目路径。
    pub target_project: String,

    /// 当前标题。
    pub title: String,

    /// 当前描述。
    pub description: String,

    /// 标题是否由用户手动编辑过。
    pub title_was_edited: bool,

    /// 描述是否由用户手动编辑过。
    pub description_was_edited: bool,

    /// 标题是否来自上一次唯一提交自动预填。
    pub title_was_auto_filled: bool,

    /// 描述是否来自上一次唯一提交自动预填。
    pub description_was_auto_filled: bool,

    /// 合并冲突预览状态。
    pub conflict_preview: MergeConflictPreviewState,

    /// 同方向打开中请求查重状态。
    pub duplicate_state: DuplicatePullRequestState,

    /// 两侧是否为同一分支。
    pub is_identical: bool,

    /// 当前 `commit_comparison_key`。
    pub commit_comparison_key: String,

    /// 当前 `duplicate_check_key`。
    pub duplicate_check_key: String,
}

/// 将仓库层 `MergePreview` 映射为表单冲突预览状态。
pub fn conflict_preview_state_from_merge_preview(
    preview: MergePreview,
) -> MergeConflictPreviewState {
    match preview {
        MergePreview::Clean => MergeConflictPreviewState::Clean,
        MergePreview::Unchanged => MergeConflictPreviewState::Unchanged,
        MergePreview::Conflicts(files) => MergeConflictPreviewState::Conflicts(files),
        MergePreview::Unavailable(_) => MergeConflictPreviewState::Unavailable,
    }
}

/// 按远端名与分支名查找对应远端跟踪引用的提交对象标识。
pub fn remote_object_id_in_references(
    remote: &str,
    branch: &str,
    references: &[RepositoryReference],
) -> Option<String> {
    if remote.is_empty() || branch.is_empty() {
        return None;
    }

    let target_id = format!("refs/remotes/{remote}/{branch}");

    references
        .iter()
        .find(|reference| reference.id == target_id)
        .map(|reference| reference.object_id.clone())
}

/// 判断源与目标是否为同一个分支（严格对齐 `PullRequestFormDialog.isIdentical`）。
pub fn is_identical_branches(
    source_remote: &str,
    source_branch: &str,
    target_remote: &str,
    target_branch: &str,
    editing_request: Option<&PullRequest>,
) -> bool {
    if target_branch.is_empty() {
        return false;
    }

    match editing_request {
        None => source_remote == target_remote && source_branch == target_branch,
        Some(request) => !request.is_from_fork() && target_branch == request.source.branch,
    }
}

/// 判断表单当前是否允许提交（新建模式下 `Checking` / `Found` 拦截，编辑模式豁免）。
pub fn can_submit_form(
    has_branches: bool,
    title: &str,
    is_identical: bool,
    can_write: bool,
    duplicate_state: &DuplicatePullRequestState,
    is_editing: bool,
) -> bool {
    let has_title = !title.trim_matches(|ch: char| ch.is_whitespace()).is_empty();

    if !has_branches || !has_title || is_identical || !can_write {
        return false;
    }

    if is_editing {
        return true;
    }

    !matches!(
        duplicate_state,
        DuplicatePullRequestState::Checking | DuplicatePullRequestState::Found(_)
    )
}

/// `CreatePullRequestFormEngine` 受互斥锁保护的内部状态。
struct CreateFormInner {
    /// 是否处于编辑模式。
    is_editing: bool,

    /// 被编辑的既有请求；新建模式为 `None`。
    editing_request: Option<PullRequest>,

    /// 源远端名。
    source_remote: String,

    /// 源分支短名。
    source_branch: String,

    /// 源项目路径。
    source_project: String,

    /// 源分支最新提交哈希。
    source_oid: String,

    /// 目标远端名。
    target_remote: String,

    /// 目标分支短名。
    target_branch: String,

    /// 目标项目路径。
    target_project: String,

    /// 目标分支最新提交哈希。
    target_oid: String,

    /// 表单标题。
    title: String,

    /// 表单描述。
    description: String,

    /// 标题是否由用户直接编辑过。
    title_was_edited: bool,

    /// 描述是否由用户直接编辑过。
    description_was_edited: bool,

    /// 标题是否来自上一次唯一提交自动预填。
    title_was_auto_filled: bool,

    /// 描述是否来自上一次唯一提交自动预填。
    description_was_auto_filled: bool,

    /// 合并冲突预览状态。
    conflict_preview: MergeConflictPreviewState,

    /// 同方向打开中请求查重状态。
    duplicate_state: DuplicatePullRequestState,

    /// 比较任务指纹键。
    commit_comparison_key: String,

    /// 查重任务指纹键。
    duplicate_check_key: String,

    /// 比较与预填任务代次。
    comparison_generation: u64,

    /// 在途比较与预填任务取消令牌。
    comparison_cancel: Option<Arc<CancelToken>>,

    /// 查重任务代次。
    duplicate_generation: u64,

    /// 在途查重任务取消令牌。
    duplicate_cancel: Option<Arc<CancelToken>>,
}

/// 新建 / 编辑 Pull Request 表单无头状态机。
pub struct CreatePullRequestFormEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<CreateFormInner>,
}

impl CreatePullRequestFormEngine {
    /// 构造新建模式表单状态机（初始标题默认为 `source_branch`，`title_was_edited = false`）。
    pub fn new_create(
        source_remote: String,
        source_branch: String,
        source_project: String,
        target_remote: String,
        target_branch: String,
        target_project: String,
    ) -> Self {
        let initial_title = source_branch.clone();

        Self {
            inner: Mutex::new(CreateFormInner {
                is_editing: false,
                editing_request: None,
                source_remote,
                source_branch,
                source_project,
                source_oid: String::new(),
                target_remote,
                target_branch,
                target_project,
                target_oid: String::new(),
                title: initial_title,
                description: String::new(),
                title_was_edited: false,
                description_was_edited: false,
                title_was_auto_filled: false,
                description_was_auto_filled: false,
                conflict_preview: MergeConflictPreviewState::Idle,
                duplicate_state: DuplicatePullRequestState::Idle,
                commit_comparison_key: String::new(),
                duplicate_check_key: String::new(),
                comparison_generation: 0,
                comparison_cancel: None,
                duplicate_generation: 0,
                duplicate_cancel: None,
            }),
        }
    }

    /// 构造编辑既有请求模式表单状态机。
    pub fn new_edit(request: PullRequest, target_remote: String, target_project: String) -> Self {
        let source_branch = request.source.branch.clone();
        let source_project = request.source.project.clone().unwrap_or_default();
        let target_branch = request.target.branch.clone();
        let title = request.title.clone();
        let description = request.body.clone();

        Self {
            inner: Mutex::new(CreateFormInner {
                is_editing: true,
                editing_request: Some(request),
                source_remote: String::new(),
                source_branch,
                source_project,
                source_oid: String::new(),
                target_remote,
                target_branch,
                target_project,
                target_oid: String::new(),
                title,
                description,
                title_was_edited: false,
                description_was_edited: false,
                title_was_auto_filled: false,
                description_was_auto_filled: false,
                conflict_preview: MergeConflictPreviewState::Idle,
                duplicate_state: DuplicatePullRequestState::Idle,
                commit_comparison_key: String::new(),
                duplicate_check_key: String::new(),
                comparison_generation: 0,
                comparison_cancel: None,
                duplicate_generation: 0,
                duplicate_cancel: None,
            }),
        }
    }

    /// 读取完整表单只读快照。
    pub fn snapshot(&self) -> CreatePullRequestFormSnapshot {
        let guard = self.inner.lock().expect("create form engine lock poisoned");
        let is_identical = is_identical_locked(&guard);

        CreatePullRequestFormSnapshot {
            is_editing: guard.is_editing,
            source_remote: guard.source_remote.clone(),
            source_branch: guard.source_branch.clone(),
            source_project: guard.source_project.clone(),
            target_remote: guard.target_remote.clone(),
            target_branch: guard.target_branch.clone(),
            target_project: guard.target_project.clone(),
            title: guard.title.clone(),
            description: guard.description.clone(),
            title_was_edited: guard.title_was_edited,
            description_was_edited: guard.description_was_edited,
            title_was_auto_filled: guard.title_was_auto_filled,
            description_was_auto_filled: guard.description_was_auto_filled,
            conflict_preview: guard.conflict_preview.clone(),
            duplicate_state: guard.duplicate_state.clone(),
            is_identical,
            commit_comparison_key: guard.commit_comparison_key.clone(),
            duplicate_check_key: guard.duplicate_check_key.clone(),
        }
    }

    /// 用户手动修改标题，并标记 `title_was_edited = true` 防止后续被异步预填覆盖。
    pub fn set_user_title(&self, title: String) {
        let mut guard = self.inner.lock().expect("create form engine lock poisoned");
        guard.title = title;
        guard.title_was_edited = true;
    }

    /// 用户手动修改描述，并标记 `description_was_edited = true` 防止后续被异步预填覆盖。
    pub fn set_user_description(&self, description: String) {
        let mut guard = self.inner.lock().expect("create form engine lock poisoned");
        guard.description = description;
        guard.description_was_edited = true;
    }

    /// 判断当前两侧是否为同一个分支。
    pub fn is_identical(&self) -> bool {
        let guard = self.inner.lock().expect("create form engine lock poisoned");
        is_identical_locked(&guard)
    }

    /// 判断当前表单是否允许提交。
    pub fn can_submit(&self, can_write: bool) -> bool {
        let guard = self.inner.lock().expect("create form engine lock poisoned");
        let has_branches = !guard.target_branch.is_empty()
            && (guard.is_editing || !guard.source_branch.is_empty());

        can_submit_form(
            has_branches,
            &guard.title,
            is_identical_locked(&guard),
            can_write,
            &guard.duplicate_state,
            guard.is_editing,
        )
    }

    /// 更新源 / 目标分支与引用提交，按两个键分别规划唯一提交预填、冲突预览与查重票据。
    pub fn update_branches(
        &self,
        input: CreatePullRequestBranchInput,
    ) -> CreatePullRequestBranchUpdateOutcome {
        let (outcome, old_comparison_cancel, old_duplicate_cancel) = {
            let mut guard = self.inner.lock().expect("create form engine lock poisoned");

            if !guard.is_editing {
                guard.source_remote = input.source_remote;
                guard.source_branch = input.source_branch;
                guard.source_project = input.source_project;
                guard.source_oid = input.source_oid;
            }

            guard.target_remote = input.target_remote;
            guard.target_branch = input.target_branch;
            guard.target_project = input.target_project;
            guard.target_oid = input.target_oid;

            let next_comparison_key = format!(
                "{}\0{}\0{}\0{}\0{}\0{}",
                guard.source_remote,
                guard.source_branch,
                guard.source_oid,
                guard.target_remote,
                guard.target_branch,
                guard.target_oid
            );

            let next_duplicate_key = format!(
                "{}\0{}\0{}\0{}",
                guard.source_project,
                guard.source_branch,
                guard.target_project,
                guard.target_branch
            );

            let has_selected = !guard.source_remote.is_empty()
                && !guard.source_branch.is_empty()
                && !guard.target_remote.is_empty()
                && !guard.target_branch.is_empty();
            let identical = is_identical_locked(&guard);

            let mut old_comparison_cancel = None;
            let mut comparison_ticket = None;

            if next_comparison_key != guard.commit_comparison_key {
                guard.commit_comparison_key = next_comparison_key.clone();
                guard.comparison_generation = guard.comparison_generation.saturating_add(1);
                old_comparison_cancel = guard.comparison_cancel.take();

                // 分支切换时回退未手改的自动预填，保留用户手动编辑过的字段。
                if !guard.is_editing {
                    if guard.title_was_auto_filled && !guard.title_was_edited {
                        guard.title = guard.source_branch.clone();
                        guard.title_was_auto_filled = false;
                    }

                    if guard.description_was_auto_filled && !guard.description_was_edited {
                        guard.description.clear();
                        guard.description_was_auto_filled = false;
                    }
                }

                if !guard.is_editing
                    && has_selected
                    && !identical
                    && !guard.source_oid.is_empty()
                    && !guard.target_oid.is_empty()
                {
                    let cancel = Arc::new(CancelToken::new());
                    guard.comparison_cancel = Some(Arc::clone(&cancel));
                    guard.conflict_preview = MergeConflictPreviewState::Checking;

                    comparison_ticket = Some(CreatePullRequestComparisonTicket {
                        generation: guard.comparison_generation,
                        comparison_key: next_comparison_key,
                        source_oid: guard.source_oid.clone(),
                        target_oid: guard.target_oid.clone(),
                        cancel,
                    });
                } else {
                    guard.conflict_preview = MergeConflictPreviewState::Idle;
                }
            }

            let mut old_duplicate_cancel = None;
            let mut duplicate_ticket = None;

            if next_duplicate_key != guard.duplicate_check_key {
                guard.duplicate_check_key = next_duplicate_key.clone();
                guard.duplicate_generation = guard.duplicate_generation.saturating_add(1);
                old_duplicate_cancel = guard.duplicate_cancel.take();

                if !guard.is_editing
                    && has_selected
                    && !identical
                    && !guard.source_project.is_empty()
                    && !guard.target_project.is_empty()
                {
                    let cancel = Arc::new(CancelToken::new());
                    guard.duplicate_cancel = Some(Arc::clone(&cancel));
                    guard.duplicate_state = DuplicatePullRequestState::Checking;

                    duplicate_ticket = Some(CreatePullRequestDuplicateTicket {
                        generation: guard.duplicate_generation,
                        duplicate_key: next_duplicate_key,
                        source_project: guard.source_project.clone(),
                        source_branch: guard.source_branch.clone(),
                        target_project: guard.target_project.clone(),
                        target_branch: guard.target_branch.clone(),
                        cancel,
                    });
                } else {
                    guard.duplicate_state = DuplicatePullRequestState::Idle;
                }
            }

            (
                CreatePullRequestBranchUpdateOutcome {
                    comparison_ticket,
                    duplicate_ticket,
                },
                old_comparison_cancel,
                old_duplicate_cancel,
            )
        };

        if let Some(cancel) = old_comparison_cancel {
            cancel.cancel();
        }

        if let Some(cancel) = old_duplicate_cancel {
            cancel.cancel();
        }

        outcome
    }

    /// 执行唯一提交差集预填：仅当 `target..source` 恰好存在 1 条提交且票据仍有效时回填未手改字段。
    pub async fn execute_commit_prefill(
        &self,
        ticket: &CreatePullRequestComparisonTicket,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) {
        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &ticket.cancel);

        let result = RevisionComparison::new(
            runner.clone(),
            ticket.target_oid.clone(),
            ticket.source_oid.clone(),
        )
        .commits(0, 2, &HistoryQuerySpec::default(), combined_cancel.clone())
        .await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        let Ok(page) = result else {
            return;
        };

        if combined_cancel.is_cancelled() || page.commits.len() != 1 {
            return;
        }

        let commit = &page.commits[0];
        let mut guard = self.inner.lock().expect("create form engine lock poisoned");

        if guard.is_editing
            || guard.comparison_generation != ticket.generation
            || guard.commit_comparison_key != ticket.comparison_key
        {
            return;
        }

        if !guard.title_was_edited {
            guard.title = commit.subject().to_owned();
            guard.title_was_auto_filled = true;
        }

        if !guard.description_was_edited {
            let body = commit.body().unwrap_or_default();
            guard.description = body.clone();
            guard.description_was_auto_filled = !body.is_empty();
        }
    }

    /// 执行本地合并冲突预览（`git merge-tree`），异常回落 `Unavailable`，过期或取消直接丢弃。
    pub async fn execute_conflict_preview(
        &self,
        ticket: &CreatePullRequestComparisonTicket,
        runner: &GitRunner,
        outer_cancel: &CancelToken,
    ) {
        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &ticket.cancel);

        let result = preview_merge(
            runner,
            &ticket.target_oid,
            &ticket.source_oid,
            combined_cancel.clone(),
        )
        .await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        if combined_cancel.is_cancelled() {
            return;
        }

        let next_state = match result {
            Ok(preview) => conflict_preview_state_from_merge_preview(preview),
            Err(_) => MergeConflictPreviewState::Unavailable,
        };

        let mut guard = self.inner.lock().expect("create form engine lock poisoned");

        if guard.is_editing
            || guard.comparison_generation != ticket.generation
            || guard.commit_comparison_key != ticket.comparison_key
        {
            return;
        }

        guard.conflict_preview = next_state;
    }

    /// 执行同方向打开中请求查重，落入 `Found` / `Absent` / `Failed`；过期或取消直接丢弃。
    pub async fn execute_duplicate_check(
        &self,
        ticket: &CreatePullRequestDuplicateTicket,
        client: &HostingClient,
        outer_cancel: &CancelToken,
    ) {
        let (combined_cancel, bridge_handle) = combine_cancel_tokens(outer_cancel, &ticket.cancel);

        let result = client
            .find_open_pull_request(
                &ticket.source_project,
                &ticket.source_branch,
                &ticket.target_project,
                &ticket.target_branch,
                combined_cancel.clone(),
            )
            .await;

        if let Some(handle) = bridge_handle {
            handle.abort();
        }

        if combined_cancel.is_cancelled() || matches!(result, Err(HostingError::Cancelled)) {
            return;
        }

        let next_state = match result {
            Ok(Some(existing)) => DuplicatePullRequestState::Found(Box::new(existing)),
            Ok(None) => DuplicatePullRequestState::Absent,
            Err(_) => DuplicatePullRequestState::Failed,
        };

        let mut guard = self.inner.lock().expect("create form engine lock poisoned");

        if guard.is_editing
            || guard.duplicate_generation != ticket.generation
            || guard.duplicate_check_key != ticket.duplicate_key
        {
            return;
        }

        guard.duplicate_state = next_state;
    }

    /// 当找不到托管客户端时直接标记查重失败（不阻断提交），仅当票据仍匹配当前代次时写入。
    pub fn mark_duplicate_check_unavailable(&self, ticket: &CreatePullRequestDuplicateTicket) {
        let mut guard = self.inner.lock().expect("create form engine lock poisoned");

        if guard.is_editing
            || guard.duplicate_generation != ticket.generation
            || guard.duplicate_check_key != ticket.duplicate_key
        {
            return;
        }

        guard.duplicate_state = DuplicatePullRequestState::Failed;
    }

    /// 关闭表单并取消所有在途预填、冲突预览与查重任务。
    pub fn close(&self) {
        let (comparison_cancel, duplicate_cancel) = {
            let mut guard = self.inner.lock().expect("create form engine lock poisoned");
            guard.comparison_generation = guard.comparison_generation.saturating_add(1);
            guard.duplicate_generation = guard.duplicate_generation.saturating_add(1);
            (
                guard.comparison_cancel.take(),
                guard.duplicate_cancel.take(),
            )
        };

        if let Some(cancel) = comparison_cancel {
            cancel.cancel();
        }

        if let Some(cancel) = duplicate_cancel {
            cancel.cancel();
        }
    }
}

/// 在持锁状态下判断源与目标是否为同一个分支。
fn is_identical_locked(guard: &CreateFormInner) -> bool {
    is_identical_branches(
        &guard.source_remote,
        &guard.source_branch,
        &guard.target_remote,
        &guard.target_branch,
        guard.editing_request.as_ref(),
    )
}
