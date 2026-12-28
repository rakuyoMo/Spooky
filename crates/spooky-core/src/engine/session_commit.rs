//! 进行中操作上下文、冲突过渡、三模式提交草稿、提交配置与本机 `git-svn` 远端状态机。

use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;

use crate::git::GitRunner;
use crate::references::snapshot::RepositoryReference;
use crate::runtime::CancelToken;
use crate::svn::{self, SvnRemote};
use crate::working_copy::{
    BranchStatus, CommitConfiguration, OperationProgress, RepositoryOperationState,
    WorkingCopyContext, commit_configuration as load_git_commit_configuration,
};

use super::operation::ConflictSideLabel;
use super::repository_handle::RepositoryEngineHandle;
use super::session_refresh::WorkingCopySummary;

/// 判定单个 Unicode 标量是否为 Git 提交正文首尾裁剪时允许剥离的换行符。
pub fn is_commit_newline(scalar: char) -> bool {
    matches!(
        scalar,
        '\n' | '\r' | '\u{000b}' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

/// 将完整提交信息按首个 `'\n'` 拆分为 `(subject, body)`。
///
/// 正文仅剥离首尾换行符，保留首行缩进空格与 Tab。
pub fn split_commit_message(message: &str) -> (String, String) {
    let Some((subject, rest)) = message.split_once('\n') else {
        return (message.to_owned(), String::new());
    };

    let body = rest.trim_matches(is_commit_newline).to_owned();
    (subject.to_owned(), body)
}

/// 将标题与正文拼接为 Git 接受的 NFC 规范化提交信息。
pub fn format_commit_message(subject: &str, body: &str) -> String {
    let raw = if body.is_empty() {
        format!("{subject}\n")
    } else {
        format!("{subject}\n\n{body}\n")
    };

    raw.nfc().collect()
}

/// 判断提交信息中是否存在以 `prefix` 开头的注释行；`prefix` 为 `None` 时无注释行。
pub fn has_commit_comments(message: &str, prefix: Option<&str>) -> bool {
    let Some(prefix) = prefix else {
        return false;
    };

    message.split('\n').any(|line| line.starts_with(prefix))
}

/// 移除所有以 `prefix` 开头的注释行；`prefix` 为 `None` 时原样返回。
pub fn removing_commit_comments(message: &str, prefix: Option<&str>) -> String {
    let Some(prefix) = prefix else {
        return message.to_owned();
    };

    message
        .split('\n')
        .filter(|line| !line.starts_with(prefix))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 按注释配置整理提交信息后的处理计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitMessagePlan {
    /// 无需询问，直接采用该最终提交文本。
    Ready(String),

    /// 存在注释行且需要用户选择保留或删除。
    NeedsPrompt {
        /// 剥离注释行后的正文文本。
        stripped: String,

        /// 原始带注释提交文本。
        original: String,

        /// 剥离注释并去除空白后是否为空（为空时即使关闭警告也必须提示）。
        stripped_is_empty: bool,
    },
}

/// 按给定提交配置与注释偏好生成提交信息处理计划。
///
/// 未读到 `commit_configuration` 时默认前缀为 `"#"`；读到 `comment_prefix == None`（`auto`）时视为无注释行。
pub fn prepare_commit_message_plan_with_config(
    message: &str,
    commit_configuration: Option<&CommitConfiguration>,
    warns_comments: bool,
    strips_comments: bool,
) -> CommitMessagePlan {
    let prefix = match commit_configuration {
        Some(config) => config.comment_prefix.as_deref(),
        None => Some("#"),
    };

    if !has_commit_comments(message, prefix) {
        return CommitMessagePlan::Ready(message.to_owned());
    }

    let stripped = removing_commit_comments(message, prefix);
    let stripped_is_empty = stripped.trim().is_empty();

    if !warns_comments && !(strips_comments && stripped_is_empty) {
        let final_text = if strips_comments {
            stripped
        } else {
            message.to_owned()
        };

        return CommitMessagePlan::Ready(final_text);
    }

    CommitMessagePlan::NeedsPrompt {
        stripped,
        original: message.to_owned(),
        stripped_is_empty,
    }
}

/// 提交草稿与提交锁定标量的轻量只读快照，避免草稿同步时拷贝上下文、SVN 远端与提交配置。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommitDraftSnapshot {
    /// 当前标题草稿。
    pub commit_subject: String,

    /// 当前正文草稿。
    pub commit_body: String,

    /// 是否处于修补（Amend）模式。
    pub amend: bool,

    /// 进入修补前暂存的普通草稿，退出或修补成功后恢复。
    pub original_draft: Option<(String, String)>,

    /// 本次提交是否跳过 `pre-commit` 与 `commit-msg` 钩子。
    pub skip_hooks: bool,

    /// 是否正在提交排队或执行中。
    pub is_committing: bool,

    /// 是否显示提交转圈进度。
    pub shows_commit_progress: bool,
}

/// 提交区与进行中操作状态的只读快照。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionCommitSnapshot {
    /// 当前标题草稿。
    pub commit_subject: String,

    /// 当前正文草稿。
    pub commit_body: String,

    /// 是否处于修补（Amend）模式。
    pub amend: bool,

    /// 进入修补前暂存的普通草稿，退出或修补成功后恢复。
    pub original_draft: Option<(String, String)>,

    /// 本次提交是否跳过 `pre-commit` 与 `commit-msg` 钩子。
    pub skip_hooks: bool,

    /// 是否正在提交排队或执行中。
    pub is_committing: bool,

    /// 是否显示提交转圈进度。
    pub shows_commit_progress: bool,

    /// 当前提交尝试的自增标识。
    pub commit_attempt_id: u64,

    /// 是否处于提交成功后的等待重置窗口。
    pub is_awaiting_commit_reset: bool,

    /// 当前工作区进行中操作与最近提交上下文。
    pub context: Option<WorkingCopyContext>,

    /// 状态快照已消除冲突、但尚未被上下文读取消解的冲突路径集合。
    pub pending_resolved_paths: HashSet<String>,

    /// 仓库生效的提交配置。
    pub commit_configuration: Option<CommitConfiguration>,

    /// 本机 `git-svn` 远端列表。
    pub svn_remotes: Vec<SvnRemote>,

    /// 待核对的 `git-svn` 发布远端名。
    pub pending_svn_remote: Option<String>,
}

/// 进行中操作、三模式提交草稿、提交配置与本机 SVN 远端内部状态。
#[derive(Default)]
pub(crate) struct SessionCommitState {
    /// 当前标题草稿。
    pub commit_subject: String,

    /// 当前正文草稿。
    pub commit_body: String,

    /// 是否处于修补（Amend）模式。
    pub amend: bool,

    /// 进入修补前保存的普通提交草稿，退出修补或修补成功后恢复；进入合并时丢弃。
    pub original_draft: Option<(String, String)>,

    /// 本次提交是否跳过 `pre-commit` 与 `commit-msg` 钩子。
    pub skip_hooks: bool,

    /// 提交被接受直到结束或取消之间为真。
    pub is_committing: bool,

    /// 提交延迟提示到达后显示转圈。
    pub shows_commit_progress: bool,

    /// 当前提交尝试的递增标识。
    pub commit_attempt_id: u64,

    /// 提交成功后等待定时重置提交信息期间为真。
    pub is_awaiting_commit_reset: bool,

    /// Git 返回的最近提交与进行中操作上下文。
    pub context: Option<WorkingCopyContext>,

    /// 刚解决但尚未在上下文 `resolve-undo` 中读出的冲突路径。
    pub pending_resolved_paths: HashSet<String>,

    /// 仓库生效的提交配置。
    pub commit_configuration: Option<CommitConfiguration>,

    /// 本机 `git-svn` 远端配置清单。
    pub svn_remotes: Vec<SvnRemote>,

    /// 有待核对发布记录时对应的 SVN 远端名称。
    pub pending_svn_remote: Option<String>,
}

impl SessionCommitState {
    /// 重置全部提交草稿、进行中上下文、配置与 SVN 远端状态。
    pub fn reset(&mut self) {
        if self.is_awaiting_commit_reset {
            self.reset_committed_message();
        }

        self.commit_subject.clear();
        self.commit_body.clear();
        self.amend = false;
        self.original_draft = None;
        self.skip_hooks = false;
        self.is_committing = false;
        self.shows_commit_progress = false;
        self.is_awaiting_commit_reset = false;
        self.context = None;
        self.pending_resolved_paths.clear();
        self.commit_configuration = None;
        self.svn_remotes.clear();
        self.pending_svn_remote = None;
    }

    /// 导出当前提交状态的只读快照。
    pub fn snapshot(&self) -> SessionCommitSnapshot {
        SessionCommitSnapshot {
            commit_subject: self.commit_subject.clone(),
            commit_body: self.commit_body.clone(),
            amend: self.amend,
            original_draft: self.original_draft.clone(),
            skip_hooks: self.skip_hooks,
            is_committing: self.is_committing,
            shows_commit_progress: self.shows_commit_progress,
            commit_attempt_id: self.commit_attempt_id,
            is_awaiting_commit_reset: self.is_awaiting_commit_reset,
            context: self.context.clone(),
            pending_resolved_paths: self.pending_resolved_paths.clone(),
            commit_configuration: self.commit_configuration.clone(),
            svn_remotes: self.svn_remotes.clone(),
            pending_svn_remote: self.pending_svn_remote.clone(),
        }
    }

    /// 导出仅含草稿与提交锁定标量的轻量只读快照。
    pub fn draft_snapshot(&self) -> CommitDraftSnapshot {
        CommitDraftSnapshot {
            commit_subject: self.commit_subject.clone(),
            commit_body: self.commit_body.clone(),
            amend: self.amend,
            original_draft: self.original_draft.clone(),
            skip_hooks: self.skip_hooks,
            is_committing: self.is_committing,
            shows_commit_progress: self.shows_commit_progress,
        }
    }

    /// 写入开始前使在途读取逻辑可忽略（具体代次由句柄控制）。
    pub fn suspend_reads_for_writing(&mut self) {}

    /// 判定当前 HEAD 是否允许修补：需存在 HEAD，且若有进行中操作则仅在 `edit` 停顿且 HEAD 非 `edited_parent` 时可修补。
    pub fn is_head_amendable(&self, head_oid: Option<&str>) -> bool {
        let Some(head) = head_oid else {
            return false;
        };

        let Some(progress) = self.context.as_ref().and_then(|ctx| ctx.progress.as_ref()) else {
            return true;
        };

        progress.stops_for_edit() && progress.edited_parent.as_deref() != Some(head)
    }

    /// 切换修补模式：开启时保存当前普通草稿并载入 `last_message`，关闭时恢复 `original_draft`。
    pub fn set_amend(&mut self, enabled: bool, can_write: bool, head_oid: Option<&str>) -> bool {
        if enabled == self.amend || self.is_awaiting_commit_reset {
            return false;
        }

        if enabled {
            let Some(context) = &self.context else {
                return false;
            };

            if self.is_committing || !can_write || !self.is_head_amendable(head_oid) {
                return false;
            }

            self.original_draft = Some((self.commit_subject.clone(), self.commit_body.clone()));
            let (subject, body) = split_commit_message(&context.last_message);
            self.commit_subject = subject;
            self.commit_body = body;
        } else if let Some((subject, body)) = self.original_draft.take() {
            self.commit_subject = subject;
            self.commit_body = body;
        }

        self.amend = enabled;
        true
    }

    /// 接收新上下文并按编辑模式更新提交草稿，同时从 `pending_resolved_paths` 消解本次读取覆盖的路径。
    pub fn apply_context_inner(
        &mut self,
        covered_resolved: &HashSet<String>,
        context: WorkingCopyContext,
        can_write: bool,
        head_oid: Option<&str>,
    ) {
        let previous = self.context.replace(context.clone());

        for path in covered_resolved {
            self.pending_resolved_paths.remove(path);
        }

        let Some(progress) = context.progress.as_ref() else {
            if previous
                .as_ref()
                .and_then(|prev| prev.progress.as_ref())
                .is_some_and(OperationProgress::stops_for_edit)
            {
                self.set_amend(false, can_write, head_oid);
            }

            // 进行中操作结束后，若草稿仍是上一步的预填原文且不在提交重置窗口内，则自动清空。
            if let Some(prev) = previous
                && prev.progress.is_some()
                && !self.is_awaiting_commit_reset
            {
                let prepared = split_commit_message(&prev.prepared_message);

                if self.commit_subject == prepared.0 && self.commit_body == prepared.1 {
                    self.commit_subject.clear();
                    self.commit_body.clear();
                }
            }

            return;
        };

        if !self.is_head_amendable(head_oid) {
            self.set_amend(false, can_write, head_oid);
        }

        let last = previous.as_ref().and_then(|prev| prev.progress.as_ref());

        let changed = last.is_none_or(|prev_progress| {
            progress.state != prev_progress.state
                || progress.step != prev_progress.step
                || progress.theirs != prev_progress.theirs
        });

        if !changed {
            return;
        }

        // 刚切回仓库（previous == None）且已恢复非空合并草稿时不覆盖用户草稿。
        if previous.is_none() && !self.commit_subject.is_empty() {
            return;
        }

        self.amend = false;
        self.original_draft = None;
        let (subject, body) = split_commit_message(&context.prepared_message);
        self.commit_subject = subject;
        self.commit_body = body;
    }

    /// 获取修补提交成功后需恢复的普通草稿（兼容 ⌥ 快速修补提交后立即松开退出的场景）。
    pub fn amend_restoration_draft(&self) -> Option<(String, String)> {
        if !self.amend {
            return None;
        }

        Some(
            self.original_draft
                .clone()
                .unwrap_or_else(|| (self.commit_subject.clone(), self.commit_body.clone())),
        )
    }

    /// 开始一次提交尝试，置 `is_committing = true` 并分配递增的 `commit_attempt_id`。
    pub fn begin_committing(&mut self) -> u64 {
        self.commit_attempt_id = self.commit_attempt_id.saturating_add(1);
        self.is_committing = true;
        self.shows_commit_progress = false;
        self.commit_attempt_id
    }

    /// 仅当 `attempt_id` 仍为当前进行中的提交尝试时显示转圈进度。
    pub fn show_commit_progress(&mut self, attempt_id: u64) -> bool {
        if !self.is_committing || self.commit_attempt_id != attempt_id {
            return false;
        }

        self.shows_commit_progress = true;
        true
    }

    /// 仅当 `attempt_id` 匹配当前进行中的提交尝试时结束提交中状态。
    pub fn end_committing_if_matches(&mut self, attempt_id: u64) -> bool {
        if !self.is_committing || self.commit_attempt_id != attempt_id {
            return false;
        }

        self.end_committing();
        true
    }

    /// 结束提交中状态并隐藏转圈进度。
    pub fn end_committing(&mut self) {
        self.is_committing = false;
        self.shows_commit_progress = false;
    }

    /// 提交成功后立即停止转圈并进入延迟重置窗口，记录待恢复草稿。
    pub fn begin_successful_commit_reset(&mut self, restoring_draft: Option<(String, String)>) {
        self.end_committing();

        if let Some(draft) = restoring_draft {
            self.original_draft = Some(draft);
        }

        self.is_awaiting_commit_reset = true;
    }

    /// 按编辑模式重置已提交的信息：修补恢复原草稿，其余清空，并清理一次性的钩子开关。
    pub fn reset_committed_message(&mut self) {
        if let Some((subject, body)) = self.original_draft.take() {
            self.commit_subject = subject;
            self.commit_body = body;
        } else {
            self.commit_subject.clear();
            self.commit_body.clear();
        }

        self.amend = false;
        self.original_draft = None;
        self.skip_hooks = false;
        self.is_awaiting_commit_reset = false;
    }

    /// 按注释设置整理指定文本或当前草稿的提交计划。
    pub fn prepare_commit_message_plan(
        &self,
        message: Option<&str>,
        warns_comments: bool,
        strips_comments: bool,
    ) -> CommitMessagePlan {
        let owned;
        let text = match message {
            Some(raw) => raw,
            None => {
                owned = format_commit_message(&self.commit_subject, &self.commit_body);
                &owned
            }
        };

        prepare_commit_message_plan_with_config(
            text,
            self.commit_configuration.as_ref(),
            warns_comments,
            strips_comments,
        )
    }

    /// 这次进行中操作里已解决的冲突路径（`resolve-undo` 加上刚解决、上下文尚未重读到的路径）。
    pub fn resolved_conflict_paths(&self) -> HashSet<String> {
        let Some(progress) = self.context.as_ref().and_then(|ctx| ctx.progress.as_ref()) else {
            return HashSet::new();
        };

        progress
            .resolved_paths
            .iter()
            .cloned()
            .chain(self.pending_resolved_paths.iter().cloned())
            .collect()
    }

    /// 进行中操作里已解决且当前不再冲突的文件数量。
    pub fn resolved_conflict_count(&self, conflicted_paths: &HashSet<String>) -> usize {
        self.resolved_conflict_paths()
            .difference(conflicted_paths)
            .count()
    }

    /// 只看冲突模式下的可见路径集合；无进行中操作或既无冲突也无已解决记录时返回 `None`。
    pub fn conflict_paths(&self, conflicted_paths: &HashSet<String>) -> Option<HashSet<String>> {
        self.context
            .as_ref()
            .and_then(|ctx| ctx.progress.as_ref())?;

        let mut paths = self.resolved_conflict_paths();
        paths.extend(conflicted_paths.iter().cloned());

        if paths.is_empty() { None } else { Some(paths) }
    }

    /// 工作区是否没有任何待提交或待跟踪改动（未读到快照时返回 `false`）。
    pub fn is_working_copy_clean(summary: &WorkingCopySummary) -> bool {
        summary.is_clean
    }

    /// 当前操作提交或继续是否会创建空提交（存在进行中操作、不在 `edit` 步且工作区干净）。
    pub fn commits_empty(&self, summary: &WorkingCopySummary) -> bool {
        let Some(progress) = self.context.as_ref().and_then(|ctx| ctx.progress.as_ref()) else {
            return false;
        };

        !progress.stops_for_edit() && summary.is_clean
    }

    /// 提交主按钮是否执行继续序列（变基 / 序列操作且未停在 `edit` 步）。
    pub fn continues_sequence(&self) -> bool {
        let Some(progress) = self.context.as_ref().and_then(|ctx| ctx.progress.as_ref()) else {
            return false;
        };

        progress.is_sequence && !progress.stops_for_edit()
    }

    /// 是否显示提交区（进行中操作无未解决冲突且交互式变基已开始，或无进行中操作）。
    pub fn shows_commit_area(&self, summary: &WorkingCopySummary) -> bool {
        let Some(progress) = self.context.as_ref().and_then(|ctx| ctx.progress.as_ref()) else {
            return true;
        };

        summary.conflict_count == 0 && !progress.is_pending_interactive
    }

    /// 横幅是否提供 Skip 按钮（序列操作、工作区干净、非 `edit` 步且交互式变基已开始）。
    pub fn offers_skip(&self, summary: &WorkingCopySummary) -> bool {
        let Some(progress) = self.context.as_ref().and_then(|ctx| ctx.progress.as_ref()) else {
            return false;
        };

        progress.is_sequence
            && summary.is_clean
            && !progress.stops_for_edit()
            && !progress.is_pending_interactive
    }

    /// 共用的提交内容与工作区前置条件核对：冲突数、标题非空、修补目标与暂存 / 合并 / 空提交规则。
    fn satisfies_commit_preconditions(
        &self,
        summary: &WorkingCopySummary,
        subject: &str,
        amend: bool,
        allow_empty: bool,
        expected_amend_head: Option<&str>,
    ) -> bool {
        if summary.conflict_count != 0 || subject.trim().is_empty() {
            return false;
        }

        if amend {
            let current_head = summary.branch.oid.as_deref();

            return self.is_head_amendable(current_head)
                && expected_amend_head.is_some()
                && current_head == expected_amend_head;
        }

        let is_merge = self.context.as_ref().and_then(|ctx| ctx.operation)
            == Some(RepositoryOperationState::Merge);

        summary.has_staged_changes || is_merge || (allow_empty && self.commits_empty(summary))
    }

    /// 当前是否满足发起提交的前置条件。
    pub fn can_commit(&self, can_write: bool, summary: &WorkingCopySummary) -> bool {
        if !can_write || self.is_committing || self.is_awaiting_commit_reset {
            return false;
        }

        self.satisfies_commit_preconditions(
            summary,
            &self.commit_subject,
            self.amend,
            true,
            summary.branch.oid.as_deref(),
        )
    }

    /// 排队的提交轮到执行时核对本次尝试仍有效、暂存索引基准未漂移、进行中操作上下文匹配且提交前置条件（含修补目标 `HEAD`）未失效。
    #[allow(clippy::too_many_arguments)]
    pub fn can_execute_queued_commit(
        &self,
        can_write: bool,
        summary: &WorkingCopySummary,
        current_index_baseline: Option<&str>,
        attempt_id: u64,
        subject: &str,
        amend: bool,
        allow_empty: bool,
        expected_amend_head: Option<&str>,
        expected_index_baseline: Option<&str>,
        verify_operation: bool,
        expected_operation: Option<RepositoryOperationState>,
        expected_theirs: Option<&str>,
    ) -> bool {
        if !can_write
            || !self.is_committing
            || self.commit_attempt_id != attempt_id
            || self.is_awaiting_commit_reset
        {
            return false;
        }

        if let Some(expected) = expected_index_baseline
            && current_index_baseline != Some(expected)
        {
            return false;
        }

        if verify_operation {
            let current_operation = self.context.as_ref().and_then(|ctx| ctx.operation);
            let current_theirs = self
                .context
                .as_ref()
                .and_then(|ctx| ctx.progress.as_ref())
                .and_then(|progress| progress.theirs.as_deref());

            if current_operation != expected_operation || current_theirs != expected_theirs {
                return false;
            }
        }

        self.satisfies_commit_preconditions(
            summary,
            subject,
            amend,
            allow_empty,
            expected_amend_head,
        )
    }

    /// 我方的结构化冲突来源标识。
    pub fn ours_label(
        &self,
        branch: &BranchStatus,
        references: &[RepositoryReference],
    ) -> ConflictSideLabel {
        let commit = self
            .context
            .as_ref()
            .and_then(|ctx| ctx.progress.as_ref())
            .and_then(|progress| progress.ours.as_deref())
            .or(branch.oid.as_deref());

        side_label(commit, branch, references)
    }

    /// 对方的结构化冲突来源标识；无进行中操作时返回 `Applied`。
    pub fn theirs_label(
        &self,
        branch: &BranchStatus,
        references: &[RepositoryReference],
    ) -> ConflictSideLabel {
        let Some(progress) = self.context.as_ref().and_then(|ctx| ctx.progress.as_ref()) else {
            return ConflictSideLabel::Applied;
        };

        if let Some(branch_ref) = &progress.branch {
            let short = branch_ref.strip_prefix("refs/heads/").unwrap_or(branch_ref);
            return ConflictSideLabel::Named(short.to_owned());
        }

        side_label(progress.theirs.as_deref(), branch, references)
    }

    /// 提交区展示的生效提交人 `(name, email)`。
    pub fn committer(&self) -> (String, String) {
        let Some(config) = &self.commit_configuration else {
            return (String::new(), String::new());
        };

        (
            config.user_name.clone().unwrap_or_default(),
            config.user_email.clone().unwrap_or_default(),
        )
    }

    /// 判断给定完整引用是否为当前仓库中 `git-svn` 维护的跟踪引用。
    pub fn is_svn_tracking_reference(&self, reference: &str) -> bool {
        self.svn_remotes.iter().any(|remote| {
            remote
                .tracked_references
                .iter()
                .any(|tracked| tracked == reference)
        })
    }
}

impl RepositoryEngineHandle {
    /// 返回提交区与进行中操作状态的只读快照。
    pub fn commit_state(&self) -> SessionCommitSnapshot {
        self.with_state(|guard| guard.commit.snapshot())
    }

    /// 返回仅含草稿与提交锁定标量的轻量只读快照。
    pub fn commit_draft_state(&self) -> CommitDraftSnapshot {
        self.with_state(|guard| guard.commit.draft_snapshot())
    }

    /// 返回当前提交尝试的自增标识。
    pub fn commit_attempt_id(&self) -> u64 {
        self.with_state(|guard| guard.commit.commit_attempt_id)
    }

    /// 返回状态快照已消除冲突、但尚未被上下文读取消解的冲突路径集合。
    pub fn pending_resolved_paths(&self) -> HashSet<String> {
        self.with_state(|guard| guard.commit.pending_resolved_paths.clone())
    }

    /// 返回仓库生效的提交配置（若有）。
    pub fn commit_configuration(&self) -> Option<CommitConfiguration> {
        self.with_state(|guard| guard.commit.commit_configuration.clone())
    }

    /// 返回本机 `git-svn` 远端列表与待核对发布远端名。
    pub fn svn_remotes_state(&self) -> (Vec<SvnRemote>, Option<String>) {
        self.with_state(|guard| {
            (
                guard.commit.svn_remotes.clone(),
                guard.commit.pending_svn_remote.clone(),
            )
        })
    }

    /// 更新提交标题与正文草稿。
    pub fn set_commit_message(&self, subject: impl Into<String>, body: impl Into<String>) {
        let subject = subject.into();
        let body = body.into();

        self.with_state_mut(|guard| {
            guard.commit.commit_subject = subject;
            guard.commit.commit_body = body;
        });
    }

    /// 从完整提交文本拆分并更新标题与正文草稿。
    pub fn set_commit_message_from_text(&self, message: &str) {
        let (subject, body) = split_commit_message(message);
        self.set_commit_message(subject, body);
    }

    /// 设置本次提交是否跳过提交钩子。
    pub fn set_skip_hooks(&self, skip: bool) {
        self.with_state_mut(|guard| {
            guard.commit.skip_hooks = skip;
        });
    }

    /// 当前 HEAD 是否为可修补的提交。
    pub fn is_head_amendable(&self) -> bool {
        self.with_state(|guard| {
            let head_oid = guard.refresh.working_copy_summary.branch.oid.as_deref();
            guard.commit.is_head_amendable(head_oid)
        })
    }

    /// 提交区当前是否允许开启修补。
    pub fn can_amend(&self) -> bool {
        self.can_write() && self.is_head_amendable()
    }

    /// 提交区当前是否允许发起提交。
    pub fn can_commit(&self) -> bool {
        let can_write = self.can_write();

        self.with_state(|guard| {
            guard
                .commit
                .can_commit(can_write, &guard.refresh.working_copy_summary)
        })
    }

    /// 排队的提交轮到执行时核对本次尝试标识、暂存索引基准、可选进行中操作上下文及当前工作区前置条件是否依然满足。
    #[allow(clippy::too_many_arguments)]
    pub fn can_execute_queued_commit(
        &self,
        attempt_id: u64,
        subject: &str,
        amend: bool,
        allow_empty: bool,
        expected_amend_head: Option<&str>,
        expected_index_baseline: Option<&str>,
        verify_operation: bool,
        expected_operation: Option<RepositoryOperationState>,
        expected_theirs: Option<&str>,
    ) -> bool {
        let can_write = self.can_write();

        self.with_state(|guard| {
            guard.commit.can_execute_queued_commit(
                can_write,
                &guard.refresh.working_copy_summary,
                guard.refresh.staged_index_baseline.as_deref(),
                attempt_id,
                subject,
                amend,
                allow_empty,
                expected_amend_head,
                expected_index_baseline,
                verify_operation,
                expected_operation,
                expected_theirs,
            )
        })
    }

    /// 切换修补模式（内部自动检查当前可写状态与 HEAD）。
    pub fn set_amend(&self, enabled: bool) -> bool {
        let can_write = self.can_write();

        self.with_state_mut(|guard| {
            let head_oid = guard
                .refresh
                .working_copy_summary
                .branch
                .oid
                .as_deref()
                .map(str::to_owned);

            guard
                .commit
                .set_amend(enabled, can_write, head_oid.as_deref())
        })
    }

    /// 启动上下文读取前记录当前代次与尚未被上下文覆盖的已解决冲突路径快照。
    pub fn begin_context_read(&self) -> (u64, HashSet<String>) {
        self.with_state(|guard| {
            (
                guard.generation,
                guard.commit.pending_resolved_paths.clone(),
            )
        })
    }

    /// 应用读取到的进行中上下文（按 `generation` 隔离，忽略已关闭或切仓后的迟到响应）。
    pub fn apply_context(
        &self,
        request_generation: u64,
        covered_resolved: &HashSet<String>,
        context: WorkingCopyContext,
    ) -> bool {
        let can_write = self.can_write();

        self.with_state_mut(|guard| {
            if guard.closed || guard.location.is_none() || guard.generation != request_generation {
                return false;
            }

            let head_oid = guard
                .refresh
                .working_copy_summary
                .branch
                .oid
                .as_deref()
                .map(str::to_owned);

            guard.commit.apply_context_inner(
                covered_resolved,
                context,
                can_write,
                head_oid.as_deref(),
            );
            true
        })
    }

    /// 取出修补成功后需要恢复的普通草稿（若当前处于修补模式）。
    pub fn amend_restoration_draft(&self) -> Option<(String, String)> {
        self.with_state(|guard| guard.commit.amend_restoration_draft())
    }

    /// 开始一次提交尝试，返回递增后的 `commit_attempt_id`。
    pub fn begin_committing(&self) -> u64 {
        self.with_state_mut(|guard| guard.commit.begin_committing())
    }

    /// 在匹配当前提交尝试时显示提交转圈进度。
    pub fn show_commit_progress(&self, attempt_id: u64) -> bool {
        self.with_state_mut(|guard| guard.commit.show_commit_progress(attempt_id))
    }

    /// 仅当 `attempt_id` 匹配当前提交尝试时结束提交中状态。
    pub fn end_committing_if_matches(&self, attempt_id: u64) -> bool {
        self.with_state_mut(|guard| guard.commit.end_committing_if_matches(attempt_id))
    }

    /// 结束当前提交中状态并隐藏转圈进度。
    pub fn end_committing(&self) {
        self.with_state_mut(|guard| guard.commit.end_committing());
    }

    /// 提交成功后立即停止转圈并进入延迟重置窗口。
    pub fn begin_successful_commit_reset(&self, restoring_draft: Option<(String, String)>) {
        self.with_state_mut(|guard| {
            guard.commit.begin_successful_commit_reset(restoring_draft);
        });
    }

    /// 重置已提交信息并结束等待重置锁定。
    pub fn reset_committed_message(&self) {
        self.with_state_mut(|guard| guard.commit.reset_committed_message());
    }

    /// 若正处于提交成功后等待重置窗口，在捕获视图状态前立即完成重置，防止旧提交文字存入视图缓存。
    pub fn finalize_pending_commit_reset(&self) -> bool {
        self.with_state_mut(|guard| {
            if !guard.commit.is_awaiting_commit_reset {
                return false;
            }

            guard.commit.reset_committed_message();
            true
        })
    }

    /// 按托管提交配置与注释设置生成提交信息处理计划。
    pub fn prepare_commit_message_plan(
        &self,
        message: Option<&str>,
        warns_comments: bool,
        strips_comments: bool,
    ) -> CommitMessagePlan {
        self.with_state(|guard| {
            guard
                .commit
                .prepare_commit_message_plan(message, warns_comments, strips_comments)
        })
    }

    /// 返回这次进行中操作里所有已解决的冲突文件路径集合。
    pub fn resolved_conflict_paths(&self) -> HashSet<String> {
        self.with_state(|guard| guard.commit.resolved_conflict_paths())
    }

    /// 返回这次进行中操作里已解决且当前不再冲突的文件数量。
    pub fn resolved_conflict_count(&self) -> usize {
        self.with_state(|guard| {
            guard
                .commit
                .resolved_conflict_count(&guard.refresh.working_copy_summary.conflicted_paths)
        })
    }

    /// 返回“只看冲突”过滤模式下的可见路径集合。
    pub fn conflict_paths(&self) -> Option<HashSet<String>> {
        self.with_state(|guard| {
            guard
                .commit
                .conflict_paths(&guard.refresh.working_copy_summary.conflicted_paths)
        })
    }

    /// 当前工作区是否干净（未读出快照时返回 `false`）。
    pub fn is_working_copy_clean(&self) -> bool {
        self.with_state(|guard| {
            SessionCommitState::is_working_copy_clean(&guard.refresh.working_copy_summary)
        })
    }

    /// 当前操作提交或继续是否会创建空提交。
    pub fn commits_empty(&self) -> bool {
        self.with_state(|guard| {
            guard
                .commit
                .commits_empty(&guard.refresh.working_copy_summary)
        })
    }

    /// 提交区主按钮是否继续当前序列。
    pub fn continues_sequence(&self) -> bool {
        self.with_state(|guard| guard.commit.continues_sequence())
    }

    /// 工作区是否显示提交区。
    pub fn shows_commit_area(&self) -> bool {
        self.with_state(|guard| {
            guard
                .commit
                .shows_commit_area(&guard.refresh.working_copy_summary)
        })
    }

    /// 横幅是否显示 Skip 按钮。
    pub fn offers_skip(&self) -> bool {
        self.with_state(|guard| {
            guard
                .commit
                .offers_skip(&guard.refresh.working_copy_summary)
        })
    }

    /// 返回我方的结构化冲突来源标识。
    pub fn ours_label(&self, references: &[RepositoryReference]) -> ConflictSideLabel {
        self.with_state(|guard| {
            guard
                .commit
                .ours_label(&guard.refresh.working_copy_summary.branch, references)
        })
    }

    /// 返回对方的结构化冲突来源标识。
    pub fn theirs_label(&self, references: &[RepositoryReference]) -> ConflictSideLabel {
        self.with_state(|guard| {
            guard
                .commit
                .theirs_label(&guard.refresh.working_copy_summary.branch, references)
        })
    }

    /// 返回提交区展示的生效提交人 `(name, email)`。
    pub fn committer(&self) -> (String, String) {
        self.with_state(|guard| guard.commit.committer())
    }

    /// 判断给定完整引用是否为当前仓库中 `git-svn` 维护的跟踪引用。
    pub fn is_svn_tracking_reference(&self, reference: &str) -> bool {
        self.with_state(|guard| guard.commit.is_svn_tracking_reference(reference))
    }

    /// 校验会话代次后写入生效提交配置。
    pub fn apply_commit_configuration(
        &self,
        request_generation: u64,
        config: CommitConfiguration,
    ) -> bool {
        self.with_state_mut(|guard| {
            if guard.closed || guard.location.is_none() || guard.generation != request_generation {
                return false;
            }

            guard.commit.commit_configuration = Some(config);
            true
        })
    }

    /// 校验会话代次后写入本机 `git-svn` 远端配置与待核对发布远端。
    pub fn apply_svn_remotes(
        &self,
        request_generation: u64,
        remotes: Vec<SvnRemote>,
        pending_remote: Option<String>,
    ) -> bool {
        self.with_state_mut(|guard| {
            if guard.closed || guard.location.is_none() || guard.generation != request_generation {
                return false;
            }

            guard.commit.svn_remotes = remotes;
            guard.commit.pending_svn_remote = pending_remote;
            true
        })
    }

    /// 异步读取仓库提交配置并按 `generation` 隔离写回句柄；读取失败时保留上次配置。
    pub async fn load_commit_configuration(
        &self,
        runner: &GitRunner,
        cancel: &CancelToken,
    ) -> bool {
        let Some(request_generation) = self.with_state(|guard| {
            if guard.closed || guard.location.is_none() {
                None
            } else {
                Some(guard.generation)
            }
        }) else {
            return false;
        };

        let Ok(config) = load_git_commit_configuration(runner, cancel.clone()).await else {
            return false;
        };

        if cancel.is_cancelled() {
            return false;
        }

        self.apply_commit_configuration(request_generation, config)
    }

    /// 异步读取本机 `git-svn` 远端配置与待核对发布标记并按 `generation` 隔离写回；远端仓库直接返回 `false`。
    pub async fn load_svn_remotes(&self, runner: &GitRunner, cancel: &CancelToken) -> bool {
        if runner.is_remote() {
            return false;
        }

        let Some(request_generation) = self.with_state(|guard| {
            let is_local = guard
                .location
                .as_ref()
                .is_some_and(|loc| loc.host().is_none());

            if guard.closed || !is_local {
                None
            } else {
                Some(guard.generation)
            }
        }) else {
            return false;
        };

        let non_interactive = runner.allowing_interaction(false);

        let Ok(configured) = svn::remotes(&non_interactive, true, cancel.clone()).await else {
            return false;
        };

        let pending_remote = if configured.is_empty() {
            None
        } else {
            svn::pending_remote(&non_interactive, cancel.clone())
                .await
                .ok()
                .flatten()
        };

        if cancel.is_cancelled() {
            return false;
        }

        self.apply_svn_remotes(request_generation, configured, pending_remote)
    }
}

/// 根据提交哈希与引用快照推导冲突一侧的结构化显示标签。
fn side_label(
    commit: Option<&str>,
    branch: &BranchStatus,
    references: &[RepositoryReference],
) -> ConflictSideLabel {
    let Some(commit) = commit else {
        return ConflictSideLabel::NoHead;
    };

    if branch.oid.as_deref() == Some(commit)
        && let Some(head) = &branch.head
    {
        return ConflictSideLabel::Named(head.clone());
    }

    let candidates: Vec<&RepositoryReference> = references
        .iter()
        .filter(|reference| reference.object_id == commit && reference.symbolic_target.is_none())
        .collect();

    let preferred = candidates
        .iter()
        .copied()
        .find(|reference| reference.is_local())
        .or_else(|| {
            candidates
                .iter()
                .copied()
                .find(|reference| reference.id.starts_with("refs/remotes/"))
        })
        .or_else(|| {
            candidates
                .iter()
                .copied()
                .find(|reference| reference.id.starts_with("refs/tags/"))
        });

    let label = preferred
        .map(short_reference_name)
        .unwrap_or_else(|| commit.chars().take(8).collect());

    ConflictSideLabel::Named(label)
}

/// 剥离标准 Git 引用前缀得到可读短名，与 Swift `RepositoryReference.name` 保持一致。
fn short_reference_name(reference: &RepositoryReference) -> String {
    for prefix in ["refs/heads/", "refs/remotes/", "refs/tags/"] {
        if let Some(short) = reference.id.strip_prefix(prefix) {
            return short.to_owned();
        }
    }

    reference.id.clone()
}
