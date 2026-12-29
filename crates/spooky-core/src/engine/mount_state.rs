//! 服务器仓库本机位置持久化迁移、挂载查找跨平台状态机与 Show in Finder 流程状态机。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::navigation::NavRepositoryLocation;
use crate::references::worktrees::Worktree;

use super::ports::PersistencePort;
use super::wire::EngineRepositoryLocation;

/// Spooky 支持将服务器仓库目录挂载到本机的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteMountMethod {
    /// 经 SMB 挂载服务器共享。
    Smb,

    /// 经 sshfs 通过 SFTP 挂载仓库目录。
    Sshfs,
}

/// 服务器仓库本机位置配置方式（不含关联路径或共享 URL）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerLocalLocationMethod {
    /// 在本机已挂载的网络卷里自动查找。
    Automatic,

    /// 自动查找并在未挂载时由 Spooky 挂载 SMB 共享。
    SmbMount,

    /// 由 Spooky 用 sshfs 挂载到指定本机文件夹。
    SshfsMount,

    /// 用户手动指定的本机文件夹。
    ChosenFolder,
}

impl ServerLocalLocationMethod {
    /// 返回与 Swift `ServerLocalLocation.Method.rawValue` 兼容的持久化原始值。
    pub const fn raw_value(&self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::SmbMount => "smbMount",
            Self::SshfsMount => "sshfsMount",
            Self::ChosenFolder => "chosenFolder",
        }
    }

    /// 从持久化原始值解析本机位置配置方式。
    pub fn from_raw_value(raw: &str) -> Option<Self> {
        match raw {
            "automatic" => Some(Self::Automatic),
            "smbMount" => Some(Self::SmbMount),
            "sshfsMount" => Some(Self::SshfsMount),
            "chosenFolder" => Some(Self::ChosenFolder),
            _ => None,
        }
    }

    /// 由 Spooky 负责挂载的方式对应的挂载方法；其余方式为 `None`。
    pub const fn mounting(&self) -> Option<RemoteMountMethod> {
        match self {
            Self::SmbMount => Some(RemoteMountMethod::Smb),
            Self::SshfsMount => Some(RemoteMountMethod::Sshfs),
            Self::Automatic | Self::ChosenFolder => None,
        }
    }
}

/// 服务器仓库目录在本机的位置确定方式。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum ServerLocalLocation {
    /// 在本机已挂载的网络卷里自动查找。
    #[default]
    Automatic,

    /// 自动查找，未挂载时经 SMB 挂载指定（或交互选择的）共享。
    SmbMount {
        /// 上次成功挂载后记录的重新挂载地址，不含密码。
        share: Option<String>,
    },

    /// 由 Spooky 用 sshfs 挂载到指定本机文件夹。
    SshfsMount {
        /// 挂载目标文件夹本机路径。
        folder: String,
    },

    /// 手动指定的本机文件夹。
    ChosenFolder {
        /// 手动指定的本机文件夹路径。
        folder: String,
    },
}

impl ServerLocalLocation {
    /// 按仓库保存本机位置配置的新持久化键（以 `display_path` 为键）。
    pub const KEY: &'static str = "serverLocalLocations";

    /// 仅保存手动指定文件夹的旧持久化键；读取时逐项迁移进 `KEY`。
    pub const LEGACY_KEY: &'static str = "serverLocalFolders";

    /// 返回当前方式枚举。
    pub const fn method(&self) -> ServerLocalLocationMethod {
        match self {
            Self::Automatic => ServerLocalLocationMethod::Automatic,
            Self::SmbMount { .. } => ServerLocalLocationMethod::SmbMount,
            Self::SshfsMount { .. } => ServerLocalLocationMethod::SshfsMount,
            Self::ChosenFolder { .. } => ServerLocalLocationMethod::ChosenFolder,
        }
    }

    /// 方式携带的本机文件夹路径（仅 `SshfsMount` 与 `ChosenFolder` 为 `Some`）。
    pub fn folder(&self) -> Option<&str> {
        match self {
            Self::SshfsMount { folder } | Self::ChosenFolder { folder } => Some(folder.as_str()),
            Self::Automatic | Self::SmbMount { .. } => None,
        }
    }

    /// 读取指定服务器仓库记录的本机位置；若仅存在于旧键 `serverLocalFolders` 则原子取出并仅在目标缺失时迁入新键。
    pub fn stored(
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
    ) -> Self {
        let id = repository.display_path();

        if let Some(record) = persistence
            .nested_string_dictionary(Self::KEY)
            .and_then(|mut all| all.remove(&id))
        {
            return Self::from_record(&record).unwrap_or(Self::Automatic);
        }

        let Some(path) = persistence.take_string_dictionary_entry(Self::LEGACY_KEY, &id) else {
            return Self::Automatic;
        };

        let location = Self::ChosenFolder { folder: path };
        let _ = persistence.insert_nested_string_dictionary_entry_if_absent(
            Self::KEY,
            &id,
            location.to_record(),
        );

        persistence
            .nested_string_dictionary(Self::KEY)
            .and_then(|mut all| all.remove(&id))
            .and_then(|record| Self::from_record(&record))
            .unwrap_or(location)
    }

    /// 保存指定服务器仓库的本机位置配置；`Automatic` 为默认行为，从字典中移除该仓库条目。
    pub fn store(
        location: &Self,
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
    ) {
        let id = repository.display_path();
        let record = (!matches!(location, Self::Automatic)).then(|| location.to_record());
        persistence.set_nested_string_dictionary_entry(Self::KEY, &id, record);
    }

    /// 序列化为持久化字典记录。
    fn to_record(&self) -> HashMap<String, String> {
        let mut record = HashMap::new();
        record.insert("method".to_owned(), self.method().raw_value().to_owned());

        match self {
            Self::SmbMount { share } => {
                if let Some(url) = share {
                    record.insert("share".to_owned(), url.clone());
                }
            }

            Self::SshfsMount { folder } | Self::ChosenFolder { folder } => {
                record.insert("folder".to_owned(), folder.clone());
            }

            Self::Automatic => {}
        }

        record
    }

    /// 从持久化字典记录反序列化；方式未知或缺少必需文件夹时返回 `None`。
    fn from_record(record: &HashMap<String, String>) -> Option<Self> {
        let method = record
            .get("method")
            .and_then(|raw| ServerLocalLocationMethod::from_raw_value(raw))?;

        match method {
            ServerLocalLocationMethod::Automatic => Some(Self::Automatic),

            ServerLocalLocationMethod::SmbMount => Some(Self::SmbMount {
                share: record.get("share").filter(|s| !s.is_empty()).cloned(),
            }),

            ServerLocalLocationMethod::SshfsMount => {
                let folder = record.get("folder")?.clone();
                Some(Self::SshfsMount { folder })
            }

            ServerLocalLocationMethod::ChosenFolder => {
                let folder = record.get("folder")?.clone();
                Some(Self::ChosenFolder { folder })
            }
        }
    }
}

