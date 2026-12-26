//! 托管账号存储、OAuth 令牌串行续期、迟到写回隔离、URL 匹配与认证编排引擎。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::watch;
use url::Url;

use crate::hosting::{
    DeviceAuthorization, DeviceFlowSleeper, GitHubDeviceFlow, GitLabPasswordGrant,
    HostingAuthentication, HostingClient, HostingError, HostingInstance, HostingRuntime,
    HostingService, HostingUser, OAuthToken, StaticTokenProvider, TokenProvider,
    TokioDeviceFlowSleeper, percent_decode_utf8,
};
use crate::runtime::{self, CancelToken};

use super::ports::{
    CoreEngineEvent, EngineEventBus, PersistencePort, SecretStoreError, SecretStorePort,
};
use super::wire::{generate_uuid_v4_upper, serde_opt_apple_date, uuid_eq_ignore_ascii_case};

/// 时钟注入函数签名，返回当前 Unix 时间戳（秒）。
pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// 账号列表变化后的内部通知回调签名。
pub(crate) type AccountsChangedCallback = Arc<dyn Fn() + Send + Sync>;

/// 异步刷新 OAuth 令牌的抽象接口，便于测试注入可控续期器以消除网络与时序依赖。
pub trait OAuthRenewer: Send + Sync + 'static {
    /// 使用 `refresh_token` 向指定托管实例换取新的 `OAuthToken`。
    fn renew(
        &self,
        instance: HostingInstance,
        refresh_token: String,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>>;
}

/// 基于 `GitHubDeviceFlow` 与 `GitLabPasswordGrant` 的默认 OAuth 令牌续期器。
pub struct DefaultOAuthRenewer {
    /// 共用的托管 HTTP 运行时。
    runtime: Arc<HostingRuntime>,

    /// GitHub OAuth App Client ID（缺失时续期返回 `HostingError::Incompatible`）。
    github_client_id: Option<String>,
}

impl DefaultOAuthRenewer {
    /// 构造默认续期器。
    pub fn new(runtime: Arc<HostingRuntime>, github_client_id: Option<String>) -> Self {
        Self {
            runtime,
            github_client_id,
        }
    }
}

impl OAuthRenewer for DefaultOAuthRenewer {
    fn renew(
        &self,
        instance: HostingInstance,
        refresh_token: String,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
        let runtime = Arc::clone(&self.runtime);
        let github_client_id = self.github_client_id.clone();

        Box::pin(async move {
            match instance.service {
                HostingService::GitHub => {
                    let client_id = github_client_id
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| {
                            HostingError::Incompatible("SpookyGitHubClientID".to_owned())
                        })?;

                    GitHubDeviceFlow::new(client_id, Arc::clone(runtime.transport()))
                        .refresh(&refresh_token, cancel)
                        .await
                }

                HostingService::GitLab => {
                    GitLabPasswordGrant::new(instance, Arc::clone(runtime.transport()))
                        .refresh(&refresh_token, cancel)
                        .await
                }
            }
        })
    }
}

/// 解析私有部署 GitLab 实例地址：去首尾空白，仅接受 `http` / `https`，禁止携带用户名或口令，
/// 小写 `scheme` 与 `host`，清空 `query` / `fragment`，并剥离末尾全部 `"/"`。
pub fn parse_gitlab_instance(address: &str) -> Option<HostingInstance> {
    let trimmed = address.trim();

    if trimmed.is_empty() {
        return None;
    }

    // 在交由 `Url::parse` 规范化之前，显式拦截空用户名形式（例如 `https://@host`）。
    if let Some((_, rest)) = trimmed.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");

        if authority.contains('@') {
            return None;
        }
    }

    let mut parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();

    if scheme != "http" && scheme != "https" {
        return None;
    }

    if parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }

    parsed.set_query(None);
    parsed.set_fragment(None);

    let web_url = parsed.as_str().trim_end_matches('/').to_owned();

    if web_url.is_empty() {
        return None;
    }

    Some(HostingInstance {
        service: HostingService::GitLab,
        web_url,
    })
}

/// 由远端地址换算规范化网页地址（对齐 Swift `RemoteConfiguration.webURL(for:)`）：
/// `http` / `https` 保留协议与非默认端口；`ssh` / `git` / `git+ssh` / `ssh+git` 与 scp 写法转为 `https` 并去掉端口；
/// 剥离用户名、口令、末尾 `"/"` 与不区分大小写的 `".git"`；路径除开头 `"/"` 外必须非空。
pub fn remote_web_url(remote_url: &str) -> Option<String> {
    let value = remote_url.trim();

    if value.is_empty() {
        return None;
    }

    let (scheme, host, port, raw_path) = if value.contains("://") {
        let parsed = Url::parse(value).ok()?;
        let raw_scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed.host_str()?.to_owned();

        if host.is_empty() {
            return None;
        }

        let (scheme, port) = match raw_scheme.as_str() {
            "http" | "https" => (raw_scheme, parsed.port()),
            "ssh" | "git" | "git+ssh" | "ssh+git" => ("https".to_owned(), None),
            _ => return None,
        };

        (scheme, host, port, parsed.path().to_owned())
    } else if let Some((scp_host, scp_path)) = scp_parts(value) {
        let trimmed_path = scp_path.trim_start_matches('/');

        (
            "https".to_owned(),
            scp_host,
            None,
            format!("/{trimmed_path}"),
        )
    } else {
        return None;
    };

    let mut path = raw_path.trim_end_matches('/').to_owned();

    if path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(".git") {
        path.truncate(path.len() - 4);
    }

    if path.len() <= 1 || !path.starts_with('/') {
        return None;
    }

    let authority = match port {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };

    let candidate = format!("{scheme}://{authority}{path}");
    let parsed = Url::parse(&candidate).ok()?;

    Some(parsed.as_str().trim_end_matches('/').to_owned())
}

