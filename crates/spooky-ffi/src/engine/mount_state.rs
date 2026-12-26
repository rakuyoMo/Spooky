//! 服务器仓库本机位置持久化迁移、挂载查找状态机与 Show in Finder 流程状态机的 UniFFI 导出层。

use std::collections::HashMap;
use std::sync::Arc;

use spooky_core::engine::mount_state::{
    BackgroundMountPlan, FolderProbeCommand, FolderProbeKind, LocalLocationFailureReason,
    LocalLocationFailureRecord, LocateTaskPlan, MountFinishOutcome, MountLookup, MountStateEngine,
    MountStatus, MountTicket, RemoteMount, RemoteMountMethod, RevealFinderIssue,
    ServerLocalLocation, ServerLocalLocationMethod, ShowInFinderFlowEngine, ShowInFinderFormInput,
    ShowInFinderStep, ShowInFinderTransition, VolumesChangedPlan,
};
use spooky_core::references::worktrees::Worktree;

use crate::references::FfiWorktree;

use super::{
    FfiEngineRepositoryLocation, FfiFilePersistence, FfiPersistenceAdapter, FfiPersistencePort,
};

/// Spooky 将服务器仓库目录挂载到本机方式的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRemoteMountMethod {
    /// 经 SMB 挂载服务器共享。
    Smb,

    /// 经 sshfs 通过 SFTP 挂载仓库目录。
    Sshfs,
}

impl From<RemoteMountMethod> for FfiRemoteMountMethod {
    fn from(value: RemoteMountMethod) -> Self {
        match value {
            RemoteMountMethod::Smb => Self::Smb,
            RemoteMountMethod::Sshfs => Self::Sshfs,
        }
    }
}

impl From<FfiRemoteMountMethod> for RemoteMountMethod {
    fn from(value: FfiRemoteMountMethod) -> Self {
        match value {
            FfiRemoteMountMethod::Smb => Self::Smb,
            FfiRemoteMountMethod::Sshfs => Self::Sshfs,
        }
    }
}

/// 服务器仓库本机位置配置方式的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiServerLocalLocationMethod {
    /// 自动查找已挂载卷。
    Automatic,

    /// SMB 挂载。
    SmbMount,

    /// sshfs 挂载。
    SshfsMount,

    /// 手动指定文件夹。
    ChosenFolder,
}

impl From<ServerLocalLocationMethod> for FfiServerLocalLocationMethod {
    fn from(value: ServerLocalLocationMethod) -> Self {
        match value {
            ServerLocalLocationMethod::Automatic => Self::Automatic,
            ServerLocalLocationMethod::SmbMount => Self::SmbMount,
            ServerLocalLocationMethod::SshfsMount => Self::SshfsMount,
            ServerLocalLocationMethod::ChosenFolder => Self::ChosenFolder,
        }
    }
}

impl From<FfiServerLocalLocationMethod> for ServerLocalLocationMethod {
    fn from(value: FfiServerLocalLocationMethod) -> Self {
        match value {
            FfiServerLocalLocationMethod::Automatic => Self::Automatic,
            FfiServerLocalLocationMethod::SmbMount => Self::SmbMount,
            FfiServerLocalLocationMethod::SshfsMount => Self::SshfsMount,
            FfiServerLocalLocationMethod::ChosenFolder => Self::ChosenFolder,
        }
    }
}

/// 返回配置方式对应的 Spooky 挂载方法；非挂载方式返回 `None`。
#[uniffi::export]
pub fn ffi_server_local_location_method_mounting(
    method: FfiServerLocalLocationMethod,
) -> Option<FfiRemoteMountMethod> {
    ServerLocalLocationMethod::from(method)
        .mounting()
        .map(Into::into)
}

/// 服务器仓库目录在本机位置确定方式的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiServerLocalLocation {
    /// 自动查找。
    Automatic,

    /// SMB 挂载。
    SmbMount {
        /// 上次记录的重新挂载 URL。
        share: Option<String>,
    },

    /// sshfs 挂载。
    SshfsMount {
        /// 目标本机文件夹路径。
        folder: String,
    },

    /// 手动指定文件夹。
    ChosenFolder {
        /// 目标本机文件夹路径。
        folder: String,
    },
}