/// 远端目录与本机已挂载路径的映射关系。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteMount {
    /// 远端绝对路径（已规范化，不含末尾多余 `/`）。
    pub remote_path: String,

    /// 对应的本机目录路径。
    pub local_path: String,
}

impl RemoteMount {
    /// 规范化远端路径并建立映射记录。
    pub fn new(remote_path: impl Into<String>, local_path: impl Into<String>) -> Self {
        let raw_remote = remote_path.into();

        // 含 NUL 字节的非法远端路径原样保留，交由后续映射校验直接拒绝，避免退化为根路径 “/”。
        let normalized_remote = try_normalize_posix_path(&raw_remote).unwrap_or(raw_remote);

        Self {
            remote_path: normalized_remote,
            local_path: local_path.into(),
        }
    }

    /// 将位于该远端目录内的路径换算为本机绝对路径；不在目录内或含非法路径段时返回 `None`。
    pub fn local_path_for(&self, path: &str) -> Option<String> {
        if self.local_path.as_bytes().contains(&0) {
            return None;
        }

        let normalized_remote = try_normalize_posix_path(&self.remote_path)?;
        let normalized = try_normalize_posix_path(path)?;

        if normalized == normalized_remote {
            return Some(self.local_path.clone());
        }

        let base = if normalized_remote == "/" {
            "/".to_owned()
        } else {
            format!("{normalized_remote}/")
        };

        let relative = normalized.strip_prefix(&base)?;

        if is_windows_local_path(&self.local_path) {
            return join_windows_local_path(&self.local_path, relative);
        }

        let local_base = self.local_path.trim_end_matches('/');

        if local_base.is_empty() {
            Some(format!("/{relative}"))
        } else {
            Some(format!("{local_base}/{relative}"))
        }
    }
}

/// 挂载或目录核对失败的结构化原因。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LocalLocationFailureReason {
    /// SMB 挂载返回系统状态码与可读说明。
    Smb {
        /// NetFS 返回的状态码。
        status: i32,

        /// 系统错误描述。
        description: String,
    },

    /// sshfs 进程退出失败。
    Sshfs {
        /// 进程退出状态码。
        status: i32,

        /// 标准错误输出文本。
        standard_error: String,
    },

    /// 挂载进程启动失败。
    Launch {
        /// 系统错误描述。
        description: String,
    },

    /// 挂载的共享不包含目标仓库目录。
    NotInShare,

    /// 选定或挂载的本机目录与服务器仓库不匹配。
    FolderRejected {
        /// 缩写后的本机目录路径。
        abbreviated_path: String,

        /// 服务器仓库显示路径。
        repository_display_path: String,
    },

    /// 原始文本错误说明。
    Raw {
        /// 错误说明文本。
        text: String,
    },
}

/// 挂载失败记录（结构化原因 + 可选原始输出）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalLocationFailureRecord {
    /// 结构化原因枚举。
    pub reason_kind: LocalLocationFailureReason,

    /// 原始输出文本（如状态码字符串），无则为 `None`。
    pub output: Option<String>,
}

/// 无法在文件管理器中直接显示服务器仓库或工作树的结构化原因。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RevealFinderIssue {
    /// 手动指定或 sshfs 挂载的文件夹当前不存在。
    FolderMissing {
        /// 缩写后的文件夹路径。
        abbreviated_path: String,
    },

    /// 上一次挂载失败。
    Failed {
        /// 挂载失败的结构化原因。
        reason: LocalLocationFailureReason,
    },

    /// 仓库或工作树尚未挂载到本机。
    NotMounted {
        /// 仓库显示路径。
        repository_display_path: String,
    },

    /// 尚未连接到服务器或仍在查找挂载。
    NotConnected {
        /// SSH 主机别名。
        host: String,
    },
}

/// 单个远端目录的本机挂载查找结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountLookup {
    /// 正在查找。
    Searching,

    /// 已找到并核对通过。
    Found(RemoteMount),

    /// 本机当前未挂载该目录。
    NotMounted,
}

/// 仓库目录当前的本机可用状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountStatus {
    /// 已知可用本机路径。
    Available {
        /// 本机绝对路径。
        local_path: String,
    },

    /// 尚无查找结果（未打开仓库或尚未连接查找）。
    Unknown,

    /// 正在查找已挂载网络卷。
    Searching,

    /// Spooky 正在执行挂载。
    Mounting,

    /// 确认未挂载。
    NotMounted,

    /// 上次挂载失败。
    Failed(LocalLocationFailureRecord),

    /// 指定文件夹当前不存在。
    FolderMissing {
        /// 缺失的本机文件夹路径。
        folder: String,
    },
}

/// 平台侧执行文件夹探测的操作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FolderProbeKind {
    /// 检查本机目录是否存在。
    DirectoryExists,

    /// 检查本机文件夹是否为已挂载卷的根目录。
    IsVolumeRoot,
}

/// 派发给平台端口异步执行的文件夹可用性探测指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderProbeCommand {
    /// 单调递增探测令牌，用于丢弃过期回调结果。
    pub token: u64,

    /// 探测类型。
    pub kind: FolderProbeKind,

    /// 目标本机文件夹路径。
    pub folder: String,
}

/// 派发给平台端口异步执行的单目录挂载查找计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocateTaskPlan {
    /// 待查找的远端绝对路径。
    pub remote_path: String,

    /// 单调递增查找令牌，用于防止旧查找覆盖新查找。
    pub token: u64,
}

/// 卷变化后需执行的文件夹探测与重查计划汇总。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumesChangedPlan {
    /// 若当前方式带文件夹，返回新的后台探测指令。
    pub folder_probe: Option<FolderProbeCommand>,

    /// 对所有曾查找过的目录重新分配的查找计划。
    pub locate_plans: Vec<LocateTaskPlan>,
}

/// 每次开仓仅消费一次的后台静默挂载计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundMountPlan {
    /// 目标服务器仓库位置。
    pub repository: EngineRepositoryLocation,

    /// 当前本机位置配置。
    pub location: ServerLocalLocation,
}

/// 单次挂载操作的身份票据，用于结算时校验仓库与配置方式是否被换掉。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountTicket {
    /// 递增挂载令牌。
    pub token: u64,

    /// 开始挂载时的服务器仓库位置。
    pub repository: EngineRepositoryLocation,

    /// 开始挂载时的本机位置配置。
    pub location: ServerLocalLocation,
}

/// 一次挂载结束后的状态机结算结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountFinishOutcome {
    /// 挂载成功并已持久化最新配置。
    Saved {
        /// 保存后的本机位置（SMB 已附带实际共享地址）。
        location: ServerLocalLocation,

        /// 若包含文件夹，返回随之发起的后台探测指令。
        folder_probe: Option<FolderProbeCommand>,
    },

    /// 挂载失败并已记录失败原因。
    Failed {
        /// 失败记录。
        failure: LocalLocationFailureRecord,
    },

    /// 挂载期间仓库或配置方式已变化，或令牌已过期，结果已丢弃。
    Discarded,
}