/// 解析远端地址在指定托管实例上的项目路径（对齐 Swift `HostingInstance.projectPath(forRemote:)`）。
pub fn project_path_for_remote(instance: &HostingInstance, remote_url: &str) -> Option<String> {
    let remote_str = remote_web_url(remote_url)?;
    let remote = Url::parse(&remote_str).ok()?;
    let host = remote.host_str()?.to_ascii_lowercase();

    let instance_url = Url::parse(&instance.web_url).ok()?;
    let instance_host = instance_url.host_str()?.to_ascii_lowercase();

    let lower_raw = remote_url.trim_start().to_ascii_lowercase();
    let is_http = lower_raw.starts_with("http://") || lower_raw.starts_with("https://");

    // github.com 的 SSH 也允许经 ssh.github.com 的 443 端口连接。
    let same_host = host == instance_host
        || (instance.service == HostingService::GitHub && !is_http && host == "ssh.github.com");

    if !same_host {
        return None;
    }

    let remote_decoded =
        percent_decode_utf8(remote.path()).unwrap_or_else(|| remote.path().to_owned());
    let mut path = remote_decoded
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/");

    let instance_decoded =
        percent_decode_utf8(instance_url.path()).unwrap_or_else(|| instance_url.path().to_owned());
    let prefix = instance_decoded
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/");

    if is_http {
        if remote.port_or_known_default() != instance_url.port_or_known_default() {
            return None;
        }

        // HTTP(S) 地址里包含部署子路径前缀时，项目路径位于前缀之后。
        if !prefix.is_empty() {
            let prefix_with_slash = format!("{prefix}/");
            path = path.strip_prefix(&prefix_with_slash)?.to_owned();
        }
    }

    let segment_count = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .count();

    match instance.service {
        HostingService::GitHub => (segment_count == 2).then_some(path),
        HostingService::GitLab => (segment_count >= 2).then_some(path),
    }
}

/// 拆分 scp 写法 `[user@]host:path`；冒号前含 `"/"` 属于本机路径而非 scp 写法。
fn scp_parts(value: &str) -> Option<(String, String)> {
    let (authority, path) = value.split_once(':')?;

    if authority.contains('/') || path.is_empty() {
        return None;
    }

    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_part)| host_part);

    if host.is_empty() {
        return None;
    }

    Some((host.to_owned(), path.to_owned()))
}

/// `HostingInstance` 在 JSON 中的序列化线格式包装。
#[derive(Serialize, Deserialize)]
struct HostingInstanceWire {
    /// 服务类型字符串（`"github"` 或 `"gitlab"`）。
    service: String,

    /// 网页根地址。
    #[serde(rename = "webURL")]
    web_url: String,
}

/// 序列化 `HostingInstance` 为 Swift 兼容 JSON 对象。
fn serialize_instance<S>(instance: &HostingInstance, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let service = match instance.service {
        HostingService::GitHub => "github",
        HostingService::GitLab => "gitlab",
    };

    HostingInstanceWire {
        service: service.to_owned(),
        web_url: instance.web_url.clone(),
    }
    .serialize(serializer)
}

/// 从 Swift 兼容 JSON 对象反序列化 `HostingInstance`。
fn deserialize_instance<'de, D>(deserializer: D) -> Result<HostingInstance, D::Error>
where
    D: Deserializer<'de>,
{
    let wire = HostingInstanceWire::deserialize(deserializer)?;

    let service = match wire.service.as_str() {
        "github" => HostingService::GitHub,
        "gitlab" => HostingService::GitLab,
        other => {
            return Err(serde::de::Error::unknown_variant(
                other,
                &["github", "gitlab"],
            ));
        }
    };

    Ok(HostingInstance {
        service,
        web_url: wire.web_url,
    })
}

/// 序列化 `HostingAuthentication` 为 Swift 兼容字符串。
fn serialize_authentication<S>(
    authentication: &HostingAuthentication,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let raw = match authentication {
        HostingAuthentication::OAuth => "oauth",
        HostingAuthentication::PersonalAccessToken => "personalAccessToken",
        HostingAuthentication::Password => "password",
    };

    serializer.serialize_str(raw)
}

/// 从 Swift 兼容字符串反序列化 `HostingAuthentication`。
fn deserialize_authentication<'de, D>(deserializer: D) -> Result<HostingAuthentication, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;

    match raw.as_str() {
        "oauth" => Ok(HostingAuthentication::OAuth),
        "personalAccessToken" => Ok(HostingAuthentication::PersonalAccessToken),
        "password" => Ok(HostingAuthentication::Password),
        other => Err(serde::de::Error::unknown_variant(
            other,
            &["oauth", "personalAccessToken", "password"],
        )),
    }
}

/// 已登录的托管服务账号，JSON 线格式与 Swift `HostingAccount` 完全一致。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostingAccount {
    /// 账号稳定大写 UUID，同时作为钥匙串条目账户名。
    pub id: String,

    /// 账号所属的托管实例。
    #[serde(
        serialize_with = "serialize_instance",
        deserialize_with = "deserialize_instance"
    )]
    pub instance: HostingInstance,

    /// 托管服务用户名。
    pub username: String,

    /// 用户显示名；未设置时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// 账号认证方式。
    #[serde(
        serialize_with = "serialize_authentication",
        deserialize_with = "deserialize_authentication"
    )]
    pub authentication: HostingAuthentication,

    /// 令牌已被拒绝、过期或撤销，需要重新认证。
    #[serde(default)]
    pub needs_reauthentication: bool,
}

impl HostingAccount {
    /// 生成新 UUID 构造托管账号。
    pub fn new(
        instance: HostingInstance,
        username: impl Into<String>,
        name: Option<String>,
        authentication: HostingAuthentication,
    ) -> Self {
        Self {
            id: generate_uuid_v4_upper(),
            instance,
            username: username.into(),
            name,
            authentication,
            needs_reauthentication: false,
        }
    }

    /// 返回账号令牌在安全凭据存储中对应的服务名。
    pub fn keychain_service(&self) -> String {
        format!(
            "{}{}",
            HostingAccountsEngine::KEYCHAIN_PREFIX,
            self.instance.web_url
        )
    }
}