impl From<ServerLocalLocation> for FfiServerLocalLocation {
    fn from(value: ServerLocalLocation) -> Self {
        match value {
            ServerLocalLocation::Automatic => Self::Automatic,
            ServerLocalLocation::SmbMount { share } => Self::SmbMount { share },
            ServerLocalLocation::SshfsMount { folder } => Self::SshfsMount { folder },
            ServerLocalLocation::ChosenFolder { folder } => Self::ChosenFolder { folder },
        }
    }
}

impl From<FfiServerLocalLocation> for ServerLocalLocation {
    fn from(value: FfiServerLocalLocation) -> Self {
        match value {
            FfiServerLocalLocation::Automatic => Self::Automatic,
            FfiServerLocalLocation::SmbMount { share } => Self::SmbMount { share },
            FfiServerLocalLocation::SshfsMount { folder } => Self::SshfsMount { folder },
            FfiServerLocalLocation::ChosenFolder { folder } => Self::ChosenFolder { folder },
        }
    }
}

/// 读取指定服务器仓库保存的本机位置（含旧键 `serverLocalFolders` 逐项迁移）。
#[uniffi::export]
pub fn ffi_server_local_location_stored(
    repository: FfiEngineRepositoryLocation,
    persistence: Box<dyn FfiPersistencePort>,
) -> FfiServerLocalLocation {
    let adapter = FfiPersistenceAdapter::new(persistence);
    ServerLocalLocation::stored(&repository.into(), &adapter).into()
}

/// 从 Rust 原生 `FfiFilePersistence` 读取指定服务器仓库保存的本机位置。
#[uniffi::export]
pub fn ffi_server_local_location_stored_in_file(
    repository: FfiEngineRepositoryLocation,
    persistence: Arc<FfiFilePersistence>,
) -> FfiServerLocalLocation {
    ServerLocalLocation::stored(&repository.into(), persistence.inner().as_ref()).into()
}

/// 保存指定服务器仓库的本机位置配置。
#[uniffi::export]
pub fn ffi_server_local_location_store(
    location: FfiServerLocalLocation,
    repository: FfiEngineRepositoryLocation,
    persistence: Box<dyn FfiPersistencePort>,
) {
    let adapter = FfiPersistenceAdapter::new(persistence);
    ServerLocalLocation::store(&location.into(), &repository.into(), &adapter);
}

/// 向 Rust 原生 `FfiFilePersistence` 保存指定服务器仓库的本机位置配置。
#[uniffi::export]
pub fn ffi_server_local_location_store_in_file(
    location: FfiServerLocalLocation,
    repository: FfiEngineRepositoryLocation,
    persistence: Arc<FfiFilePersistence>,
) {
    ServerLocalLocation::store(
        &location.into(),
        &repository.into(),
        persistence.inner().as_ref(),
    );
}

/// 远端目录与本机挂载路径映射关系的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiRemoteMount {
    /// 远端规范化绝对路径。
    pub remote_path: String,

    /// 本机挂载路径。
    pub local_path: String,
}

impl From<RemoteMount> for FfiRemoteMount {
    fn from(value: RemoteMount) -> Self {
        Self {
            remote_path: value.remote_path,
            local_path: value.local_path,
        }
    }
}

impl From<FfiRemoteMount> for RemoteMount {
    fn from(value: FfiRemoteMount) -> Self {
        RemoteMount::new(value.remote_path, value.local_path)
    }
}

/// 将给定远端路径按挂载映射换算为本机路径。
#[uniffi::export]
pub fn ffi_remote_mount_local_path(mount: FfiRemoteMount, remote_path: String) -> Option<String> {
    RemoteMount::from(mount).local_path_for(&remote_path)
}

/// 挂载或目录核对失败结构化原因的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiLocalLocationFailureReason {
    /// SMB 挂载返回状态码与系统说明。
    Smb {
        /// NetFS 状态码。
        status: i32,

        /// 系统描述。
        description: String,
    },

    /// sshfs 进程退出失败。
    Sshfs {
        /// 退出状态码。
        status: i32,

        /// 标准错误输出。
        standard_error: String,
    },

    /// 挂载进程启动失败。
    Launch {
        /// 系统描述。
        description: String,
    },

    /// 挂载共享不包含目标仓库。
    NotInShare,

    /// 选定或挂载的文件夹不匹配该仓库。
    FolderRejected {
        /// 缩写后的本机路径。
        abbreviated_path: String,

        /// 服务器仓库显示路径。
        repository_display_path: String,
    },

    /// 原始文本错误说明。
    Raw {
        /// 文本说明。
        text: String,
    },
}

