//! 与语言无关的结构化操作描述符、工作区进度、撤销阻塞原因与写队列日志注解模型。

use crate::hosting::{HostingInstance, HostingService};

/// 冲突解决中我方 / 对方来源的结构化标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConflictSideLabel {
    /// 已解析出的分支或提交显示名。
    Named(String),

    /// 来自补丁或储藏应用的对方版本（无进行中操作）。
    Applied,

    /// 当前仓库尚无 HEAD。
    NoHead,
}

/// 恢复冲突文件版本的操作目标。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConflictRestoreKind {
    /// 重新生成未合并冲突标记，保留作用对象的名称或计数供显示。
    Unmerged {
        /// 受影响条目名称。
        item_name: Option<String>,

        /// 受影响条目数量。
        count: usize,
    },

    /// 恢复为我方或对方版本。
    Version(ConflictSideLabel),

    /// 恢复为共同祖先版本。
    Ancestor,
}

/// 工作区写入操作种类。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WorkingCopyOperationKind {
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
    ResolveConflict(ConflictSideLabel),

    /// 恢复冲突文件的指定版本或重新生成冲突标记。
    RestoreConflict(ConflictRestoreKind),
}

/// 工作区文件级操作与导出种类。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileOperationKind {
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

/// 分支管理与分支整理操作种类。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BranchOperationKind {
    /// 新建分支。
    Create,

    /// 跟踪远端分支。
    Track,

    /// 检出具名分支。
    CheckoutNamed(String),

    /// 快进具名分支。
    FastForward(String),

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

/// 标签管理操作种类。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TagOperationKind {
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

/// 远端配置管理操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteOperationKind {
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

/// 同步、获取、拉取、推送、合并与变基操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncOperationKind {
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

/// SVN 操作在 Activity 与工作区进度中的名称。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SvnOperation {
    /// 更新跟踪引用。
    Fetch,

    /// 从 SVN 更新当前分支。
    Update,

    /// 把本地提交发布到 SVN。
    Publish,

    /// 核对一次未结束的发布。
    Verify,
}

/// 历史改写与 Reflog 操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RewriteOperationKind {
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

/// 储藏操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StashOperationKind {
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

/// 子模块管理操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleOperationKind {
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

/// 工作树管理操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorktreeOperationKind {
    /// 添加工作树。
    Add,

    /// 移动工作树。
    Move,

    /// 删除工作树。
    Remove,

    /// 修复工作树。
    Repair,
}

/// Git LFS 操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LfsOperationKind {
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

/// 仓库设置、提交身份与外部工具操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsOperationKind {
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

/// 按托管服务术语（PR / MR）命名的请求操作。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PullRequestOperationKind {
    /// 加载请求列表。
    Load,

    /// 加载单个请求详情。
    LoadDetail,

    /// 创建请求。
    Create {
        /// 托管服务实例（可选）。
        instance: Option<HostingInstance>,
    },

    /// 编辑请求。
    Edit {
        /// 托管服务实例。
        instance: HostingInstance,

        /// 请求引用标识。
        reference: String,
    },

    /// 发表评论。
    Comment {
        /// 托管服务实例。
        instance: HostingInstance,
    },

    /// 编辑评论。
    EditComment,

    /// 回复评论。
    ReplyComment,

    /// 删除评论。
    DeleteComment {
        /// 托管服务实例。
        instance: HostingInstance,
    },

    /// 编辑描述。
    EditDescription,

    /// 编辑标题。
    EditTitle,

    /// 关闭请求。
    Close {
        /// 托管服务实例。
        instance: HostingInstance,
    },

    /// 合并 / 接受请求。
    Accept {
        /// 托管服务实例。
        instance: HostingInstance,
    },

    /// 取回请求源分支提交。
    FetchHead {
        /// 源分支引用标识。
        reference: String,
    },

    /// 检出请求到本地分支。
    Checkout,
}

/// 托管服务 API 与拉取请求操作种类。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HostingOperationKind {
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
    AddLabel(String),

    /// 为请求移除标签。
    RemoveLabel(String),

    /// 新建标签。
    CreateLabel,

    /// 读取合并请求选项。
    LoadMergeOptions,

    /// 依赖服务术语（Pull Request / Merge Request）的请求操作。
    PullRequest {
        /// 请求子操作种类。
        kind: PullRequestOperationKind,

        /// 所属托管服务类型。
        service: HostingService,
    },
}

/// 仓库只读操作的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadOperationKind {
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

/// 供跨 FFI 扁平化传递使用的外层撤销 / 重做包装层标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationWrap {
    /// 撤销包装层。
    Undo,

    /// 重做包装层。
    Redo,
}

