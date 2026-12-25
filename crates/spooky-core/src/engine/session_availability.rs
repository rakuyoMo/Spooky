//! 仓库会话操作可用性纯逻辑（`can…` 全矩阵、引用可用性摘要与视图草稿恢复）。

use std::collections::HashSet;

use crate::references::snapshot::{ReferenceSnapshot, RepositoryReference};
use crate::working_copy::{
    ConflictVersion, StatusEntry, StatusEntryKind, has_staged_changes, has_unstaged_changes,
};

use super::credentials::{PullRequestAssociations, PullRequestTarget};
use super::operation::SvnOperation;
use super::repository_handle::RepositoryEngineHandle;

/// 引用快照刷新后同步给会话句柄的轻量可用性摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReferenceAvailabilitySummary {
    /// 引用快照是否已经读出；未读出时不得将空远端视为可发布仓库。
    pub is_loaded: bool,

    /// 已配置的远端名称列表。
    pub remote_names: Vec<String>,

    /// 已配置的远端地址列表（用于 Pull Request 创建条件匹配）。
    pub remote_urls: Vec<String>,

    /// 本地分支完整引用名集合（`refs/heads/...`）。
    pub local_branch_ids: HashSet<String>,

    /// 非符号远端跟踪分支完整引用名集合（`refs/remotes/...`）。
    pub remote_branch_ids: HashSet<String>,
}

/// 引用级可用性判定所需的最小结构化候选信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceCandidate {
    /// 完整引用名。
    pub id: String,

    /// 是否为本地分支。
    pub is_local: bool,

    /// 是否为远端跟踪分支。
    pub is_remote: bool,

    /// 配置的上游完整引用名（若有）。
    pub upstream: Option<String>,
}

impl From<&RepositoryReference> for ReferenceCandidate {
    fn from(reference: &RepositoryReference) -> Self {
        Self {
            id: reference.id.clone(),
            is_local: reference.is_local(),
            is_remote: reference.id.starts_with("refs/remotes/"),
            upstream: reference.upstream.clone(),
        }
    }
}

/// 工作区文件选区的 O(1) 布尔摘要标记，避免大选区跨 FFI 重复拷贝数千条 `StatusEntry`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EntryAvailabilityFlags {
    /// 选区中是否存在未暂存改动（含未跟踪与冲突）。
    pub has_unstaged: bool,

    /// 选区中是否存在已暂存改动。
    pub has_staged: bool,

    /// 选区中是否存在可丢弃文件（非 `Unchanged` 且非 `Ignored`）。
    pub has_discardable: bool,

    /// 选区中是否存在冲突文件（`Conflicted`）。
    pub has_conflicted: bool,
}

impl EntryAvailabilityFlags {
    /// 线性扫描状态条目切片汇总选区可用性标记。
    pub fn from_entries(entries: &[StatusEntry]) -> Self {
        let mut flags = Self::default();

        for entry in entries {
            if has_unstaged_changes(entry) {
                flags.has_unstaged = true;
            }

            if has_staged_changes(entry) {
                flags.has_staged = true;
            }

            if !matches!(
                entry.kind,
                StatusEntryKind::Unchanged | StatusEntryKind::Ignored
            ) {
                flags.has_discardable = true;
            }

            if entry.kind == StatusEntryKind::Conflicted {
                flags.has_conflicted = true;
            }

            if flags.has_unstaged
                && flags.has_staged
                && flags.has_discardable
                && flags.has_conflicted
            {
                break;
            }
        }

        flags
    }
}

impl RepositoryEngineHandle {
    /// 校验会话代次后同步引用快照可用性摘要，置 `is_loaded = true`。
    pub fn sync_reference_summary(
        &self,
        request_generation: u64,
        remote_names: Vec<String>,
        remote_urls: Vec<String>,
        local_branch_ids: HashSet<String>,
        remote_branch_ids: HashSet<String>,
    ) -> bool {
        self.with_state_mut(|guard| {
            if guard.closed || guard.location.is_none() || guard.generation != request_generation {
                return false;
            }

            guard.reference_summary = ReferenceAvailabilitySummary {
                is_loaded: true,
                remote_names,
                remote_urls,
                local_branch_ids,
                remote_branch_ids,
            };
            true
        })
    }

    /// 从完整 `ReferenceSnapshot` 提取摘要并按代次同步到句柄。
    pub fn sync_from_reference_snapshot(
        &self,
        request_generation: u64,
        snapshot: &ReferenceSnapshot,
        remote_urls: Vec<String>,
    ) -> bool {
        let mut local_branch_ids = HashSet::new();
        let mut remote_branch_ids = HashSet::new();

        for reference in &snapshot.references {
            if reference.is_local() {
                local_branch_ids.insert(reference.id.clone());
            } else if reference.id.starts_with("refs/remotes/")
                && reference.symbolic_target.is_none()
            {
                remote_branch_ids.insert(reference.id.clone());
            }
        }

        self.sync_reference_summary(
            request_generation,
            snapshot.remotes.clone(),
            remote_urls,
            local_branch_ids,
            remote_branch_ids,
        )
    }