impl From<LocalLocationFailureReason> for FfiLocalLocationFailureReason {
    fn from(value: LocalLocationFailureReason) -> Self {
        match value {
            LocalLocationFailureReason::Smb {
                status,
                description,
            } => Self::Smb {
                status,
                description,
            },
            LocalLocationFailureReason::Sshfs {
                status,
                standard_error,
            } => Self::Sshfs {
                status,
                standard_error,
            },
            LocalLocationFailureReason::Launch { description } => Self::Launch { description },
            LocalLocationFailureReason::NotInShare => Self::NotInShare,
            LocalLocationFailureReason::FolderRejected {
                abbreviated_path,
                repository_display_path,
            } => Self::FolderRejected {
                abbreviated_path,
                repository_display_path,
            },
            LocalLocationFailureReason::Raw { text } => Self::Raw { text },
        }
    }
}

impl From<FfiLocalLocationFailureReason> for LocalLocationFailureReason {
    fn from(value: FfiLocalLocationFailureReason) -> Self {
        match value {
            FfiLocalLocationFailureReason::Smb {
                status,
                description,
            } => Self::Smb {
                status,
                description,
            },
            FfiLocalLocationFailureReason::Sshfs {
                status,
                standard_error,
            } => Self::Sshfs {
                status,
                standard_error,
            },
            FfiLocalLocationFailureReason::Launch { description } => Self::Launch { description },
            FfiLocalLocationFailureReason::NotInShare => Self::NotInShare,
            FfiLocalLocationFailureReason::FolderRejected {
                abbreviated_path,
                repository_display_path,
            } => Self::FolderRejected {
                abbreviated_path,
                repository_display_path,
            },
            FfiLocalLocationFailureReason::Raw { text } => Self::Raw { text },
        }
    }
}

/// 挂载失败记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiLocalLocationFailureRecord {
    /// 结构化原因枚举。
    pub reason_kind: FfiLocalLocationFailureReason,

    /// 原始输出文本。
    pub output: Option<String>,
}

impl From<LocalLocationFailureRecord> for FfiLocalLocationFailureRecord {
    fn from(value: LocalLocationFailureRecord) -> Self {
        Self {
            reason_kind: value.reason_kind.into(),
            output: value.output,
        }
    }
}

impl From<FfiLocalLocationFailureRecord> for LocalLocationFailureRecord {
    fn from(value: FfiLocalLocationFailureRecord) -> Self {
        Self {
            reason_kind: value.reason_kind.into(),
            output: value.output,
        }
    }
}

/// 无法在文件管理器中显示服务器仓库或工作树原因的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiRevealFinderIssue {
    /// 指定文件夹当前不存在。
    FolderMissing {
        /// 缩写后的本机文件夹路径。
        abbreviated_path: String,
    },

    /// 上一次挂载失败。
    Failed {
        /// 失败结构化原因。
        reason: FfiLocalLocationFailureReason,
    },

    /// 尚未挂载到本机。
    NotMounted {
        /// 仓库显示路径。
        repository_display_path: String,
    },

    /// 尚未连接到服务器或仍在查找。
    NotConnected {
        /// SSH 主机别名。
        host: String,
    },
}

impl From<RevealFinderIssue> for FfiRevealFinderIssue {
    fn from(value: RevealFinderIssue) -> Self {
        match value {
            RevealFinderIssue::FolderMissing { abbreviated_path } => {
                Self::FolderMissing { abbreviated_path }
            }
            RevealFinderIssue::Failed { reason } => Self::Failed {
                reason: reason.into(),
            },
            RevealFinderIssue::NotMounted {
                repository_display_path,
            } => Self::NotMounted {
                repository_display_path,
            },
            RevealFinderIssue::NotConnected { host } => Self::NotConnected { host },
        }
    }
}