/// 非递归基础操作枚举（覆盖 15 类结构化操作与自定义文本操作），供 UniFFI 扁平化零 JSON 传递。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BaseOperationDescriptor {
    /// 工作区暂存、提交、丢弃与冲突解决操作。
    WorkingCopy(WorkingCopyOperationKind),

    /// 工作区文件操作、补丁与导出。
    Files(FileOperationKind),

    /// 分支创建、检出、整理与归档操作。
    Branch(BranchOperationKind),

    /// 标签创建、发布与删除操作。
    Tag(TagOperationKind),

    /// 远端配置与引用规则管理操作。
    Remote(RemoteOperationKind),

    /// 获取、拉取、推送、合并、变基与同步操作。
    Sync(SyncOperationKind),

    /// 与 SVN 同步或核对发布结果。
    Svn(SvnOperation),

    /// 历史改写与 Reflog 恢复操作。
    Rewrite(RewriteOperationKind),

    /// 储藏操作。
    Stash(StashOperationKind),

    /// 子模块操作。
    Submodule(SubmoduleOperationKind),

    /// 工作树操作。
    Worktree(WorktreeOperationKind),

    /// Git LFS 操作。
    Lfs(LfsOperationKind),

    /// 仓库设置、提交身份与外部工具操作。
    Settings(SettingsOperationKind),

    /// 托管服务 API 与拉取请求操作。
    Hosting(HostingOperationKind),

    /// Activity Repository 页记录的仓库读取操作。
    Read(ReadOperationKind),

    /// 原始文本操作名（用于测试夹具或未结构化的自定义名称）。
    Custom(String),
}

impl BaseOperationDescriptor {
    /// 返回基础操作对应的稳定诊断日志类别名，不含分支名、文件名或远端名等用户数据。
    pub fn log_name(&self) -> &'static str {
        match self {
            Self::WorkingCopy(_) => "workingCopy",
            Self::Files(_) => "files",
            Self::Branch(_) => "branch",
            Self::Tag(_) => "tag",
            Self::Remote(_) => "remote",
            Self::Sync(_) => "sync",
            Self::Svn(_) => "svn",
            Self::Rewrite(_) => "rewrite",
            Self::Stash(_) => "stash",
            Self::Submodule(_) => "submodule",
            Self::Worktree(_) => "worktree",
            Self::Lfs(_) => "lfs",
            Self::Settings(_) => "settings",
            Self::Hosting(_) => "hosting",
            Self::Read(_) => "read",
            Self::Custom(_) => "custom",
        }
    }
}

/// 与语言无关的结构化操作描述符：覆盖写操作、只读记录、托管服务请求与递归撤销 / 重做。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OperationDescriptor {
    /// 工作区暂存、提交、丢弃与冲突解决操作。
    WorkingCopy(WorkingCopyOperationKind),

    /// 工作区文件操作、补丁与导出。
    Files(FileOperationKind),

    /// 分支创建、检出、整理与归档操作。
    Branch(BranchOperationKind),

    /// 标签创建、发布与删除操作。
    Tag(TagOperationKind),

    /// 远端配置与引用规则管理操作。
    Remote(RemoteOperationKind),

    /// 获取、拉取、推送、合并、变基与同步操作。
    Sync(SyncOperationKind),

    /// 与 SVN 同步或核对发布结果。
    Svn(SvnOperation),

    /// 历史改写与 Reflog 恢复操作。
    Rewrite(RewriteOperationKind),

    /// 储藏操作。
    Stash(StashOperationKind),

    /// 子模块操作。
    Submodule(SubmoduleOperationKind),

    /// 工作树操作。
    Worktree(WorktreeOperationKind),

    /// Git LFS 操作。
    Lfs(LfsOperationKind),

    /// 仓库设置、提交身份与外部工具操作。
    Settings(SettingsOperationKind),

    /// 托管服务 API 与拉取请求操作。
    Hosting(HostingOperationKind),

    /// Activity Repository 页记录的仓库读取操作。
    Read(ReadOperationKind),

    /// 撤销指定操作。
    Undo(Box<Self>),

    /// 重做指定操作。
    Redo(Box<Self>),

    /// 原始文本操作名（用于测试夹具或未结构化的自定义名称）。
    Custom(String),
}

