//! 远端与托管账号关联、PR/MR 服务记录及 Git 凭据助手匹配引擎。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::git::GitRuntime;
use crate::hosting::{HostingAuthentication, HostingInstance, HostingService};
use crate::runtime::CancelToken;
use crate::ssh::SshRuntime;

use super::file_persistence::StorageBucket;
use super::hosting_accounts::{
    HostingAccount, HostingAccountsEngine, decode_active_account_ids, project_path_for_remote,
    remote_web_url,
};
use super::ports::{
    CoreEngineEvent, DataLoadState, DataUpdateStatus, DecodedLoad, DictionaryUpdateStatus,
    EngineEventBus, PendingAssociationOp, PersistenceDisposition, PersistencePort, RawDataEntry,
    SettlementObserver, StructuredCollectionOp, StructuredMutationDecision,
};
use super::storage::{
    canonical_repository_storage_key, is_windows_local_location,
    matches_canonical_windows_storage_key,
};
use super::wire::{EngineRepositoryLocation, uuid_eq_ignore_ascii_case};

/// 一个远端地址手动关联或选定的账号，以及可选的手动项目路径。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PullRequestAssociation {
    /// 关联的托管账号稳定 UUID。
    pub account: String,

    /// 手动填写的项目路径；为 `None` 时按账号实例从远端地址推导。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl PullRequestAssociation {
    /// 构造远端地址与托管账号的关联记录。
    pub fn new(account: impl Into<String>, project: Option<String>) -> Self {
        Self {
            account: account.into(),
            project,
        }
    }
}

/// 远端 PR / MR 手动关联写入失败原因，区分数据损坏、表单基准过期、离线重放冲突与账号失效。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestAssociationError {
    /// 磁盘分桶或业务 JSON 载荷损坏 / 类型不兼容，已保护原文件。
    CorruptedData,

    /// 提交携带的表单观察基准已过期（磁盘上该远端已被其他实例改写）。
    StaleBaseline,

    /// 该远端的离线待重放操作与磁盘最新状态冲突或目标账号已失效。
    ReplayConflict,

    /// 目标关联指向的托管账号不存在或已被移除。
    InvalidAccount,

    /// 持久化写入或序列化失败。
    WriteFailed,
}

impl fmt::Display for PullRequestAssociationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptedData => formatter.write_str("corrupted pull request association data"),
            Self::StaleBaseline => formatter.write_str("stale pull request association baseline"),
            Self::ReplayConflict => formatter.write_str("pull request association replay conflict"),
            Self::InvalidAccount => {
                formatter.write_str("pull request association account is invalid")
            }
            Self::WriteFailed => formatter.write_str("pull request association write failed"),
        }
    }
}

impl std::error::Error for PullRequestAssociationError {}

/// 校验 `hostingAssociations` 原始字节是否能解码为合法远端关联映射。
pub(crate) fn is_valid_associations_bytes(bytes: &[u8]) -> bool {
    serde_json::from_slice::<HashMap<String, PullRequestAssociation>>(bytes).is_ok()
}

/// 远端地址到账号与项目的手动关联持久化工具（全局共享）。
pub struct PullRequestAssociations;

impl PullRequestAssociations {
    /// 持久化键，值为远端地址到关联对象的 JSON 字典。
    pub const KEY: &'static str = "hostingAssociations";

    /// 读取全部关联；内容缺失或损坏时回退为空字典。
    pub fn load(persistence: &dyn PersistencePort) -> HashMap<String, PullRequestAssociation> {
        persistence
            .data(Self::KEY)
            .and_then(|bytes| {
                serde_json::from_slice::<HashMap<String, PullRequestAssociation>>(&bytes).ok()
            })
            .unwrap_or_default()
    }

    /// 若 `hostingAssociations` 磁盘载荷完好且挂起着重放冲突，仅清理实际冲突或已幂等落盘的远端条目，
    /// 保留同一队列中尚未落盘的其他无冲突远端操作。
    pub fn clear_conflict_if_readable(persistence: &dyn PersistencePort) {
        let readable = match persistence.data_load_state(Self::KEY) {
            DataLoadState::Missing => true,

            DataLoadState::Bytes(bytes) => {
                serde_json::from_slice::<HashMap<String, PullRequestAssociation>>(&bytes).is_ok()
            }

            DataLoadState::Unusable => false,
        };

        if readable && persistence.has_pending_conflict(Self::KEY) {
            persistence.clear_conflicted_associations();
        }
    }