/// 受互斥锁保护的本机位置内部状态。
#[derive(Default)]
struct MountStateInner {
    /// 当前打开的仓库位置。
    repository: Option<EngineRepositoryLocation>,

    /// 当前仓库目录的本机位置配置。
    location: ServerLocalLocation,

    /// 按远端目录路径索引的挂载查找结果。
    lookups: HashMap<String, MountLookup>,

    /// 按远端目录路径记录的最新查找令牌。
    search_tokens: HashMap<String, u64>,

    /// 递增查找令牌计数器。
    next_search_token: u64,

    /// 最新文件夹探测令牌。
    folder_check_token: u64,

    /// 方式携带的文件夹当前是否可用。
    is_folder_available: bool,

    /// 是否正在执行挂载。
    is_mounting: bool,

    /// 当前活跃挂载票据令牌。
    active_mount_token: Option<u64>,

    /// 递增挂载令牌计数器。
    next_mount_token: u64,

    /// 最近一次挂载失败记录。
    failure: Option<LocalLocationFailureRecord>,

    /// 当前开仓周期尚未执行的后台静默挂载标记。
    background_mount_pending: bool,

    /// 是否曾建立过查找源（即是否已有远端主机与执行器上下文）。
    has_source: bool,

    /// 是否已开启卷挂载 / 卸载监听。
    is_observing_volumes: bool,
}

impl MountStateInner {
    /// 依据当前方式调度新的文件夹探测令牌与指令（纯同步更新）。
    fn refresh_folder(&mut self) -> Option<FolderProbeCommand> {
        self.folder_check_token = self.folder_check_token.saturating_add(1);
        let token = self.folder_check_token;

        match &self.location {
            ServerLocalLocation::ChosenFolder { folder } => Some(FolderProbeCommand {
                token,
                kind: FolderProbeKind::DirectoryExists,
                folder: folder.clone(),
            }),

            ServerLocalLocation::SshfsMount { folder } => Some(FolderProbeCommand {
                token,
                kind: FolderProbeKind::IsVolumeRoot,
                folder: folder.clone(),
            }),

            ServerLocalLocation::Automatic | ServerLocalLocation::SmbMount { .. } => {
                self.is_folder_available = false;
                None
            }
        }
    }

    /// 切换配置方式、清空失败并按需作废带文件夹模式下仓库根目录的自动查找结果。
    fn apply(&mut self, location: ServerLocalLocation) -> Option<FolderProbeCommand> {
        if self.location != location {
            self.location = location;
        }

        self.failure = None;
        let probe = self.refresh_folder();

        if self.location.folder().is_some() {
            if let Some(repo_path) = self.repository.as_ref().map(|repo| repo.path().to_owned()) {
                self.search_tokens.remove(&repo_path);
                self.lookups.remove(&repo_path);
            }

            self.is_observing_volumes = true;
        }

        probe
    }

    /// 规划一组远端目录的查找任务并写入 `Searching` 状态。
    fn plan_locate(&mut self, paths: &[String], refreshes: bool) -> Vec<LocateTaskPlan> {
        self.has_source = true;
        self.is_observing_volumes = true;

        let skip_repo_path = if self.location.folder().is_some() {
            self.repository.as_ref().map(|repo| repo.path().to_owned())
        } else {
            None
        };

        let mut plans = Vec::new();

        for path in paths {
            if skip_repo_path.as_deref() == Some(path.as_str()) {
                continue;
            }

            if !refreshes && self.lookups.contains_key(path.as_str()) {
                continue;
            }

            self.next_search_token = self.next_search_token.saturating_add(1);
            let token = self.next_search_token;
            self.lookups.insert(path.clone(), MountLookup::Searching);
            self.search_tokens.insert(path.clone(), token);
            plans.push(LocateTaskPlan {
                remote_path: path.clone(),
                token,
            });
        }

        plans
    }

    /// 计算仓库目录当前的本机可用状态。
    fn status(&self) -> MountStatus {
        let Some(repo) = &self.repository else {
            return MountStatus::Unknown;
        };

        let path = repo.path();

        match &self.location {
            ServerLocalLocation::ChosenFolder { folder } => {
                if self.is_folder_available {
                    MountStatus::Available {
                        local_path: folder.clone(),
                    }
                } else {
                    MountStatus::FolderMissing {
                        folder: folder.clone(),
                    }
                }
            }

            ServerLocalLocation::SshfsMount { folder } => {
                if self.is_folder_available {
                    MountStatus::Available {
                        local_path: folder.clone(),
                    }
                } else if self.is_mounting {
                    MountStatus::Mounting
                } else if let Some(failure) = &self.failure {
                    MountStatus::Failed(failure.clone())
                } else {
                    MountStatus::NotMounted
                }
            }

            ServerLocalLocation::Automatic | ServerLocalLocation::SmbMount { .. } => {
                if let Some(MountLookup::Found(mount)) = self.lookups.get(path) {
                    return MountStatus::Available {
                        local_path: mount.local_path.clone(),
                    };
                }

                if self.is_mounting {
                    return MountStatus::Mounting;
                }

                if self.lookups.get(path) == Some(&MountLookup::Searching) {
                    return MountStatus::Searching;
                }

                if let Some(failure) = &self.failure {
                    return MountStatus::Failed(failure.clone());
                }

                if self.lookups.get(path) == Some(&MountLookup::NotMounted) {
                    MountStatus::NotMounted
                } else {
                    MountStatus::Unknown
                }
            }
        }
    }
}

/// 服务器仓库与外部工作树本机位置的跨平台无头状态机。
#[derive(Default)]
pub struct MountStateEngine {
    /// 受互斥锁保护的内部状态。
    inner: Mutex<MountStateInner>,
}

impl MountStateEngine {
    /// 创建初始未打开仓库的本机位置状态机。
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回当前打开的仓库位置（若有）。
    pub fn repository(&self) -> Option<EngineRepositoryLocation> {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .repository
            .clone()
    }

    /// 返回当前本机位置配置。
    pub fn location(&self) -> ServerLocalLocation {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .location
            .clone()
    }

    /// 返回所有已查目录的查找结果映射拷贝。
    pub fn lookups(&self) -> HashMap<String, MountLookup> {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .lookups
            .clone()
    }

    /// 返回方式携带的文件夹当前是否可用。
    pub fn is_folder_available(&self) -> bool {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .is_folder_available
    }

    /// 返回当前是否正在挂载仓库目录。
    pub fn is_mounting(&self) -> bool {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .is_mounting
    }

    /// 返回最近一次挂载失败记录。
    pub fn failure(&self) -> Option<LocalLocationFailureRecord> {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .failure
            .clone()
    }

    /// 返回是否已建立过查找源。
    pub fn has_source(&self) -> bool {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .has_source
    }

    /// 返回当前是否已开启卷变化监听。
    pub fn is_observing_volumes(&self) -> bool {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .is_observing_volumes
    }