impl From<BaseOperationDescriptor> for OperationDescriptor {
    fn from(base: BaseOperationDescriptor) -> Self {
        match base {
            BaseOperationDescriptor::WorkingCopy(kind) => Self::WorkingCopy(kind),
            BaseOperationDescriptor::Files(kind) => Self::Files(kind),
            BaseOperationDescriptor::Branch(kind) => Self::Branch(kind),
            BaseOperationDescriptor::Tag(kind) => Self::Tag(kind),
            BaseOperationDescriptor::Remote(kind) => Self::Remote(kind),
            BaseOperationDescriptor::Sync(kind) => Self::Sync(kind),
            BaseOperationDescriptor::Svn(op) => Self::Svn(op),
            BaseOperationDescriptor::Rewrite(kind) => Self::Rewrite(kind),
            BaseOperationDescriptor::Stash(kind) => Self::Stash(kind),
            BaseOperationDescriptor::Submodule(kind) => Self::Submodule(kind),
            BaseOperationDescriptor::Worktree(kind) => Self::Worktree(kind),
            BaseOperationDescriptor::Lfs(kind) => Self::Lfs(kind),
            BaseOperationDescriptor::Settings(kind) => Self::Settings(kind),
            BaseOperationDescriptor::Hosting(kind) => Self::Hosting(kind),
            BaseOperationDescriptor::Read(kind) => Self::Read(kind),
            BaseOperationDescriptor::Custom(name) => Self::Custom(name),
        }
    }
}

impl OperationDescriptor {
    /// 构造撤销操作描述符。
    pub fn undo(inner: Self) -> Self {
        Self::Undo(Box::new(inner))
    }

    /// 构造重做操作描述符。
    pub fn redo(inner: Self) -> Self {
        Self::Redo(Box::new(inner))
    }

    /// 构造自定义文本操作描述符。
    pub fn custom(name: impl Into<String>) -> Self {
        Self::Custom(name.into())
    }

    /// 供诊断日志记录的稳定操作类别名，不含分支名、文件名或远端名等用户数据。
    pub fn log_name(&self) -> String {
        match self {
            Self::WorkingCopy(_) => "workingCopy".to_owned(),
            Self::Files(_) => "files".to_owned(),
            Self::Branch(_) => "branch".to_owned(),
            Self::Tag(_) => "tag".to_owned(),
            Self::Remote(_) => "remote".to_owned(),
            Self::Sync(_) => "sync".to_owned(),
            Self::Svn(_) => "svn".to_owned(),
            Self::Rewrite(_) => "rewrite".to_owned(),
            Self::Stash(_) => "stash".to_owned(),
            Self::Submodule(_) => "submodule".to_owned(),
            Self::Worktree(_) => "worktree".to_owned(),
            Self::Lfs(_) => "lfs".to_owned(),
            Self::Settings(_) => "settings".to_owned(),
            Self::Hosting(_) => "hosting".to_owned(),
            Self::Read(_) => "read".to_owned(),
            Self::Undo(inner) => format!("undo.{}", inner.log_name()),
            Self::Redo(inner) => format!("redo.{}", inner.log_name()),
            Self::Custom(_) => "custom".to_owned(),
        }
    }

    /// 拆解为扁平结构 `(wraps, base)`；`wraps` 按外层在前、内层在后的顺序排列（如 `undo(redo(x))` → `[Undo, Redo]`）。
    pub fn into_flattened(self) -> (Vec<OperationWrap>, BaseOperationDescriptor) {
        let mut wraps = Vec::new();
        let mut current = self;

        loop {
            match current {
                Self::Undo(inner) => {
                    wraps.push(OperationWrap::Undo);
                    current = *inner;
                }

                Self::Redo(inner) => {
                    wraps.push(OperationWrap::Redo);
                    current = *inner;
                }

                Self::WorkingCopy(kind) => {
                    return (wraps, BaseOperationDescriptor::WorkingCopy(kind));
                }

                Self::Files(kind) => return (wraps, BaseOperationDescriptor::Files(kind)),
                Self::Branch(kind) => return (wraps, BaseOperationDescriptor::Branch(kind)),
                Self::Tag(kind) => return (wraps, BaseOperationDescriptor::Tag(kind)),
                Self::Remote(kind) => return (wraps, BaseOperationDescriptor::Remote(kind)),
                Self::Sync(kind) => return (wraps, BaseOperationDescriptor::Sync(kind)),
                Self::Svn(op) => return (wraps, BaseOperationDescriptor::Svn(op)),
                Self::Rewrite(kind) => return (wraps, BaseOperationDescriptor::Rewrite(kind)),
                Self::Stash(kind) => return (wraps, BaseOperationDescriptor::Stash(kind)),
                Self::Submodule(kind) => return (wraps, BaseOperationDescriptor::Submodule(kind)),
                Self::Worktree(kind) => return (wraps, BaseOperationDescriptor::Worktree(kind)),
                Self::Lfs(kind) => return (wraps, BaseOperationDescriptor::Lfs(kind)),
                Self::Settings(kind) => return (wraps, BaseOperationDescriptor::Settings(kind)),
                Self::Hosting(kind) => return (wraps, BaseOperationDescriptor::Hosting(kind)),
                Self::Read(kind) => return (wraps, BaseOperationDescriptor::Read(kind)),
                Self::Custom(name) => return (wraps, BaseOperationDescriptor::Custom(name)),
            }
        }
    }

