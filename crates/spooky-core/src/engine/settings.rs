//! 核心运行配置键名、配置快照与带变更去重通知的跨平台配置存储。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::history::MergeDiffMode;
use crate::sync::{MergeOptions, PushOptions, SubmodulePushMode};
use crate::working_copy::DiffOptions;

use super::file_persistence::StorageBucket;
use super::ports::{CoreEngineEvent, EngineEventBus, PersistencePort, SettlementObserver};

/// 服务器仓库里删除或覆盖文件前的确认种类，偏好键为 `false` 时不再确认。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ServerConfirmationKind {
    /// 丢弃块或行，覆盖服务器上的文件内容。
    DiscardChunks,

    /// 丢弃所选文件或全部改动。
    DiscardChanges,

    /// 服务器上没有可用的废纸篓时永久删除文件。
    DeletePermanently,

    /// 把文件恢复到某个版本，覆盖服务器上的文件。
    RestoreFiles,
}

impl ServerConfirmationKind {
    /// 全部确认种类列表，按枚举定义顺序排列。
    pub const ALL: [Self; 4] = [
        Self::DiscardChunks,
        Self::DiscardChanges,
        Self::DeletePermanently,
        Self::RestoreFiles,
    ];

    /// 对应的持久化键名。
    pub const fn key(&self) -> &'static str {
        match self {
            Self::DiscardChunks => EngineSettingsKey::WARNS_DISCARDING_CHUNKS,
            Self::DiscardChanges => EngineSettingsKey::SERVER_WARNS_DISCARDING_CHANGES,
            Self::DeletePermanently => EngineSettingsKey::SERVER_WARNS_DELETING_PERMANENTLY,
            Self::RestoreFiles => EngineSettingsKey::SERVER_WARNS_RESTORING_FILES,
        }
    }
}

/// 核心运行配置与跨平台用户数据的持久化键名清单，沿用现有键名以保持存量数据兼容。
pub struct EngineSettingsKey;

impl EngineSettingsKey {
    /// 历史分页大小。
    pub const HISTORY_PAGE_SIZE: &'static str = "historyPageSize";

    /// 大 Diff 警告阈值（KiB）。
    pub const DIFF_WARNING_KILOBYTES: &'static str = "diffWarningKilobytes";

    /// Diff 是否忽略空白变化。
    pub const DIFF_IGNORES_WHITESPACE: &'static str = "diffIgnoresWhitespace";

    /// Diff 上下文行数。
    pub const DIFF_CONTEXT_LINES: &'static str = "diffContextLines";

    /// 自动获取间隔（秒）。
    pub const AUTO_FETCH_INTERVAL: &'static str = "autoFetchInterval";

    /// 进入仓库视图时是否立即获取。
    pub const FETCH_ON_ENTER_REPOSITORY: &'static str = "fetchOnEnterRepository";

    /// 各仓库远端上次获取时刻。
    pub const REMOTE_LAST_FETCH: &'static str = "remoteLastFetch";

    /// 检出、拉取或合并后是否自动更新子模块。
    pub const SUBMODULE_ALWAYS_UPDATE: &'static str = "alwaysUpdateSubmodules";

    /// 默认合并提交 Diff 模式。
    pub const DEFAULT_MERGE_DIFF_MODE: &'static str = "historyMergeDiffMode";

    /// 本机文件监听与远端轮询是否自动刷新仓库。
    pub const AUTO_RELOAD_REPOSITORY: &'static str = "autoReloadRepository";

    /// 被本地改动挡住时是否询问自动储藏。
    pub const OFFER_AUTO_STASH: &'static str = "offerAutoStash";

    /// 自动或手动储藏是否包含未跟踪文件。
    pub const STASH_INCLUDE_UNTRACKED: &'static str = "stashIncludeUntracked";

    /// 丢弃块或行前是否确认。
    pub const WARNS_DISCARDING_CHUNKS: &'static str = "workingCopyWarnDiscardingChunks";

    /// 服务器上丢弃改动前是否确认。
    pub const SERVER_WARNS_DISCARDING_CHANGES: &'static str = "serverWarnsDiscardingChanges";