impl From<FfiRevealFinderIssue> for RevealFinderIssue {
    fn from(value: FfiRevealFinderIssue) -> Self {
        match value {
            FfiRevealFinderIssue::FolderMissing { abbreviated_path } => {
                Self::FolderMissing { abbreviated_path }
            }
            FfiRevealFinderIssue::Failed { reason } => Self::Failed {
                reason: reason.into(),
            },
            FfiRevealFinderIssue::NotMounted {
                repository_display_path,
            } => Self::NotMounted {
                repository_display_path,
            },
            FfiRevealFinderIssue::NotConnected { host } => Self::NotConnected { host },
        }
    }
}

/// 单个远端目录查找结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMountLookup {
    /// 正在查找。
    Searching,

    /// 已找到并核对通过。
    Found {
        /// 挂载映射记录。
        mount: FfiRemoteMount,
    },

    /// 当前未挂载。
    NotMounted,
}

impl From<MountLookup> for FfiMountLookup {
    fn from(value: MountLookup) -> Self {
        match value {
            MountLookup::Searching => Self::Searching,
            MountLookup::Found(mount) => Self::Found {
                mount: mount.into(),
            },
            MountLookup::NotMounted => Self::NotMounted,
        }
    }
}

/// 仓库目录当前本机可用状态的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMountStatus {
    /// 已知可用本机路径。
    Available {
        /// 本机绝对路径。
        local_path: String,
    },

    /// 尚无查找结果。
    Unknown,

    /// 正在查找已挂载网络卷。
    Searching,

    /// 正在执行挂载。
    Mounting,

    /// 确认未挂载。
    NotMounted,

    /// 上次挂载失败。
    Failed {
        /// 失败记录。
        failure: FfiLocalLocationFailureRecord,
    },

    /// 指定文件夹当前不存在。
    FolderMissing {
        /// 缺失的文件夹路径。
        folder: String,
    },
}

impl From<MountStatus> for FfiMountStatus {
    fn from(value: MountStatus) -> Self {
        match value {
            MountStatus::Available { local_path } => Self::Available { local_path },
            MountStatus::Unknown => Self::Unknown,
            MountStatus::Searching => Self::Searching,
            MountStatus::Mounting => Self::Mounting,
            MountStatus::NotMounted => Self::NotMounted,
            MountStatus::Failed(failure) => Self::Failed {
                failure: failure.into(),
            },
            MountStatus::FolderMissing { folder } => Self::FolderMissing { folder },
        }
    }
}

/// 文件夹可用性探测操作类型的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFolderProbeKind {
    /// 检查目录是否存在。
    DirectoryExists,

    /// 检查文件夹是否为已挂载卷根目录。
    IsVolumeRoot,
}

impl From<FolderProbeKind> for FfiFolderProbeKind {
    fn from(value: FolderProbeKind) -> Self {
        match value {
            FolderProbeKind::DirectoryExists => Self::DirectoryExists,
            FolderProbeKind::IsVolumeRoot => Self::IsVolumeRoot,
        }
    }
}

/// 异步文件夹可用性探测指令的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFolderProbeCommand {
    /// 单调递增探测令牌。
    pub token: u64,

    /// 探测类型。
    pub kind: FfiFolderProbeKind,

    /// 目标文件夹路径。
    pub folder: String,
}

impl From<FolderProbeCommand> for FfiFolderProbeCommand {
    fn from(value: FolderProbeCommand) -> Self {
        Self {
            token: value.token,
            kind: value.kind.into(),
            folder: value.folder,
        }
    }
}

/// 单目录挂载查找计划的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiLocateTaskPlan {
    /// 待查找的远端绝对路径。
    pub remote_path: String,

    /// 单调递增查找令牌。
    pub token: u64,
}

impl From<LocateTaskPlan> for FfiLocateTaskPlan {
    fn from(value: LocateTaskPlan) -> Self {
        Self {
            remote_path: value.remote_path,
            token: value.token,
        }
    }
}

/// 卷变化后探测与重查计划汇总的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiVolumesChangedPlan {
    /// 若当前方式带文件夹，返回新的后台探测指令。
    pub folder_probe: Option<FfiFolderProbeCommand>,

    /// 全部已查目录的重查计划列表。
    pub locate_plans: Vec<FfiLocateTaskPlan>,
}

impl From<VolumesChangedPlan> for FfiVolumesChangedPlan {
    fn from(value: VolumesChangedPlan) -> Self {
        Self {
            folder_probe: value.folder_probe.map(Into::into),
            locate_plans: value.locate_plans.into_iter().map(Into::into).collect(),
        }
    }
}

