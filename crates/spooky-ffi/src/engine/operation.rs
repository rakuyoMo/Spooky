//! 结构化操作描述符、工作区进度、撤销阻塞原因、后置效果与写队列日志注解的 UniFFI 导出层。

use spooky_core::engine::operation::{
    BaseOperationDescriptor, BranchOperationKind, ConflictRestoreKind, ConflictSideLabel,
    FileOperationKind, HostingOperationKind, LfsOperationKind, OperationDescriptor, OperationWrap,
    PostUndoEffect, PullRequestOperationKind, QueueLogNote, ReadOperationKind, RemoteOperationKind,
    RewriteOperationKind, SettingsOperationKind, StashOperationKind, SubmoduleOperationKind,
    SvnOperation, SyncOperationKind, TagOperationKind, UndoBlockedReason, WorkingCopyOperationKind,
    WorkspaceProgressDescriptor, WorktreeOperationKind,
};

use crate::hosting::{FfiHostingInstance, FfiHostingService};

/// 冲突解决中我方 / 对方来源的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiConflictSideLabel {
    /// 已解析出的分支或提交显示名。
    Named {
        /// 显示名称。
        name: String,
    },

    /// 来自补丁或储藏应用的对方版本（无进行中操作）。
    Applied,

    /// 当前仓库尚无 HEAD。
    NoHead,
}

impl From<ConflictSideLabel> for FfiConflictSideLabel {
    fn from(label: ConflictSideLabel) -> Self {
        match label {
            ConflictSideLabel::Named(name) => Self::Named { name },
            ConflictSideLabel::Applied => Self::Applied,
            ConflictSideLabel::NoHead => Self::NoHead,
        }
    }
}

impl From<FfiConflictSideLabel> for ConflictSideLabel {
    fn from(label: FfiConflictSideLabel) -> Self {
        match label {
            FfiConflictSideLabel::Named { name } => Self::Named(name),
            FfiConflictSideLabel::Applied => Self::Applied,
            FfiConflictSideLabel::NoHead => Self::NoHead,
        }
    }
}

/// 恢复冲突文件版本操作目标的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiConflictRestoreKind {
    /// 重新生成未合并冲突标记，保留作用对象的名称或计数供显示。
    Unmerged {
        /// 受影响条目名称。
        item_name: Option<String>,

        /// 受影响条目数量。
        count: u64,
    },

    /// 恢复为我方或对方版本。
    Version {
        /// 我方或对方来源标识。
        side: FfiConflictSideLabel,
    },

    /// 恢复为共同祖先版本。
    Ancestor,
}

impl From<ConflictRestoreKind> for FfiConflictRestoreKind {
    fn from(kind: ConflictRestoreKind) -> Self {
        match kind {
            ConflictRestoreKind::Unmerged { item_name, count } => Self::Unmerged {
                item_name,
                count: count as u64,
            },
            ConflictRestoreKind::Version(side) => Self::Version { side: side.into() },
            ConflictRestoreKind::Ancestor => Self::Ancestor,
        }
    }
}

impl From<FfiConflictRestoreKind> for ConflictRestoreKind {
    fn from(kind: FfiConflictRestoreKind) -> Self {
        match kind {
            FfiConflictRestoreKind::Unmerged { item_name, count } => Self::Unmerged {
                item_name,
                count: usize::try_from(count).unwrap_or(usize::MAX),
            },
            FfiConflictRestoreKind::Version { side } => Self::Version(side.into()),
            FfiConflictRestoreKind::Ancestor => Self::Ancestor,
        }
    }
}

/// 工作区写入操作种类的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiWorkingCopyOperationKind {
    /// 暂存文件。
    Stage,

    /// 取消暂存文件。
    Unstage,

    /// 丢弃改动。
    Discard,

    /// 丢弃所选块。
    DiscardChunk,

    /// 丢弃单行。
    DiscardLine,

    /// 丢弃多行。
    DiscardLines,

    /// 暂存整块。
    StageChunk,

    /// 暂存单行。
    StageLine,

    /// 暂存多行。
    StageLines,

    /// 取消暂存整块。
    UnstageChunk,

    /// 取消暂存单行。
    UnstageLine,

    /// 取消暂存多行。
    UnstageLines,

    /// 新建提交。
    Commit,

    /// 修补上次提交。
    Amend,

    /// 继续进行中的操作。
    ContinueOperation,

    /// 中止进行中的操作。
    AbortOperation,

    /// 跳过当前冲突提交。
    SkipOperation,

    /// 按指定一侧版本解决冲突。
    ResolveConflict {
        /// 来源侧标识。
        side: FfiConflictSideLabel,
    },

    /// 恢复冲突文件的指定版本或重新生成冲突标记。
    RestoreConflict {
        /// 恢复目标种类。
        restore: FfiConflictRestoreKind,
    },
}

impl From<WorkingCopyOperationKind> for FfiWorkingCopyOperationKind {
    fn from(kind: WorkingCopyOperationKind) -> Self {
        match kind {
            WorkingCopyOperationKind::Stage => Self::Stage,
            WorkingCopyOperationKind::Unstage => Self::Unstage,
            WorkingCopyOperationKind::Discard => Self::Discard,
            WorkingCopyOperationKind::DiscardChunk => Self::DiscardChunk,
            WorkingCopyOperationKind::DiscardLine => Self::DiscardLine,
            WorkingCopyOperationKind::DiscardLines => Self::DiscardLines,
            WorkingCopyOperationKind::StageChunk => Self::StageChunk,
            WorkingCopyOperationKind::StageLine => Self::StageLine,
            WorkingCopyOperationKind::StageLines => Self::StageLines,
            WorkingCopyOperationKind::UnstageChunk => Self::UnstageChunk,
            WorkingCopyOperationKind::UnstageLine => Self::UnstageLine,
            WorkingCopyOperationKind::UnstageLines => Self::UnstageLines,
            WorkingCopyOperationKind::Commit => Self::Commit,
            WorkingCopyOperationKind::Amend => Self::Amend,
            WorkingCopyOperationKind::ContinueOperation => Self::ContinueOperation,
            WorkingCopyOperationKind::AbortOperation => Self::AbortOperation,
            WorkingCopyOperationKind::SkipOperation => Self::SkipOperation,
            WorkingCopyOperationKind::ResolveConflict(side) => {
                Self::ResolveConflict { side: side.into() }
            }
            WorkingCopyOperationKind::RestoreConflict(restore) => Self::RestoreConflict {
                restore: restore.into(),
            },
        }
    }
}

impl From<FfiWorkingCopyOperationKind> for WorkingCopyOperationKind {
    fn from(kind: FfiWorkingCopyOperationKind) -> Self {
        match kind {
            FfiWorkingCopyOperationKind::Stage => Self::Stage,
            FfiWorkingCopyOperationKind::Unstage => Self::Unstage,
            FfiWorkingCopyOperationKind::Discard => Self::Discard,
            FfiWorkingCopyOperationKind::DiscardChunk => Self::DiscardChunk,
            FfiWorkingCopyOperationKind::DiscardLine => Self::DiscardLine,
            FfiWorkingCopyOperationKind::DiscardLines => Self::DiscardLines,
            FfiWorkingCopyOperationKind::StageChunk => Self::StageChunk,
            FfiWorkingCopyOperationKind::StageLine => Self::StageLine,
            FfiWorkingCopyOperationKind::StageLines => Self::StageLines,
            FfiWorkingCopyOperationKind::UnstageChunk => Self::UnstageChunk,
            FfiWorkingCopyOperationKind::UnstageLine => Self::UnstageLine,
            FfiWorkingCopyOperationKind::UnstageLines => Self::UnstageLines,
            FfiWorkingCopyOperationKind::Commit => Self::Commit,
            FfiWorkingCopyOperationKind::Amend => Self::Amend,
            FfiWorkingCopyOperationKind::ContinueOperation => Self::ContinueOperation,
            FfiWorkingCopyOperationKind::AbortOperation => Self::AbortOperation,
            FfiWorkingCopyOperationKind::SkipOperation => Self::SkipOperation,
            FfiWorkingCopyOperationKind::ResolveConflict { side } => {
                Self::ResolveConflict(side.into())
            }
            FfiWorkingCopyOperationKind::RestoreConflict { restore } => {
                Self::RestoreConflict(restore.into())
            }
        }
    }
}