    /// 保存或移除指定远端地址的关联记录（无旧观察基准，适用于种子初始化或直接设置场景）；
    /// 在存储写锁内按 `remote_url` 合并并按同分桶活跃账号校验有效性。
    pub fn set(
        association: Option<PullRequestAssociation>,
        remote_url: &str,
        persistence: &dyn PersistencePort,
    ) -> Result<PersistenceDisposition, PullRequestAssociationError> {
        Self::set_internal(None, association, remote_url, persistence, false)
    }

    /// 携带打开对话框时冻结的原关联基准提交更新或移除；在同一次存储写锁内核对活跃账号与观察基准，
    /// 区分表单基准过期（`StaleBaseline`）、账号失效（`InvalidAccount`）与该远端离线重放冲突（`ReplayConflict`）。
    pub fn set_based_on(
        expected_base: Option<PullRequestAssociation>,
        association: Option<PullRequestAssociation>,
        remote_url: &str,
        persistence: &dyn PersistencePort,
    ) -> Result<PersistenceDisposition, PullRequestAssociationError> {
        Self::set_internal(
            Some(expected_base),
            association,
            remote_url,
            persistence,
            true,
        )
    }

    /// 在单次存储写锁内执行关联写入、同分桶活跃账号校验与可选观察基准校验。
    fn set_internal(
        expected_base: Option<Option<PullRequestAssociation>>,
        association: Option<PullRequestAssociation>,
        remote_url: &str,
        persistence: &dyn PersistencePort,
        require_active_account: bool,
    ) -> Result<PersistenceDisposition, PullRequestAssociationError> {
        let mut serialization_failed = false;
        let mut base_conflict = false;
        let mut invalid_account = false;
        let mut idempotent_match = false;
        let supersede_remote_conflict = expected_base.is_some();

        let status = persistence.try_update_pull_request_association(
            remote_url,
            supersede_remote_conflict,
            &mut |assoc_entry, accounts_entry| {
                let mut all = match assoc_entry {
                    RawDataEntry::Missing => HashMap::new(),

                    RawDataEntry::Bytes(bytes) => {
                        match serde_json::from_slice::<HashMap<String, PullRequestAssociation>>(
                            bytes,
                        ) {
                            Ok(decoded) => decoded,
                            Err(_) => return StructuredMutationDecision::ProtectCorrupted,
                        }
                    }

                    RawDataEntry::Unusable => return StructuredMutationDecision::ProtectCorrupted,
                };

                // 写入非空关联时校验目标账号仍在活跃列表中；移除关联（`None`）始终允许以支持解除失效关联。
                if let Some(ref target) = association {
                    match decode_active_account_ids(accounts_entry) {
                        DecodedLoad::Corrupted => {
                            return StructuredMutationDecision::ProtectCorrupted;
                        }

                        DecodedLoad::Valid(active_ids) => {
                            if !active_ids
                                .iter()
                                .any(|id| uuid_eq_ignore_ascii_case(id, &target.account))
                            {
                                invalid_account = true;
                                return StructuredMutationDecision::Unchanged;
                            }
                        }

                        DecodedLoad::Missing => {
                            if require_active_account {
                                invalid_account = true;
                                return StructuredMutationDecision::Unchanged;
                            }
                        }
                    }
                }

                let current = all.get(remote_url).cloned();

                if current == association {
                    idempotent_match = true;
                    return StructuredMutationDecision::Unchanged;
                }

                if let Some(ref expected) = expected_base
                    && current != *expected
                {
                    base_conflict = true;
                    return StructuredMutationDecision::Unchanged;
                }

                match &association {
                    Some(value) => {
                        all.insert(remote_url.to_owned(), value.clone());
                    }

                    None => {
                        all.remove(remote_url);
                    }
                }

                match serde_json::to_vec(&all) {
                    Ok(encoded) => StructuredMutationDecision::Write {
                        bytes: encoded,
                        ops: vec![StructuredCollectionOp::PullRequestAssociation(
                            PendingAssociationOp {
                                remote_url: remote_url.to_owned(),
                                base: current,
                                target: association.clone(),
                                require_active_account,
                            },
                        )],
                    },

                    Err(_) => {
                        serialization_failed = true;
                        StructuredMutationDecision::Unchanged
                    }
                }
            },
        );

        if status == DataUpdateStatus::Protected {
            return Err(PullRequestAssociationError::CorruptedData);
        }

        if invalid_account {
            return Err(PullRequestAssociationError::InvalidAccount);
        }

        if status == DataUpdateStatus::Conflict {
            if !base_conflict && idempotent_match {
                persistence.clear_pending_association_for_remote(remote_url);
                return Ok(PersistenceDisposition::Unchanged);
            }

            return Err(PullRequestAssociationError::ReplayConflict);
        }

        if base_conflict {
            return Err(PullRequestAssociationError::StaleBaseline);
        }

        if serialization_failed {
            return Err(PullRequestAssociationError::WriteFailed);
        }

        Ok(match status {
            DataUpdateStatus::Persisted => PersistenceDisposition::Persisted,
            DataUpdateStatus::WriteFailed => PersistenceDisposition::QueuedPending,
            DataUpdateStatus::Unchanged => PersistenceDisposition::Unchanged,
            DataUpdateStatus::Protected => return Err(PullRequestAssociationError::CorruptedData),
            DataUpdateStatus::Conflict => return Err(PullRequestAssociationError::ReplayConflict),
        })
    }
}