/// 每次开仓一次性后台静默挂载计划的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBackgroundMountPlan {
    /// 目标服务器仓库。
    pub repository: FfiEngineRepositoryLocation,

    /// 当前本机位置配置。
    pub location: FfiServerLocalLocation,
}

impl From<BackgroundMountPlan> for FfiBackgroundMountPlan {
    fn from(value: BackgroundMountPlan) -> Self {
        Self {
            repository: value.repository.into(),
            location: value.location.into(),
        }
    }
}

/// 单次挂载操作身份票据的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMountTicket {
    /// 递增挂载令牌。
    pub token: u64,

    /// 开始挂载时的服务器仓库位置。
    pub repository: FfiEngineRepositoryLocation,

    /// 开始挂载时的本机位置配置。
    pub location: FfiServerLocalLocation,
}

impl From<MountTicket> for FfiMountTicket {
    fn from(value: MountTicket) -> Self {
        Self {
            token: value.token,
            repository: value.repository.into(),
            location: value.location.into(),
        }
    }
}

impl From<FfiMountTicket> for MountTicket {
    fn from(value: FfiMountTicket) -> Self {
        Self {
            token: value.token,
            repository: value.repository.into(),
            location: value.location.into(),
        }
    }
}

/// 平台挂载执行结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMountResult {
    /// 挂载并核对成功，携带要保存的新本机位置。
    Success {
        /// 新本机位置。
        location: FfiServerLocalLocation,
    },

    /// 挂载或核对失败。
    Failure {
        /// 失败记录。
        failure: FfiLocalLocationFailureRecord,
    },
}

/// 一次挂载结束结算结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiMountFinishOutcome {
    /// 挂载成功并已持久化保存。
    Saved {
        /// 保存后的本机位置。
        location: FfiServerLocalLocation,

        /// 若包含文件夹，返回后台探测指令。
        folder_probe: Option<FfiFolderProbeCommand>,
    },

    /// 挂载失败并已记录失败原因。
    Failed {
        /// 失败记录。
        failure: FfiLocalLocationFailureRecord,
    },

    /// 期间仓库或配置方式变化，结果已丢弃。
    Discarded,
}

impl From<MountFinishOutcome> for FfiMountFinishOutcome {
    fn from(value: MountFinishOutcome) -> Self {
        match value {
            MountFinishOutcome::Saved {
                location,
                folder_probe,
            } => Self::Saved {
                location: location.into(),
                folder_probe: folder_probe.map(Into::into),
            },
            MountFinishOutcome::Failed { failure } => Self::Failed {
                failure: failure.into(),
            },
            MountFinishOutcome::Discarded => Self::Discarded,
        }
    }
}

/// 服务器仓库与外部工作树本机位置无头状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiMountStateEngine {
    /// 底层本机位置状态机。
    inner: Arc<MountStateEngine>,
}