    /// 返回当前开仓周期是否仍有未消费的后台静默挂载标记。
    pub fn background_mount_pending(&self) -> bool {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .background_mount_pending
    }

    /// 返回仓库目录当前的本机可用状态。
    pub fn status(&self) -> MountStatus {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .status()
    }

    /// 返回仓库目录当前对应的本机挂载映射；不可用时为 `None`。
    pub fn repository_mount(&self) -> Option<RemoteMount> {
        let guard = self.inner.lock().expect("mount state lock poisoned");
        let repo = guard.repository.as_ref()?;

        match guard.status() {
            MountStatus::Available { local_path } => {
                Some(RemoteMount::new(repo.path(), local_path))
            }
            _ => None,
        }
    }

    /// 返回仓库目录不能直接在文件管理器中显示的结构化原因；可直接显示或非服务器仓库时为 `None`。
    pub fn unavailable_issue(&self, abbreviated_folder: Option<&str>) -> Option<RevealFinderIssue> {
        let guard = self.inner.lock().expect("mount state lock poisoned");
        let repo = guard.repository.as_ref()?;
        let host = repo.host()?;

        match guard.status() {
            MountStatus::Available { .. } => None,

            MountStatus::FolderMissing { folder } => Some(RevealFinderIssue::FolderMissing {
                abbreviated_path: abbreviated_folder.unwrap_or(&folder).to_owned(),
            }),

            MountStatus::Failed(failure) => Some(RevealFinderIssue::Failed {
                reason: failure.reason_kind,
            }),

            MountStatus::NotMounted | MountStatus::Mounting => {
                Some(RevealFinderIssue::NotMounted {
                    repository_display_path: repo.display_path(),
                })
            }

            MountStatus::Unknown | MountStatus::Searching => {
                Some(RevealFinderIssue::NotConnected {
                    host: host.to_owned(),
                })
            }
        }
    }

    /// 返回工作树不能直接在文件管理器中显示的结构化原因；位于仓库目录内沿用仓库原因，其余仅在确认未挂载时返回原因。
    pub fn worktree_unavailable_issue(
        &self,
        worktree: &Worktree,
        abbreviated_folder: Option<&str>,
    ) -> Option<RevealFinderIssue> {
        if worktree.prunable_reason.is_some() || worktree.is_bare {
            return None;
        }

        let (is_inside, host, lookup) = {
            let guard = self.inner.lock().expect("mount state lock poisoned");
            let repo = guard.repository.as_ref()?;
            let host = repo.host()?.to_owned();
            let is_inside = is_path_inside(&worktree.path, repo.path());
            let lookup = guard.lookups.get(&worktree.path).cloned();
            (is_inside, host, lookup)
        };

        if is_inside {
            return self.unavailable_issue(abbreviated_folder);
        }

        if lookup == Some(MountLookup::NotMounted) {
            let display_path = EngineRepositoryLocation::Remote {
                host,
                path: worktree.path.clone(),
            }
            .display_path();

            Some(RevealFinderIssue::NotMounted {
                repository_display_path: display_path,
            })
        } else {
            None
        }
    }

    /// 筛选需在后台查找挂载的外部工作树路径（排除失效、bare 与位于仓库目录内的工作树）。
    pub fn worktree_paths_to_locate(&self, worktrees: &[Worktree]) -> Vec<String> {
        let guard = self.inner.lock().expect("mount state lock poisoned");
        let Some(repo) = &guard.repository else {
            return Vec::new();
        };

        worktrees
            .iter()
            .filter(|wt| {
                wt.prunable_reason.is_none()
                    && !wt.is_bare
                    && !is_path_inside(&wt.path, repo.path())
            })
            .map(|wt| wt.path.clone())
            .collect()
    }

    /// 将服务器上的远端路径解析为当前已知的本机路径（仓库内路径走 `repository_mount`，外部路径查已命中的工作树挂载）。
    pub fn resolve_local_path_for_remote(&self, remote_path: &str) -> Option<String> {
        let guard = self.inner.lock().expect("mount state lock poisoned");
        let repo = guard.repository.as_ref()?;

        if repo.host().is_none() {
            return Some(remote_path.to_owned());
        }

        if is_path_inside(remote_path, repo.path()) {
            return match guard.status() {
                MountStatus::Available { local_path } => {
                    RemoteMount::new(repo.path(), local_path).local_path_for(remote_path)
                }
                _ => None,
            };
        }

        if let Some(MountLookup::Found(mount)) = guard.lookups.get(remote_path) {
            return mount.local_path_for(remote_path);
        }

        guard.lookups.values().find_map(|lookup| match lookup {
            MountLookup::Found(mount) => mount.local_path_for(remote_path),
            MountLookup::Searching | MountLookup::NotMounted => None,
        })
    }

    /// 载入打开仓库时读出的本机位置配置，并按需标记一次性后台挂载待执行。
    pub fn load(
        &self,
        location: ServerLocalLocation,
        repository: EngineRepositoryLocation,
        mounts_in_background: bool,
    ) -> Option<FolderProbeCommand> {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");
        guard.repository = Some(repository);
        guard.background_mount_pending =
            mounts_in_background && location.method().mounting().is_some();
        guard.apply(location)
    }

    /// 切换运行期本机位置配置（清除失败、作废带文件夹模式下仓库根自动查找并返回后台探测指令）。
    pub fn apply(&self, location: ServerLocalLocation) -> Option<FolderProbeCommand> {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");
        guard.apply(location)
    }

    /// 持久化并应用新的本机位置；若配置包含本机文件夹则立即置 `is_folder_available = true`。
    pub fn save(
        &self,
        location: ServerLocalLocation,
        persistence: &dyn PersistencePort,
    ) -> Option<FolderProbeCommand> {
        let repo = {
            let guard = self.inner.lock().expect("mount state lock poisoned");
            guard.repository.clone()
        }?;

        ServerLocalLocation::store(&location, &repo, persistence);

        let mut guard = self.inner.lock().expect("mount state lock poisoned");
        let has_folder = location.folder().is_some();
        let probe = guard.apply(location);

        if has_folder {
            guard.is_folder_available = true;
        }

        probe
    }

    /// 回填异步文件夹探测结果；若 `token` 已过期则丢弃并返回 `false`。
    pub fn complete_folder_probe(&self, token: u64, available: bool) -> bool {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");

        if guard.folder_check_token != token {
            return false;
        }

        guard.is_folder_available = available;
        true
    }

    /// 回填同步文件夹核对结果；若期间本机位置配置已发生变化则丢弃并返回 `false`。
    pub fn complete_sync_folder_check(
        &self,
        expected_location: &ServerLocalLocation,
        available: bool,
    ) -> bool {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");

        if &guard.location != expected_location {
            return false;
        }

        guard.is_folder_available = available;
        true
    }

    /// 规划需要查找挂载的远端路径并分配防串扰 `token`，带文件夹时跳过仓库根目录。
    pub fn plan_locate(&self, paths: &[String], refreshes: bool) -> Vec<LocateTaskPlan> {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");
        guard.plan_locate(paths, refreshes)
    }