    /// 返回当前引用快照是否已加载完成。
    pub fn is_reference_snapshot_loaded(&self) -> bool {
        self.with_state(|guard| guard.reference_summary.is_loaded)
    }

    /// 返回当前引用可用性摘要拷贝。
    pub fn reference_summary(&self) -> ReferenceAvailabilitySummary {
        self.with_state(|guard| guard.reference_summary.clone())
    }

    /// 从窗口视图缓存切回仓库时恢复提交区草稿与修补模式状态。
    pub fn restore_commit_draft(
        &self,
        subject: impl Into<String>,
        body: impl Into<String>,
        amend: bool,
        original_draft: Option<(String, String)>,
    ) {
        let subject = subject.into();
        let body = body.into();

        self.with_state_mut(|guard| {
            if guard.closed {
                return;
            }

            guard.commit.is_awaiting_commit_reset = false;
            guard.commit.commit_subject = subject;
            guard.commit.commit_body = body;
            guard.commit.amend = amend;
            guard.commit.original_draft = original_draft;
        });
    }

    /// 当前仓库是否已加载引用快照且至少配置了一个远端。
    pub fn has_remotes(&self) -> bool {
        self.with_state(|guard| {
            guard.reference_summary.is_loaded && !guard.reference_summary.remote_names.is_empty()
        })
    }

    /// 当前没有远端时推送 HEAD 转为发布仓库入口；快照尚未读出时必须为 `false`。
    pub fn push_publishes_repository(&self) -> bool {
        self.with_state(|guard| {
            guard.reference_summary.is_loaded && guard.reference_summary.remote_names.is_empty()
        })
    }

    /// 当前分支是否已附着、已有提交且没有进行中的操作。
    pub fn has_current_branch(&self) -> bool {
        self.with_state(|guard| {
            let branch = &guard.refresh.working_copy_summary.branch;
            let operation = guard.commit.context.as_ref().and_then(|ctx| ctx.operation);

            branch.head.is_some() && branch.oid.is_some() && operation.is_none()
        })
    }

    /// 当前分支的完整引用名；分离 HEAD 或未出生时返回空字符串。
    pub fn current_branch_id(&self) -> String {
        self.with_state(|guard| {
            guard
                .refresh
                .working_copy_summary
                .branch
                .head
                .as_ref()
                .map(|head| format!("refs/heads/{head}"))
                .unwrap_or_default()
        })
    }

    /// 新建 Pull Request / Merge Request 的可用性：存在远端 URL 匹配已登录托管账号（唯一或待选）即返回 `true`。
    pub fn can_create_pull_request(&self, remote_urls_override: Option<&[String]>) -> bool {
        let owned_urls;
        let urls = match remote_urls_override {
            Some(override_urls) => override_urls,
            None => {
                owned_urls = self.with_state(|guard| guard.reference_summary.remote_urls.clone());
                &owned_urls
            }
        };

        if urls.is_empty() {
            return false;
        }

        let associations = PullRequestAssociations::load(self.persistence().as_ref());
        let accounts = self.hosting_accounts().items();

        urls.iter().any(|url| {
            matches!(
                PullRequestTarget::resolve(url, &accounts, &associations),
                PullRequestTarget::Resolved { .. } | PullRequestTarget::ChooseAccount { .. }
            )
        })
    }

    /// 获取远端更新的可用性：具备写入前提且已配置远端。
    pub fn can_fetch(&self) -> bool {
        self.can_write() && self.has_remotes()
    }

    /// 拉取到当前分支的可用性：可写、存在可同步当前分支且至少存在一个远端分支。
    pub fn can_pull(&self) -> bool {
        if !self.can_write() || !self.has_current_branch() {
            return false;
        }

        self.with_state(|guard| !guard.reference_summary.remote_branch_ids.is_empty())
    }

    /// 推送当前分支的可用性：可写、HEAD 存在且指向已出生本地分支，并已配置远端。
    pub fn can_push(&self) -> bool {
        if !self.can_write() || !self.has_remotes() {
            return false;
        }

        self.with_state(|guard| {
            let branch = &guard.refresh.working_copy_summary.branch;
            branch.head.is_some() && branch.oid.is_some()
        })
    }

    /// 将无远端仓库发布到托管服务的可用性：可写且存在至少一个已登录账号。
    pub fn can_publish_repository(&self, has_accounts_override: Option<bool>) -> bool {
        if !self.can_write() {
            return false;
        }

        has_accounts_override.unwrap_or_else(|| !self.hosting_accounts().items().is_empty())
    }