    /// 服务器上永久删除前是否确认。
    pub const SERVER_WARNS_DELETING_PERMANENTLY: &'static str = "serverWarnsDeletingPermanently";

    /// 服务器上恢复文件前是否确认。
    pub const SERVER_WARNS_RESTORING_FILES: &'static str = "serverWarnsRestoringFiles";

    /// 提交空变更前是否警告。
    pub const WARNS_EMPTY_COMMIT: &'static str = "workingCopyWarnsEmptyCommit";

    /// 导出补丁时是否省略 `a/` `b/` 前缀。
    pub const OMITS_PATCH_PREFIXES: &'static str = "savePatchOmitPrefixes";

    /// 工作区列表是否显示忽略文件。
    pub const WORKING_COPY_SHOW_IGNORED: &'static str = "workingCopyShowIgnored";

    /// 工作区列表是否显示 assume-unchanged 文件。
    pub const WORKING_COPY_SHOW_ASSUME_UNCHANGED: &'static str = "workingCopyShowAssumeUnchanged";

    /// 工作区列表是否仅显示冲突文件。
    pub const WORKING_COPY_SHOW_ONLY_CONFLICTS: &'static str = "workingCopyShowOnlyConflicts";

    /// 获取对话框是否默认获取全部远端。
    pub const FETCH_ALL_REMOTES: &'static str = "fetchAllRemotes";

    /// 获取时是否清理已删除远端跟踪分支。
    pub const FETCH_PRUNE: &'static str = "fetchPrune";

    /// 获取时是否递归获取子模块。
    pub const FETCH_SUBMODULES: &'static str = "fetchSubmodules";

    /// 拉取时是否以变基代替合并。
    pub const PULL_USE_REBASE: &'static str = "pullUseRebase";

    /// 拉取时是否校验提交签名。
    pub const PULL_VERIFY_SIGNATURES: &'static str = "pullVerifySignatures";

    /// 推送时是否推送全部标签。
    pub const PUSH_ALL_TAGS: &'static str = "pushAllTags";

    /// 推送时是否递归处理子模块。
    pub const PUSH_RECURSE_SUBMODULES: &'static str = "pushRecurseSubmodules";

    /// 推送子模块的递归模式。
    pub const PUSH_SUBMODULE_MODE: &'static str = "pushSubmoduleMode";

    /// 合并时是否始终生成合并提交。
    pub const MERGE_ALWAYS_CREATE_COMMIT: &'static str = "mergeAlwaysCreateCommit";

    /// 合并时是否自动提交。
    pub const MERGE_AUTO_COMMIT: &'static str = "mergeAutoCommit";

    /// 合并时是否校验提交签名。
    pub const MERGE_VERIFY_SIGNATURES: &'static str = "mergeVerifySignatures";

    /// 本机 SSH 主机别名记录。
    pub const SSH_HOST_ALIASES: &'static str = "sshHostAliases";

    /// 判定陈旧分支的月数。
    pub const STALE_BRANCH_INTERVAL: &'static str = "staleBranchInterval";

    /// 提交信息含注释行时是否询问。
    pub const COMMIT_WARNS_COMMENTS: &'static str = "commitWarnsComments";

    /// 提交信息含注释行时是否直接删去。
    pub const COMMIT_STRIPS_COMMENTS: &'static str = "commitStripsComments";

    /// 提交时是否追加 Signed-off-by 尾注。
    pub const COMMIT_SIGN_OFF: &'static str = "commitSignOff";
}