/// 工作区文件级操作与导出种类的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFileOperationKind {
    /// 停止跟踪文件。
    Untrack,

    /// 移入废纸篓。
    Trash,

    /// 永久删除文件。
    Delete,

    /// 移动或重命名文件。
    Move,

    /// 恢复文件到指定版本。
    Revert,

    /// 加入 `.gitignore`。
    Ignore,

    /// 加入 `.git/info/exclude`。
    Exclude,

    /// 设置 assume-unchanged 标记。
    SetAssumeUnchanged,

    /// 取消 assume-unchanged 标记。
    UnsetAssumeUnchanged,

    /// 应用补丁。
    ApplyPatch,

    /// 恢复提交中的文件。
    RestoreFile,

    /// 导出提交补丁。
    FormatPatch,

    /// 导出文件。
    ExportFiles,

    /// 创建归档包。
    CreateArchive,

    /// 用外部编辑器打开仓库文件。
    OpenInEditor,

    /// 将外部编辑器的临时副本写回服务器仓库。
    SaveCopy {
        /// 写回的文件名。
        file_name: String,
    },
}

impl From<FileOperationKind> for FfiFileOperationKind {
    fn from(kind: FileOperationKind) -> Self {
        match kind {
            FileOperationKind::Untrack => Self::Untrack,
            FileOperationKind::Trash => Self::Trash,
            FileOperationKind::Delete => Self::Delete,
            FileOperationKind::Move => Self::Move,
            FileOperationKind::Revert => Self::Revert,
            FileOperationKind::Ignore => Self::Ignore,
            FileOperationKind::Exclude => Self::Exclude,
            FileOperationKind::SetAssumeUnchanged => Self::SetAssumeUnchanged,
            FileOperationKind::UnsetAssumeUnchanged => Self::UnsetAssumeUnchanged,
            FileOperationKind::ApplyPatch => Self::ApplyPatch,
            FileOperationKind::RestoreFile => Self::RestoreFile,
            FileOperationKind::FormatPatch => Self::FormatPatch,
            FileOperationKind::ExportFiles => Self::ExportFiles,
            FileOperationKind::CreateArchive => Self::CreateArchive,
            FileOperationKind::OpenInEditor => Self::OpenInEditor,
            FileOperationKind::SaveCopy { file_name } => Self::SaveCopy { file_name },
        }
    }
}

impl From<FfiFileOperationKind> for FileOperationKind {
    fn from(kind: FfiFileOperationKind) -> Self {
        match kind {
            FfiFileOperationKind::Untrack => Self::Untrack,
            FfiFileOperationKind::Trash => Self::Trash,
            FfiFileOperationKind::Delete => Self::Delete,
            FfiFileOperationKind::Move => Self::Move,
            FfiFileOperationKind::Revert => Self::Revert,
            FfiFileOperationKind::Ignore => Self::Ignore,
            FfiFileOperationKind::Exclude => Self::Exclude,
            FfiFileOperationKind::SetAssumeUnchanged => Self::SetAssumeUnchanged,
            FfiFileOperationKind::UnsetAssumeUnchanged => Self::UnsetAssumeUnchanged,
            FfiFileOperationKind::ApplyPatch => Self::ApplyPatch,
            FfiFileOperationKind::RestoreFile => Self::RestoreFile,
            FfiFileOperationKind::FormatPatch => Self::FormatPatch,
            FfiFileOperationKind::ExportFiles => Self::ExportFiles,
            FfiFileOperationKind::CreateArchive => Self::CreateArchive,
            FfiFileOperationKind::OpenInEditor => Self::OpenInEditor,
            FfiFileOperationKind::SaveCopy { file_name } => Self::SaveCopy { file_name },
        }
    }
}

/// 分支管理与分支整理操作种类的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiBranchOperationKind {
    /// 新建分支。
    Create,

    /// 跟踪远端分支。
    Track,

    /// 检出具名分支。
    CheckoutNamed {
        /// 目标分支名。
        name: String,
    },

    /// 快进具名分支。
    FastForward {
        /// 目标分支名。
        name: String,
    },

    /// 设置上游跟踪分支。
    SetTracking,

    /// 移除上游跟踪分支。
    RemoveTracking,

    /// 设置父分支。
    SetParent,

    /// 移除父分支。
    RemoveParent,

    /// 删除单个分支。
    Delete,

    /// 删除多个分支。
    DeleteMultiple,

    /// 删除单个远端分支。
    DeleteRemote,

    /// 删除多个远端分支。
    DeleteRemoteMultiple,

    /// 重命名分支。
    Rename,

    /// 重命名远端分支。
    RenameRemote,

    /// 固定分支。
    Pin,

    /// 取消固定分支。
    Unpin,

    /// 归档分支。
    Archive,

    /// 取消归档分支。
    Unarchive,

    /// 自动归档分支。
    AutoArchive,

    /// 设置跳过自动归档。
    SkipAutoArchive,

    /// 标记为已审查。
    MarkReviewed,

    /// 更新分支。
    UpdateBranch,

    /// 解决分支冲突。
    ResolveConflicts,
}

impl From<BranchOperationKind> for FfiBranchOperationKind {
    fn from(kind: BranchOperationKind) -> Self {
        match kind {
            BranchOperationKind::Create => Self::Create,
            BranchOperationKind::Track => Self::Track,
            BranchOperationKind::CheckoutNamed(name) => Self::CheckoutNamed { name },
            BranchOperationKind::FastForward(name) => Self::FastForward { name },
            BranchOperationKind::SetTracking => Self::SetTracking,
            BranchOperationKind::RemoveTracking => Self::RemoveTracking,
            BranchOperationKind::SetParent => Self::SetParent,
            BranchOperationKind::RemoveParent => Self::RemoveParent,
            BranchOperationKind::Delete => Self::Delete,
            BranchOperationKind::DeleteMultiple => Self::DeleteMultiple,
            BranchOperationKind::DeleteRemote => Self::DeleteRemote,
            BranchOperationKind::DeleteRemoteMultiple => Self::DeleteRemoteMultiple,
            BranchOperationKind::Rename => Self::Rename,
            BranchOperationKind::RenameRemote => Self::RenameRemote,
            BranchOperationKind::Pin => Self::Pin,
            BranchOperationKind::Unpin => Self::Unpin,
            BranchOperationKind::Archive => Self::Archive,
            BranchOperationKind::Unarchive => Self::Unarchive,
            BranchOperationKind::AutoArchive => Self::AutoArchive,
            BranchOperationKind::SkipAutoArchive => Self::SkipAutoArchive,
            BranchOperationKind::MarkReviewed => Self::MarkReviewed,
            BranchOperationKind::UpdateBranch => Self::UpdateBranch,
            BranchOperationKind::ResolveConflicts => Self::ResolveConflicts,
        }
    }
}

impl From<FfiBranchOperationKind> for BranchOperationKind {
    fn from(kind: FfiBranchOperationKind) -> Self {
        match kind {
            FfiBranchOperationKind::Create => Self::Create,
            FfiBranchOperationKind::Track => Self::Track,
            FfiBranchOperationKind::CheckoutNamed { name } => Self::CheckoutNamed(name),
            FfiBranchOperationKind::FastForward { name } => Self::FastForward(name),
            FfiBranchOperationKind::SetTracking => Self::SetTracking,
            FfiBranchOperationKind::RemoveTracking => Self::RemoveTracking,
            FfiBranchOperationKind::SetParent => Self::SetParent,
            FfiBranchOperationKind::RemoveParent => Self::RemoveParent,
            FfiBranchOperationKind::Delete => Self::Delete,
            FfiBranchOperationKind::DeleteMultiple => Self::DeleteMultiple,
            FfiBranchOperationKind::DeleteRemote => Self::DeleteRemote,
            FfiBranchOperationKind::DeleteRemoteMultiple => Self::DeleteRemoteMultiple,
            FfiBranchOperationKind::Rename => Self::Rename,
            FfiBranchOperationKind::RenameRemote => Self::RenameRemote,
            FfiBranchOperationKind::Pin => Self::Pin,
            FfiBranchOperationKind::Unpin => Self::Unpin,
            FfiBranchOperationKind::Archive => Self::Archive,
            FfiBranchOperationKind::Unarchive => Self::Unarchive,
            FfiBranchOperationKind::AutoArchive => Self::AutoArchive,
            FfiBranchOperationKind::SkipAutoArchive => Self::SkipAutoArchive,
            FfiBranchOperationKind::MarkReviewed => Self::MarkReviewed,
            FfiBranchOperationKind::UpdateBranch => Self::UpdateBranch,
            FfiBranchOperationKind::ResolveConflicts => Self::ResolveConflicts,
        }
    }
}