#[uniffi::export]
impl FfiMountStateEngine {
    /// 创建初始未打开仓库的本机位置状态机。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(MountStateEngine::new()),
        })
    }

    /// 返回当前打开的仓库位置。
    pub fn repository(&self) -> Option<FfiEngineRepositoryLocation> {
        self.inner.repository().map(Into::into)
    }

    /// 返回当前本机位置配置。
    pub fn location(&self) -> FfiServerLocalLocation {
        self.inner.location().into()
    }

    /// 返回所有已查目录的查找结果映射拷贝。
    pub fn lookups(&self) -> HashMap<String, FfiMountLookup> {
        self.inner
            .lookups()
            .into_iter()
            .map(|(path, lookup)| (path, lookup.into()))
            .collect()
    }

    /// 返回方式携带的文件夹当前是否可用。
    pub fn is_folder_available(&self) -> bool {
        self.inner.is_folder_available()
    }

    /// 返回当前是否正在挂载仓库目录。
    pub fn is_mounting(&self) -> bool {
        self.inner.is_mounting()
    }

    /// 返回最近一次挂载失败记录。
    pub fn failure(&self) -> Option<FfiLocalLocationFailureRecord> {
        self.inner.failure().map(Into::into)
    }

    /// 返回是否已建立过查找源。
    pub fn has_source(&self) -> bool {
        self.inner.has_source()
    }

    /// 返回是否已开启卷变化监听。
    pub fn is_observing_volumes(&self) -> bool {
        self.inner.is_observing_volumes()
    }

    /// 返回当前开仓周期是否仍有未消费的后台静默挂载标记。
    pub fn background_mount_pending(&self) -> bool {
        self.inner.background_mount_pending()
    }

    /// 返回仓库目录当前的本机可用状态。
    pub fn status(&self) -> FfiMountStatus {
        self.inner.status().into()
    }

    /// 返回仓库目录当前对应的本机挂载映射。
    pub fn repository_mount(&self) -> Option<FfiRemoteMount> {
        self.inner.repository_mount().map(Into::into)
    }

    /// 返回仓库目录不能直接在文件管理器中显示的结构化原因。
    pub fn unavailable_issue(
        &self,
        abbreviated_folder: Option<String>,
    ) -> Option<FfiRevealFinderIssue> {
        self.inner
            .unavailable_issue(abbreviated_folder.as_deref())
            .map(Into::into)
    }

    /// 返回工作树不能直接在文件管理器中显示的结构化原因。
    pub fn worktree_unavailable_issue(
        &self,
        worktree: FfiWorktree,
        abbreviated_folder: Option<String>,
    ) -> Option<FfiRevealFinderIssue> {
        let core_worktree: Worktree = worktree.into();
        self.inner
            .worktree_unavailable_issue(&core_worktree, abbreviated_folder.as_deref())
            .map(Into::into)
    }

    /// 筛选需在后台查找挂载的外部工作树路径。
    pub fn worktree_paths_to_locate(&self, worktrees: Vec<FfiWorktree>) -> Vec<String> {
        let core_worktrees: Vec<Worktree> = worktrees.into_iter().map(Into::into).collect();
        self.inner.worktree_paths_to_locate(&core_worktrees)
    }

    /// 将服务器上的远端路径解析为当前已知的本机路径。
    pub fn resolve_local_path_for_remote(&self, remote_path: String) -> Option<String> {
        self.inner.resolve_local_path_for_remote(&remote_path)
    }

    /// 载入打开仓库时读出的本机位置配置。
    pub fn load(
        &self,
        location: FfiServerLocalLocation,
        repository: FfiEngineRepositoryLocation,
        mounts_in_background: bool,
    ) -> Option<FfiFolderProbeCommand> {
        self.inner
            .load(location.into(), repository.into(), mounts_in_background)
            .map(Into::into)
    }

    /// 切换运行期本机位置配置。
    pub fn apply(&self, location: FfiServerLocalLocation) -> Option<FfiFolderProbeCommand> {
        self.inner.apply(location.into()).map(Into::into)
    }

    /// 持久化并应用新的本机位置配置。
    pub fn save(
        &self,
        location: FfiServerLocalLocation,
        persistence: Box<dyn FfiPersistencePort>,
    ) -> Option<FfiFolderProbeCommand> {
        let adapter = FfiPersistenceAdapter::new(persistence);
        self.inner.save(location.into(), &adapter).map(Into::into)
    }

    /// 使用 Rust 原生 `FfiFilePersistence` 持久化并应用新的本机位置配置。
    pub fn save_with_file_persistence(
        &self,
        location: FfiServerLocalLocation,
        persistence: Arc<FfiFilePersistence>,
    ) -> Option<FfiFolderProbeCommand> {
        self.inner
            .save(location.into(), persistence.inner().as_ref())
            .map(Into::into)
    }

    /// 回填异步文件夹探测结果。
    pub fn complete_folder_probe(&self, token: u64, available: bool) -> bool {
        self.inner.complete_folder_probe(token, available)
    }

    /// 回填同步文件夹核对结果。
    pub fn complete_sync_folder_check(
        &self,
        expected_location: FfiServerLocalLocation,
        available: bool,
    ) -> bool {
        self.inner
            .complete_sync_folder_check(&expected_location.into(), available)
    }

    /// 规划需要查找挂载的远端路径。
    pub fn plan_locate(&self, paths: Vec<String>, refreshes: bool) -> Vec<FfiLocateTaskPlan> {
        self.inner
            .plan_locate(&paths, refreshes)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 回填单条目录查找结果。
    pub fn complete_locate(
        &self,
        path: String,
        token: u64,
        found_local_path: Option<String>,
    ) -> bool {
        self.inner.complete_locate(&path, token, found_local_path)
    }

    /// 直接记录已知并核对通过的远端目录挂载映射。
    pub fn record_found(&self, remote_path: String, local_path: String) {
        self.inner.record_found(&remote_path, &local_path);
    }

    /// 重连后规划对所有此前记为 `NotMounted` 目录的重新查找任务。
    pub fn plan_relocate_unmounted(&self) -> Vec<FfiLocateTaskPlan> {
        self.inner
            .plan_relocate_unmounted()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 本机卷列表变化后重新探测文件夹并规划重查所有已查过目录。
    pub fn plan_volumes_changed(&self) -> FfiVolumesChangedPlan {
        self.inner.plan_volumes_changed().into()
    }

    /// 清除待执行的后台静默挂载标记。
    pub fn clear_background_mount_pending(&self) {
        self.inner.clear_background_mount_pending();
    }

    /// 原子消费一次开仓周期的后台静默重挂资格。
    pub fn take_background_mount_plan(&self) -> Option<FfiBackgroundMountPlan> {
        self.inner.take_background_mount_plan().map(Into::into)
    }

    /// 评估当前是否满足后台静默自动重挂条件。
    pub fn evaluate_background_mount_eligibility(
        &self,
        supported_methods: Vec<FfiRemoteMountMethod>,
        sshfs_folder_is_volume_root: bool,
    ) -> bool {
        let methods: Vec<RemoteMountMethod> =
            supported_methods.into_iter().map(Into::into).collect();
        self.inner
            .evaluate_background_mount_eligibility(&methods, sshfs_folder_is_volume_root)
    }

    /// 开始一次挂载操作并分配令牌。
    pub fn begin_mount(&self) -> Option<FfiMountTicket> {
        self.inner.begin_mount().map(Into::into)
    }

    /// 结束并结算挂载结果。
    pub fn finish_mount(
        &self,
        ticket: FfiMountTicket,
        result: FfiMountResult,
        persistence: Box<dyn FfiPersistencePort>,
    ) -> FfiMountFinishOutcome {
        let adapter = FfiPersistenceAdapter::new(persistence);
        let core_result = match result {
            FfiMountResult::Success { location } => Ok(location.into()),
            FfiMountResult::Failure { failure } => Err(failure.into()),
        };

        self.inner
            .finish_mount(&ticket.into(), core_result, &adapter)
            .into()
    }

    /// 使用 Rust 原生 `FfiFilePersistence` 结束并结算挂载结果。
    pub fn finish_mount_with_file_persistence(
        &self,
        ticket: FfiMountTicket,
        result: FfiMountResult,
        persistence: Arc<FfiFilePersistence>,
    ) -> FfiMountFinishOutcome {
        let core_result = match result {
            FfiMountResult::Success { location } => Ok(location.into()),
            FfiMountResult::Failure { failure } => Err(failure.into()),
        };

        self.inner
            .finish_mount(&ticket.into(), core_result, persistence.inner().as_ref())
            .into()
    }

    /// 关仓或重置时清空全部查找、挂载与监听状态。
    pub fn reset(&self) {
        self.inner.reset();
    }
}

/// Show in Finder 表单步骤携带信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiShowInFinderFormInput {
    /// 无法自动定位的原因。
    pub reason: Option<FfiRevealFinderIssue>,

    /// 挂载失败详情。
    pub failure: Option<FfiLocalLocationFailureRecord>,
}