/// 核心运行配置快照：由引擎统一经 `PersistencePort` 加载与更新，精确对齐 Swift `EngineSettings`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSettings {
    /// 历史分页每次读取的提交数。
    pub history_page_size: i64,

    /// 大 Diff 警告阈值（KiB）。
    pub diff_warning_kilobytes: i64,

    /// 全局 Diff 选项（是否忽略空白与上下文行数）。
    pub diff_options: DiffOptions,

    /// 自动获取周期（秒），`0` 表示仅手动获取。
    pub auto_fetch_interval: i64,

    /// 进入仓库视图时是否立即获取。
    pub fetches_on_enter: bool,

    /// 检出 / 拉取 / 合并后是否自动更新子模块。
    pub auto_updates_submodules: bool,

    /// 默认合并提交 Diff 模式。
    pub default_merge_diff_mode: MergeDiffMode,

    /// 本机文件监听与服务器轮询是否自动刷新仓库。
    pub auto_reloads_repository: bool,

    /// 写操作被本地改动挡住时是否询问自动储藏。
    pub offers_auto_stash: bool,

    /// 储藏时是否包含未跟踪文件。
    pub stash_includes_untracked: bool,

    /// 提交空变更前是否警告。
    pub warns_empty_commit: bool,

    /// 导出补丁时是否省略路径前缀。
    pub omits_patch_prefixes: bool,

    /// 工作区列表是否显示忽略文件。
    pub shows_ignored_files: bool,

    /// 工作区列表是否显示 assume-unchanged 文件。
    pub shows_assume_unchanged_files: bool,

    /// 工作区列表是否仅显示冲突文件。
    pub shows_only_conflict_files: bool,

    /// 获取是否覆盖全部远端。
    pub fetch_all_remotes: bool,

    /// 获取是否清理远端已删除引用。
    pub fetch_prune: bool,

    /// 获取是否递归子模块。
    pub fetch_submodules: bool,

    /// 拉取是否使用变基。
    pub pull_use_rebase: bool,

    /// 拉取是否校验提交签名。
    pub pull_verify_signatures: bool,

    /// 推送的附带选项。
    pub push_options: PushOptions,

    /// 合并的显式选项。
    pub merge_options: MergeOptions,

    /// 各项确认对话框的启用状态。
    pub confirmations: HashMap<ServerConfirmationKind, bool>,

    /// 判定陈旧分支的月数阈值。
    pub stale_branch_months: i64,

    /// 提交信息含注释行时是否先弹窗提示。
    pub warns_commit_comments: bool,

    /// 提交信息含注释行时是否自动去除注释行。
    pub strips_commit_comments: bool,

    /// 提交时是否自动追加 Signed-off-by 尾注。
    pub adds_commit_sign_off: bool,
}

impl EngineSettings {
    /// 允许配置的自动获取间隔选项（秒）；`0` 表示仅手动获取。
    pub const ALLOWED_AUTO_FETCH_INTERVALS: [i64; 5] = [0, 300, 600, 1800, 3600];

    /// 自动获取默认间隔（秒）。
    pub const DEFAULT_AUTO_FETCH_INTERVAL: i64 = 1800;

    /// 历史分页允许配置的每页条数选项。
    pub const ALLOWED_HISTORY_PAGE_SIZES: [i64; 4] = [100, 200, 500, 1000];

    /// 历史分页默认大小。
    pub const DEFAULT_HISTORY_PAGE_SIZE: i64 = 100;

    /// 大 Diff 默认警告阈值（KiB）。
    pub const DEFAULT_DIFF_WARNING_KILOBYTES: i64 = 20_000;