    /// 工具栏 / 主菜单 / 右键推送 HEAD 的可用性：无远端时转入发布仓库判定，否则同 `can_push`。
    pub fn can_push_head(&self, has_accounts_override: Option<bool>) -> bool {
        if !self.push_publishes_repository() {
            return self.can_push();
        }

        let has_born_branch = self.with_state(|guard| {
            let branch = &guard.refresh.working_copy_summary.branch;
            branch.head.is_some() && branch.oid.is_some()
        });

        has_born_branch && self.can_publish_repository(has_accounts_override)
    }

    /// 发布分支的可用性：可写、存在本地分支且已配置远端。
    pub fn can_publish(&self) -> bool {
        if !self.can_write() || !self.has_remotes() {
            return false;
        }

        self.with_state(|guard| !guard.reference_summary.local_branch_ids.is_empty())
    }

    /// 合并分支的可用性：可写、存在可同步当前分支，且存在其它本地或远端分支。
    pub fn can_merge(&self) -> bool {
        if !self.can_write() || !self.has_current_branch() {
            return false;
        }

        let current_id = self.current_branch_id();

        self.with_state(|guard| {
            guard
                .reference_summary
                .local_branch_ids
                .iter()
                .any(|id| id != &current_id)
                || guard
                    .reference_summary
                    .remote_branch_ids
                    .iter()
                    .any(|id| id != &current_id)
        })
    }

    /// Sync HEAD 对话框入口可用性：可写且存在可同步当前分支（无远端时仍可打开，由对话框禁用提交）。
    pub fn can_sync(&self) -> bool {
        self.can_write() && self.has_current_branch()
    }

    /// 变基当前分支的可用性，规则与合并一致。
    pub fn can_rebase(&self) -> bool {
        self.can_merge()
    }

    /// 将任意版本推送到远端引用的对话框入口可用性：可写且 HEAD 已存在提交。
    pub fn can_push_revision(&self) -> bool {
        if !self.can_write() {
            return false;
        }

        self.with_state(|guard| guard.refresh.working_copy_summary.branch.oid.is_some())
    }

    /// 从当前 HEAD 新建分支的可用性：可写、HEAD 已有提交且无进行中操作。
    pub fn can_create_branch(&self) -> bool {
        if !self.can_write() {
            return false;
        }

        self.with_state(|guard| {
            let has_oid = guard.refresh.working_copy_summary.branch.oid.is_some();
            let no_op = guard
                .commit
                .context
                .as_ref()
                .and_then(|ctx| ctx.operation)
                .is_none();

            has_oid && no_op
        })
    }

    /// 从指定引用或提交新建分支的可用性：可写且无进行中操作（不依赖当前 HEAD）。
    pub fn can_create_branch_from_reference(&self) -> bool {
        if !self.can_write() {
            return false;
        }

        self.with_state(|guard| {
            guard
                .commit
                .context
                .as_ref()
                .and_then(|ctx| ctx.operation)
                .is_none()
        })
    }

    /// 检出指定分支引用的可用性：可写、无进行中操作，且目标为远端分支或非当前本地分支。
    pub fn can_checkout_reference(&self, reference: &ReferenceCandidate) -> bool {
        if !self.can_create_branch_from_reference() {
            return false;
        }

        reference.is_remote || reference.id != self.current_branch_id()
    }

    /// 将指定分支合并到当前分支的可用性。
    pub fn can_merge_reference(&self, reference: &ReferenceCandidate) -> bool {
        self.can_write() && self.has_current_branch() && reference.id != self.current_branch_id()
    }

    /// 从指定远端分支拉取到当前分支的可用性。
    pub fn can_pull_from_reference(&self, reference: &ReferenceCandidate) -> bool {
        self.can_write() && self.has_current_branch() && reference.is_remote
    }

    /// 推送或发布指定本地分支的可用性。
    pub fn can_push_reference(&self, reference: &ReferenceCandidate) -> bool {
        self.can_write() && self.has_remotes() && reference.is_local
    }

    /// 安全强推指定本地分支的可用性：须满足推送条件，且上游存在于当前远端跟踪分支中。
    pub fn can_force_push_reference(&self, reference: &ReferenceCandidate) -> bool {
        if !self.can_push_reference(reference) {
            return false;
        }

        let Some(upstream) = &reference.upstream else {
            return false;
        };

        self.with_state(|guard| guard.reference_summary.remote_branch_ids.contains(upstream))
    }

    /// 为指定远端分支新建跟踪分支的可用性。
    pub fn can_track_reference(&self, reference: &ReferenceCandidate) -> bool {
        self.can_create_branch_from_reference() && reference.is_remote
    }