/// 各仓库最近一次识别出的托管服务类型，供加载远端前决定 PR / MR 文案。
pub struct PullRequestServices;

impl PullRequestServices {
    /// 持久化键，值为仓库显示路径到服务原始值（`"github"` / `"gitlab"`）的字典。
    pub const KEY: &'static str = "hostingServices";

    /// 读取上次为指定仓库记下的托管服务类型。
    pub fn stored(
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
    ) -> Option<HostingService> {
        let dict = persistence.string_dictionary(Self::KEY)?;
        let canonical_key = canonical_repository_storage_key(repository);

        if let Some(raw) = dict.get(&canonical_key) {
            return parse_hosting_service(raw);
        }

        if !is_windows_local_location(repository) {
            return None;
        }

        let display_key = repository.display_path();

        if let Some(raw) = dict.get(&display_key) {
            return parse_hosting_service(raw);
        }

        let mut legacy_matches: Vec<(&str, &str)> = dict
            .iter()
            .filter(|(entry_key, _)| {
                matches_canonical_windows_storage_key(entry_key, &canonical_key)
            })
            .map(|(entry_key, raw)| (entry_key.as_str(), raw.as_str()))
            .collect();

        legacy_matches.sort_by_key(|(entry_key, _)| *entry_key);
        legacy_matches
            .into_iter()
            .find_map(|(_, raw)| parse_hosting_service(raw))
    }