/// Keychain 中保存的 `OAuthToken` JSON 线格式，时间戳对齐 Swift `JSONEncoder` 默认 `Date` 格式。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthTokenWire {
    /// 访问令牌。
    access_token: String,

    /// 可选刷新令牌。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,

    /// 可选到期时间戳（JSON 中为距 2001-01-01 的秒数）。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_opt_apple_date"
    )]
    expires_at: Option<f64>,
}

/// 将 `OAuthToken` 编码为钥匙串 JSON 字符串。
pub fn encode_oauth_token(token: &OAuthToken) -> Result<String, serde_json::Error> {
    let wire = OAuthTokenWire {
        access_token: token.access_token.clone(),
        refresh_token: token.refresh_token.clone(),
        expires_at: token.expires_at_epoch_secs,
    };

    serde_json::to_string(&wire)
}

/// 从钥匙串 JSON 字符串解码 `OAuthToken`。
pub fn decode_oauth_token(raw: &str) -> Result<OAuthToken, serde_json::Error> {
    let wire = serde_json::from_str::<OAuthTokenWire>(raw)?;

    Ok(OAuthToken {
        access_token: wire.access_token,
        refresh_token: wire.refresh_token,
        expires_at_epoch_secs: wire.expires_at,
    })
}

/// 单次续期槽：用单调递增代际识别凭据替换，并通过 `watch` 向并发等待方广播结果。
#[derive(Clone)]
struct RenewalSlot {
    /// 本次续期的代际编号。
    generation: u64,

    /// 接收续期最终结果或替代凭据的通道。
    rx: watch::Receiver<Option<Result<Option<String>, HostingError>>>,

    /// 当前仍在等待该续期结果的活跃调用方数量。
    active_waiters: Arc<AtomicUsize>,

    /// 仅当全部等待方均取消或退出时才触发的续期取消令牌。
    renewal_cancel: CancelToken,
}

/// `HostingAccountsEngine` 受短临界区锁保护的内存状态。
struct AccountsState {
    /// 按添加先后排列的已登录账号列表。
    items: Vec<HostingAccount>,

    /// 本次会话中被 Git 拒绝过令牌的账号 ID（大写规范形式）。
    git_rejected_accounts: HashSet<String>,

    /// 进行中的账号续期槽，键为大写规范账号 ID。
    renewals: HashMap<String, RenewalSlot>,

    /// 各账号最近一次凭据变更或删除对应的单调代次，用于隔离读取与登记之间的竞态。
    credential_versions: HashMap<String, u64>,

    /// 续期槽与凭据变更共用的单调自增代次计数器。
    next_generation: u64,
}

impl AccountsState {
    /// 分配下一个单调递增的代次编号。
    fn allocate_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        generation
    }

    /// 返回指定规范账号键当前的凭据代次；尚未发生变更时为 `0`。
    fn credential_version(&self, key: &str) -> u64 {
        self.credential_versions.get(key).copied().unwrap_or(0)
    }

    /// 推进指定规范账号键的凭据代次，使此前读取旧凭据的请求失去登记与写回资格。
    fn bump_credential_version(&mut self, key: &str) {
        let next = self.allocate_generation();
        self.credential_versions.insert(key.to_owned(), next);
    }

    /// 判断指定账号是否仍存在于当前账号列表中（忽略 UUID 大小写）。
    fn has_account(&self, account_id: &str) -> bool {
        self.items
            .iter()
            .any(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
    }

    /// 用持久化中的最新账号列表同步内存镜像，并为已删除或身份变更的账号推进凭据代次、清理失效续期槽与拒绝集合。
    fn sync_items(&mut self, next: Vec<HostingAccount>) -> bool {
        if self.items == next {
            return false;
        }

        let previous_by_id: HashMap<String, HostingAccount> = self
            .items
            .iter()
            .map(|item| (item.id.to_ascii_uppercase(), item.clone()))
            .collect();

        self.items = next;

        let active_by_id: HashMap<String, HostingAccount> = self
            .items
            .iter()
            .map(|item| (item.id.to_ascii_uppercase(), item.clone()))
            .collect();

        // 对被删除或认证方式、实例发生变化的账号推进代次并废弃旧续期槽。
        for (id, prev) in &previous_by_id {
            let invalidated = match active_by_id.get(id) {
                None => true,
                Some(curr) => {
                    curr.authentication != prev.authentication
                        || curr.instance != prev.instance
                        || curr.username != prev.username
                }
            };

            if invalidated {
                self.bump_credential_version(id);
                self.renewals.remove(id);
            }
        }

        self.git_rejected_accounts
            .retain(|id| active_by_id.contains_key(id));
        self.renewals.retain(|id, _| active_by_id.contains_key(id));
        true
    }
}

/// 跨窗口共享的托管账号引擎：管理账号持久化、钥匙串令牌读写与同账号并发串行续期。
pub struct HostingAccountsEngine {
    /// 持久化端口。
    persistence: Arc<dyn PersistencePort>,

    /// 安全凭据存储端口。
    secrets: Arc<dyn SecretStorePort>,

    /// 共用托管 HTTP 运行时。
    runtime: Arc<HostingRuntime>,

    /// OAuth 令牌续期器。
    renewer: Arc<dyn OAuthRenewer>,

    /// 可注入时钟函数。
    clock: ClockFn,

    /// 可选引擎事件总线。
    event_bus: Option<Arc<EngineEventBus>>,

    /// 账号持久化变更后通知关联凭据引擎的回调槽位。
    on_changed: Mutex<Option<AccountsChangedCallback>>,

    /// 串行化钥匙串写入、删除与迟到续期写回核对，避免跨异步边界的写入竞态。
    credential_write_lock: Mutex<()>,

    /// 受互斥锁保护的账号列表与续期槽表。
    state: Arc<Mutex<AccountsState>>,
}

impl HostingAccountsEngine {
    /// 账号列表在持久化端口中的键名。
    pub const KEY: &'static str = "hostingAccounts";

    /// 托管账号凭据在安全存储中的服务名前缀。
    pub const KEYCHAIN_PREFIX: &'static str = "com.rakuyo.spooky.hosting.";