    /// 从外层在前的包装列表与基础操作描述符对称还原为递归 `OperationDescriptor`。
    pub fn from_flattened(wraps: Vec<OperationWrap>, base: BaseOperationDescriptor) -> Self {
        let mut descriptor = Self::from(base);

        for wrap in wraps.into_iter().rev() {
            descriptor = match wrap {
                OperationWrap::Undo => Self::undo(descriptor),
                OperationWrap::Redo => Self::redo(descriptor),
            };
        }

        descriptor
    }
}

/// 占用工作区时的整页进度描述符，由 UI 壳层渲染为本地化进度标题。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WorkspaceProgressDescriptor {
    /// 正在检出指定分支。
    CheckoutBranch(String),

    /// 正在检出指定提交或引用。
    CheckoutRevision(String),

    /// 正在合并。
    Merge,

    /// 正在变基。
    Rebase,

    /// SVN 操作正在更新工作区。
    Svn(SvnOperation),

    /// 正在重置。
    Reset,

    /// 正在执行同步中的拉取步骤。
    SyncPull,
}

/// 撤销或重做栈顶有记录但此刻无法执行的结构化原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UndoBlockedReason {
    /// 仓库正有用户写操作、刷新或进行中的合并 / 变基等操作。
    Busy,

    /// 服务器仓库已断开或上次中断的写入尚未核对。
    Disconnected,

    /// 仓库当前状态与撤销记录预期不符。
    Changed,
}

/// 反向操作在撤销或重做成功后需执行的窗口状态调整。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PostUndoEffect {
    /// 当前选中远端等于 `when_selected` 时，将其切换为 `target`。
    SelectRemote {
        /// 目标远端名。
        target: String,

        /// 触发切换所需的原选中远端名。
        when_selected: String,
    },
}

/// 写队列附加到等待记录的结构化说明。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum QueueLogNote {
    /// 排队项因前序写操作失败而被连带取消。
    QueueCancelledAfterFailure(OperationDescriptor),

    /// 排队项轮到时前提不符而被跳过。
    QueueSkipped,

    /// 排队项因服务器断开连接而被取消。
    QueueCancelledDisconnected,

    /// 后台自动获取因用户发起写操作而让路。
    AutoFetchYielded(OperationDescriptor),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_descriptor_log_name_and_flatten_roundtrip() {
        let base = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::RestoreConflict(
            ConflictRestoreKind::Unmerged {
                item_name: Some("a.txt".to_owned()),
                count: 2,
            },
        ));
        assert_eq!(base.log_name(), "workingCopy");

        let nested = OperationDescriptor::undo(OperationDescriptor::redo(base.clone()));
        assert_eq!(nested.log_name(), "undo.redo.workingCopy");

        let (wraps, flat_base) = nested.clone().into_flattened();
        assert_eq!(wraps, vec![OperationWrap::Undo, OperationWrap::Redo]);
        assert_eq!(flat_base.log_name(), "workingCopy");

        let restored = OperationDescriptor::from_flattened(wraps, flat_base);
        assert_eq!(restored, nested);

        let custom = OperationDescriptor::custom("fixture");
        assert_eq!(custom.log_name(), "custom");

        let (empty_wraps, custom_base) = custom.clone().into_flattened();
        assert!(empty_wraps.is_empty());
        assert_eq!(
            OperationDescriptor::from_flattened(empty_wraps, custom_base),
            custom
        );
    }

    #[test]
    fn hosting_and_queue_notes_preserve_structured_fields() {
        let pr = OperationDescriptor::Hosting(HostingOperationKind::PullRequest {
            kind: PullRequestOperationKind::Edit {
                instance: HostingInstance::github(),
                reference: "#42".to_owned(),
            },
            service: HostingService::GitHub,
        });
        assert_eq!(pr.log_name(), "hosting");

        let note = QueueLogNote::QueueCancelledAfterFailure(pr.clone());
        assert_eq!(note, QueueLogNote::QueueCancelledAfterFailure(pr));

        let effect = PostUndoEffect::SelectRemote {
            target: "upstream".to_owned(),
            when_selected: "origin".to_owned(),
        };
        assert_eq!(
            effect,
            PostUndoEffect::SelectRemote {
                target: "upstream".to_owned(),
                when_selected: "origin".to_owned(),
            }
        );
    }
}