/// 标签管理操作种类的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiTagOperationKind {
    /// 新建标签。
    Create,

    /// 发布单个标签。
    Publish,

    /// 删除单个标签。
    Delete,

    /// 删除多个标签。
    DeleteMultiple,

    /// 推送全部标签到指定远端。
    PushAll {
        /// 目标远端名。
        remote: String,
    },
}

impl From<TagOperationKind> for FfiTagOperationKind {
    fn from(kind: TagOperationKind) -> Self {
        match kind {
            TagOperationKind::Create => Self::Create,
            TagOperationKind::Publish => Self::Publish,
            TagOperationKind::Delete => Self::Delete,
            TagOperationKind::DeleteMultiple => Self::DeleteMultiple,
            TagOperationKind::PushAll { remote } => Self::PushAll { remote },
        }
    }
}

impl From<FfiTagOperationKind> for TagOperationKind {
    fn from(kind: FfiTagOperationKind) -> Self {
        match kind {
            FfiTagOperationKind::Create => Self::Create,
            FfiTagOperationKind::Publish => Self::Publish,
            FfiTagOperationKind::Delete => Self::Delete,
            FfiTagOperationKind::DeleteMultiple => Self::DeleteMultiple,
            FfiTagOperationKind::PushAll { remote } => Self::PushAll { remote },
        }
    }
}

/// 远端配置管理操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRemoteOperationKind {
    /// 添加远端。
    Add,

    /// 重命名远端。
    Rename,

    /// 删除单个远端。
    Remove,

    /// 删除多个远端。
    RemoveMultiple,

    /// 修改 fetch 地址。
    EditFetchUrl,

    /// 修改 push 地址。
    EditPushUrl,

    /// 清除独立 push 地址。
    UnsetPushUrl,

    /// 添加 fetch refspec。
    AddFetchRefspec,

    /// 添加 push refspec。
    AddPushRefspec,

    /// 修改 fetch refspec。
    EditFetchRefspec,

    /// 修改 push refspec。
    EditPushRefspec,

    /// 删除 fetch refspec。
    DeleteFetchRefspec,

    /// 删除 push refspec。
    DeletePushRefspec,

    /// 切换是否跳过全部获取。
    SkipFetchAll,
}

impl From<RemoteOperationKind> for FfiRemoteOperationKind {
    fn from(kind: RemoteOperationKind) -> Self {
        match kind {
            RemoteOperationKind::Add => Self::Add,
            RemoteOperationKind::Rename => Self::Rename,
            RemoteOperationKind::Remove => Self::Remove,
            RemoteOperationKind::RemoveMultiple => Self::RemoveMultiple,
            RemoteOperationKind::EditFetchUrl => Self::EditFetchUrl,
            RemoteOperationKind::EditPushUrl => Self::EditPushUrl,
            RemoteOperationKind::UnsetPushUrl => Self::UnsetPushUrl,
            RemoteOperationKind::AddFetchRefspec => Self::AddFetchRefspec,
            RemoteOperationKind::AddPushRefspec => Self::AddPushRefspec,
            RemoteOperationKind::EditFetchRefspec => Self::EditFetchRefspec,
            RemoteOperationKind::EditPushRefspec => Self::EditPushRefspec,
            RemoteOperationKind::DeleteFetchRefspec => Self::DeleteFetchRefspec,
            RemoteOperationKind::DeletePushRefspec => Self::DeletePushRefspec,
            RemoteOperationKind::SkipFetchAll => Self::SkipFetchAll,
        }
    }
}

impl From<FfiRemoteOperationKind> for RemoteOperationKind {
    fn from(kind: FfiRemoteOperationKind) -> Self {
        match kind {
            FfiRemoteOperationKind::Add => Self::Add,
            FfiRemoteOperationKind::Rename => Self::Rename,
            FfiRemoteOperationKind::Remove => Self::Remove,
            FfiRemoteOperationKind::RemoveMultiple => Self::RemoveMultiple,
            FfiRemoteOperationKind::EditFetchUrl => Self::EditFetchUrl,
            FfiRemoteOperationKind::EditPushUrl => Self::EditPushUrl,
            FfiRemoteOperationKind::UnsetPushUrl => Self::UnsetPushUrl,
            FfiRemoteOperationKind::AddFetchRefspec => Self::AddFetchRefspec,
            FfiRemoteOperationKind::AddPushRefspec => Self::AddPushRefspec,
            FfiRemoteOperationKind::EditFetchRefspec => Self::EditFetchRefspec,
            FfiRemoteOperationKind::EditPushRefspec => Self::EditPushRefspec,
            FfiRemoteOperationKind::DeleteFetchRefspec => Self::DeleteFetchRefspec,
            FfiRemoteOperationKind::DeletePushRefspec => Self::DeletePushRefspec,
            FfiRemoteOperationKind::SkipFetchAll => Self::SkipFetchAll,
        }
    }
}

/// 同步、获取、拉取、推送、合并与变基操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSyncOperationKind {
    /// 获取。
    Fetch,

    /// 快速获取。
    QuickFetch,

    /// 自动获取。
    AutoFetch,

    /// 拉取。
    Pull,

    /// 快速拉取。
    QuickPull,

    /// 推送分支。
    Push,

    /// 推送当前 HEAD 分支。
    PushHead,

    /// 快速推送。
    QuickPush,

    /// 强推。
    ForcePush,

    /// 推送指定版本到目标引用。
    PushRevision,

    /// 发布分支。
    PublishBranch,

    /// 同步。
    Sync,

    /// 合并。
    Merge,

    /// 快速合并。
    QuickMerge,

    /// 变基当前分支。
    RebaseHead,

    /// 快速变基。
    QuickRebase,
}

impl From<SyncOperationKind> for FfiSyncOperationKind {
    fn from(kind: SyncOperationKind) -> Self {
        match kind {
            SyncOperationKind::Fetch => Self::Fetch,
            SyncOperationKind::QuickFetch => Self::QuickFetch,
            SyncOperationKind::AutoFetch => Self::AutoFetch,
            SyncOperationKind::Pull => Self::Pull,
            SyncOperationKind::QuickPull => Self::QuickPull,
            SyncOperationKind::Push => Self::Push,
            SyncOperationKind::PushHead => Self::PushHead,
            SyncOperationKind::QuickPush => Self::QuickPush,
            SyncOperationKind::ForcePush => Self::ForcePush,
            SyncOperationKind::PushRevision => Self::PushRevision,
            SyncOperationKind::PublishBranch => Self::PublishBranch,
            SyncOperationKind::Sync => Self::Sync,
            SyncOperationKind::Merge => Self::Merge,
            SyncOperationKind::QuickMerge => Self::QuickMerge,
            SyncOperationKind::RebaseHead => Self::RebaseHead,
            SyncOperationKind::QuickRebase => Self::QuickRebase,
        }
    }
}