impl From<ShowInFinderFormInput> for FfiShowInFinderFormInput {
    fn from(value: ShowInFinderFormInput) -> Self {
        Self {
            reason: value.reason.map(Into::into),
            failure: value.failure.map(Into::into),
        }
    }
}

/// Show in Finder 4 步交互流程阶段的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiShowInFinderStep {
    /// 正在连接服务器。
    Connecting,

    /// 正在查找已挂载卷或验证文件夹。
    Searching,

    /// 正在执行交互式挂载。
    Mounting,

    /// 连接服务器失败。
    Failed,

    /// 已切换至本机位置表单。
    Form {
        /// 表单携带的提示原因与挂载失败信息。
        input: FfiShowInFinderFormInput,
    },
}

impl From<ShowInFinderStep> for FfiShowInFinderStep {
    fn from(value: ShowInFinderStep) -> Self {
        match value {
            ShowInFinderStep::Connecting => Self::Connecting,
            ShowInFinderStep::Searching => Self::Searching,
            ShowInFinderStep::Mounting => Self::Mounting,
            ShowInFinderStep::Failed => Self::Failed,
            ShowInFinderStep::Form(input) => Self::Form {
                input: input.into(),
            },
        }
    }
}

/// Show in Finder 状态推进动作指令的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiShowInFinderTransition {
    /// 进入查找阶段。
    Search,

    /// 进入交互式挂载阶段。
    Mount,

    /// 已取得可用本机路径列表。
    Reveal {
        /// 换算出的本机路径列表。
        local_paths: Vec<String>,
    },

    /// 已切换到表单阶段。
    ShowForm {
        /// 无法直接显示的提示原因。
        reason: Option<FfiRevealFinderIssue>,

        /// 挂载失败详情。
        failure: Option<FfiLocalLocationFailureRecord>,
    },

    /// 连接失败。
    Failed,

    /// 流程已不可继续，保持进行中阶段供外层静默关闭。
    Ended,

    /// 流程已被用户取消。
    Stop,
}