    /// Diff 上下文行数的可选档位。
    pub const DIFF_CONTEXT_CHOICES: [i64; 13] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 15, 25, 50];

    /// 陈旧分支阈值的允许月数选项。
    pub const ALLOWED_STALE_BRANCH_MONTHS: [i64; 9] = [1, 2, 3, 4, 6, 9, 12, 18, 24];

    /// 陈旧分支阈值的默认月数。
    pub const DEFAULT_STALE_BRANCH_MONTHS: i64 = 6;

    /// 从持久化端口读取并规范化当前核心运行配置快照。
    pub fn load(persistence: &dyn PersistencePort) -> Self {
        let configured_page_size = persistence
            .integer(EngineSettingsKey::HISTORY_PAGE_SIZE)
            .unwrap_or(0);
        let history_page_size = if Self::ALLOWED_HISTORY_PAGE_SIZES.contains(&configured_page_size)
        {
            configured_page_size
        } else {
            Self::DEFAULT_HISTORY_PAGE_SIZE
        };

        let diff_warning_kilobytes = persistence
            .integer(EngineSettingsKey::DIFF_WARNING_KILOBYTES)
            .unwrap_or(Self::DEFAULT_DIFF_WARNING_KILOBYTES);

        let stored_context = persistence
            .integer(EngineSettingsKey::DIFF_CONTEXT_LINES)
            .unwrap_or(DiffOptions::DEFAULT_CONTEXT_LINES as i64);
        let context_lines = if Self::DIFF_CONTEXT_CHOICES.contains(&stored_context) {
            stored_context as u32
        } else {
            DiffOptions::DEFAULT_CONTEXT_LINES
        };

        let diff_options = DiffOptions {
            context_lines,
            shows_entire_file: false,
            ignores_whitespace: persistence
                .bool(EngineSettingsKey::DIFF_IGNORES_WHITESPACE)
                .unwrap_or(false),
        };

        let auto_fetch_interval = Self::load_auto_fetch_interval(persistence);

        let default_merge_diff_mode =
            match persistence.integer(EngineSettingsKey::DEFAULT_MERGE_DIFF_MODE) {
                Some(0) => MergeDiffMode::Off,
                Some(1) => MergeDiffMode::FirstParent,
                Some(2) => MergeDiffMode::MergedFilePaths,
                _ => MergeDiffMode::FirstParent,
            };

        let mut push_options = PushOptions {
            all_tags: persistence
                .bool(EngineSettingsKey::PUSH_ALL_TAGS)
                .unwrap_or(false),
            ..PushOptions::default()
        };

        if persistence
            .bool(EngineSettingsKey::PUSH_RECURSE_SUBMODULES)
            .unwrap_or(false)
        {
            let mode = persistence
                .string(EngineSettingsKey::PUSH_SUBMODULE_MODE)
                .unwrap_or_default();
            push_options.submodules = Some(match mode.as_str() {
                "check" => SubmodulePushMode::Check,
                _ => SubmodulePushMode::OnDemand,
            });
        }

        let always_create_commit = persistence
            .bool(EngineSettingsKey::MERGE_ALWAYS_CREATE_COMMIT)
            .unwrap_or(false);
        let commit = if always_create_commit {
            persistence
                .bool(EngineSettingsKey::MERGE_AUTO_COMMIT)
                .unwrap_or(true)
        } else {
            true
        };
        let merge_options = MergeOptions {
            always_create_commit,
            commit,
            verify_signatures: persistence
                .bool(EngineSettingsKey::MERGE_VERIFY_SIGNATURES)
                .unwrap_or(false),
            ..MergeOptions::default()
        };

        let confirmations = ServerConfirmationKind::ALL
            .into_iter()
            .map(|kind| (kind, persistence.bool(kind.key()).unwrap_or(true)))
            .collect();

        let raw_stale_months = persistence
            .integer(EngineSettingsKey::STALE_BRANCH_INTERVAL)
            .unwrap_or(Self::DEFAULT_STALE_BRANCH_MONTHS);
        let stale_branch_months = if Self::ALLOWED_STALE_BRANCH_MONTHS.contains(&raw_stale_months) {
            raw_stale_months
        } else {
            Self::DEFAULT_STALE_BRANCH_MONTHS
        };

        Self {
            history_page_size,
            diff_warning_kilobytes,
            diff_options,
            auto_fetch_interval,
            fetches_on_enter: Self::load_fetches_on_enter(persistence),
            auto_updates_submodules: persistence
                .bool(EngineSettingsKey::SUBMODULE_ALWAYS_UPDATE)
                .unwrap_or(false),
            default_merge_diff_mode,
            auto_reloads_repository: persistence
                .bool(EngineSettingsKey::AUTO_RELOAD_REPOSITORY)
                .unwrap_or(true),
            offers_auto_stash: persistence
                .bool(EngineSettingsKey::OFFER_AUTO_STASH)
                .unwrap_or(true),
            stash_includes_untracked: persistence
                .bool(EngineSettingsKey::STASH_INCLUDE_UNTRACKED)
                .unwrap_or(false),
            warns_empty_commit: persistence
                .bool(EngineSettingsKey::WARNS_EMPTY_COMMIT)
                .unwrap_or(true),
            omits_patch_prefixes: persistence
                .bool(EngineSettingsKey::OMITS_PATCH_PREFIXES)
                .unwrap_or(false),
            shows_ignored_files: persistence
                .bool(EngineSettingsKey::WORKING_COPY_SHOW_IGNORED)
                .unwrap_or(false),
            shows_assume_unchanged_files: persistence
                .bool(EngineSettingsKey::WORKING_COPY_SHOW_ASSUME_UNCHANGED)
                .unwrap_or(false),
            shows_only_conflict_files: persistence
                .bool(EngineSettingsKey::WORKING_COPY_SHOW_ONLY_CONFLICTS)
                .unwrap_or(false),
            fetch_all_remotes: persistence
                .bool(EngineSettingsKey::FETCH_ALL_REMOTES)
                .unwrap_or(false),
            fetch_prune: persistence
                .bool(EngineSettingsKey::FETCH_PRUNE)
                .unwrap_or(true),
            fetch_submodules: persistence
                .bool(EngineSettingsKey::FETCH_SUBMODULES)
                .unwrap_or(false),
            pull_use_rebase: persistence
                .bool(EngineSettingsKey::PULL_USE_REBASE)
                .unwrap_or(false),
            pull_verify_signatures: persistence
                .bool(EngineSettingsKey::PULL_VERIFY_SIGNATURES)
                .unwrap_or(false),
            push_options,
            merge_options,
            confirmations,
            stale_branch_months,
            warns_commit_comments: persistence
                .bool(EngineSettingsKey::COMMIT_WARNS_COMMENTS)
                .unwrap_or(true),
            strips_commit_comments: persistence
                .bool(EngineSettingsKey::COMMIT_STRIPS_COMMENTS)
                .unwrap_or(false),
            adds_commit_sign_off: persistence
                .bool(EngineSettingsKey::COMMIT_SIGN_OFF)
                .unwrap_or(false),
        }
    }

    /// 检查某项确认提示是否处于启用状态。
    pub fn is_confirmation_enabled(&self, kind: ServerConfirmationKind) -> bool {
        self.confirmations.get(&kind).copied().unwrap_or(true)
    }

    /// 仅读取并规范化自动获取间隔（秒），避免无关偏好键的跨端口查询开销。
    pub fn load_auto_fetch_interval(persistence: &dyn PersistencePort) -> i64 {
        let raw_interval = persistence
            .integer(EngineSettingsKey::AUTO_FETCH_INTERVAL)
            .unwrap_or(Self::DEFAULT_AUTO_FETCH_INTERVAL);

        if Self::ALLOWED_AUTO_FETCH_INTERVALS.contains(&raw_interval) {
            raw_interval
        } else {
            Self::DEFAULT_AUTO_FETCH_INTERVAL
        }
    }

    /// 仅读取 “进入仓库视图时获取” 开关，避免加载全部配置快照。
    pub fn load_fetches_on_enter(persistence: &dyn PersistencePort) -> bool {
        persistence
            .bool(EngineSettingsKey::FETCH_ON_ENTER_REPOSITORY)
            .unwrap_or(true)
    }
}