impl From<FfiSyncOperationKind> for SyncOperationKind {
    fn from(kind: FfiSyncOperationKind) -> Self {
        match kind {
            FfiSyncOperationKind::Fetch => Self::Fetch,
            FfiSyncOperationKind::QuickFetch => Self::QuickFetch,
            FfiSyncOperationKind::AutoFetch => Self::AutoFetch,
            FfiSyncOperationKind::Pull => Self::Pull,
            FfiSyncOperationKind::QuickPull => Self::QuickPull,
            FfiSyncOperationKind::Push => Self::Push,
            FfiSyncOperationKind::PushHead => Self::PushHead,
            FfiSyncOperationKind::QuickPush => Self::QuickPush,
            FfiSyncOperationKind::ForcePush => Self::ForcePush,
            FfiSyncOperationKind::PushRevision => Self::PushRevision,
            FfiSyncOperationKind::PublishBranch => Self::PublishBranch,
            FfiSyncOperationKind::Sync => Self::Sync,
            FfiSyncOperationKind::Merge => Self::Merge,
            FfiSyncOperationKind::QuickMerge => Self::QuickMerge,
            FfiSyncOperationKind::RebaseHead => Self::RebaseHead,
            FfiSyncOperationKind::QuickRebase => Self::QuickRebase,
        }
    }
}

/// SVN 操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSvnOperation {
    /// 更新跟踪引用。
    Fetch,

    /// 从 SVN 更新当前分支。
    Update,

    /// 把本地提交发布到 SVN。
    Publish,

    /// 核对一次未结束的发布。
    Verify,
}

impl From<SvnOperation> for FfiSvnOperation {
    fn from(op: SvnOperation) -> Self {
        match op {
            SvnOperation::Fetch => Self::Fetch,
            SvnOperation::Update => Self::Update,
            SvnOperation::Publish => Self::Publish,
            SvnOperation::Verify => Self::Verify,
        }
    }
}

impl From<FfiSvnOperation> for SvnOperation {
    fn from(op: FfiSvnOperation) -> Self {
        match op {
            FfiSvnOperation::Fetch => Self::Fetch,
            FfiSvnOperation::Update => Self::Update,
            FfiSvnOperation::Publish => Self::Publish,
            FfiSvnOperation::Verify => Self::Verify,
        }
    }
}

/// 历史改写与 Reflog 操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRewriteOperationKind {
    /// 反转提交。
    Revert,

    /// 摘取提交。
    CherryPick,

    /// 重置当前分支。
    Reset,

    /// 检出版本。
    Checkout,

    /// 变基到指定目标。
    RebaseOnto,

    /// 压缩提交。
    Squash,

    /// Fixup 提交。
    Fixup,

    /// 编辑提交。
    Edit,

    /// 改写提交信息。
    Reword,

    /// 修补历史提交。
    Amend,

    /// 丢弃提交。
    Drop,

    /// 移动提交。
    Move,

    /// 自动压缩提交。
    Autosquash,

    /// 从 Reflog 恢复提交。
    RestoreReflog,
}

impl From<RewriteOperationKind> for FfiRewriteOperationKind {
    fn from(kind: RewriteOperationKind) -> Self {
        match kind {
            RewriteOperationKind::Revert => Self::Revert,
            RewriteOperationKind::CherryPick => Self::CherryPick,
            RewriteOperationKind::Reset => Self::Reset,
            RewriteOperationKind::Checkout => Self::Checkout,
            RewriteOperationKind::RebaseOnto => Self::RebaseOnto,
            RewriteOperationKind::Squash => Self::Squash,
            RewriteOperationKind::Fixup => Self::Fixup,
            RewriteOperationKind::Edit => Self::Edit,
            RewriteOperationKind::Reword => Self::Reword,
            RewriteOperationKind::Amend => Self::Amend,
            RewriteOperationKind::Drop => Self::Drop,
            RewriteOperationKind::Move => Self::Move,
            RewriteOperationKind::Autosquash => Self::Autosquash,
            RewriteOperationKind::RestoreReflog => Self::RestoreReflog,
        }
    }
}

impl From<FfiRewriteOperationKind> for RewriteOperationKind {
    fn from(kind: FfiRewriteOperationKind) -> Self {
        match kind {
            FfiRewriteOperationKind::Revert => Self::Revert,
            FfiRewriteOperationKind::CherryPick => Self::CherryPick,
            FfiRewriteOperationKind::Reset => Self::Reset,
            FfiRewriteOperationKind::Checkout => Self::Checkout,
            FfiRewriteOperationKind::RebaseOnto => Self::RebaseOnto,
            FfiRewriteOperationKind::Squash => Self::Squash,
            FfiRewriteOperationKind::Fixup => Self::Fixup,
            FfiRewriteOperationKind::Edit => Self::Edit,
            FfiRewriteOperationKind::Reword => Self::Reword,
            FfiRewriteOperationKind::Amend => Self::Amend,
            FfiRewriteOperationKind::Drop => Self::Drop,
            FfiRewriteOperationKind::Move => Self::Move,
            FfiRewriteOperationKind::Autosquash => Self::Autosquash,
            FfiRewriteOperationKind::RestoreReflog => Self::RestoreReflog,
        }
    }
}

/// 储藏操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiStashOperationKind {
    /// 保存储藏。
    Save,

    /// 创建工作区快照储藏。
    Snapshot,

    /// 应用储藏。
    Apply,

    /// 应用储藏中的单个文件。
    ApplyFile,

    /// 删除单个储藏。
    Delete,

    /// 删除多个储藏。
    DeleteMultiple,
}

impl From<StashOperationKind> for FfiStashOperationKind {
    fn from(kind: StashOperationKind) -> Self {
        match kind {
            StashOperationKind::Save => Self::Save,
            StashOperationKind::Snapshot => Self::Snapshot,
            StashOperationKind::Apply => Self::Apply,
            StashOperationKind::ApplyFile => Self::ApplyFile,
            StashOperationKind::Delete => Self::Delete,
            StashOperationKind::DeleteMultiple => Self::DeleteMultiple,
        }
    }
}

impl From<FfiStashOperationKind> for StashOperationKind {
    fn from(kind: FfiStashOperationKind) -> Self {
        match kind {
            FfiStashOperationKind::Save => Self::Save,
            FfiStashOperationKind::Snapshot => Self::Snapshot,
            FfiStashOperationKind::Apply => Self::Apply,
            FfiStashOperationKind::ApplyFile => Self::ApplyFile,
            FfiStashOperationKind::Delete => Self::Delete,
            FfiStashOperationKind::DeleteMultiple => Self::DeleteMultiple,
        }
    }
}

/// 子模块管理操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSubmoduleOperationKind {
    /// 添加子模块。
    Add,

    /// 获取单个子模块。
    Fetch,

    /// 获取全部子模块。
    FetchAll,

    /// 更新单个子模块。
    Update,

    /// 更新全部子模块。
    UpdateAll,

    /// 初始化子模块。
    Initialize,

    /// 同步子模块地址。
    Synchronize,

    /// 修改子模块地址。
    EditUrl,

    /// 设置或清除子模块 fetch 递归选项。
    SetFetchMode {
        /// 是否为清除配置。
        is_unset: bool,
    },

    /// 设置或清除子模块忽略选项。
    SetIgnoreMode {
        /// 是否为清除配置。
        is_unset: bool,
    },

    /// 设置或清除子模块更新策略。
    SetUpdateStrategy {
        /// 是否为清除配置。
        is_unset: bool,
    },

    /// 检出子模块指定版本。
    CheckoutRevision,

    /// 移动子模块。
    Move,

    /// 重命名子模块。
    Rename,

    /// 删除子模块。
    Delete,

    /// 修复子模块。
    Repair,
}