    /// 记下指定仓库的托管服务类型；值未变化且无历史异形 Windows 键待清理时不写存储。
    ///
    /// 在 Windows 本机路径下，更新或删除在单次锁内 `update_string_dictionary` 闭包中原子更新规范键并一并移除所有匹配异形旧键，
    /// 避免分步写盘中途崩溃后旧值复活。
    pub fn store(
        service: Option<HostingService>,
        repository: &EngineRepositoryLocation,
        persistence: &dyn PersistencePort,
    ) {
        let canonical_key = canonical_repository_storage_key(repository);
        let raw = service.map(|svc| match svc {
            HostingService::GitHub => "github".to_owned(),
            HostingService::GitLab => "gitlab".to_owned(),
        });

        if !is_windows_local_location(repository) {
            let existing_dict = persistence.string_dictionary(Self::KEY);
            let current_raw = existing_dict
                .as_ref()
                .and_then(|dict| dict.get(&canonical_key));
            let current_service = current_raw.and_then(|value| parse_hosting_service(value));

            let unchanged = match service {
                Some(target) => current_service == Some(target),
                None => current_raw.is_none(),
            };

            if unchanged {
                return;
            }

            persistence.set_string_dictionary_entry(Self::KEY, &canonical_key, raw);
            return;
        }

        let mut callback_invoked = false;

        let status =
            persistence.update_string_dictionary_with_status(Self::KEY, true, &mut |mut dict| {
                callback_invoked = true;

                let legacy_keys: Vec<String> = dict
                    .keys()
                    .filter(|entry_key| {
                        entry_key.as_str() != canonical_key.as_str()
                            && matches_canonical_windows_storage_key(entry_key, &canonical_key)
                    })
                    .cloned()
                    .collect();

                let current_raw = dict.get(&canonical_key);
                let current_service = current_raw.and_then(|value| parse_hosting_service(value));

                let canonical_matches = match service {
                    Some(target) => current_service == Some(target),
                    None => current_raw.is_none(),
                };

                if canonical_matches && legacy_keys.is_empty() {
                    return None;
                }

                for legacy_key in legacy_keys {
                    dict.remove(&legacy_key);
                }

                match &raw {
                    Some(value) => {
                        dict.insert(canonical_key.clone(), value.clone());
                    }

                    None => {
                        dict.remove(&canonical_key);
                    }
                }

                Some(dict)
            });

        // 字典键尚不存在时（首次写入非空服务类型），创建字典并写入规范键。
        if !callback_invoked && status != DictionaryUpdateStatus::Protected && raw.is_some() {
            persistence.set_string_dictionary_entry(Self::KEY, &canonical_key, raw);
        }
    }
}

/// 一个远端在托管服务上对应的账号与项目，或无法自动对应时的归类原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestTarget {
    /// 唯一确定到指定账号与项目路径。
    Resolved {
        /// 对应的托管账号。
        account: HostingAccount,

        /// 规范化项目路径。
        project: String,
    },

    /// 远端属于已知公开托管实例（`github.com` / `gitlab.com`），但尚未登录该实例账号。
    NoAccount(HostingInstance),

    /// 同一实例下存在多个候选账号，需要用户择一或手动关联。
    ChooseAccount {
        /// 候选账号列表。
        accounts: Vec<HostingAccount>,

        /// 解析出的项目路径。
        project: String,
    },

    /// 远端不属于支持的托管服务，或缺少手动关联。
    Unsupported,
}

impl PullRequestTarget {
    /// 返回目标所属的托管服务类型；无法对应时为 `None`。
    pub fn service(&self) -> Option<HostingService> {
        match self {
            Self::Resolved { account, .. } => Some(account.instance.service),
            Self::NoAccount(instance) => Some(instance.service),
            Self::ChooseAccount { accounts, .. } => accounts.first().map(|a| a.instance.service),
            Self::Unsupported => None,
        }
    }

    /// 按手动关联、已登录账号实例与已知公共实例顺序解析远端对应目标。
    pub fn resolve(
        remote_url: &str,
        accounts: &[HostingAccount],
        associations: &HashMap<String, PullRequestAssociation>,
    ) -> Self {
        // 手动关联优先；若关联的账号已被移除，则视作未关联并继续走自动匹配。
        if let Some(association) = associations.get(remote_url)
            && let Some(account) = accounts
                .iter()
                .find(|item| uuid_eq_ignore_ascii_case(&item.id, &association.account))
        {
            let Some(project) = association
                .project
                .clone()
                .or_else(|| project_path_for_remote(&account.instance, remote_url))
            else {
                return Self::Unsupported;
            };

            return Self::Resolved {
                account: account.clone(),
                project,
            };
        }

        let matches: Vec<(HostingAccount, String)> = accounts
            .iter()
            .filter_map(|account| {
                project_path_for_remote(&account.instance, remote_url)
                    .map(|project| (account.clone(), project))
            })
            .collect();

        if matches.len() == 1 {
            let (account, project) = matches.into_iter().next().expect("length checked");
            return Self::Resolved { account, project };
        }

        if matches.len() > 1 {
            let project = matches[0].1.clone();
            let candidate_accounts = matches.into_iter().map(|(account, _)| account).collect();

            return Self::ChooseAccount {
                accounts: candidate_accounts,
                project,
            };
        }

        for instance in [HostingInstance::github(), HostingInstance::gitlab_com()] {
            if project_path_for_remote(&instance, remote_url).is_some() {
                return Self::NoAccount(instance);
            }
        }

        Self::Unsupported
    }
}