    /// 使用默认时钟与默认 OAuth 续期器构造托管账号引擎。
    pub fn new(
        persistence: Arc<dyn PersistencePort>,
        secrets: Arc<dyn SecretStorePort>,
        runtime: Arc<HostingRuntime>,
        github_client_id: Option<String>,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let renewer = Arc::new(DefaultOAuthRenewer::new(
            Arc::clone(&runtime),
            github_client_id,
        ));

        Self::with_dependencies(
            persistence,
            secrets,
            runtime,
            renewer,
            default_clock(),
            event_bus,
        )
    }

    /// 使用自定义 `OAuthRenewer` 与时钟函数构造托管账号引擎。
    pub fn with_dependencies(
        persistence: Arc<dyn PersistencePort>,
        secrets: Arc<dyn SecretStorePort>,
        runtime: Arc<HostingRuntime>,
        renewer: Arc<dyn OAuthRenewer>,
        clock: ClockFn,
        event_bus: Option<Arc<EngineEventBus>>,
    ) -> Self {
        let loaded = Self::decode_from(persistence.as_ref());

        Self {
            persistence,
            secrets,
            runtime,
            renewer,
            clock,
            event_bus,
            on_changed: Mutex::new(None),
            credential_write_lock: Mutex::new(()),
            state: Arc::new(Mutex::new(AccountsState {
                items: loaded,
                git_rejected_accounts: HashSet::new(),
                renewals: HashMap::new(),
                credential_versions: HashMap::new(),
                next_generation: 1,
            })),
        }
    }

    /// 注册账号变更回调（供 `CoreEngine` 联动 `AccountGitCredentialsEngine::reload`）。
    pub(crate) fn set_on_changed(&self, callback: AccountsChangedCallback) {
        *self
            .on_changed
            .lock()
            .expect("accounts on_changed lock poisoned") = Some(callback);
    }

    /// 返回共用的托管 HTTP 运行时引用。
    pub fn runtime(&self) -> &Arc<HostingRuntime> {
        &self.runtime
    }

    /// 返回当前全部已登录账号列表拷贝。
    pub fn items(&self) -> Vec<HostingAccount> {
        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .items
            .clone()
    }

    /// 按标识查找账号（不区分 UUID 大小写）。
    pub fn account(&self, account_id: &str) -> Option<HostingAccount> {
        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .items
            .iter()
            .find(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
            .cloned()
    }

    /// 返回属于指定托管实例的全部账号。
    pub fn accounts_on(&self, instance: &HostingInstance) -> Vec<HostingAccount> {
        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .items
            .iter()
            .filter(|item| &item.instance == instance)
            .cloned()
            .collect()
    }

    /// 返回当前被 Git 拒绝过令牌的账号 ID 集合。
    pub fn git_rejected_accounts(&self) -> HashSet<String> {
        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .git_rejected_accounts
            .clone()
    }

    /// 判断指定账号在本会话中是否曾被 Git 拒绝令牌。
    pub fn is_git_token_rejected(&self, account_id: &str) -> bool {
        let key = account_id.to_ascii_uppercase();

        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .git_rejected_accounts
            .contains(&key)
    }

    /// 保存校验过的令牌原文：先写 `SecretStorePort`，失败直接返回错误且账号列表与续期表保持不变。
    pub fn save_token(
        &self,
        user: &HostingUser,
        instance: &HostingInstance,
        authentication: HostingAuthentication,
        token: &str,
    ) -> Result<HostingAccount, SecretStoreError> {
        let account = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let existing_id = {
                let guard = self.state.lock().expect("hosting accounts lock poisoned");

                guard
                    .items
                    .iter()
                    .find(|item| &item.instance == instance && item.username == user.username)
                    .map(|item| item.id.clone())
            };

            let account = HostingAccount {
                id: existing_id.unwrap_or_else(generate_uuid_v4_upper),
                instance: instance.clone(),
                username: user.username.clone(),
                name: user.name.clone(),
                authentication,
                needs_reauthentication: false,
            };

            // 必须先成功写入安全凭据存储，写入失败时不得改动账号列表或正在进行的续期状态。
            self.secrets
                .set_password(token, &account.keychain_service(), &account.id)?;

            let key = account.id.to_ascii_uppercase();
            let mut superseded_secret: Option<(String, String)> = None;

            {
                let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

                self.persistence.update_data(Self::KEY, &mut |current| {
                    let mut latest = Self::decode_slice(current);

                    if let Some(existing) = latest.iter_mut().find(|item| {
                        uuid_eq_ignore_ascii_case(&item.id, &account.id)
                            || (item.instance == account.instance
                                && item.username == account.username)
                    }) {
                        if !uuid_eq_ignore_ascii_case(&existing.id, &account.id) {
                            superseded_secret =
                                Some((existing.keychain_service(), existing.id.clone()));
                        }

                        *existing = account.clone();
                    } else {
                        latest.push(account.clone());
                    }

                    guard.sync_items(latest.clone());

                    // 新凭据已生效，推进代次并废弃旧凭据发起的在途续期。
                    guard.bump_credential_version(&key);
                    guard.renewals.remove(&key);
                    guard.git_rejected_accounts.remove(&key);

                    serde_json::to_vec(&latest).ok()
                });
            }

            if let Some((old_service, old_id)) = superseded_secret {
                self.secrets.remove_password(&old_service, &old_id);
            }

            account
        };

        self.notify_changed();
        Ok(account)
    }

    /// 保存 OAuth 令牌结构：编码为 Swift 兼容 `OAuthToken` JSON 后存入安全凭据存储。
    pub fn save_oauth_token(
        &self,
        user: &HostingUser,
        instance: &HostingInstance,
        authentication: HostingAuthentication,
        token: &OAuthToken,
    ) -> Result<HostingAccount, SecretStoreError> {
        let encoded = encode_oauth_token(token).map_err(|_| SecretStoreError::UnsupportedItem)?;
        self.save_token(user, instance, authentication, &encoded)
    }