impl From<SubmoduleOperationKind> for FfiSubmoduleOperationKind {
    fn from(kind: SubmoduleOperationKind) -> Self {
        match kind {
            SubmoduleOperationKind::Add => Self::Add,
            SubmoduleOperationKind::Fetch => Self::Fetch,
            SubmoduleOperationKind::FetchAll => Self::FetchAll,
            SubmoduleOperationKind::Update => Self::Update,
            SubmoduleOperationKind::UpdateAll => Self::UpdateAll,
            SubmoduleOperationKind::Initialize => Self::Initialize,
            SubmoduleOperationKind::Synchronize => Self::Synchronize,
            SubmoduleOperationKind::EditUrl => Self::EditUrl,
            SubmoduleOperationKind::SetFetchMode { is_unset } => Self::SetFetchMode { is_unset },
            SubmoduleOperationKind::SetIgnoreMode { is_unset } => Self::SetIgnoreMode { is_unset },
            SubmoduleOperationKind::SetUpdateStrategy { is_unset } => {
                Self::SetUpdateStrategy { is_unset }
            }
            SubmoduleOperationKind::CheckoutRevision => Self::CheckoutRevision,
            SubmoduleOperationKind::Move => Self::Move,
            SubmoduleOperationKind::Rename => Self::Rename,
            SubmoduleOperationKind::Delete => Self::Delete,
            SubmoduleOperationKind::Repair => Self::Repair,
        }
    }
}

impl From<FfiSubmoduleOperationKind> for SubmoduleOperationKind {
    fn from(kind: FfiSubmoduleOperationKind) -> Self {
        match kind {
            FfiSubmoduleOperationKind::Add => Self::Add,
            FfiSubmoduleOperationKind::Fetch => Self::Fetch,
            FfiSubmoduleOperationKind::FetchAll => Self::FetchAll,
            FfiSubmoduleOperationKind::Update => Self::Update,
            FfiSubmoduleOperationKind::UpdateAll => Self::UpdateAll,
            FfiSubmoduleOperationKind::Initialize => Self::Initialize,
            FfiSubmoduleOperationKind::Synchronize => Self::Synchronize,
            FfiSubmoduleOperationKind::EditUrl => Self::EditUrl,
            FfiSubmoduleOperationKind::SetFetchMode { is_unset } => Self::SetFetchMode { is_unset },
            FfiSubmoduleOperationKind::SetIgnoreMode { is_unset } => {
                Self::SetIgnoreMode { is_unset }
            }
            FfiSubmoduleOperationKind::SetUpdateStrategy { is_unset } => {
                Self::SetUpdateStrategy { is_unset }
            }
            FfiSubmoduleOperationKind::CheckoutRevision => Self::CheckoutRevision,
            FfiSubmoduleOperationKind::Move => Self::Move,
            FfiSubmoduleOperationKind::Rename => Self::Rename,
            FfiSubmoduleOperationKind::Delete => Self::Delete,
            FfiSubmoduleOperationKind::Repair => Self::Repair,
        }
    }
}

/// 工作树管理操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiWorktreeOperationKind {
    /// 添加工作树。
    Add,

    /// 移动工作树。
    Move,

    /// 删除工作树。
    Remove,

    /// 修复工作树。
    Repair,
}

impl From<WorktreeOperationKind> for FfiWorktreeOperationKind {
    fn from(kind: WorktreeOperationKind) -> Self {
        match kind {
            WorktreeOperationKind::Add => Self::Add,
            WorktreeOperationKind::Move => Self::Move,
            WorktreeOperationKind::Remove => Self::Remove,
            WorktreeOperationKind::Repair => Self::Repair,
        }
    }
}

impl From<FfiWorktreeOperationKind> for WorktreeOperationKind {
    fn from(kind: FfiWorktreeOperationKind) -> Self {
        match kind {
            FfiWorktreeOperationKind::Add => Self::Add,
            FfiWorktreeOperationKind::Move => Self::Move,
            FfiWorktreeOperationKind::Remove => Self::Remove,
            FfiWorktreeOperationKind::Repair => Self::Repair,
        }
    }
}

/// Git LFS 操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiLfsOperationKind {
    /// 启用 Git LFS。
    Enable,

    /// 更新 Git LFS 钩子。
    Update,

    /// 跟踪 LFS 模式。
    Track,

    /// 移除 LFS 跟踪模式。
    Remove,

    /// 获取 LFS 对象。
    Fetch,

    /// 拉取 LFS 对象。
    Pull,

    /// 推送 LFS 对象。
    Push,
}

impl From<LfsOperationKind> for FfiLfsOperationKind {
    fn from(kind: LfsOperationKind) -> Self {
        match kind {
            LfsOperationKind::Enable => Self::Enable,
            LfsOperationKind::Update => Self::Update,
            LfsOperationKind::Track => Self::Track,
            LfsOperationKind::Remove => Self::Remove,
            LfsOperationKind::Fetch => Self::Fetch,
            LfsOperationKind::Pull => Self::Pull,
            LfsOperationKind::Push => Self::Push,
        }
    }
}

impl From<FfiLfsOperationKind> for LfsOperationKind {
    fn from(kind: FfiLfsOperationKind) -> Self {
        match kind {
            FfiLfsOperationKind::Enable => Self::Enable,
            FfiLfsOperationKind::Update => Self::Update,
            FfiLfsOperationKind::Track => Self::Track,
            FfiLfsOperationKind::Remove => Self::Remove,
            FfiLfsOperationKind::Fetch => Self::Fetch,
            FfiLfsOperationKind::Pull => Self::Pull,
            FfiLfsOperationKind::Push => Self::Push,
        }
    }
}

/// 仓库设置、提交身份与外部工具操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSettingsOperationKind {
    /// 写入仓库本地配置或描述。
    Write,

    /// 编辑仓库描述。
    EditDescription,

    /// 编辑仓库本地提交身份。
    EditIdentity,

    /// 清除仓库本地提交身份。
    ClearIdentity,

    /// 应用提交身份档案。
    ApplyProfile,

    /// 设置全局提交人身份。
    SetGlobalUser,

    /// 打开外部合并工具。
    OpenMergeTool,
}

impl From<SettingsOperationKind> for FfiSettingsOperationKind {
    fn from(kind: SettingsOperationKind) -> Self {
        match kind {
            SettingsOperationKind::Write => Self::Write,
            SettingsOperationKind::EditDescription => Self::EditDescription,
            SettingsOperationKind::EditIdentity => Self::EditIdentity,
            SettingsOperationKind::ClearIdentity => Self::ClearIdentity,
            SettingsOperationKind::ApplyProfile => Self::ApplyProfile,
            SettingsOperationKind::SetGlobalUser => Self::SetGlobalUser,
            SettingsOperationKind::OpenMergeTool => Self::OpenMergeTool,
        }
    }
}

impl From<FfiSettingsOperationKind> for SettingsOperationKind {
    fn from(kind: FfiSettingsOperationKind) -> Self {
        match kind {
            FfiSettingsOperationKind::Write => Self::Write,
            FfiSettingsOperationKind::EditDescription => Self::EditDescription,
            FfiSettingsOperationKind::EditIdentity => Self::EditIdentity,
            FfiSettingsOperationKind::ClearIdentity => Self::ClearIdentity,
            FfiSettingsOperationKind::ApplyProfile => Self::ApplyProfile,
            FfiSettingsOperationKind::SetGlobalUser => Self::SetGlobalUser,
            FfiSettingsOperationKind::OpenMergeTool => Self::OpenMergeTool,
        }
    }
}

/// 按托管服务术语命名的请求操作种类的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPullRequestOperationKind {
    /// 加载请求列表。
    Load,

    /// 加载单个请求详情。
    LoadDetail,

    /// 创建请求。
    Create {
        /// 托管服务实例（可选）。
        instance: Option<FfiHostingInstance>,
    },

    /// 编辑请求。
    Edit {
        /// 托管服务实例。
        instance: FfiHostingInstance,

        /// 请求引用标识。
        reference: String,
    },

    /// 发表评论。
    Comment {
        /// 托管服务实例。
        instance: FfiHostingInstance,
    },

    /// 编辑评论。
    EditComment,

    /// 回复评论。
    ReplyComment,

    /// 删除评论。
    DeleteComment {
        /// 托管服务实例。
        instance: FfiHostingInstance,
    },

    /// 编辑描述。
    EditDescription,

    /// 编辑标题。
    EditTitle,

    /// 关闭请求。
    Close {
        /// 托管服务实例。
        instance: FfiHostingInstance,
    },

    /// 合并 / 接受请求。
    Accept {
        /// 托管服务实例。
        instance: FfiHostingInstance,
    },

    /// 取回请求源分支提交。
    FetchHead {
        /// 源分支引用标识。
        reference: String,
    },

    /// 检出请求到本地分支。
    Checkout,
}