    /// 批量删除引用的可用性：可写、列表非空、全为本地分支且不包含当前分支。
    pub fn can_delete_references(&self, references: &[ReferenceCandidate]) -> bool {
        if !self.can_write() || references.is_empty() {
            return false;
        }

        let current_id = self.current_branch_id();

        references
            .iter()
            .all(|reference| reference.is_local && reference.id != current_id)
    }

    /// 所选条目中是否存在可暂存改动。
    pub fn can_stage_entries(&self, entries: &[StatusEntry]) -> bool {
        self.can_write_files() && entries.iter().any(has_unstaged_changes)
    }

    /// 按 O(1) 选区标记判定是否允许执行暂存。
    pub fn can_stage_flags(&self, flags: EntryAvailabilityFlags) -> bool {
        self.can_write_files() && flags.has_unstaged
    }

    /// 所选条目中是否存在可取消暂存改动。
    pub fn can_unstage_entries(&self, entries: &[StatusEntry]) -> bool {
        self.can_write_files() && entries.iter().any(has_staged_changes)
    }

    /// 按 O(1) 选区标记判定是否允许执行取消暂存。
    pub fn can_unstage_flags(&self, flags: EntryAvailabilityFlags) -> bool {
        self.can_write_files() && flags.has_staged
    }

    /// 所选条目中是否存在可丢弃改动（排除 `Unchanged` 与 `Ignored`）。
    pub fn can_discard_entries(&self, entries: &[StatusEntry]) -> bool {
        self.can_write_files()
            && entries.iter().any(|entry| {
                !matches!(
                    entry.kind,
                    StatusEntryKind::Unchanged | StatusEntryKind::Ignored
                )
            })
    }

    /// 按 O(1) 选区标记判定是否允许丢弃改动。
    pub fn can_discard_flags(&self, flags: EntryAvailabilityFlags) -> bool {
        self.can_write_files() && flags.has_discardable
    }

    /// 所选条目中是否存在处于冲突状态的文件。
    pub fn can_resolve_entries(&self, entries: &[StatusEntry]) -> bool {
        self.can_write_files()
            && entries
                .iter()
                .any(|entry| entry.kind == StatusEntryKind::Conflicted)
    }

    /// 按 O(1) 选区标记判定是否允许执行冲突解决。
    pub fn can_resolve_flags(&self, flags: EntryAvailabilityFlags) -> bool {
        self.can_write_files() && flags.has_conflicted
    }

    /// 所选文件中是否存在可恢复到指定冲突版本的条目（重新生成冲突亦适用于已标记解决的文件）。
    pub fn can_restore_conflicts(&self, entries: &[StatusEntry], version: ConflictVersion) -> bool {
        if !self.can_write() {
            return false;
        }

        let resolved = self.resolved_conflict_paths();

        entries.iter().any(|entry| match version {
            ConflictVersion::Unmerged => {
                entry.kind == StatusEntryKind::Conflicted || resolved.contains(&entry.path)
            }
            ConflictVersion::Ours => entry
                .conflict
                .as_ref()
                .is_some_and(|conflict| conflict.ours.is_some()),
            ConflictVersion::Theirs => entry
                .conflict
                .as_ref()
                .is_some_and(|conflict| conflict.theirs.is_some()),
            ConflictVersion::Base => entry
                .conflict
                .as_ref()
                .is_some_and(|conflict| conflict.base.is_some()),
        })
    }

    /// 按 O(1) 标志判定是否允许恢复冲突文件至指定版本。
    pub fn can_restore_conflict_flags(
        &self,
        has_unmerged_or_resolved: bool,
        has_ours: bool,
        has_theirs: bool,
        has_base: bool,
        version: ConflictVersion,
    ) -> bool {
        if !self.can_write() {
            return false;
        }

        match version {
            ConflictVersion::Unmerged => has_unmerged_or_resolved,
            ConflictVersion::Ours => has_ours,
            ConflictVersion::Theirs => has_theirs,
            ConflictVersion::Base => has_base,
        }
    }

    /// 判断本机仓库当前是否可执行指定 `git-svn` 远端操作。
    pub fn can_use_svn(&self, operation: SvnOperation, remote: &str) -> bool {
        if !self.can_write() {
            return false;
        }

        self.with_state(|guard| {
            let is_local = guard
                .location
                .as_ref()
                .is_some_and(|loc| loc.host().is_none());

            if !is_local
                || !guard
                    .commit
                    .svn_remotes
                    .iter()
                    .any(|configured| configured.id == remote)
            {
                return false;
            }

            match operation {
                SvnOperation::Publish => guard.commit.pending_svn_remote.is_none(),
                SvnOperation::Verify => guard.commit.pending_svn_remote.as_deref() == Some(remote),
                SvnOperation::Fetch | SvnOperation::Update => true,
            }
        })
    }
}