    /// 回填单条目录查找结果；若 `token` 已被更新的查找取代则丢弃并返回 `false`。
    pub fn complete_locate(
        &self,
        path: &str,
        token: u64,
        found_local_path: Option<String>,
    ) -> bool {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");

        if guard.search_tokens.get(path).copied() != Some(token) {
            return false;
        }

        let lookup = match found_local_path {
            Some(local_path) => MountLookup::Found(RemoteMount::new(path, local_path)),
            None => MountLookup::NotMounted,
        };

        guard.lookups.insert(path.to_owned(), lookup);
        true
    }

    /// 直接记录已知并核对通过的远端目录挂载映射，同时清除该路径的在途查找令牌。
    pub fn record_found(&self, remote_path: &str, local_path: &str) {
        let mount = RemoteMount::new(remote_path, local_path);
        let mut guard = self.inner.lock().expect("mount state lock poisoned");

        guard.search_tokens.remove(remote_path);
        guard.search_tokens.remove(&mount.remote_path);
        guard
            .lookups
            .insert(mount.remote_path.clone(), MountLookup::Found(mount));
    }

    /// 重连服务器后规划对所有此前记为 `NotMounted` 目录的重新查找任务。
    pub fn plan_relocate_unmounted(&self) -> Vec<LocateTaskPlan> {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");

        if !guard.has_source {
            return Vec::new();
        }

        let mut paths: Vec<String> = guard
            .lookups
            .iter()
            .filter(|(_, lookup)| **lookup == MountLookup::NotMounted)
            .map(|(path, _)| path.clone())
            .collect();

        if paths.is_empty() {
            return Vec::new();
        }

        paths.sort();
        guard.plan_locate(&paths, true)
    }

    /// 本机卷列表变化后重新探测文件夹并规划重查所有已查过的远端目录。
    pub fn plan_volumes_changed(&self) -> VolumesChangedPlan {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");
        let folder_probe = guard.refresh_folder();

        let locate_plans = if guard.has_source {
            let mut keys: Vec<String> = guard.lookups.keys().cloned().collect();
            keys.sort();
            guard.plan_locate(&keys, true)
        } else {
            Vec::new()
        };

        VolumesChangedPlan {
            folder_probe,
            locate_plans,
        }
    }

    /// 清除待执行的后台静默挂载标记（例如新建仓库已由用户立即挂载）。
    pub fn clear_background_mount_pending(&self) {
        self.inner
            .lock()
            .expect("mount state lock poisoned")
            .background_mount_pending = false;
    }

    /// 原子消费一次开仓周期的后台静默重挂资格；同一开仓周期第二次调用必返回 `None`。
    pub fn take_background_mount_plan(&self) -> Option<BackgroundMountPlan> {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");

        if !guard.background_mount_pending {
            return None;
        }

        guard.background_mount_pending = false;

        let repository = guard.repository.clone()?;
        guard.location.method().mounting()?;

        Some(BackgroundMountPlan {
            repository,
            location: guard.location.clone(),
        })
    }

    /// 评估当前是否满足后台静默自动重挂条件。
    pub fn evaluate_background_mount_eligibility(
        &self,
        supported_methods: &[RemoteMountMethod],
        sshfs_folder_is_volume_root: bool,
    ) -> bool {
        let guard = self.inner.lock().expect("mount state lock poisoned");
        let Some(repo) = &guard.repository else {
            return false;
        };

        let Some(mounting) = guard.location.method().mounting() else {
            return false;
        };

        if !supported_methods.contains(&mounting) {
            return false;
        }

        match &guard.location {
            ServerLocalLocation::SmbMount { share } => {
                share.is_some() && guard.lookups.get(repo.path()) == Some(&MountLookup::NotMounted)
            }

            ServerLocalLocation::SshfsMount { .. } => !sshfs_folder_is_volume_root,

            ServerLocalLocation::Automatic | ServerLocalLocation::ChosenFolder { .. } => false,
        }
    }

    /// 开始一次挂载操作并分配令牌；若已在挂载中、无仓库或当前方式不支持挂载则返回 `None`。
    pub fn begin_mount(&self) -> Option<MountTicket> {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");

        if guard.is_mounting {
            return None;
        }

        let repository = guard.repository.clone()?;
        guard.location.method().mounting()?;

        guard.next_mount_token = guard.next_mount_token.saturating_add(1);
        let token = guard.next_mount_token;
        guard.is_mounting = true;
        guard.active_mount_token = Some(token);
        guard.failure = None;

        Some(MountTicket {
            token,
            repository,
            location: guard.location.clone(),
        })
    }

    /// 结束并结算挂载结果；若期间换仓或切换了位置方式，清除自身 `is_mounting` 后丢弃结果。
    pub fn finish_mount(
        &self,
        ticket: &MountTicket,
        result: Result<ServerLocalLocation, LocalLocationFailureRecord>,
        persistence: &dyn PersistencePort,
    ) -> MountFinishOutcome {
        let (is_active, still_valid) = {
            let mut guard = self.inner.lock().expect("mount state lock poisoned");

            if guard.active_mount_token != Some(ticket.token) {
                return MountFinishOutcome::Discarded;
            }

            guard.is_mounting = false;
            guard.active_mount_token = None;

            let still_valid = guard.repository.as_ref() == Some(&ticket.repository)
                && guard.location.method() == ticket.location.method();

            (true, still_valid)
        };

        if !is_active || !still_valid {
            return MountFinishOutcome::Discarded;
        }

        match result {
            Ok(mounted) => {
                let folder_probe = self.save(mounted.clone(), persistence);
                MountFinishOutcome::Saved {
                    location: mounted,
                    folder_probe,
                }
            }

            Err(failure) => {
                let mut guard = self.inner.lock().expect("mount state lock poisoned");
                guard.failure = Some(failure.clone());
                MountFinishOutcome::Failed { failure }
            }
        }
    }

    /// 关仓或重置时清空全部查找、挂载与监听状态。
    pub fn reset(&self) {
        let mut guard = self.inner.lock().expect("mount state lock poisoned");
        guard.lookups.clear();
        guard.repository = None;
        guard.location = ServerLocalLocation::Automatic;
        guard.is_folder_available = false;
        guard.is_mounting = false;
        guard.active_mount_token = None;
        guard.failure = None;
        guard.background_mount_pending = false;
        guard.search_tokens.clear();
        guard.has_source = false;
        guard.is_observing_volumes = false;
        guard.folder_check_token = guard.folder_check_token.saturating_add(1);
    }
}

/// Show in Finder 表单步骤携带的提示原因与挂载失败信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowInFinderFormInput {
    /// 无法自动定位的原因（仅非挂载方式进入表单时携带）。
    pub reason: Option<RevealFinderIssue>,

    /// 挂载失败详情（仅挂载失败进入表单时携带，此时 `reason` 为 `None`）。
    pub failure: Option<LocalLocationFailureRecord>,
}