impl From<PullRequestOperationKind> for FfiPullRequestOperationKind {
    fn from(kind: PullRequestOperationKind) -> Self {
        match kind {
            PullRequestOperationKind::Load => Self::Load,
            PullRequestOperationKind::LoadDetail => Self::LoadDetail,
            PullRequestOperationKind::Create { instance } => Self::Create {
                instance: instance.map(Into::into),
            },
            PullRequestOperationKind::Edit {
                instance,
                reference,
            } => Self::Edit {
                instance: instance.into(),
                reference,
            },
            PullRequestOperationKind::Comment { instance } => Self::Comment {
                instance: instance.into(),
            },
            PullRequestOperationKind::EditComment => Self::EditComment,
            PullRequestOperationKind::ReplyComment => Self::ReplyComment,
            PullRequestOperationKind::DeleteComment { instance } => Self::DeleteComment {
                instance: instance.into(),
            },
            PullRequestOperationKind::EditDescription => Self::EditDescription,
            PullRequestOperationKind::EditTitle => Self::EditTitle,
            PullRequestOperationKind::Close { instance } => Self::Close {
                instance: instance.into(),
            },
            PullRequestOperationKind::Accept { instance } => Self::Accept {
                instance: instance.into(),
            },
            PullRequestOperationKind::FetchHead { reference } => Self::FetchHead { reference },
            PullRequestOperationKind::Checkout => Self::Checkout,
        }
    }
}

impl From<FfiPullRequestOperationKind> for PullRequestOperationKind {
    fn from(kind: FfiPullRequestOperationKind) -> Self {
        match kind {
            FfiPullRequestOperationKind::Load => Self::Load,
            FfiPullRequestOperationKind::LoadDetail => Self::LoadDetail,
            FfiPullRequestOperationKind::Create { instance } => Self::Create {
                instance: instance.map(Into::into),
            },
            FfiPullRequestOperationKind::Edit {
                instance,
                reference,
            } => Self::Edit {
                instance: instance.into(),
                reference,
            },
            FfiPullRequestOperationKind::Comment { instance } => Self::Comment {
                instance: instance.into(),
            },
            FfiPullRequestOperationKind::EditComment => Self::EditComment,
            FfiPullRequestOperationKind::ReplyComment => Self::ReplyComment,
            FfiPullRequestOperationKind::DeleteComment { instance } => Self::DeleteComment {
                instance: instance.into(),
            },
            FfiPullRequestOperationKind::EditDescription => Self::EditDescription,
            FfiPullRequestOperationKind::EditTitle => Self::EditTitle,
            FfiPullRequestOperationKind::Close { instance } => Self::Close {
                instance: instance.into(),
            },
            FfiPullRequestOperationKind::Accept { instance } => Self::Accept {
                instance: instance.into(),
            },
            FfiPullRequestOperationKind::FetchHead { reference } => Self::FetchHead { reference },
            FfiPullRequestOperationKind::Checkout => Self::Checkout,
        }
    }
}

/// 托管服务 API 与拉取请求操作种类的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiHostingOperationKind {
    /// 校验托管账号凭证。
    VerifyAccount,

    /// 加载可建仓的所有者列表。
    LoadOwners,

    /// 检查托管服务中同名仓库是否存在。
    CheckRepositoryName,

    /// 发布本地仓库到托管服务。
    PublishRepository,

    /// 发布仓库后推送初始分支。
    PublishPush,

    /// 加载流水线检查状态。
    LoadChecks,

    /// 加载单条检查日志。
    LoadCheckLog,

    /// 读取运行中的作业步骤。
    LoadCheckSteps,

    /// 加载仓库标签列表。
    LoadLabels,

    /// 加载仓库议题列表。
    LoadIssues,

    /// 加载仓库成员列表。
    LoadMembers,

    /// 为请求添加标签。
    AddLabel {
        /// 标签名。
        name: String,
    },

    /// 为请求移除标签。
    RemoveLabel {
        /// 标签名。
        name: String,
    },

    /// 新建标签。
    CreateLabel,

    /// 读取合并请求选项。
    LoadMergeOptions,

    /// 依赖服务术语的请求操作。
    PullRequest {
        /// 请求子操作种类。
        kind: FfiPullRequestOperationKind,

        /// 所属托管服务类型。
        service: FfiHostingService,
    },
}

impl From<HostingOperationKind> for FfiHostingOperationKind {
    fn from(kind: HostingOperationKind) -> Self {
        match kind {
            HostingOperationKind::VerifyAccount => Self::VerifyAccount,
            HostingOperationKind::LoadOwners => Self::LoadOwners,
            HostingOperationKind::CheckRepositoryName => Self::CheckRepositoryName,
            HostingOperationKind::PublishRepository => Self::PublishRepository,
            HostingOperationKind::PublishPush => Self::PublishPush,
            HostingOperationKind::LoadChecks => Self::LoadChecks,
            HostingOperationKind::LoadCheckLog => Self::LoadCheckLog,
            HostingOperationKind::LoadCheckSteps => Self::LoadCheckSteps,
            HostingOperationKind::LoadLabels => Self::LoadLabels,
            HostingOperationKind::LoadIssues => Self::LoadIssues,
            HostingOperationKind::LoadMembers => Self::LoadMembers,
            HostingOperationKind::AddLabel(name) => Self::AddLabel { name },
            HostingOperationKind::RemoveLabel(name) => Self::RemoveLabel { name },
            HostingOperationKind::CreateLabel => Self::CreateLabel,
            HostingOperationKind::LoadMergeOptions => Self::LoadMergeOptions,
            HostingOperationKind::PullRequest { kind, service } => Self::PullRequest {
                kind: kind.into(),
                service: service.into(),
            },
        }
    }
}

impl From<FfiHostingOperationKind> for HostingOperationKind {
    fn from(kind: FfiHostingOperationKind) -> Self {
        match kind {
            FfiHostingOperationKind::VerifyAccount => Self::VerifyAccount,
            FfiHostingOperationKind::LoadOwners => Self::LoadOwners,
            FfiHostingOperationKind::CheckRepositoryName => Self::CheckRepositoryName,
            FfiHostingOperationKind::PublishRepository => Self::PublishRepository,
            FfiHostingOperationKind::PublishPush => Self::PublishPush,
            FfiHostingOperationKind::LoadChecks => Self::LoadChecks,
            FfiHostingOperationKind::LoadCheckLog => Self::LoadCheckLog,
            FfiHostingOperationKind::LoadCheckSteps => Self::LoadCheckSteps,
            FfiHostingOperationKind::LoadLabels => Self::LoadLabels,
            FfiHostingOperationKind::LoadIssues => Self::LoadIssues,
            FfiHostingOperationKind::LoadMembers => Self::LoadMembers,
            FfiHostingOperationKind::AddLabel { name } => Self::AddLabel(name),
            FfiHostingOperationKind::RemoveLabel { name } => Self::RemoveLabel(name),
            FfiHostingOperationKind::CreateLabel => Self::CreateLabel,
            FfiHostingOperationKind::LoadMergeOptions => Self::LoadMergeOptions,
            FfiHostingOperationKind::PullRequest { kind, service } => Self::PullRequest {
                kind: kind.into(),
                service: service.into(),
            },
        }
    }
}

/// 仓库只读操作种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiReadOperationKind {
    /// 读取工作区状态。
    Status,

    /// 读取提交历史。
    Commits,

    /// 统计提交总数。
    CommitCount,

    /// 读取分支清单。
    Branches,

    /// 读取远端清单。
    Remotes,

    /// 读取标签清单。
    Tags,

    /// 读取储藏清单。
    Stashes,

    /// 读取子模块清单。
    Submodules,

    /// 读取工作树清单。
    Worktrees,

    /// 读取嵌套仓库清单。
    NestedRepositories,

    /// 读取暂存侧 Diff。
    StagedDiff,

    /// 读取未暂存侧 Diff。
    UnstagedDiff,

    /// 读取文件内容。
    Blob,

    /// 读取文件逐行归属。
    Blame,

    /// 读取提交文件补丁。
    CommitDiffs,
}