    /// 移除指定账号、删除其安全凭据，并废弃该账号正在进行的续期任务。
    pub fn remove(&self, account_id: &str) {
        let changed = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
            let mut removed_account: Option<HostingAccount> = None;
            let mut synced_changes = false;

            self.persistence.update_data(Self::KEY, &mut |current| {
                let mut latest = Self::decode_slice(current);

                if let Some(pos) = latest
                    .iter()
                    .position(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                {
                    let account = latest.remove(pos);
                    let key = account.id.to_ascii_uppercase();
                    removed_account = Some(account);

                    guard.sync_items(latest.clone());

                    // 推进代次并废弃在途续期，确保删除前读取旧凭据的请求无法再登记或写回。
                    guard.bump_credential_version(&key);
                    guard.renewals.remove(&key);
                    guard.git_rejected_accounts.remove(&key);
                    synced_changes = true;
                    serde_json::to_vec(&latest).ok()
                } else {
                    synced_changes = guard.sync_items(latest);
                    None
                }
            });

            if let Some(account) = removed_account {
                self.secrets
                    .remove_password(&account.keychain_service(), &account.id);
            }

            synced_changes
        };

        if changed {
            self.notify_changed();
        }
    }

    /// 标记指定账号需要重新认证并持久化；已标记或账号不存在时不做改动。
    pub fn mark_needs_reauthentication(&self, account_id: &str) {
        let changed = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
            let mut updated = false;

            self.persistence.update_data(Self::KEY, &mut |current| {
                let mut latest = Self::decode_slice(current);

                if let Some(account) = latest
                    .iter_mut()
                    .find(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                    && !account.needs_reauthentication
                {
                    account.needs_reauthentication = true;
                    guard.sync_items(latest.clone());
                    updated = true;
                    serde_json::to_vec(&latest).ok()
                } else {
                    if guard.sync_items(latest) {
                        updated = true;
                    }

                    None
                }
            });

            updated
        };

        if changed {
            self.notify_changed();
        }
    }