/// Show in Finder 4 步交互流程的当前阶段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowInFinderStep {
    /// 正在连接服务器。
    Connecting,

    /// 正在查找已挂载卷或验证文件夹。
    Searching,

    /// Spooky 正在执行交互式挂载。
    Mounting,

    /// 连接服务器失败。
    Failed,

    /// 已切换至本机位置表单。
    Form(ShowInFinderFormInput),
}

/// Show in Finder 状态推进返回的动作指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowInFinderTransition {
    /// 进入查找阶段，由外层执行重查或等待在途查找。
    Search,

    /// 进入交互式挂载阶段，由外层执行挂载。
    Mount,

    /// 已取得可用本机路径列表，立即关闭流程并在文件管理器中选中。
    Reveal {
        /// 换算出的本机路径列表。
        local_paths: Vec<String>,
    },

    /// 已切换到表单阶段。
    ShowForm {
        /// 无法直接显示的提示原因。
        reason: Option<RevealFinderIssue>,

        /// 挂载失败详情。
        failure: Option<LocalLocationFailureRecord>,
    },

    /// 连接失败。
    Failed,

    /// 流程已不可继续（如仓库关闭），保持进行中阶段供外层静默关闭。
    Ended,

    /// 流程已被用户取消。
    Stop,
}

/// 受互斥锁保护的 Show in Finder 流程内部状态。
struct ShowInFinderFlowInner {
    /// 当前流程阶段。
    step: ShowInFinderStep,

    /// 用户是否已取消。
    is_cancelled: bool,

    /// 弹窗是否已关闭。
    is_closed: bool,
}

/// Show in Finder 4 步无头流程状态机（`Connecting` → `Searching` → `Mounting` → `Form`）。
pub struct ShowInFinderFlowEngine {
    /// 关联的本机位置状态机。
    mounts: Arc<MountStateEngine>,

    /// 目标 SSH 主机别名。
    host: String,

    /// 待在文件管理器中显示的远端绝对路径列表。
    paths: Vec<String>,

    /// 受互斥锁保护的流程状态。
    inner: Mutex<ShowInFinderFlowInner>,
}

impl ShowInFinderFlowEngine {
    /// 创建 Show in Finder 流程状态机；已连接时直接从 `Searching` 开始，未连接时从 `Connecting` 开始。
    pub fn new(
        mounts: Arc<MountStateEngine>,
        host: impl Into<String>,
        paths: Vec<String>,
        is_connected: bool,
    ) -> Self {
        let initial_step = if is_connected {
            ShowInFinderStep::Searching
        } else {
            ShowInFinderStep::Connecting
        };

        Self {
            mounts,
            host: host.into(),
            paths,
            inner: Mutex::new(ShowInFinderFlowInner {
                step: initial_step,
                is_cancelled: false,
                is_closed: false,
            }),
        }
    }

    /// 返回关联主机别名。
    pub fn host(&self) -> &str {
        &self.host
    }

    /// 返回待显示的远端路径列表。
    pub fn paths(&self) -> &[String] {
        &self.paths
    }

    /// 返回当前流程步骤。
    pub fn step(&self) -> ShowInFinderStep {
        self.inner
            .lock()
            .expect("show in finder flow lock poisoned")
            .step
            .clone()
    }

    /// 流程是否仍处于连接、查找或挂载的进行中阶段。
    pub fn is_in_progress(&self) -> bool {
        matches!(
            self.step(),
            ShowInFinderStep::Connecting | ShowInFinderStep::Searching | ShowInFinderStep::Mounting
        )
    }

    /// 返回用户是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.inner
            .lock()
            .expect("show in finder flow lock poisoned")
            .is_cancelled
    }

    /// 返回弹窗是否已标记关闭。
    pub fn is_closed(&self) -> bool {
        self.inner
            .lock()
            .expect("show in finder flow lock poisoned")
            .is_closed
    }

    /// 标记用户取消；进行中阶段照常收尾，绝不切换至 `Form`。
    pub fn cancel(&self) {
        self.inner
            .lock()
            .expect("show in finder flow lock poisoned")
            .is_cancelled = true;
    }

    /// 幂等标记弹窗已关闭；首次关闭返回 `true`。
    pub fn mark_closed(&self) -> bool {
        let mut guard = self
            .inner
            .lock()
            .expect("show in finder flow lock poisoned");

        if guard.is_closed {
            return false;
        }

        guard.is_closed = true;
        true
    }

    /// 连接成功：未取消时推进至 `Searching`，否则停止。
    pub fn on_connected(&self) -> ShowInFinderTransition {
        let mut guard = self
            .inner
            .lock()
            .expect("show in finder flow lock poisoned");

        if guard.is_cancelled {
            return ShowInFinderTransition::Stop;
        }

        guard.step = ShowInFinderStep::Searching;
        ShowInFinderTransition::Search
    }

    /// 连接失败：推进至 `Failed`。
    pub fn on_connection_failed(&self) -> ShowInFinderTransition {
        let mut guard = self
            .inner
            .lock()
            .expect("show in finder flow lock poisoned");
        guard.step = ShowInFinderStep::Failed;
        ShowInFinderTransition::Failed
    }

    /// 连接因仓库关闭等原因提前结束：保持当前进行中阶段供外层静默关窗。
    pub fn on_connection_ended(&self) -> ShowInFinderTransition {
        ShowInFinderTransition::Ended
    }

    /// 查找结束：找到路径则 `Reveal`；否则可挂载进入 `Mounting`，不可挂载进入携带原因的 `Form`。
    pub fn on_search_finished(&self, abbreviated_folder: Option<&str>) -> ShowInFinderTransition {
        if let Some(local_paths) = self.local_paths() {
            if self.is_cancelled() {
                return ShowInFinderTransition::Stop;
            }

            return ShowInFinderTransition::Reveal { local_paths };
        }

        if self.is_cancelled() {
            return ShowInFinderTransition::Stop;
        }

        if self.mounts.location().method().mounting().is_some() {
            let mut guard = self
                .inner
                .lock()
                .expect("show in finder flow lock poisoned");
            guard.step = ShowInFinderStep::Mounting;
            return ShowInFinderTransition::Mount;
        }

        if self.mounts.repository().is_none() {
            return ShowInFinderTransition::Ended;
        }

        let reason = self.mounts.unavailable_issue(abbreviated_folder);
        let mut guard = self
            .inner
            .lock()
            .expect("show in finder flow lock poisoned");
        guard.step = ShowInFinderStep::Form(ShowInFinderFormInput {
            reason: reason.clone(),
            failure: None,
        });

        ShowInFinderTransition::ShowForm {
            reason,
            failure: None,
        }
    }

    /// 交互挂载结束：找到路径则 `Reveal`；若已取消则保持 `Mounting` 绝不切换至 `Form`；失败进入携带挂载错误的 `Form`。
    pub fn on_mount_finished(&self) -> ShowInFinderTransition {
        if let Some(local_paths) = self.local_paths() {
            if self.is_cancelled() {
                return ShowInFinderTransition::Stop;
            }

            return ShowInFinderTransition::Reveal { local_paths };
        }

        if self.is_cancelled() {
            return ShowInFinderTransition::Stop;
        }

        if self.mounts.repository().is_none() {
            return ShowInFinderTransition::Ended;
        }

        let failure = self.mounts.failure();
        let mut guard = self
            .inner
            .lock()
            .expect("show in finder flow lock poisoned");
        guard.step = ShowInFinderStep::Form(ShowInFinderFormInput {
            reason: None,
            failure: failure.clone(),
        });

        ShowInFinderTransition::ShowForm {
            reason: None,
            failure,
        }
    }

    /// 表单保存并等待自动查找完成后解析最终本机路径列表。
    pub fn resolve_saved_paths(&self) -> Option<Vec<String>> {
        self.local_paths()
    }

    /// 依据 `MountStateEngine::repository_mount` 将全部目标远端路径换算为本机路径。
    fn local_paths(&self) -> Option<Vec<String>> {
        let mount = self.mounts.repository_mount()?;
        let resolved: Vec<String> = self
            .paths
            .iter()
            .filter_map(|path| mount.local_path_for(path))
            .collect();

        (!resolved.is_empty()).then_some(resolved)
    }
}