/// 缓存中已预排序并预规范化的单条手动关联。
#[derive(Clone)]
struct CachedAssociationEntry {
    /// 原始远端地址键。
    raw_key: String,

    /// 供 `account_for_address` 比较的规范化 HTTPS 地址。
    normalized_https: Option<String>,

    /// 供 `scopes` 输出的去用户名与口令后的前缀。
    scope_prefix: Option<String>,

    /// 关联记录本体。
    association: PullRequestAssociation,
}

/// 基于原始序列化字节比对的关联表轻量缓存。
#[derive(Default)]
struct AssociationsCache {
    /// 是否已完成首次读取。
    initialized: bool,

    /// 上次解析时的原始存储字节；字节未变时直接命中预规范化表。
    raw_bytes: Option<Vec<u8>>,

    /// 按 `raw_key` 字典序升序排列的预规范化关联项。
    entries: Vec<CachedAssociationEntry>,
}

/// 一次使用账号令牌回答 Git `get` 请求的记录，供后续同操作 `erase` 识别令牌被拒。
struct Answer {
    /// 发起请求的 Git 操作标识。
    operation: String,

    /// 请求的目标远端地址。
    address: String,

    /// 回答所使用的托管账号 ID。
    account: String,
}

/// 绑定的底层传输运行时。
#[derive(Default)]
struct BoundRuntimes {
    /// 本机 Git 运行时。
    git: Option<Arc<GitRuntime>>,

    /// 远端 SSH 运行时。
    ssh: Option<Arc<SshRuntime>>,
}

/// 托管账号 Git 凭据助手引擎：计算 HTTPS 凭据作用域、回答 `get` / `erase` 请求并联动拒签状态。
pub struct AccountGitCredentialsEngine {
    /// 最多记住的回答条数，覆盖并发网络操作即可。
    answer_limit: usize,

    /// 托管账号存储引擎。
    accounts: Arc<HostingAccountsEngine>,

    /// 持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 手动关联表的轻量字节比对缓存。
    cache: Arc<Mutex<AssociationsCache>>,

    /// 最近回答过的环形缓冲区（上限 64 条）。
    answers: Mutex<VecDeque<Answer>>,

    /// 绑定的 Git / SSH 运行时集合。
    runtimes: Arc<Mutex<BoundRuntimes>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
}

impl AccountGitCredentialsEngine {
    /// 回答记录环形缓冲上限。
    pub const ANSWER_LIMIT: usize = 64;

    /// 创建托管账号 Git 凭据助手引擎。
    pub fn new(
        accounts: Arc<HostingAccountsEngine>,
        persistence: Arc<dyn PersistencePort>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let cache = Arc::new(Mutex::new(AssociationsCache::default()));
        let runtimes = Arc::new(Mutex::new(BoundRuntimes::default()));

        let observer_accounts = Arc::clone(&accounts);
        let observer_persistence = Arc::clone(&persistence);
        let observer_cache = Arc::clone(&cache);
        let observer_runtimes = Arc::clone(&runtimes);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::HostingAccounts)
                || observer_persistence.has_pending_conflict(PullRequestAssociations::KEY)
            {
                return;
            }