    /// 记录指定账号的令牌在 Git 凭据请求中被拒绝。
    pub fn mark_git_token_rejected(&self, account_id: &str) {
        let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

        if guard
            .items
            .iter()
            .any(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
        {
            guard
                .git_rejected_accounts
                .insert(account_id.to_ascii_uppercase());
        }
    }

    /// 从持久化端口重新加载账号列表；内容发生变化时广播变更事件并刷新作用域。
    pub fn reload(&self) -> Vec<HostingAccount> {
        let next = Self::decode_from(self.persistence.as_ref());

        let (changed, snapshot) = {
            let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
            let changed = guard.sync_items(next);
            (changed, guard.items.clone())
        };

        if changed {
            self.notify_changed();
        }

        snapshot
    }

    /// 异步读取账号当前可用访问令牌；即将过期且含刷新令牌时同账号串行续期并轮换写回。
    pub fn token_for_account(
        self: &Arc<Self>,
        account_id: &str,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, HostingError>> + Send>> {
        let engine = Arc::clone(self);
        let account_id = account_id.to_owned();

        Box::pin(async move {
            let key = account_id.to_ascii_uppercase();

            loop {
                if cancel.is_cancelled() {
                    return Err(HostingError::Cancelled);
                }

                enum TokenLookup {
                    Join(RenewalSlot),
                    Account {
                        account: HostingAccount,
                        observed_version: u64,
                    },
                    Missing,
                }

                // 在单次临界区内同步检查在途续期槽、读取账号快照并捕获当前凭据代次。
                let lookup = {
                    let guard = engine.state.lock().expect("hosting accounts lock poisoned");

                    if let Some(slot) = guard.renewals.get(&key) {
                        slot.active_waiters.fetch_add(1, Ordering::AcqRel);
                        TokenLookup::Join(slot.clone())
                    } else if let Some(account) = guard
                        .items
                        .iter()
                        .find(|item| uuid_eq_ignore_ascii_case(&item.id, &account_id))
                        .cloned()
                    {
                        TokenLookup::Account {
                            account,
                            observed_version: guard.credential_version(&key),
                        }
                    } else {
                        TokenLookup::Missing
                    }
                };

                let (account, observed_version) = match lookup {
                    TokenLookup::Join(slot) => {
                        return await_renewal_slot(&engine.state, key, slot, cancel).await;
                    }

                    TokenLookup::Missing => return Ok(None),

                    TokenLookup::Account {
                        account,
                        observed_version,
                    } => (account, observed_version),
                };

                let Some(stored) = engine
                    .secrets
                    .password(&account.keychain_service(), &account.id)
                else {
                    // 读取钥匙串期间若账号凭据被重新写入，重试一次以读取新凭据。
                    let should_retry = {
                        let guard = engine.state.lock().expect("hosting accounts lock poisoned");

                        guard.has_account(&account_id)
                            && guard.credential_version(&key) != observed_version
                    };

                    if should_retry {
                        continue;
                    }

                    return Ok(None);
                };

                // 若读取钥匙串期间账号已被移除或凭据被替换，丢弃旧快照并按最新状态处理。
                enum PostReadStatus {
                    Valid,
                    Removed,
                    Retry,
                }

                let post_read = {
                    let guard = engine.state.lock().expect("hosting accounts lock poisoned");

                    if !guard.has_account(&account_id) {
                        PostReadStatus::Removed
                    } else if guard.credential_version(&key) != observed_version {
                        PostReadStatus::Retry
                    } else {
                        PostReadStatus::Valid
                    }
                };

                match post_read {
                    PostReadStatus::Valid => {}
                    PostReadStatus::Removed => return Ok(None),
                    PostReadStatus::Retry => continue,
                }

                let token = match account.authentication {
                    HostingAuthentication::PersonalAccessToken => return Ok(Some(stored)),

                    HostingAuthentication::OAuth => match decode_oauth_token(&stored) {
                        Ok(parsed) => parsed,

                        // GitHub OAuth 兼容旧版直接保存在钥匙串中的纯文本令牌。
                        Err(_) => return Ok(Some(stored)),
                    },

                    HostingAuthentication::Password => match decode_oauth_token(&stored) {
                        Ok(parsed) => parsed,

                        // GitLab 密码登录令牌无法解码 JSON 时视为损坏，返回 None。
                        Err(_) => return Ok(None),
                    },
                };

                let now = (engine.clock)();

                if !token.needs_refresh_at(now) {
                    return Ok(Some(token.access_token));
                }

                let Some(refresh_token) = token.refresh_token.clone() else {
                    return Ok(Some(token.access_token));
                };

                enum SlotAcquisition {
                    Removed,
                    Retry,
                    Join(RenewalSlot),
                    Leader {
                        slot: RenewalSlot,
                        tx: watch::Sender<Option<Result<Option<String>, HostingError>>>,
                    },
                }

                let acquisition = {
                    let mut guard = engine.state.lock().expect("hosting accounts lock poisoned");

                    // 登记前复核账号存在性与凭据代次，阻断删除或重认证前的旧读取进入续期。
                    if !guard.has_account(&account_id) {
                        SlotAcquisition::Removed
                    } else if guard.credential_version(&key) != observed_version {
                        SlotAcquisition::Retry
                    } else if let Some(slot) = guard.renewals.get(&key) {
                        // 二次检查避免读取凭据期间已有并发调用方抢先登记了续期槽。
                        slot.active_waiters.fetch_add(1, Ordering::AcqRel);
                        SlotAcquisition::Join(slot.clone())
                    } else {
                        let generation = guard.allocate_generation();
                        let (tx, rx) = watch::channel(None);
                        let slot = RenewalSlot {
                            generation,
                            rx,
                            active_waiters: Arc::new(AtomicUsize::new(1)),
                            renewal_cancel: CancelToken::new(),
                        };

                        guard.renewals.insert(key.clone(), slot.clone());
                        SlotAcquisition::Leader { slot, tx }
                    }
                };

                let slot = match acquisition {
                    SlotAcquisition::Removed => return Ok(None),

                    SlotAcquisition::Retry => continue,

                    SlotAcquisition::Join(slot) => slot,

                    SlotAcquisition::Leader { slot, tx } => {
                        let engine_for_task = Arc::clone(&engine);
                        let account_for_task = account.clone();
                        let key_for_task = key.clone();
                        let generation = slot.generation;
                        let renewal_cancel = slot.renewal_cancel.clone();

                        runtime::spawn(async move {
                            let outcome = engine_for_task
                                .run_renewal(
                                    account_for_task,
                                    key_for_task,
                                    refresh_token,
                                    generation,
                                    observed_version,
                                    renewal_cancel,
                                )
                                .await;

                            let _ = tx.send(Some(outcome));
                        });

                        slot
                    }
                };

                return await_renewal_slot(&engine.state, key, slot, cancel).await;
            }
        })
    }

    /// 为指定账号创建 `HostingClient`；账号不存在或钥匙串中缺少令牌时返回 `None`。
    pub fn client_for_account(self: &Arc<Self>, account_id: &str) -> Option<HostingClient> {
        let account = self.account(account_id)?;
        let stored = self
            .secrets
            .password(&account.keychain_service(), &account.id)?;

        match account.authentication {
            HostingAuthentication::PersonalAccessToken => Some(HostingClient::with_static_token(
                account.instance,
                stored,
                Arc::clone(&self.runtime),
            )),

            HostingAuthentication::OAuth | HostingAuthentication::Password => {
                let provider = Arc::new(AccountTokenProvider {
                    engine: Arc::clone(self),
                    account_id: account.id,
                });

                Some(HostingClient::new(
                    account.instance,
                    account.authentication,
                    Arc::clone(&self.runtime),
                    provider,
                ))
            }
        }
    }

    /// 执行单次续期并在返回后严格核对代际、账号存在性与凭据代次，确保迟到旧请求不会污染新凭据。
    async fn run_renewal(
        self: Arc<Self>,
        account: HostingAccount,
        key: String,
        refresh_token: String,
        generation: u64,
        expected_credential_version: u64,
        cancel: CancelToken,
    ) -> Result<Option<String>, HostingError> {
        let renew_result = self
            .renewer
            .renew(account.instance.clone(), refresh_token, cancel)
            .await;

        enum WritebackDisposition {
            StaleKeepCurrent,
            StaleRemoved,
            Applied(Result<Option<String>, HostingError>, bool),
        }

        let disposition = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
            let is_current_generation = guard
                .renewals
                .get(&key)
                .is_some_and(|slot| slot.generation == generation);
            let account_exists = guard.has_account(&account.id);
            let version_matches = guard.credential_version(&key) == expected_credential_version;

            if !is_current_generation || !account_exists || !version_matches {
                if is_current_generation {
                    guard.renewals.remove(&key);
                }

                if account_exists {
                    WritebackDisposition::StaleKeepCurrent
                } else {
                    WritebackDisposition::StaleRemoved
                }
            } else {
                guard.renewals.remove(&key);

                match renew_result {
                    Ok(new_token) => match encode_oauth_token(&new_token) {
                        Ok(encoded) => {
                            if let Err(err) = self.secrets.set_password(
                                &encoded,
                                &account.keychain_service(),
                                &account.id,
                            ) {
                                WritebackDisposition::Applied(
                                    Err(HostingError::Incompatible(err.to_string())),
                                    false,
                                )
                            } else {
                                // 新凭据已落盘钥匙串，推进代次使续期前读取旧令牌的迟到请求重读新凭据而非重复续期。
                                guard.bump_credential_version(&key);
                                WritebackDisposition::Applied(
                                    Ok(Some(new_token.access_token)),
                                    false,
                                )
                            }
                        }

                        Err(err) => WritebackDisposition::Applied(
                            Err(HostingError::Incompatible(err.to_string())),
                            false,
                        ),
                    },

                    Err(HostingError::Unauthorized(message)) => {
                        let mut marked = false;

                        self.persistence.update_data(Self::KEY, &mut |current| {
                            let mut latest = Self::decode_slice(current);

                            if let Some(target) = latest
                                .iter_mut()
                                .find(|item| uuid_eq_ignore_ascii_case(&item.id, &account.id))
                                && !target.needs_reauthentication
                            {
                                target.needs_reauthentication = true;
                                guard.sync_items(latest.clone());
                                marked = true;
                                serde_json::to_vec(&latest).ok()
                            } else {
                                if guard.sync_items(latest) {
                                    marked = true;
                                }

                                None
                            }
                        });

                        WritebackDisposition::Applied(
                            Err(HostingError::Unauthorized(message)),
                            marked,
                        )
                    }

                    // 网络不可达或服务端临时异常等错误原样上抛，不标记需要重新认证。
                    Err(err) => WritebackDisposition::Applied(Err(err), false),
                }
            }
        };

        match disposition {
            WritebackDisposition::StaleRemoved => Ok(None),

            WritebackDisposition::StaleKeepCurrent => {
                self.token_for_account(&account.id, CancelToken::new())
                    .await
            }

            WritebackDisposition::Applied(result, marked_reauth) => {
                if marked_reauth {
                    self.notify_changed();
                }

                result
            }
        }
    }

    /// 触发事件总线与关联凭据作用域刷新。
    fn notify_changed(&self) {
        if let Some(callback) = self
            .on_changed
            .lock()
            .expect("accounts on_changed lock poisoned")
            .clone()
        {
            callback();
        }

        if let Some(bus) = &self.event_bus {
            bus.emit(CoreEngineEvent::HostingAccountsChanged);
        }
    }

    /// 从持久化端口解码账号数组。
    fn decode_from(persistence: &dyn PersistencePort) -> Vec<HostingAccount> {
        Self::decode_slice(persistence.data(Self::KEY).as_deref())
    }

    /// 从原始 JSON 字节切片解码账号数组。
    fn decode_slice(bytes: Option<&[u8]>) -> Vec<HostingAccount> {
        bytes
            .and_then(|raw| serde_json::from_slice::<Vec<HostingAccount>>(raw).ok())
            .unwrap_or_default()
    }
}

/// 账号引擎向 `HostingClient` 暴露动态令牌的内部桥接适配器。
struct AccountTokenProvider {
    /// 托管账号引擎引用。
    engine: Arc<HostingAccountsEngine>,