impl From<ShowInFinderTransition> for FfiShowInFinderTransition {
    fn from(value: ShowInFinderTransition) -> Self {
        match value {
            ShowInFinderTransition::Search => Self::Search,
            ShowInFinderTransition::Mount => Self::Mount,
            ShowInFinderTransition::Reveal { local_paths } => Self::Reveal { local_paths },
            ShowInFinderTransition::ShowForm { reason, failure } => Self::ShowForm {
                reason: reason.map(Into::into),
                failure: failure.map(Into::into),
            },
            ShowInFinderTransition::Failed => Self::Failed,
            ShowInFinderTransition::Ended => Self::Ended,
            ShowInFinderTransition::Stop => Self::Stop,
        }
    }
}

/// Show in Finder 4 步无头流程状态机的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiShowInFinderFlowEngine {
    /// 底层流程状态机。
    inner: ShowInFinderFlowEngine,
}

#[uniffi::export]
impl FfiShowInFinderFlowEngine {
    /// 创建 Show in Finder 流程状态机。
    #[uniffi::constructor]
    pub fn new(
        mounts: Arc<FfiMountStateEngine>,
        host: String,
        paths: Vec<String>,
        is_connected: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: ShowInFinderFlowEngine::new(
                Arc::clone(&mounts.inner),
                host,
                paths,
                is_connected,
            ),
        })
    }

    /// 返回关联主机别名。
    pub fn host(&self) -> String {
        self.inner.host().to_owned()
    }

    /// 返回待显示的远端路径列表。
    pub fn paths(&self) -> Vec<String> {
        self.inner.paths().to_vec()
    }

    /// 返回当前流程步骤。
    pub fn step(&self) -> FfiShowInFinderStep {
        self.inner.step().into()
    }

    /// 流程是否仍处于连接、查找或挂载的进行中阶段。
    pub fn is_in_progress(&self) -> bool {
        self.inner.is_in_progress()
    }

    /// 返回用户是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }

    /// 返回弹窗是否已标记关闭。
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// 标记用户取消。
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// 幂等标记弹窗已关闭。
    pub fn mark_closed(&self) -> bool {
        self.inner.mark_closed()
    }

    /// 连接成功推进。
    pub fn on_connected(&self) -> FfiShowInFinderTransition {
        self.inner.on_connected().into()
    }

    /// 连接失败推进。
    pub fn on_connection_failed(&self) -> FfiShowInFinderTransition {
        self.inner.on_connection_failed().into()
    }

    /// 连接提前结束推进。
    pub fn on_connection_ended(&self) -> FfiShowInFinderTransition {
        self.inner.on_connection_ended().into()
    }

    /// 查找结束推进。
    pub fn on_search_finished(
        &self,
        abbreviated_folder: Option<String>,
    ) -> FfiShowInFinderTransition {
        self.inner
            .on_search_finished(abbreviated_folder.as_deref())
            .into()
    }

    /// 交互挂载结束推进。
    pub fn on_mount_finished(&self) -> FfiShowInFinderTransition {
        self.inner.on_mount_finished().into()
    }

    /// 表单保存并等待自动查找完成后解析最终本机路径列表。
    pub fn resolve_saved_paths(&self) -> Option<Vec<String>> {
        self.inner.resolve_saved_paths()
    }
}