            let _ = Self::reload_scopes_from_parts(
                observer_accounts.as_ref(),
                observer_persistence.as_ref(),
                &observer_cache,
                &observer_runtimes,
                observer_bus.as_deref(),
            );
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        Self {
            answer_limit: Self::ANSWER_LIMIT,
            accounts,
            persistence,
            event_bus,
            cache,
            answers: Mutex::new(VecDeque::with_capacity(Self::ANSWER_LIMIT)),
            runtimes,
            _settlement_observer: observer,
        }
    }

    /// 绑定 `GitRuntime` 与 `SshRuntime` 并立即同步当前凭据作用域。
    pub fn bind_runtimes(
        &self,
        git_runtime: Option<Arc<GitRuntime>>,
        ssh_runtime: Option<Arc<SshRuntime>>,
    ) {
        {
            let mut guard = self.runtimes.lock().expect("runtimes lock poisoned");
            guard.git = git_runtime;
            guard.ssh = ssh_runtime;
        }

        // 绑定运行时仅同步凭据作用域，不得静默清除未上报给用户的 `hostingAssociations` 冲突。
        self.reload_scopes_only();
    }

    /// 重新计算凭据作用域：磁盘载荷完好时顺带解除 `hostingAssociations` 已上报的挂起冲突，同步更新运行时并广播事件。
    pub fn reload(&self) -> Vec<String> {
        PullRequestAssociations::clear_conflict_if_readable(self.persistence.as_ref());
        self.reload_scopes_only()
    }

    /// 仅重新计算凭据作用域、同步运行时并广播事件，不改动挂起冲突状态。
    pub fn reload_scopes_only(&self) -> Vec<String> {
        Self::reload_scopes_from_parts(
            self.accounts.as_ref(),
            self.persistence.as_ref(),
            &self.cache,
            &self.runtimes,
            self.event_bus.as_deref(),
        )
    }

    /// 供引擎实例与分桶结算观察者共用的凭据作用域重算、运行时同步与事件广播逻辑。
    fn reload_scopes_from_parts(
        accounts: &HostingAccountsEngine,
        persistence: &dyn PersistencePort,
        cache: &Mutex<AssociationsCache>,
        runtimes: &Mutex<BoundRuntimes>,
        event_bus: Option<&EngineEventBus>,
    ) -> Vec<String> {
        let next = Self::compute_scopes_from_parts(accounts, persistence, cache);

        let (git, ssh) = {
            let guard = runtimes.lock().expect("runtimes lock poisoned");
            (guard.git.clone(), guard.ssh.clone())
        };

        if let Some(git_runtime) = git {
            git_runtime.set_credential_scopes(next.clone());
        }

        if let Some(ssh_runtime) = ssh {
            ssh_runtime.set_credential_scopes(next.clone());
        }

        if let Some(bus) = event_bus {
            bus.emit(CoreEngineEvent::CredentialScopesChanged(next.clone()));
        }

        next
    }

    /// 返回托管账号及有效手动关联对应的 HTTPS 凭据作用域前缀列表（保序去重）。
    pub fn scopes(&self) -> Vec<String> {
        Self::compute_scopes_from_parts(
            self.accounts.as_ref(),
            self.persistence.as_ref(),
            &self.cache,
        )
    }

    /// 从账号列表与关联缓存计算 HTTPS 凭据作用域前缀列表（保序去重）。
    fn compute_scopes_from_parts(
        accounts: &HostingAccountsEngine,
        persistence: &dyn PersistencePort,
        cache: &Mutex<AssociationsCache>,
    ) -> Vec<String> {
        let items = accounts.items();
        let associations = Self::cached_associations_from_parts(persistence, cache);

        let mut seen = HashSet::new();
        let mut out = Vec::new();

        for account in &items {
            let prefix = &account.instance.web_url;

            if is_https(prefix) && seen.insert(prefix.clone()) {
                out.push(prefix.clone());
            }
        }

        for entry in associations {
            if !items
                .iter()
                .any(|item| uuid_eq_ignore_ascii_case(&item.id, &entry.association.account))
            {
                continue;
            }

            if let Some(prefix) = entry.scope_prefix
                && is_https(&prefix)
                && seen.insert(prefix.clone())
            {
                out.push(prefix);
            }
        }

        out
    }

    /// 更新指定远端地址的手动关联并在有效写入或冲突同步后刷新凭据作用域；异常返回 `PullRequestAssociationError`。
    pub fn set_association(
        &self,
        association: Option<PullRequestAssociation>,
        remote_url: &str,
    ) -> Result<PersistenceDisposition, PullRequestAssociationError> {
        let result =
            PullRequestAssociations::set(association, remote_url, self.persistence.as_ref());

        if matches!(
            result,
            Ok(_)
                | Err(PullRequestAssociationError::StaleBaseline
                    | PullRequestAssociationError::ReplayConflict)
        ) {
            self.reload_scopes_only();
        }

        result
    }

    /// 携带观察基准更新指定远端地址的手动关联并刷新凭据作用域；异常返回 `PullRequestAssociationError`。
    pub fn set_association_based_on(
        &self,
        expected_base: Option<PullRequestAssociation>,
        association: Option<PullRequestAssociation>,
        remote_url: &str,
    ) -> Result<PersistenceDisposition, PullRequestAssociationError> {
        let result = PullRequestAssociations::set_based_on(
            expected_base,
            association,
            remote_url,
            self.persistence.as_ref(),
        );

        if matches!(
            result,
            Ok(_)
                | Err(PullRequestAssociationError::StaleBaseline
                    | PullRequestAssociationError::ReplayConflict)
        ) {
            self.reload_scopes_only();
        }

        result
    }

    /// 查找 HTTPS 远端地址对应的托管账号：先匹配手动关联，再回退到唯一实例匹配。
    pub fn account_for_address(&self, address: &str) -> Option<HostingAccount> {
        let items = self.accounts.items();

        if let Some(key) = normalized_https(address) {
            let associations = self.cached_associations();

            for entry in associations {
                if entry.normalized_https.as_deref() == Some(key.as_str())
                    && let Some(account) = items.iter().find(|item| {
                        uuid_eq_ignore_ascii_case(&item.id, &entry.association.account)
                    })
                {
                    return Some(account.clone());
                }
            }
        }

        let target = PullRequestTarget::resolve(address, &items, &HashMap::new());

        match target {
            PullRequestTarget::Resolved { account, .. } => Some(account),
            _ => None,
        }
    }

    /// 回答 Git 凭据助手的 `get` / `erase` 请求；仅处理 HTTPS 地址。
    pub async fn respond(
        &self,
        prompt: &str,
        content: Option<&str>,
        operation: &str,
        cancel: CancelToken,
    ) -> Option<String> {
        let address = content?;

        if !is_https(address) {
            return None;
        }

        match prompt {
            "get" => self.answer_get(address, operation, cancel).await,

            "erase" => {
                self.reject_erase(address, operation);
                Some(String::new())
            }

            _ => None,
        }
    }

    /// 从 Git askpass 提示中提取首个 `'` 与末个 `'` 之间的地址，若对应账号已被 Git 拒签则返回该账号。
    pub fn rejected_account_for_prompt(&self, prompt: &str) -> Option<HostingAccount> {
        let start = prompt.find('\'')?;
        let end = prompt.rfind('\'')?;

        if start >= end {
            return None;
        }

        let address = &prompt[start + 1..end];
        let account = self.account_for_address(address)?;

        self.accounts
            .is_git_token_rejected(&account.id)
            .then_some(account)
    }

    /// 使用账号令牌回答 `get` 请求，并将本次回答记入环形缓冲以供后续 `erase` 对照。
    async fn answer_get(
        &self,
        address: &str,
        operation: &str,
        cancel: CancelToken,
    ) -> Option<String> {
        let account = self.account_for_address(address)?;

        if account.needs_reauthentication || self.accounts.is_git_token_rejected(&account.id) {
            return None;
        }

        let token = self
            .accounts
            .token_for_account(&account.id, cancel)
            .await
            .ok()
            .flatten()?;

        // 读取或续期期间账号可能被删除、被他例标为失效、被拒签或切换认证方式，必须复核最新状态。
        let latest_account = self.accounts.account(&account.id)?;

        if latest_account.needs_reauthentication
            || self.accounts.is_git_token_rejected(&latest_account.id)
        {
            return None;
        }

        // GitLab 密码登录换来的 OAuth 令牌需搭配固定用户名 `oauth2`。
        let username = if latest_account.authentication == HostingAuthentication::Password {
            "oauth2"
        } else {
            latest_account.username.as_str()
        };

        // 凭据助手协议以换行为字段分隔符，包含换行符的凭据可注入伪造字段，必须直接拒绝。
        if contains_newline(username) || contains_newline(&token) {
            return None;
        }

        {
            let mut guard = self
                .answers
                .lock()
                .expect("credential answers lock poisoned");
            guard.push_back(Answer {
                operation: operation.to_owned(),
                address: address.to_owned(),
                account: latest_account.id,
            });

            while guard.len() > self.answer_limit {
                guard.pop_front();
            }
        }

        Some(format!("username={username}\npassword={token}\n"))
    }

    /// 收到 `erase` 时按 `operation` 与 `address` 从后往前查找对应回答，命中后标记该账号令牌被拒。
    fn reject_erase(&self, address: &str, operation: &str) {
        let matched = {
            let mut guard = self
                .answers
                .lock()
                .expect("credential answers lock poisoned");

            let Some(index) = guard
                .iter()
                .rposition(|answer| answer.operation == operation && answer.address == address)
            else {
                return;
            };

            guard.remove(index)
        };

        if let Some(answer) = matched {
            self.accounts.mark_git_token_rejected(&answer.account);
        }
    }

    /// 读取关联表缓存：当 `PersistencePort` 原始字节未发生变化时直接返回已规范化缓存。
    fn cached_associations(&self) -> Vec<CachedAssociationEntry> {
        Self::cached_associations_from_parts(self.persistence.as_ref(), &self.cache)
    }

    /// 供引擎实例与分桶结算观察者共用的关联表字节比对缓存读取逻辑。
    fn cached_associations_from_parts(
        persistence: &dyn PersistencePort,
        cache: &Mutex<AssociationsCache>,
    ) -> Vec<CachedAssociationEntry> {
        let current_bytes = persistence.data(PullRequestAssociations::KEY);
        let mut guard = cache.lock().expect("associations cache lock poisoned");

        if guard.initialized && guard.raw_bytes == current_bytes {
            return guard.entries.clone();
        }

        let decoded: HashMap<String, PullRequestAssociation> = current_bytes
            .as_deref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default();

        let mut entries: Vec<CachedAssociationEntry> = decoded
            .into_iter()
            .map(|(raw_key, association)| CachedAssociationEntry {
                normalized_https: normalized_https(&raw_key),
                scope_prefix: scope_prefix(&raw_key),
                raw_key,
                association,
            })
            .collect();

        entries.sort_by(|left, right| left.raw_key.cmp(&right.raw_key));

        guard.initialized = true;
        guard.raw_bytes = current_bytes;
        guard.entries = entries.clone();

        entries
    }
}