/// 在 `/` 根边界内词法规范化 POSIX 路径：消解 `.`、`..` 与多余斜杠，并拒绝含 NUL 字节的输入。
fn try_normalize_posix_path(path: &str) -> Option<String> {
    if path.as_bytes().contains(&0) {
        return None;
    }

    let mut stack: Vec<&str> = Vec::new();

    for part in path.split('/') {
        match part {
            "" | "." => continue,

            ".." => {
                stack.pop();
            }

            segment => stack.push(segment),
        }
    }

    if stack.is_empty() {
        Some("/".to_owned())
    } else {
        Some(format!("/{}", stack.join("/")))
    }
}

/// 判断 `path` 在词法规范化后是否等于 `directory` 或位于其子目录下。
fn is_path_inside(path: &str, directory: &str) -> bool {
    let (Some(norm_path), Some(norm_dir)) = (
        try_normalize_posix_path(path),
        try_normalize_posix_path(directory),
    ) else {
        return false;
    };

    if norm_path == norm_dir {
        return true;
    }

    let prefix = if norm_dir == "/" {
        "/".to_owned()
    } else {
        format!("{norm_dir}/")
    };

    norm_path.starts_with(&prefix)
}

/// 判断本机路径是否为 Windows 盘符路径、裸盘符或 UNC 共享路径。
fn is_windows_local_path(local_path: &str) -> bool {
    NavRepositoryLocation::is_unc_path(local_path)
        || NavRepositoryLocation::has_drive_root(local_path)
        || is_bare_windows_drive(local_path)
}

/// 按 Windows 分隔符风格安全拼接远端相对路径，拒绝含非法 Windows 分段字符或尾随空格与点号的输入。
fn join_windows_local_path(local_path: &str, relative: &str) -> Option<String> {
    if !relative
        .split('/')
        .all(is_valid_windows_mount_relative_segment)
    {
        return None;
    }

    if NavRepositoryLocation::is_unc_path(local_path) {
        let tail = local_path[2..].trim_end_matches(['\\', '/']);
        let relative_win = relative.replace('/', "\\");

        return if tail.is_empty() {
            Some(format!(r"\\{relative_win}"))
        } else {
            Some(format!(r"\\{tail}\{relative_win}"))
        };
    }

    let is_bare_drive = is_bare_windows_drive(local_path);

    if !NavRepositoryLocation::has_drive_root(local_path) && !is_bare_drive {
        return None;
    }

    // 带反斜杠的盘符路径（如 `Z:\`、`Z:\projects\`）与裸盘符 `Z:` 统一使用反斜杠拼接；
    // 纯正斜杠写法的盘符路径（如 `C:/`、`C:/mount`）保留正斜杠风格并避免双斜杠。
    if local_path.contains('\\') || is_bare_drive {
        let local_base = local_path.trim_end_matches(['\\', '/']);
        let relative_win = relative.replace('/', "\\");
        Some(format!("{local_base}\\{relative_win}"))
    } else {
        let local_base = local_path.trim_end_matches('/');
        Some(format!("{local_base}/{relative}"))
    }
}

/// 校验映射到 Windows 本机挂载路径的单个远端相对段是否安全。
///
/// 拒绝空段、点导航段、反斜杠、冒号（驱动器与 NTFS ADS 流）、控制字符以及尾随空格或点号。
fn is_valid_windows_mount_relative_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.ends_with([' ', '.'])
        && !segment
            .bytes()
            .any(|byte| byte < 0x20 || byte == 0x7F || byte == b'\\' || byte == b':')
}

/// 判断路径是否为仅含盘符与冒号的 Windows 裸盘符（如 `Z:`）。
fn is_bare_windows_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cfg(test)]
mod tests {
    use super::RemoteMount;

    #[test]
    fn local_path_for_preserves_posix_behavior() {
        let mount = RemoteMount::new("/srv/work", "/Volumes/srv");
        assert_eq!(
            mount.local_path_for("/srv/work"),
            Some("/Volumes/srv".to_owned())
        );
        assert_eq!(
            mount.local_path_for("/srv/work/team/repo/src/main.rs"),
            Some("/Volumes/srv/team/repo/src/main.rs".to_owned())
        );
        assert_eq!(mount.local_path_for("/srv/working/repo"), None);

        // 末尾带多余 `/` 的 POSIX 挂载路径拼接子路径时不应出现双斜杠。
        let trailing = RemoteMount::new("/srv/work/", "/Volumes/srv/");
        assert_eq!(
            trailing.local_path_for("/srv/work"),
            Some("/Volumes/srv/".to_owned())
        );
        assert_eq!(
            trailing.local_path_for("/srv/work//team//repo/"),
            Some("/Volumes/srv/team/repo".to_owned())
        );

        // 远端根目录 `/` 映射到 POSIX 根 `/` 与普通目录均应保持既有行为。
        let root_to_root = RemoteMount::new("/", "/");
        assert_eq!(root_to_root.local_path_for("/"), Some("/".to_owned()));
        assert_eq!(
            root_to_root.local_path_for("/srv/repo"),
            Some("/srv/repo".to_owned())
        );

        // 目录名包含反斜杠的 POSIX 路径不应被误判为 Windows 路径。
        let posix_with_backslash = RemoteMount::new("/srv", r"/tmp/dir\name");
        assert_eq!(
            posix_with_backslash.local_path_for("/srv/team/repo"),
            Some(r"/tmp/dir\name/team/repo".to_owned())
        );
    }