/// 配置变更本地回调类型。
pub type SettingsChangeSink = Arc<dyn Fn(EngineSettings) + Send + Sync>;

/// 配置存储内部订阅者表。
struct SettingsSubscribers {
    /// 递增订阅句柄计数。
    next_id: u64,

    /// 活跃订阅回调表。
    sinks: HashMap<u64, SettingsChangeSink>,
}

impl Default for SettingsSubscribers {
    fn default() -> Self {
        Self {
            next_id: 1,
            sinks: HashMap::new(),
        }
    }
}

/// 带增量变更事件通知的无头运行配置存储。
pub struct EngineSettingsStore {
    /// 读写配置的持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 当前已规范化的配置快照缓存。
    current: Arc<Mutex<EngineSettings>>,

    /// 脱离 `CoreEngine` 独立使用时仍可接收变更通知的本地订阅表。
    subscribers: Arc<Mutex<SettingsSubscribers>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
}

impl EngineSettingsStore {
    /// 从持久化端口加载初始配置快照并构造配置存储。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let initial = EngineSettings::load(persistence.as_ref());
        let current = Arc::new(Mutex::new(initial));
        let subscribers = Arc::new(Mutex::new(SettingsSubscribers::default()));

        let observer_current = Arc::clone(&current);
        let observer_subscribers = Arc::clone(&subscribers);
        let observer_persistence = Arc::clone(&persistence);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::Settings) {
                return;
            }

            let next = EngineSettings::load(observer_persistence.as_ref());

            let changed = {
                let mut guard = observer_current.lock().expect("settings lock poisoned");

                if *guard == next {
                    false
                } else {
                    *guard = next.clone();
                    true
                }
            };

            if changed {
                if let Some(bus) = &observer_bus {
                    bus.emit(CoreEngineEvent::SettingsChanged(next.clone()));
                }

                let sinks: Vec<SettingsChangeSink> = observer_subscribers
                    .lock()
                    .expect("settings subscribers lock poisoned")
                    .sinks
                    .values()
                    .cloned()
                    .collect();

                for sink in sinks {
                    sink(next.clone());
                }
            }
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        Self {
            persistence,
            event_bus,
            current,
            subscribers,
            _settlement_observer: observer,
        }
    }

    /// 返回底层持久化端口引用。
    pub fn persistence(&self) -> &Arc<dyn PersistencePort> {
        &self.persistence
    }

    /// 订阅配置快照变更，返回用于注销的订阅句柄。
    pub fn subscribe(&self, sink: SettingsChangeSink) -> u64 {
        let mut guard = self
            .subscribers
            .lock()
            .expect("settings subscribers lock poisoned");

        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.sinks.insert(id, sink);
        id
    }

    /// 注销指定句柄对应的配置变更订阅。
    pub fn unsubscribe(&self, id: u64) {
        if id == 0 {
            return;
        }

        self.subscribers
            .lock()
            .expect("settings subscribers lock poisoned")
            .sinks
            .remove(&id);
    }

    /// 返回当前内存缓存的配置快照。
    pub fn current(&self) -> EngineSettings {
        self.current.lock().expect("settings lock poisoned").clone()
    }

    /// 从持久化端口重新加载配置；仅当规范化快照实际发生变化时才广播变更事件。
    pub fn reload(&self) -> EngineSettings {
        let next = EngineSettings::load(self.persistence.as_ref());

        let changed = {
            let mut guard = self.current.lock().expect("settings lock poisoned");

            if *guard == next {
                false
            } else {
                *guard = next.clone();
                true
            }
        };

        if changed {
            if let Some(bus) = &self.event_bus {
                bus.emit(CoreEngineEvent::SettingsChanged(next.clone()));
            }

            let sinks: Vec<SettingsChangeSink> = {
                self.subscribers
                    .lock()
                    .expect("settings subscribers lock poisoned")
                    .sinks
                    .values()
                    .cloned()
                    .collect()
            };

            for sink in sinks {
                sink(next.clone());
            }
        }

        next
    }

    /// 更新自动获取间隔配置并刷新快照。
    pub fn set_auto_fetch_interval(&self, interval: i64) -> EngineSettings {
        self.persistence
            .set_integer(EngineSettingsKey::AUTO_FETCH_INTERVAL, interval);
        self.reload()
    }

    /// 更新进入仓库视图时是否立即获取并刷新快照。
    pub fn set_fetches_on_enter(&self, enabled: bool) -> EngineSettings {
        self.persistence
            .set_bool(EngineSettingsKey::FETCH_ON_ENTER_REPOSITORY, enabled);
        self.reload()
    }

    /// 更新指定服务器危险操作确认开关并刷新快照。
    pub fn set_confirmation(&self, kind: ServerConfirmationKind, enabled: bool) -> EngineSettings {
        self.persistence.set_bool(kind.key(), enabled);
        self.reload()
    }

    /// 写入布尔配置项并按变更情况刷新快照。
    pub fn set_bool(&self, key: &str, value: bool) -> EngineSettings {
        self.persistence.set_bool(key, value);
        self.reload()
    }

    /// 写入整数配置项并按变更情况刷新快照。
    pub fn set_integer(&self, key: &str, value: i64) -> EngineSettings {
        self.persistence.set_integer(key, value);
        self.reload()
    }

    /// 写入字符串配置项并按变更情况刷新快照。
    pub fn set_string(&self, key: &str, value: &str) -> EngineSettings {
        self.persistence.set_string(key, value.to_owned());
        self.reload()
    }
}