impl From<ReadOperationKind> for FfiReadOperationKind {
    fn from(kind: ReadOperationKind) -> Self {
        match kind {
            ReadOperationKind::Status => Self::Status,
            ReadOperationKind::Commits => Self::Commits,
            ReadOperationKind::CommitCount => Self::CommitCount,
            ReadOperationKind::Branches => Self::Branches,
            ReadOperationKind::Remotes => Self::Remotes,
            ReadOperationKind::Tags => Self::Tags,
            ReadOperationKind::Stashes => Self::Stashes,
            ReadOperationKind::Submodules => Self::Submodules,
            ReadOperationKind::Worktrees => Self::Worktrees,
            ReadOperationKind::NestedRepositories => Self::NestedRepositories,
            ReadOperationKind::StagedDiff => Self::StagedDiff,
            ReadOperationKind::UnstagedDiff => Self::UnstagedDiff,
            ReadOperationKind::Blob => Self::Blob,
            ReadOperationKind::Blame => Self::Blame,
            ReadOperationKind::CommitDiffs => Self::CommitDiffs,
        }
    }
}

impl From<FfiReadOperationKind> for ReadOperationKind {
    fn from(kind: FfiReadOperationKind) -> Self {
        match kind {
            FfiReadOperationKind::Status => Self::Status,
            FfiReadOperationKind::Commits => Self::Commits,
            FfiReadOperationKind::CommitCount => Self::CommitCount,
            FfiReadOperationKind::Branches => Self::Branches,
            FfiReadOperationKind::Remotes => Self::Remotes,
            FfiReadOperationKind::Tags => Self::Tags,
            FfiReadOperationKind::Stashes => Self::Stashes,
            FfiReadOperationKind::Submodules => Self::Submodules,
            FfiReadOperationKind::Worktrees => Self::Worktrees,
            FfiReadOperationKind::NestedRepositories => Self::NestedRepositories,
            FfiReadOperationKind::StagedDiff => Self::StagedDiff,
            FfiReadOperationKind::UnstagedDiff => Self::UnstagedDiff,
            FfiReadOperationKind::Blob => Self::Blob,
            FfiReadOperationKind::Blame => Self::Blame,
            FfiReadOperationKind::CommitDiffs => Self::CommitDiffs,
        }
    }
}

/// 供跨 FFI 扁平化传递使用的外层撤销 / 重做包装层标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiOperationWrap {
    /// 撤销包装层。
    Undo,

    /// 重做包装层。
    Redo,
}

impl From<OperationWrap> for FfiOperationWrap {
    fn from(wrap: OperationWrap) -> Self {
        match wrap {
            OperationWrap::Undo => Self::Undo,
            OperationWrap::Redo => Self::Redo,
        }
    }
}

impl From<FfiOperationWrap> for OperationWrap {
    fn from(wrap: FfiOperationWrap) -> Self {
        match wrap {
            FfiOperationWrap::Undo => Self::Undo,
            FfiOperationWrap::Redo => Self::Redo,
        }
    }
}

/// 非递归基础操作枚举的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiBaseOperationDescriptor {
    /// 工作区操作。
    WorkingCopy {
        /// 工作区操作种类。
        kind: FfiWorkingCopyOperationKind,
    },

    /// 工作区文件操作。
    Files {
        /// 文件操作种类。
        kind: FfiFileOperationKind,
    },

    /// 分支操作。
    Branch {
        /// 分支操作种类。
        kind: FfiBranchOperationKind,
    },

    /// 标签操作。
    Tag {
        /// 标签操作种类。
        kind: FfiTagOperationKind,
    },

    /// 远端配置操作。
    Remote {
        /// 远端操作种类。
        kind: FfiRemoteOperationKind,
    },

    /// 同步、获取、拉取、推送、合并与变基操作。
    Sync {
        /// 同步操作种类。
        kind: FfiSyncOperationKind,
    },

    /// SVN 操作。
    Svn {
        /// SVN 操作种类。
        operation: FfiSvnOperation,
    },

    /// 历史改写与 Reflog 操作。
    Rewrite {
        /// 改写操作种类。
        kind: FfiRewriteOperationKind,
    },

    /// 储藏操作。
    Stash {
        /// 储藏操作种类。
        kind: FfiStashOperationKind,
    },

    /// 子模块操作。
    Submodule {
        /// 子模块操作种类。
        kind: FfiSubmoduleOperationKind,
    },

    /// 工作树操作。
    Worktree {
        /// 工作树操作种类。
        kind: FfiWorktreeOperationKind,
    },

    /// Git LFS 操作。
    Lfs {
        /// LFS 操作种类。
        kind: FfiLfsOperationKind,
    },

    /// 仓库设置与身份操作。
    Settings {
        /// 设置操作种类。
        kind: FfiSettingsOperationKind,
    },

    /// 托管服务操作。
    Hosting {
        /// 托管操作种类。
        kind: FfiHostingOperationKind,
    },

    /// 仓库只读操作。
    Read {
        /// 只读操作种类。
        kind: FfiReadOperationKind,
    },

    /// 原始文本操作名。
    Custom {
        /// 操作名。
        name: String,
    },
}

impl From<BaseOperationDescriptor> for FfiBaseOperationDescriptor {
    fn from(base: BaseOperationDescriptor) -> Self {
        match base {
            BaseOperationDescriptor::WorkingCopy(kind) => Self::WorkingCopy { kind: kind.into() },
            BaseOperationDescriptor::Files(kind) => Self::Files { kind: kind.into() },
            BaseOperationDescriptor::Branch(kind) => Self::Branch { kind: kind.into() },
            BaseOperationDescriptor::Tag(kind) => Self::Tag { kind: kind.into() },
            BaseOperationDescriptor::Remote(kind) => Self::Remote { kind: kind.into() },
            BaseOperationDescriptor::Sync(kind) => Self::Sync { kind: kind.into() },
            BaseOperationDescriptor::Svn(op) => Self::Svn {
                operation: op.into(),
            },
            BaseOperationDescriptor::Rewrite(kind) => Self::Rewrite { kind: kind.into() },
            BaseOperationDescriptor::Stash(kind) => Self::Stash { kind: kind.into() },
            BaseOperationDescriptor::Submodule(kind) => Self::Submodule { kind: kind.into() },
            BaseOperationDescriptor::Worktree(kind) => Self::Worktree { kind: kind.into() },
            BaseOperationDescriptor::Lfs(kind) => Self::Lfs { kind: kind.into() },
            BaseOperationDescriptor::Settings(kind) => Self::Settings { kind: kind.into() },
            BaseOperationDescriptor::Hosting(kind) => Self::Hosting { kind: kind.into() },
            BaseOperationDescriptor::Read(kind) => Self::Read { kind: kind.into() },
            BaseOperationDescriptor::Custom(name) => Self::Custom { name },
        }
    }
}

impl From<FfiBaseOperationDescriptor> for BaseOperationDescriptor {
    fn from(base: FfiBaseOperationDescriptor) -> Self {
        match base {
            FfiBaseOperationDescriptor::WorkingCopy { kind } => Self::WorkingCopy(kind.into()),
            FfiBaseOperationDescriptor::Files { kind } => Self::Files(kind.into()),
            FfiBaseOperationDescriptor::Branch { kind } => Self::Branch(kind.into()),
            FfiBaseOperationDescriptor::Tag { kind } => Self::Tag(kind.into()),
            FfiBaseOperationDescriptor::Remote { kind } => Self::Remote(kind.into()),
            FfiBaseOperationDescriptor::Sync { kind } => Self::Sync(kind.into()),
            FfiBaseOperationDescriptor::Svn { operation } => Self::Svn(operation.into()),
            FfiBaseOperationDescriptor::Rewrite { kind } => Self::Rewrite(kind.into()),
            FfiBaseOperationDescriptor::Stash { kind } => Self::Stash(kind.into()),
            FfiBaseOperationDescriptor::Submodule { kind } => Self::Submodule(kind.into()),
            FfiBaseOperationDescriptor::Worktree { kind } => Self::Worktree(kind.into()),
            FfiBaseOperationDescriptor::Lfs { kind } => Self::Lfs(kind.into()),
            FfiBaseOperationDescriptor::Settings { kind } => Self::Settings(kind.into()),
            FfiBaseOperationDescriptor::Hosting { kind } => Self::Hosting(kind.into()),
            FfiBaseOperationDescriptor::Read { kind } => Self::Read(kind.into()),
            FfiBaseOperationDescriptor::Custom { name } => Self::Custom(name),
        }
    }
}