    /// 目标账号标识。
    account_id: String,
}

impl TokenProvider for AccountTokenProvider {
    fn token(
        &self,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, HostingError>> + Send + '_>> {
        let engine = Arc::clone(&self.engine);
        let account_id = self.account_id.clone();

        Box::pin(async move {
            match engine.token_for_account(&account_id, cancel).await? {
                Some(access_token) => Ok(access_token),
                None => Err(HostingError::Unauthorized(String::new())),
            }
        })
    }
}

/// 保护续期等待方计数的 RAII 守卫：当最后一个等待方提前取消或被 drop 时同步清理槽位与取消底层请求。
struct WaiterGuard {
    /// 所属状态表。
    state: Arc<Mutex<AccountsState>>,

    /// 账号键。
    key: String,

    /// 关联续期槽。
    slot: RenewalSlot,

    /// 正常拿到结果后置为 `false`，不再视作取消。
    armed: bool,
}

impl WaiterGuard {
    /// 在正常收到续期通道结果后解除取消动作。
    fn disarm(&mut self) {
        if self.armed {
            self.slot.active_waiters.fetch_sub(1, Ordering::AcqRel);
            self.armed = false;
        }
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        let previous = self.slot.active_waiters.fetch_sub(1, Ordering::AcqRel);

        if previous == 1 {
            {
                let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

                if guard
                    .renewals
                    .get(&self.key)
                    .is_some_and(|existing| existing.generation == self.slot.generation)
                {
                    guard.renewals.remove(&self.key);
                }
            }

            self.slot.renewal_cancel.cancel();
        }
    }
}

/// 等待共享续期槽完成，并支持单调用方经 `CancelToken` 提前取消。
async fn await_renewal_slot(
    state: &Arc<Mutex<AccountsState>>,
    key: String,
    slot: RenewalSlot,
    cancel: CancelToken,
) -> Result<Option<String>, HostingError> {
    let mut rx = slot.rx.clone();
    let mut waiter_guard = WaiterGuard {
        state: Arc::clone(state),
        key,
        slot,
        armed: true,
    };

    tokio::select! {
        biased;

        () = cancel.cancelled() => Err(HostingError::Cancelled),

        wait_result = rx.wait_for(Option::is_some) => {
            waiter_guard.disarm();

            match wait_result {
                Ok(guard) => guard
                    .as_ref()
                    .cloned()
                    .unwrap_or(Err(HostingError::Cancelled)),

                Err(_) => Err(HostingError::Cancelled),
            }
        }
    }
}

/// 保存托管账号时的校验或持久化错误。
#[derive(Debug, Clone, PartialEq)]
pub enum HostingAccountSaveError {
    /// 托管 API 或认证协议错误（如用户名不一致 `DifferentUser` 或取消）。
    Hosting(HostingError),

    /// 同一托管实例上已存在同名账号。
    ExistingAccount,

    /// 写入安全凭据存储失败。
    SecretStore(SecretStoreError),
}

impl fmt::Display for HostingAccountSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hosting(err) => err.fmt(formatter),
            Self::ExistingAccount => {
                formatter.write_str("an account with this username already exists on this instance")
            }
            Self::SecretStore(err) => err.fmt(formatter),
        }
    }
}

impl std::error::Error for HostingAccountSaveError {}

impl From<HostingError> for HostingAccountSaveError {
    fn from(error: HostingError) -> Self {
        Self::Hosting(error)
    }
}

impl From<SecretStoreError> for HostingAccountSaveError {
    fn from(error: SecretStoreError) -> Self {
        Self::SecretStore(error)
    }
}

/// 无 UI 托管账号认证与校验核心编排服务：对应 Swift `HostingAccountEngine`。
pub struct HostingAccountAuthService {
    /// 底层托管账号存储引擎。
    accounts: Arc<HostingAccountsEngine>,
}

impl HostingAccountAuthService {
    /// 使用指定账号存储引擎创建认证编排服务。
    pub fn new(accounts: Arc<HostingAccountsEngine>) -> Self {
        Self { accounts }
    }

    /// 返回关联的账号引擎引用。
    pub fn accounts(&self) -> &Arc<HostingAccountsEngine> {
        &self.accounts
    }