/// 判断地址是否使用 HTTPS 协议（忽略大小写）。
fn is_https(address: &str) -> bool {
    address.len() >= 8 && address[..8].eq_ignore_ascii_case("https://")
}

/// 剥离远端地址中的用户名与口令作为凭据作用域前缀。
fn scope_prefix(address: &str) -> Option<String> {
    let mut parsed = Url::parse(address).ok()?;

    if parsed.set_username("").is_err() || parsed.set_password(None).is_err() {
        return None;
    }

    let formatted: String = parsed.into();
    let authority_end = address.split(['?', '#']).next().unwrap_or("");

    // 若原输入未写根路径斜杠且无 query/fragment，保持与 `URLComponents` 一致的无末尾 `/` 形式。
    if formatted.ends_with('/') && !authority_end.ends_with('/') {
        let trimmed = formatted.trim_end_matches('/');

        if !trimmed.is_empty() && !trimmed.contains("://") {
            return Some(formatted);
        }

        let after_scheme = trimmed.split_once("://").map_or("", |(_, rest)| rest);

        if !after_scheme.contains('/') {
            return Some(trimmed.to_owned());
        }
    }

    Some(formatted)
}

/// 规范化 HTTPS 地址以供手动关联匹配：去用户名、口令、末尾 `"/"` 与 `".git"`，并小写主机名。
fn normalized_https(address: &str) -> Option<String> {
    if !is_https(address) {
        return None;
    }

    remote_web_url(address)
}

/// 检查文本是否包含任意换行或行分隔字符，防止 Git 凭据协议注入。
fn contains_newline(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch,
            '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        )
    })
}

/// 解析持久化字典中的托管服务原始值。
fn parse_hosting_service(raw: &str) -> Option<HostingService> {
    match raw {
        "github" => Some(HostingService::GitHub),
        "gitlab" => Some(HostingService::GitLab),
        _ => None,
    }
}