/// 扁平化操作描述符 FFI 记录，实现零 JSON 双向无损传递。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiOperationDescriptor {
    /// 外层在前的撤销 / 重做包装列表。
    pub wraps: Vec<FfiOperationWrap>,

    /// 内层非递归基础操作描述符。
    pub base: FfiBaseOperationDescriptor,
}

impl From<OperationDescriptor> for FfiOperationDescriptor {
    fn from(descriptor: OperationDescriptor) -> Self {
        let (wraps, base) = descriptor.into_flattened();

        Self {
            wraps: wraps.into_iter().map(Into::into).collect(),
            base: base.into(),
        }
    }
}

impl From<FfiOperationDescriptor> for OperationDescriptor {
    fn from(descriptor: FfiOperationDescriptor) -> Self {
        let wraps = descriptor.wraps.into_iter().map(Into::into).collect();
        let base = BaseOperationDescriptor::from(descriptor.base);
        Self::from_flattened(wraps, base)
    }
}

/// 占用工作区时的整页进度描述符 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiWorkspaceProgressDescriptor {
    /// 正在检出指定分支。
    CheckoutBranch {
        /// 目标分支名。
        name: String,
    },

    /// 正在检出指定提交或引用。
    CheckoutRevision {
        /// 目标提交或引用名。
        reference: String,
    },

    /// 正在合并。
    Merge,

    /// 正在变基。
    Rebase,

    /// SVN 操作正在更新工作区。
    Svn {
        /// SVN 操作种类。
        operation: FfiSvnOperation,
    },

    /// 正在重置。
    Reset,

    /// 正在执行同步中的拉取步骤。
    SyncPull,
}

impl From<WorkspaceProgressDescriptor> for FfiWorkspaceProgressDescriptor {
    fn from(descriptor: WorkspaceProgressDescriptor) -> Self {
        match descriptor {
            WorkspaceProgressDescriptor::CheckoutBranch(name) => Self::CheckoutBranch { name },
            WorkspaceProgressDescriptor::CheckoutRevision(reference) => {
                Self::CheckoutRevision { reference }
            }
            WorkspaceProgressDescriptor::Merge => Self::Merge,
            WorkspaceProgressDescriptor::Rebase => Self::Rebase,
            WorkspaceProgressDescriptor::Svn(op) => Self::Svn {
                operation: op.into(),
            },
            WorkspaceProgressDescriptor::Reset => Self::Reset,
            WorkspaceProgressDescriptor::SyncPull => Self::SyncPull,
        }
    }
}

impl From<FfiWorkspaceProgressDescriptor> for WorkspaceProgressDescriptor {
    fn from(descriptor: FfiWorkspaceProgressDescriptor) -> Self {
        match descriptor {
            FfiWorkspaceProgressDescriptor::CheckoutBranch { name } => Self::CheckoutBranch(name),
            FfiWorkspaceProgressDescriptor::CheckoutRevision { reference } => {
                Self::CheckoutRevision(reference)
            }
            FfiWorkspaceProgressDescriptor::Merge => Self::Merge,
            FfiWorkspaceProgressDescriptor::Rebase => Self::Rebase,
            FfiWorkspaceProgressDescriptor::Svn { operation } => Self::Svn(operation.into()),
            FfiWorkspaceProgressDescriptor::Reset => Self::Reset,
            FfiWorkspaceProgressDescriptor::SyncPull => Self::SyncPull,
        }
    }
}

/// 撤销或重做栈顶有记录但此刻无法执行的结构化原因 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiUndoBlockedReason {
    /// 仓库正有用户写操作、刷新或进行中的合并 / 变基等操作。
    Busy,

    /// 服务器仓库已断开或上次中断的写入尚未核对。
    Disconnected,

    /// 仓库当前状态与撤销记录预期不符。
    Changed,
}

impl From<UndoBlockedReason> for FfiUndoBlockedReason {
    fn from(reason: UndoBlockedReason) -> Self {
        match reason {
            UndoBlockedReason::Busy => Self::Busy,
            UndoBlockedReason::Disconnected => Self::Disconnected,
            UndoBlockedReason::Changed => Self::Changed,
        }
    }
}

impl From<FfiUndoBlockedReason> for UndoBlockedReason {
    fn from(reason: FfiUndoBlockedReason) -> Self {
        match reason {
            FfiUndoBlockedReason::Busy => Self::Busy,
            FfiUndoBlockedReason::Disconnected => Self::Disconnected,
            FfiUndoBlockedReason::Changed => Self::Changed,
        }
    }
}

/// 反向操作在撤销或重做成功后需执行的窗口状态调整 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPostUndoEffect {
    /// 当前选中远端等于 `when_selected` 时，将其切换为 `target`。
    SelectRemote {
        /// 目标远端名。
        target: String,

        /// 触发切换所需的原选中远端名。
        when_selected: String,
    },
}

impl From<PostUndoEffect> for FfiPostUndoEffect {
    fn from(effect: PostUndoEffect) -> Self {
        match effect {
            PostUndoEffect::SelectRemote {
                target,
                when_selected,
            } => Self::SelectRemote {
                target,
                when_selected,
            },
        }
    }
}

impl From<FfiPostUndoEffect> for PostUndoEffect {
    fn from(effect: FfiPostUndoEffect) -> Self {
        match effect {
            FfiPostUndoEffect::SelectRemote {
                target,
                when_selected,
            } => Self::SelectRemote {
                target,
                when_selected,
            },
        }
    }
}

/// 写队列附加到等待记录的结构化说明 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiQueueLogNote {
    /// 排队项因前序写操作失败而被连带取消。
    QueueCancelledAfterFailure {
        /// 导致取消的前序失败操作描述符。
        operation: FfiOperationDescriptor,
    },

    /// 排队项轮到时前提不符而被跳过。
    QueueSkipped,

    /// 排队项因服务器断开连接而被取消。
    QueueCancelledDisconnected,

    /// 后台自动获取因用户发起写操作而让路。
    AutoFetchYielded {
        /// 触发让路的用户写操作描述符。
        operation: FfiOperationDescriptor,
    },
}

impl From<QueueLogNote> for FfiQueueLogNote {
    fn from(note: QueueLogNote) -> Self {
        match note {
            QueueLogNote::QueueCancelledAfterFailure(operation) => {
                Self::QueueCancelledAfterFailure {
                    operation: operation.into(),
                }
            }
            QueueLogNote::QueueSkipped => Self::QueueSkipped,
            QueueLogNote::QueueCancelledDisconnected => Self::QueueCancelledDisconnected,
            QueueLogNote::AutoFetchYielded(operation) => Self::AutoFetchYielded {
                operation: operation.into(),
            },
        }
    }
}

impl From<FfiQueueLogNote> for QueueLogNote {
    fn from(note: FfiQueueLogNote) -> Self {
        match note {
            FfiQueueLogNote::QueueCancelledAfterFailure { operation } => {
                Self::QueueCancelledAfterFailure(operation.into())
            }
            FfiQueueLogNote::QueueSkipped => Self::QueueSkipped,
            FfiQueueLogNote::QueueCancelledDisconnected => Self::QueueCancelledDisconnected,
            FfiQueueLogNote::AutoFetchYielded { operation } => {
                Self::AutoFetchYielded(operation.into())
            }
        }
    }
}

/// 返回结构化操作描述符的稳定诊断日志类别名。
#[uniffi::export]
pub fn ffi_operation_log_name(operation: FfiOperationDescriptor) -> String {
    OperationDescriptor::from(operation).log_name()
}