    /// 判断同一实例下是否已存在同名账号；处于重新认证模式时不判重。
    pub fn is_existing(
        username: &str,
        instance: &HostingInstance,
        reauthenticating_id: Option<&str>,
        accounts: &[HostingAccount],
    ) -> bool {
        if reauthenticating_id.is_some() {
            return false;
        }

        accounts
            .iter()
            .any(|account| &account.instance == instance && account.username == username)
    }

    /// 核对接口读回的用户是否允许保存：重认证必须匹配原用户名，新增账号同实例不得重名。
    pub fn require_savable(
        user: &HostingUser,
        instance: &HostingInstance,
        reauthenticating: Option<&HostingAccount>,
        accounts: &[HostingAccount],
    ) -> Result<(), HostingAccountSaveError> {
        if let Some(target) = reauthenticating
            && target.username != user.username
        {
            return Err(HostingAccountSaveError::Hosting(
                HostingError::DifferentUser(user.username.clone()),
            ));
        }

        if Self::is_existing(
            &user.username,
            instance,
            reauthenticating.map(|item| item.id.as_str()),
            accounts,
        ) {
            return Err(HostingAccountSaveError::ExistingAccount);
        }

        Ok(())
    }

    /// 校验个人访问令牌对应的用户并通过校验后保存；令牌绝不写入日志或错误。
    pub async fn verify_and_save_pat(
        &self,
        token: &str,
        instance: HostingInstance,
        reauthenticating_id: Option<&str>,
        cancel: CancelToken,
    ) -> Result<HostingAccount, HostingAccountSaveError> {
        if cancel.is_cancelled() {
            return Err(HostingAccountSaveError::Hosting(HostingError::Cancelled));
        }

        let reauthenticating = reauthenticating_id.and_then(|id| self.accounts.account(id));
        let client = HostingClient::with_static_token(
            instance.clone(),
            token.to_owned(),
            Arc::clone(self.accounts.runtime()),
        );

        let user = client.current_user(cancel.clone()).await?;

        if cancel.is_cancelled() {
            return Err(HostingAccountSaveError::Hosting(HostingError::Cancelled));
        }

        let current_items = self.accounts.items();
        Self::require_savable(&user, &instance, reauthenticating.as_ref(), &current_items)?;

        let saved = self.accounts.save_token(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            token,
        )?;

        Ok(saved)
    }

    /// 使用私有部署 GitLab 用户名与密码换取 OAuth 令牌，校验用户后保存；密码绝不落盘或入日志。
    pub async fn sign_in_and_save_gitlab(
        &self,
        username: &str,
        password: &str,
        instance: HostingInstance,
        reauthenticating_id: Option<&str>,
        cancel: CancelToken,
    ) -> Result<HostingAccount, HostingAccountSaveError> {
        if cancel.is_cancelled() {
            return Err(HostingAccountSaveError::Hosting(HostingError::Cancelled));
        }

        let reauthenticating = reauthenticating_id.and_then(|id| self.accounts.account(id));
        let runtime = Arc::clone(self.accounts.runtime());

        let token = GitLabPasswordGrant::new(instance.clone(), Arc::clone(runtime.transport()))
            .token(username, password, cancel.clone())
            .await?;

        let client = HostingClient::new(
            instance.clone(),
            HostingAuthentication::Password,
            runtime,
            Arc::new(StaticTokenProvider::new(token.access_token.clone())),
        );
        let user = client.current_user(cancel.clone()).await?;

        if cancel.is_cancelled() {
            return Err(HostingAccountSaveError::Hosting(HostingError::Cancelled));
        }

        let current_items = self.accounts.items();
        Self::require_savable(&user, &instance, reauthenticating.as_ref(), &current_items)?;

        let saved = self.accounts.save_oauth_token(
            &user,
            &instance,
            HostingAuthentication::Password,
            &token,
        )?;

        Ok(saved)
    }

    /// 启动 GitHub Device Flow 申请一次性设备验证码。
    pub async fn start_github_device_flow(
        &self,
        client_id: &str,
        cancel: CancelToken,
    ) -> Result<DeviceAuthorization, HostingError> {
        let transport = Arc::clone(self.accounts.runtime().transport());
        GitHubDeviceFlow::new(client_id.to_owned(), transport)
            .start(cancel)
            .await
    }

    /// 轮询完成 GitHub Device Flow 授权、校验用户并保存包含刷新令牌的 OAuth 令牌。
    pub async fn complete_github_device_flow(
        &self,
        client_id: &str,
        authorization: &DeviceAuthorization,
        reauthenticating_id: Option<&str>,
        sleeper: Option<Arc<dyn DeviceFlowSleeper>>,
        cancel: CancelToken,
    ) -> Result<HostingAccount, HostingAccountSaveError> {
        if cancel.is_cancelled() {
            return Err(HostingAccountSaveError::Hosting(HostingError::Cancelled));
        }

        let reauthenticating = reauthenticating_id.and_then(|id| self.accounts.account(id));
        let runtime = Arc::clone(self.accounts.runtime());
        let resolved_sleeper = sleeper.unwrap_or_else(|| Arc::new(TokioDeviceFlowSleeper));

        let flow = GitHubDeviceFlow::with_sleeper(
            client_id.to_owned(),
            Arc::clone(runtime.transport()),
            resolved_sleeper,
        );
        let token = flow.token(authorization, cancel.clone()).await?;

        let instance = HostingInstance::github();
        let client = HostingClient::new(
            instance.clone(),
            HostingAuthentication::OAuth,
            runtime,
            Arc::new(StaticTokenProvider::new(token.access_token.clone())),
        );
        let user = client.current_user(cancel.clone()).await?;

        if cancel.is_cancelled() {
            return Err(HostingAccountSaveError::Hosting(HostingError::Cancelled));
        }

        let current_items = self.accounts.items();
        Self::require_savable(&user, &instance, reauthenticating.as_ref(), &current_items)?;

        let saved = self.accounts.save_oauth_token(
            &user,
            &instance,
            HostingAuthentication::OAuth,
            &token,
        )?;

        Ok(saved)
    }
}

/// 获取默认系统 Unix 秒时间戳。
fn default_clock() -> ClockFn {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0)
    })
}