    #[test]
    fn local_path_for_supports_windows_drive_roots_and_subdirectories() {
        let drive_root = RemoteMount::new("/srv/work", r"Z:\");
        assert_eq!(
            drive_root.local_path_for("/srv/work"),
            Some(r"Z:\".to_owned())
        );
        assert_eq!(
            drive_root.local_path_for("/srv/work/team/repo/src/main.rs"),
            Some(r"Z:\team\repo\src\main.rs".to_owned())
        );
        assert_eq!(drive_root.local_path_for("/srv/working/repo"), None);

        // 盘符裸写（`Z:`）拼接子路径时应统一使用反斜杠。
        let bare_drive = RemoteMount::new("/srv/work", "Z:");
        assert_eq!(
            bare_drive.local_path_for("/srv/work"),
            Some("Z:".to_owned())
        );
        assert_eq!(
            bare_drive.local_path_for("/srv/work/team/repo"),
            Some(r"Z:\team\repo".to_owned())
        );

        // 盘符子目录（含或不含末尾 `\`）拼接后均不得出现混合斜杠。
        let drive_sub = RemoteMount::new("/srv/work", r"Z:\projects");
        assert_eq!(
            drive_sub.local_path_for("/srv/work"),
            Some(r"Z:\projects".to_owned())
        );
        assert_eq!(
            drive_sub.local_path_for("/srv/work/team/repo"),
            Some(r"Z:\projects\team\repo".to_owned())
        );

        let drive_sub_trailing = RemoteMount::new("/srv/work", r"Z:\projects\");
        assert_eq!(
            drive_sub_trailing.local_path_for("/srv/work"),
            Some(r"Z:\projects\".to_owned())
        );
        assert_eq!(
            drive_sub_trailing.local_path_for("/srv/work/team/repo/src/main.rs"),
            Some(r"Z:\projects\team\repo\src\main.rs".to_owned())
        );

        // 正斜杠写法的 Windows 盘符路径保持正斜杠风格，不产生双斜杠。
        let forward_root = RemoteMount::new("/srv/work", "C:/");
        assert_eq!(
            forward_root.local_path_for("/srv/work/team/repo"),
            Some("C:/team/repo".to_owned())
        );

        let forward_sub = RemoteMount::new("/srv/work", "C:/mount/");
        assert_eq!(
            forward_sub.local_path_for("/srv/work/team/repo"),
            Some("C:/mount/team/repo".to_owned())
        );
    }

    #[test]
    fn local_path_for_supports_windows_unc_roots_and_subdirectories() {
        let unc_root = RemoteMount::new("/srv/work", r"\\server\share");
        assert_eq!(
            unc_root.local_path_for("/srv/work"),
            Some(r"\\server\share".to_owned())
        );
        assert_eq!(
            unc_root.local_path_for("/srv/work/team/repo"),
            Some(r"\\server\share\team\repo".to_owned())
        );
        assert_eq!(unc_root.local_path_for("/srv/other"), None);

        // UNC 共享根带末尾 `\` 时拼接子路径不得出现双反斜杠或混合正斜杠。
        let unc_root_trailing = RemoteMount::new("/srv/work", r"\\server\share\");
        assert_eq!(
            unc_root_trailing.local_path_for("/srv/work"),
            Some(r"\\server\share\".to_owned())
        );
        assert_eq!(
            unc_root_trailing.local_path_for("/srv/work/team/repo/src/main.rs"),
            Some(r"\\server\share\team\repo\src\main.rs".to_owned())
        );

        // UNC 子目录（含或不含末尾 `\`）均按反斜杠正确拼接。
        let unc_sub = RemoteMount::new("/srv/work", r"\\server\share\sub");
        assert_eq!(
            unc_sub.local_path_for("/srv/work/team/repo"),
            Some(r"\\server\share\sub\team\repo".to_owned())
        );

        let unc_sub_trailing = RemoteMount::new("/srv/work", r"\\server\share\sub\");
        assert_eq!(
            unc_sub_trailing.local_path_for("/srv/work/team/repo"),
            Some(r"\\server\share\sub\team\repo".to_owned())
        );
    }

    #[test]
    fn local_path_for_maps_remote_root_to_windows_drive_and_unc() {
        let root_drive = RemoteMount::new("/", r"Z:\");
        assert_eq!(root_drive.local_path_for("/"), Some(r"Z:\".to_owned()));
        assert_eq!(
            root_drive.local_path_for("/team/repo/src/main.rs"),
            Some(r"Z:\team\repo\src\main.rs".to_owned())
        );

        let root_drive_sub = RemoteMount::new("/", r"Z:\projects\");
        assert_eq!(
            root_drive_sub.local_path_for("/team/repo"),
            Some(r"Z:\projects\team\repo".to_owned())
        );

        let root_unc = RemoteMount::new("/", r"\\server\share");
        assert_eq!(
            root_unc.local_path_for("/"),
            Some(r"\\server\share".to_owned())
        );
        assert_eq!(
            root_unc.local_path_for("/team/repo"),
            Some(r"\\server\share\team\repo".to_owned())
        );

        let root_unc_trailing = RemoteMount::new("/", r"\\server\share\");
        assert_eq!(
            root_unc_trailing.local_path_for("/team/repo"),
            Some(r"\\server\share\team\repo".to_owned())
        );
    }

    #[test]
    fn local_path_for_rejects_dotdot_escape_nul_and_invalid_windows_segments() {
        let mount = RemoteMount::new("/srv/repo", r"Z:\");

        // `..` 越出挂载前缀后经词法消解落到 `/etc`，绝不能再视为 `/srv/repo` 子路径。
        assert_eq!(mount.local_path_for("/srv/repo/../../etc"), None);
        assert_eq!(mount.local_path_for("/srv/repo/sub/../../.."), None);

        // 合法的内部 `.` 与 `..` 经词法消解后仍留在挂载根内，应正确映射到规范路径。
        assert_eq!(
            mount.local_path_for("/srv/repo/a/./b/../c"),
            Some(r"Z:\a\c".to_owned())
        );

        // 含 NUL 字节的远端路径必须拒绝。
        assert_eq!(mount.local_path_for("/srv/repo/bad\0name"), None);

        // Windows 挂载路径必须拒绝含 `\`、`:`（ADS / 盘符）以及尾随空格或点号的远端路径段。
        assert_eq!(mount.local_path_for(r"/srv/repo/foo\bar"), None);
        assert_eq!(mount.local_path_for("/srv/repo/file:ads"), None);
        assert_eq!(mount.local_path_for("/srv/repo/trail "), None);
        assert_eq!(mount.local_path_for("/srv/repo/trail."), None);

        // UNC 共享挂载同样拒绝上述非法 Windows 段，不得回退到 POSIX 拼接分支。
        let unc_mount = RemoteMount::new("/srv/repo", r"\\server\share");
        assert_eq!(unc_mount.local_path_for("/srv/repo/file:stream"), None);
        assert_eq!(unc_mount.local_path_for(r"/srv/repo/a\b"), None);
        assert_eq!(unc_mount.local_path_for("/srv/repo/dot."), None);
    }
}
