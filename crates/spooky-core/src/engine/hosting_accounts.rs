//! 托管账号存储、OAuth 令牌串行续期、迟到写回隔离、URL 匹配与认证编排引擎。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::watch;
use url::Url;

use crate::foundation::{DiagnosticEntry, DiagnosticField, DiagnosticLevel, emit_diagnostic};
use crate::hosting::{
    DeviceAuthorization, DeviceFlowSleeper, GitHubDeviceFlow, GitLabPasswordGrant,
    HostingAuthentication, HostingClient, HostingError, HostingInstance, HostingRuntime,
    HostingService, HostingUser, OAuthToken, StaticTokenProvider, TokenProvider,
    TokioDeviceFlowSleeper, percent_decode_utf8,
};
use crate::runtime::{self, CancelToken};

use super::file_persistence::StorageBucket;
use super::ports::{
    CoreEngineEvent, DataLoadState, DataMutationDecision, DataPairMutationDecision,
    DataUpdateStatus, DecodedLoad, EngineEventBus, PersistencePort, RawDataEntry, SecretStoreError,
    SecretStorePort, SettlementObserver,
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

    /// 跨实例凭据轮换单调修订号；旧版 JSON 缺省解码为 `0`。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub credential_revision: u64,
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
            credential_revision: 0,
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

/// 判定持久化凭据修订号是否为初始默认值 `0`，未发生轮换时省略该 JSON 字段以保持旧版字节兼容。
fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// 托管账号磁盘持久化线格式：与 `HostingAccount` 序列化字段完全一致，额外携带跨实例 `credentialRevision`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedHostingAccount {
    /// 账号稳定大写 UUID。
    id: String,

    /// 账号所属的托管实例。
    #[serde(
        serialize_with = "serialize_instance",
        deserialize_with = "deserialize_instance"
    )]
    instance: HostingInstance,

    /// 托管服务用户名。
    username: String,

    /// 用户显示名；未设置时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,

    /// 账号认证方式。
    #[serde(
        serialize_with = "serialize_authentication",
        deserialize_with = "deserialize_authentication"
    )]
    authentication: HostingAuthentication,

    /// 令牌已被拒绝、过期或撤销，需要重新认证。
    #[serde(default)]
    needs_reauthentication: bool,

    /// 跨实例凭据轮换单调修订号；旧版 JSON 缺省解码为 `0`。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    credential_revision: u64,
}

impl PersistedHostingAccount {
    /// 从公开账号模型与凭据修订号构造持久化记录。
    fn from_account(account: HostingAccount, credential_revision: u64) -> Self {
        Self {
            id: account.id,
            instance: account.instance,
            username: account.username,
            name: account.name,
            authentication: account.authentication,
            needs_reauthentication: account.needs_reauthentication,
            credential_revision,
        }
    }

    /// 转换为公开领域模型 `HostingAccount`。
    fn to_account(&self) -> HostingAccount {
        HostingAccount {
            id: self.id.clone(),
            instance: self.instance.clone(),
            username: self.username.clone(),
            name: self.name.clone(),
            authentication: self.authentication,
            needs_reauthentication: self.needs_reauthentication,
            credential_revision: self.credential_revision,
        }
    }
}

/// 元数据已从账号列表移除、但钥匙串旧令牌尚未清理成功的轻量墓碑记录（绝不保存任何凭据内容）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCredentialRemoval {
    /// 待清理钥匙串凭据的旧账号标识。
    pub id: String,

    /// 所属托管服务实例（供界面准确展示部分失败归属）。
    #[serde(
        serialize_with = "serialize_instance",
        deserialize_with = "deserialize_instance"
    )]
    pub instance: HostingInstance,

    /// 原账号用户名（供界面准确展示部分失败归属）。
    pub username: String,
}

impl PendingCredentialRemoval {
    /// 返回该待清理墓碑在安全凭据存储中对应的服务名。
    pub fn keychain_service(&self) -> String {
        format!(
            "{}{}",
            HostingAccountsEngine::KEYCHAIN_PREFIX,
            self.instance.web_url
        )
    }
}

/// 三态解码待清理钥匙串凭据墓碑列表：严格区分键缺失、合法记录与损坏格式。
fn decode_pending_removals(entry: RawDataEntry<'_>) -> DecodedLoad<Vec<PendingCredentialRemoval>> {
    match entry {
        RawDataEntry::Missing => DecodedLoad::Missing,

        RawDataEntry::Unusable => DecodedLoad::Corrupted,

        RawDataEntry::Bytes(bytes) => {
            match serde_json::from_slice::<Vec<PendingCredentialRemoval>>(bytes) {
                Ok(records) => DecodedLoad::Valid(records),
                Err(_) => DecodedLoad::Corrupted,
            }
        }
    }
}

/// 将待清理墓碑列表编码为可选 JSON 字节；列表为空时返回 `Ok(None)` 以便从分桶中清除该键。
fn encode_pending_removals_opt(
    pending: &[PendingCredentialRemoval],
) -> Result<Option<Vec<u8>>, serde_json::Error> {
    if pending.is_empty() {
        Ok(None)
    } else {
        serde_json::to_vec(pending).map(Some)
    }
}

/// 生成既不与活跃账号也不与待清理墓碑冲突的全新大写 UUID，彻底隔离新旧账号钥匙串条目。
fn generate_unique_account_id(
    records: &[PersistedHostingAccount],
    pending_removals: &[PendingCredentialRemoval],
) -> String {
    loop {
        let candidate = generate_uuid_v4_upper();
        let clashes_active = records
            .iter()
            .any(|item| uuid_eq_ignore_ascii_case(&item.id, &candidate));
        let clashes_pending = pending_removals
            .iter()
            .any(|item| uuid_eq_ignore_ascii_case(&item.id, &candidate));

        if !clashes_active && !clashes_pending {
            return candidate;
        }
    }
}

/// 三态解码持久化账号列表：严格区分键缺失、合法记录与损坏或未来不兼容格式。
fn decode_persisted_records(entry: RawDataEntry<'_>) -> DecodedLoad<Vec<PersistedHostingAccount>> {
    match entry {
        RawDataEntry::Missing => DecodedLoad::Missing,

        RawDataEntry::Unusable => DecodedLoad::Corrupted,

        RawDataEntry::Bytes(bytes) => {
            match serde_json::from_slice::<Vec<PersistedHostingAccount>>(bytes) {
                Ok(records) => DecodedLoad::Valid(records),
                Err(_) => DecodedLoad::Corrupted,
            }
        }
    }
}

/// 三态解码当前活跃托管账号的稳定 ID 列表，供同分桶关联写入与离线重放做零死锁校验。
pub(crate) fn decode_active_account_ids(entry: RawDataEntry<'_>) -> DecodedLoad<Vec<String>> {
    match decode_persisted_records(entry) {
        DecodedLoad::Missing => DecodedLoad::Missing,
        DecodedLoad::Corrupted => DecodedLoad::Corrupted,
        DecodedLoad::Valid(records) => {
            DecodedLoad::Valid(records.into_iter().map(|record| record.id).collect())
        }
    }
}

/// 校验 `hostingAccounts` 原始字节是否能解码为合法持久化账号列表。
pub(crate) fn is_valid_persisted_accounts_bytes(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Vec<PersistedHostingAccount>>(bytes).is_ok()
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

    /// 仅当旧续期是被新落盘的有效凭据替换（而非凭据回滚故障或全员取消）时置为 `true`，允许活跃等待方重读新凭据。
    superseded_by_fresh_credential: Arc<AtomicBool>,

    /// 仅当全部等待方均取消或退出、或槽位被替换 / 移除时才触发的续期取消令牌。
    renewal_cancel: CancelToken,
}

impl RenewalSlot {
    /// 以“已被新有效凭据替换”的语义取消旧续期槽，允许尚未取消的调用方平滑重读新凭据。
    fn cancel_as_superseded(&self) {
        self.superseded_by_fresh_credential
            .store(true, Ordering::Release);
        self.renewal_cancel.cancel();
    }
}

/// `AccountsState::sync_records` 同步磁盘记录后的变更摘要。
struct SyncRecordsOutcome {
    /// 可见账号列表或拒签状态是否发生变化。
    changed: bool,

    /// 需在释放状态锁后失效本地钥匙串缓存的 `(service, account)` 列表。
    stale_cache_keys: Vec<(String, String)>,

    /// 被移除或被替换凭据后须在释放状态锁后取消的在途续期槽列表。
    cancelled_slots: Vec<RenewalSlot>,
}

/// `HostingAccountsEngine` 受短临界区锁保护的内存状态。
struct AccountsState {
    /// 按添加先后排列的已登录账号列表。
    items: Vec<HostingAccount>,

    /// 元数据已移除但钥匙串旧令牌待重试清理的墓碑列表。
    pending_removals: Vec<PendingCredentialRemoval>,

    /// 各账号最近一次观察到的持久化凭据修订号，键为大写规范账号 ID。
    persisted_revisions: HashMap<String, u64>,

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

    /// 返回指定规范账号键最近同步到的持久化凭据修订号；未知账号默认为 `0`。
    fn persisted_revision(&self, key: &str) -> u64 {
        self.persisted_revisions.get(key).copied().unwrap_or(0)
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

    /// 同步待清理钥匙串凭据墓碑列表到内存，返回列表是否发生变化。
    fn sync_pending_removals(&mut self, next_pending: Vec<PendingCredentialRemoval>) -> bool {
        if self.pending_removals == next_pending {
            return false;
        }

        self.pending_removals = next_pending;
        true
    }

    /// 用持久化中的最新记录同步内存镜像与跨实例凭据修订号；
    /// 若账号元数据、存在性或 `credential_revision` 发生变化则推进本地代次、摘除失效续期槽与拒签标记，
    /// 返回变更标志、待失效缓存键列表与须在释放状态锁后取消的在途续期槽。
    fn sync_records(&mut self, records: Vec<PersistedHostingAccount>) -> SyncRecordsOutcome {
        let next_items: Vec<HostingAccount> = records
            .iter()
            .map(PersistedHostingAccount::to_account)
            .collect();
        let next_revisions: HashMap<String, u64> = records
            .iter()
            .map(|record| (record.id.to_ascii_uppercase(), record.credential_revision))
            .collect();

        let items_changed = self.items != next_items;
        let revisions_changed = self.persisted_revisions != next_revisions;

        if !items_changed && !revisions_changed {
            return SyncRecordsOutcome {
                changed: false,
                stale_cache_keys: Vec::new(),
                cancelled_slots: Vec::new(),
            };
        }

        let previous_by_id: HashMap<String, (HostingAccount, u64)> = self
            .items
            .iter()
            .map(|item| {
                let id = item.id.to_ascii_uppercase();
                let rev = self.persisted_revisions.get(&id).copied().unwrap_or(0);
                (id, (item.clone(), rev))
            })
            .collect();

        let active_by_id: HashMap<String, (HostingAccount, u64)> = records
            .iter()
            .map(|record| {
                (
                    record.id.to_ascii_uppercase(),
                    (record.to_account(), record.credential_revision),
                )
            })
            .collect();

        let mut stale_cache_keys = Vec::new();
        let mut cancelled_slots = Vec::new();
        let prev_rejected_len = self.git_rejected_accounts.len();

        // 对被删除、身份或认证方式变化以及跨实例修订号前进的账号推进代次、摘除旧续期槽并清理缓存与拒签标记。
        for (id, (prev, prev_rev)) in &previous_by_id {
            let (invalidated, reauthenticated) = match active_by_id.get(id) {
                None => (true, false),

                Some((curr, curr_rev)) => {
                    let changed = curr.authentication != prev.authentication
                        || curr.instance != prev.instance
                        || curr.username != prev.username
                        || curr_rev != prev_rev;
                    let cleared_reauth =
                        prev.needs_reauthentication && !curr.needs_reauthentication;

                    if changed && curr.instance != prev.instance {
                        stale_cache_keys.push((curr.keychain_service(), curr.id.clone()));
                    }

                    (changed, cleared_reauth)
                }
            };

            if invalidated {
                self.bump_credential_version(id);

                if let Some(slot) = self.renewals.remove(id) {
                    cancelled_slots.push(slot);
                }

                self.git_rejected_accounts.remove(id);
                stale_cache_keys.push((prev.keychain_service(), prev.id.clone()));
            } else if reauthenticated {
                self.git_rejected_accounts.remove(id);
            }
        }

        // 新增账号同样使可能存在的负缓存条目失效，确保立即穿透读取真实钥匙串。
        for (id, (curr, _)) in &active_by_id {
            if !previous_by_id.contains_key(id) {
                stale_cache_keys.push((curr.keychain_service(), curr.id.clone()));
            }
        }

        self.items = next_items;
        self.persisted_revisions = next_revisions;
        self.git_rejected_accounts
            .retain(|id| active_by_id.contains_key(id));

        let stale_renewal_ids: Vec<String> = self
            .renewals
            .keys()
            .filter(|id| !active_by_id.contains_key(*id))
            .cloned()
            .collect();

        for id in stale_renewal_ids {
            if let Some(slot) = self.renewals.remove(&id) {
                cancelled_slots.push(slot);
            }
        }

        let rejected_changed = self.git_rejected_accounts.len() != prev_rejected_len;

        SyncRecordsOutcome {
            changed: items_changed || rejected_changed,
            stale_cache_keys,
            cancelled_slots,
        }
    }
}

/// 托管账号引擎的结构化诊断类别名。
const HOSTING_ACCOUNTS_DIAGNOSTIC_CATEGORY: &str = "HostingAccountsEngine";

/// 托管账号持久化与凭据存储操作失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostingAccountStoreError {
    /// 读取或写入安全凭据存储失败。
    SecretStore(SecretStoreError),

    /// 元数据落盘失败后，回滚已写入的安全凭据本身也失败。
    SecretRollbackFailed(SecretStoreError),

    /// 账号元数据已从应用移除，但清理钥匙串旧令牌失败（已持久化待重试墓碑）。
    CredentialCleanupFailed(SecretStoreError),

    /// 目标账号已被并发删除或重新登录轮换凭据，基于过期确认快照的删除请求已被拒绝。
    Conflict,

    /// `hosting-accounts.json` 载荷损坏或分桶不可用，已保护原文件且未触碰钥匙串。
    CorruptedStorage,

    /// 目录锁或持久化文件写入失败（已写入的凭据已完成回滚）。
    StorageWriteFailed,
}

impl fmt::Display for HostingAccountStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecretStore(err) => err.fmt(formatter),

            Self::SecretRollbackFailed(err) => {
                write!(formatter, "failed to roll back credential: {err}")
            }

            Self::CredentialCleanupFailed(err) => {
                write!(
                    formatter,
                    "failed to remove old credential from keychain: {err}"
                )
            }

            Self::Conflict => formatter.write_str("hosting account changed concurrently"),

            Self::CorruptedStorage => formatter.write_str("corrupted hosting accounts storage"),

            Self::StorageWriteFailed => formatter.write_str("failed to persist hosting accounts"),
        }
    }
}

impl std::error::Error for HostingAccountStoreError {}

impl From<SecretStoreError> for HostingAccountStoreError {
    fn from(error: SecretStoreError) -> Self {
        Self::SecretStore(error)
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
    on_changed: Arc<Mutex<Option<AccountsChangedCallback>>>,

    /// 串行化钥匙串写入、删除与迟到续期写回核对，避免跨异步边界的写入竞态。
    credential_write_lock: Mutex<()>,

    /// 受互斥锁保护的账号列表与续期槽表。
    state: Arc<Mutex<AccountsState>>,

    /// 持久化分桶结算观察者强引用句柄，引擎销毁时自动失效。
    _settlement_observer: Arc<SettlementObserver>,
}

impl HostingAccountsEngine {
    /// 账号列表在持久化端口中的键名。
    pub const KEY: &'static str = "hostingAccounts";

    /// 待清理钥匙串旧凭据墓碑列表在持久化端口中的键名（与 `KEY` 同属 `HostingAccounts` 分桶）。
    pub const PENDING_REMOVALS_KEY: &'static str = "hostingPendingCredentialRemovals";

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
        let (items, persisted_revisions) = match Self::load_persisted_records(persistence.as_ref())
        {
            DecodedLoad::Valid(records) => {
                let items = records
                    .iter()
                    .map(PersistedHostingAccount::to_account)
                    .collect();
                let revisions = records
                    .iter()
                    .map(|record| (record.id.to_ascii_uppercase(), record.credential_revision))
                    .collect();
                (items, revisions)
            }

            DecodedLoad::Missing | DecodedLoad::Corrupted => (Vec::new(), HashMap::new()),
        };

        let pending_removals = match Self::load_pending_removals(persistence.as_ref()) {
            DecodedLoad::Valid(records) => records,
            DecodedLoad::Missing | DecodedLoad::Corrupted => Vec::new(),
        };

        let on_changed: Arc<Mutex<Option<AccountsChangedCallback>>> = Arc::new(Mutex::new(None));
        let state = Arc::new(Mutex::new(AccountsState {
            items,
            pending_removals,
            persisted_revisions,
            git_rejected_accounts: HashSet::new(),
            renewals: HashMap::new(),
            credential_versions: HashMap::new(),
            next_generation: 1,
        }));

        let observer_state = Arc::clone(&state);
        let observer_persistence = Arc::clone(&persistence);
        let observer_secrets = Arc::clone(&secrets);
        let observer_on_changed = Arc::clone(&on_changed);
        let observer_bus = event_bus.clone();
        let observer: Arc<SettlementObserver> = Arc::new(move |settled_buckets| {
            if !settled_buckets.contains(&StorageBucket::HostingAccounts) {
                return;
            }

            let (changed, _) = Self::sync_state_from_persistence(
                &observer_state,
                observer_persistence.as_ref(),
                observer_secrets.as_ref(),
            );

            if changed {
                if let Some(callback) = observer_on_changed
                    .lock()
                    .expect("accounts on_changed lock poisoned")
                    .clone()
                {
                    callback();
                }

                if let Some(bus) = &observer_bus {
                    bus.emit(CoreEngineEvent::HostingAccountsChanged);
                }
            }
        });

        persistence.register_settlement_observer(Arc::downgrade(&observer));

        Self {
            persistence,
            secrets,
            runtime,
            renewer,
            clock,
            event_bus,
            on_changed,
            credential_write_lock: Mutex::new(()),
            state,
            _settlement_observer: observer,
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

    /// 返回当前全部已登录账号列表拷贝（读取前同步跨实例磁盘变更）。
    pub fn items(&self) -> Vec<HostingAccount> {
        self.sync_and_notify_if_changed()
    }

    /// 返回元数据已移除但钥匙串旧令牌待重试清理的墓碑列表（读取前同步跨实例磁盘变更）。
    pub fn pending_credential_removals(&self) -> Vec<PendingCredentialRemoval> {
        let _ = self.sync_and_notify_if_changed();

        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .pending_removals
            .clone()
    }

    /// 按标识查找账号（不区分 UUID 大小写，读取前同步跨实例磁盘变更）。
    pub fn account(&self, account_id: &str) -> Option<HostingAccount> {
        self.sync_and_notify_if_changed()
            .into_iter()
            .find(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
    }

    /// 返回属于指定托管实例的全部账号（读取前同步跨实例磁盘变更）。
    pub fn accounts_on(&self, instance: &HostingInstance) -> Vec<HostingAccount> {
        self.sync_and_notify_if_changed()
            .into_iter()
            .filter(|item| &item.instance == instance)
            .collect()
    }

    /// 返回当前被 Git 拒绝过令牌的账号 ID 集合。
    pub fn git_rejected_accounts(&self) -> HashSet<String> {
        let _ = self.sync_and_notify_if_changed();

        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .git_rejected_accounts
            .clone()
    }

    /// 判断指定账号在本会话中是否曾被 Git 拒绝令牌。
    pub fn is_git_token_rejected(&self, account_id: &str) -> bool {
        let _ = self.sync_and_notify_if_changed();
        let key = account_id.to_ascii_uppercase();

        self.state
            .lock()
            .expect("hosting accounts lock poisoned")
            .git_rejected_accounts
            .contains(&key)
    }

    /// 保存校验过的令牌原文：在跨实例目录锁内原子写入钥匙串与账号记录，磁盘失败时在释放目录锁前完成回滚。
    pub fn save_token(
        &self,
        user: &HostingUser,
        instance: &HostingInstance,
        authentication: HostingAuthentication,
        token: &str,
    ) -> Result<HostingAccount, HostingAccountStoreError> {
        self.save_token_internal(user, instance, authentication, token, None)
            .map_err(|err| match err {
                HostingAccountSaveError::SecretStore(secret_err) => {
                    HostingAccountStoreError::SecretStore(secret_err)
                }

                HostingAccountSaveError::SecretRollbackFailed(rb_err) => {
                    HostingAccountStoreError::SecretRollbackFailed(rb_err)
                }

                HostingAccountSaveError::CorruptedStorage => {
                    HostingAccountStoreError::CorruptedStorage
                }

                HostingAccountSaveError::StorageWriteFailed
                | HostingAccountSaveError::Hosting(_)
                | HostingAccountSaveError::ExistingAccount
                | HostingAccountSaveError::AccountRemoved => {
                    HostingAccountStoreError::StorageWriteFailed
                }
            })
    }

    /// 保存 OAuth 令牌结构：编码为 Swift 兼容 `OAuthToken` JSON 后存入安全凭据存储。
    pub fn save_oauth_token(
        &self,
        user: &HostingUser,
        instance: &HostingInstance,
        authentication: HostingAuthentication,
        token: &OAuthToken,
    ) -> Result<HostingAccount, HostingAccountStoreError> {
        let encoded = encode_oauth_token(token).map_err(|_| {
            HostingAccountStoreError::SecretStore(SecretStoreError::UnsupportedItem)
        })?;
        self.save_token(user, instance, authentication, &encoded)
    }

    /// 在跨实例存储写锁内原子完成认证校验、稳定 ID 决策、钥匙串写入、同锁边界内事务回滚以及已删旧凭据墓碑的顺带清理。
    fn save_token_internal(
        &self,
        user: &HostingUser,
        instance: &HostingInstance,
        authentication: HostingAuthentication,
        token: &str,
        auth_check: Option<Option<&str>>,
    ) -> Result<HostingAccount, HostingAccountSaveError> {
        let (account, stale_cache_keys, superseded_slots) = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let mut save_error: Option<HostingAccountSaveError> = None;
            let mut rollback_error: Option<SecretStoreError> = None;
            let mut rollback_cancelled_slots: Vec<RenewalSlot> = Vec::new();
            let mut superseded_slots: Vec<RenewalSlot> = Vec::new();
            let mut stale_keys: Vec<(String, String)> = Vec::new();
            let mut cleaned_orphan_ids: Vec<String> = Vec::new();
            let written_secret: RefCell<Option<(String, String, Option<String>)>> =
                RefCell::new(None);
            let saved_account: RefCell<Option<HostingAccount>> = RefCell::new(None);
            let final_records: RefCell<Option<Vec<PersistedHostingAccount>>> = RefCell::new(None);
            let pending_snapshot: RefCell<Vec<PendingCredentialRemoval>> = RefCell::new(Vec::new());

            let status = self.persistence.try_update_data_pair_with_settle(
                Self::KEY,
                Self::PENDING_REMOVALS_KEY,
                true,
                &mut |accounts_entry, pending_entry| {
                    let mut records = match decode_persisted_records(accounts_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    let pending_removals = match decode_pending_removals(pending_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    let (target_pos, resolved_id, existing_rev) = match Self::resolve_save_target(
                        &records,
                        &pending_removals,
                        user,
                        instance,
                        auth_check,
                    ) {
                        Ok(target) => target,

                        Err(err) => {
                            save_error = Some(err);
                            return DataPairMutationDecision::Unchanged;
                        }
                    };

                    let next_revision = existing_rev.saturating_add(1);
                    let account = HostingAccount {
                        id: resolved_id,
                        instance: instance.clone(),
                        username: user.username.clone(),
                        name: user.name.clone(),
                        authentication,
                        needs_reauthentication: false,
                        credential_revision: next_revision,
                    };

                    let service = account.keychain_service();

                    // 写入新令牌前显式失效进程内缓存，并通过 `read_password` 区分凭据缺失与底层读取故障。
                    self.secrets
                        .invalidate_cached_password(&service, &account.id);

                    let previous_secret = match self.secrets.read_password(&service, &account.id) {
                        Ok(secret) => secret,

                        Err(read_err) => {
                            save_error = Some(HostingAccountSaveError::SecretStore(read_err));
                            return DataPairMutationDecision::Unchanged;
                        }
                    };

                    if let Err(secret_err) = self.secrets.set_password(token, &service, &account.id)
                    {
                        save_error = Some(HostingAccountSaveError::SecretStore(secret_err));
                        return DataPairMutationDecision::Unchanged;
                    }

                    *written_secret.borrow_mut() =
                        Some((service, account.id.clone(), previous_secret));

                    let persisted =
                        PersistedHostingAccount::from_account(account.clone(), next_revision);

                    if let Some(pos) = target_pos {
                        records[pos] = persisted;
                    } else {
                        records.push(persisted);
                    }

                    let Ok(encoded_records) = serde_json::to_vec(&records) else {
                        save_error = Some(HostingAccountSaveError::SecretStore(
                            SecretStoreError::UnsupportedItem,
                        ));
                        return DataPairMutationDecision::Unchanged;
                    };

                    let Ok(encoded_pending) = encode_pending_removals_opt(&pending_removals) else {
                        save_error = Some(HostingAccountSaveError::SecretStore(
                            SecretStoreError::UnsupportedItem,
                        ));
                        return DataPairMutationDecision::Unchanged;
                    };

                    *saved_account.borrow_mut() = Some(account);
                    *final_records.borrow_mut() = Some(records);
                    *pending_snapshot.borrow_mut() = pending_removals;

                    DataPairMutationDecision::Write {
                        primary: Some(encoded_records),
                        secondary: encoded_pending,
                    }
                },
                &mut |settled_status| {
                    if settled_status == DataUpdateStatus::Persisted {
                        // 仍在跨实例 `.storage.lock` 边界内同步内存状态、推进凭据代次并摘除旧续期槽。
                        let pending_to_try = pending_snapshot.borrow().clone();

                        let active_ids: HashSet<String> = {
                            let mut guard =
                                self.state.lock().expect("hosting accounts lock poisoned");

                            if let Some(records) = final_records.borrow_mut().take() {
                                let synced = guard.sync_records(records);
                                stale_keys = synced.stale_cache_keys;
                                superseded_slots.extend(synced.cancelled_slots);
                            }

                            let _ = guard.sync_pending_removals(pending_to_try.clone());

                            if let Some(account) = saved_account.borrow().as_ref() {
                                let key = account.id.to_ascii_uppercase();
                                guard.bump_credential_version(&key);

                                if let Some(slot) = guard.renewals.remove(&key) {
                                    superseded_slots.push(slot);
                                }

                                guard.git_rejected_accounts.remove(&key);
                            }

                            guard
                                .items
                                .iter()
                                .map(|account| account.id.to_ascii_uppercase())
                                .collect()
                        };

                        // 新账号安全落盘后，顺带清理此前因删除失败残留的旧孤立凭据；跳过活跃账号 ID 防止篡改 JSON 误删活跃令牌。
                        for orphan in &pending_to_try {
                            if active_ids.contains(&orphan.id.to_ascii_uppercase()) {
                                continue;
                            }

                            let orphan_service = orphan.keychain_service();

                            match self
                                .secrets
                                .try_remove_password(&orphan_service, &orphan.id)
                            {
                                Ok(()) => {
                                    cleaned_orphan_ids.push(orphan.id.clone());
                                }

                                Err(err) => {
                                    self.secrets
                                        .invalidate_cached_password(&orphan_service, &orphan.id);
                                    emit_credential_store_failure(
                                        "cleanup_pending_credential_on_login",
                                        err,
                                        &orphan.id,
                                    );
                                }
                            }
                        }

                        return;
                    }

                    // 仍在 `.storage.lock` 跨实例写锁保护下执行失败回滚，杜绝回滚窗口覆盖其他实例的新凭据。
                    if let Some((service, id, previous_secret)) = written_secret.borrow_mut().take()
                    {
                        let rb_result = match previous_secret {
                            Some(prev) => self.secrets.set_password(&prev, &service, &id),
                            None => self.secrets.try_remove_password(&service, &id),
                        };

                        if let Err(rb_err) = rb_result {
                            self.secrets.invalidate_cached_password(&service, &id);

                            let key = id.to_ascii_uppercase();
                            let cancelled = {
                                let mut guard =
                                    self.state.lock().expect("hosting accounts lock poisoned");
                                guard.bump_credential_version(&key);
                                guard.renewals.remove(&key)
                            };

                            if let Some(slot) = cancelled {
                                rollback_cancelled_slots.push(slot);
                            }

                            emit_credential_store_failure("rollback_credential", rb_err, &id);
                            rollback_error = Some(rb_err);
                        }
                    }
                },
            );

            if status != DataUpdateStatus::Persisted {
                for slot in rollback_cancelled_slots {
                    slot.renewal_cancel.cancel();
                }

                if let Some(rb_err) = rollback_error {
                    return Err(HostingAccountSaveError::SecretRollbackFailed(rb_err));
                }

                if let Some(err) = save_error {
                    return Err(err);
                }

                return match status {
                    DataUpdateStatus::Protected => Err(HostingAccountSaveError::CorruptedStorage),

                    DataUpdateStatus::WriteFailed
                    | DataUpdateStatus::Unchanged
                    | DataUpdateStatus::Conflict
                    | DataUpdateStatus::Persisted => {
                        Err(HostingAccountSaveError::StorageWriteFailed)
                    }
                };
            }

            if !cleaned_orphan_ids.is_empty() {
                self.prune_pending_removals_locked(&cleaned_orphan_ids);
            }

            let account = saved_account
                .into_inner()
                .expect("persisted save must produce account");

            (account, stale_keys, superseded_slots)
        };

        for slot in superseded_slots {
            slot.cancel_as_superseded();
        }

        self.invalidate_secret_caches(&stale_cache_keys);
        self.notify_changed();
        Ok(account)
    }

    /// 供认证服务在保持原子校验语义的前提下保存已编码的 OAuth 令牌。
    fn save_oauth_token_checked(
        &self,
        user: &HostingUser,
        instance: &HostingInstance,
        authentication: HostingAuthentication,
        token: &OAuthToken,
        reauthenticating_id: Option<&str>,
    ) -> Result<HostingAccount, HostingAccountSaveError> {
        let encoded = encode_oauth_token(token)
            .map_err(|_| HostingAccountSaveError::SecretStore(SecretStoreError::UnsupportedItem))?;

        self.save_token_internal(
            user,
            instance,
            authentication,
            &encoded,
            Some(reauthenticating_id),
        )
    }

    /// 在磁盘最新记录上完成账号保存前的重认证 / 重名校验，并决定复用既有活跃 ID 还是生成绝不与墓碑冲突的新 ID。
    fn resolve_save_target(
        records: &[PersistedHostingAccount],
        pending_removals: &[PendingCredentialRemoval],
        user: &HostingUser,
        instance: &HostingInstance,
        auth_check: Option<Option<&str>>,
    ) -> Result<(Option<usize>, String, u64), HostingAccountSaveError> {
        match auth_check {
            None => {
                if let Some((pos, existing)) = records
                    .iter()
                    .enumerate()
                    .find(|(_, item)| &item.instance == instance && item.username == user.username)
                {
                    Ok((Some(pos), existing.id.clone(), existing.credential_revision))
                } else {
                    Ok((
                        None,
                        generate_unique_account_id(records, pending_removals),
                        0,
                    ))
                }
            }

            Some(Some(reauth_id)) => {
                if let Some((pos, target)) = records
                    .iter()
                    .enumerate()
                    .find(|(_, item)| uuid_eq_ignore_ascii_case(&item.id, reauth_id))
                {
                    if target.username != user.username || target.instance != *instance {
                        return Err(HostingAccountSaveError::Hosting(
                            HostingError::DifferentUser(user.username.clone()),
                        ));
                    }

                    return Ok((Some(pos), target.id.clone(), target.credential_revision));
                }

                // 显式重新认证目标已在并发期间被移除：拒绝静默复活已删除账号。
                Err(HostingAccountSaveError::AccountRemoved)
            }

            Some(None) => {
                if records
                    .iter()
                    .any(|item| &item.instance == instance && item.username == user.username)
                {
                    return Err(HostingAccountSaveError::ExistingAccount);
                }

                Ok((
                    None,
                    generate_unique_account_id(records, pending_removals),
                    0,
                ))
            }
        }
    }

    /// 基于确认时刻观察到的 `expected_credential_revision` 原子移除指定活跃账号并清理安全凭据。
    ///
    /// - 若活跃列表中不存在该账号或 `credential_revision` 已变更（已被他例删除或重新登录轮换凭据），
    ///   严禁移除账号、严禁写入墓碑、严禁调用凭据删除端口，同步最新磁盘状态后返回 `Err(Conflict)`；
    /// - 仅在账号元数据移除与墓碑写盘 `Persisted` 确认后才同步内存、取消在途续期并清理安全凭据；
    /// - 凭据清理失败时保留磁盘墓碑并返回 `Err(CredentialCleanupFailed)`。
    pub fn remove_account(
        &self,
        account_id: &str,
        expected_credential_revision: u64,
    ) -> Result<bool, HostingAccountStoreError> {
        let (result, changed, removed_slots_to_cancel, synced_slots_to_cancel, stale_cache_keys) = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let latest_records: RefCell<Option<Vec<PersistedHostingAccount>>> = RefCell::new(None);
            let latest_pending: RefCell<Option<Vec<PendingCredentialRemoval>>> = RefCell::new(None);
            let removed_from_active: RefCell<Option<PendingCredentialRemoval>> = RefCell::new(None);
            let secret_cleanup_error: RefCell<Option<SecretStoreError>> = RefCell::new(None);
            let mut conflict_detected = false;
            let mut encode_failed = false;
            let mut cleaned_active_id: Option<String> = None;
            let mut removed_slots: Vec<RenewalSlot> = Vec::new();
            let mut synced_slots: Vec<RenewalSlot> = Vec::new();
            let mut stale_keys = Vec::new();
            let mut state_changed = false;

            let status = self.persistence.try_update_data_pair_with_settle(
                Self::KEY,
                Self::PENDING_REMOVALS_KEY,
                true,
                &mut |accounts_entry, pending_entry| {
                    let mut records = match decode_persisted_records(accounts_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    let mut pending_removals = match decode_pending_removals(pending_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    let Some(pos) = records
                        .iter()
                        .position(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                    else {
                        conflict_detected = true;
                        *latest_records.borrow_mut() = Some(records);
                        *latest_pending.borrow_mut() = Some(pending_removals);
                        return DataPairMutationDecision::Unchanged;
                    };

                    if records[pos].credential_revision != expected_credential_revision {
                        conflict_detected = true;
                        *latest_records.borrow_mut() = Some(records);
                        *latest_pending.borrow_mut() = Some(pending_removals);
                        return DataPairMutationDecision::Unchanged;
                    }

                    let removed = records.remove(pos).to_account();
                    let tombstone = PendingCredentialRemoval {
                        id: removed.id.clone(),
                        instance: removed.instance.clone(),
                        username: removed.username.clone(),
                    };

                    if !pending_removals
                        .iter()
                        .any(|item| uuid_eq_ignore_ascii_case(&item.id, &tombstone.id))
                    {
                        pending_removals.push(tombstone.clone());
                    }

                    let Ok(encoded_records) = serde_json::to_vec(&records) else {
                        encode_failed = true;
                        return DataPairMutationDecision::Unchanged;
                    };

                    let Ok(encoded_pending) = encode_pending_removals_opt(&pending_removals) else {
                        encode_failed = true;
                        return DataPairMutationDecision::Unchanged;
                    };

                    *removed_from_active.borrow_mut() = Some(tombstone);
                    *latest_records.borrow_mut() = Some(records);
                    *latest_pending.borrow_mut() = Some(pending_removals);

                    DataPairMutationDecision::Write {
                        primary: Some(encoded_records),
                        secondary: encoded_pending,
                    }
                },
                &mut |settled_status| {
                    if settled_status != DataUpdateStatus::Persisted {
                        return;
                    }

                    let removed = removed_from_active.borrow();

                    // 先同步内存状态、推进代次并摘除在途续期，确保已删账号立即丧失认证与续期写回资格。
                    {
                        let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

                        if let Some(records) = latest_records.borrow_mut().take() {
                            let synced = guard.sync_records(records);
                            stale_keys = synced.stale_cache_keys;
                            removed_slots.extend(synced.cancelled_slots);
                            state_changed |= synced.changed;
                        }

                        if let Some(pending) = latest_pending.borrow_mut().take() {
                            state_changed |= guard.sync_pending_removals(pending);
                        }

                        if let Some(tombstone) = removed.as_ref() {
                            let key = tombstone.id.to_ascii_uppercase();
                            guard.bump_credential_version(&key);

                            if let Some(slot) = guard.renewals.remove(&key) {
                                removed_slots.push(slot);
                            }

                            guard.git_rejected_accounts.remove(&key);
                            stale_keys.push((tombstone.keychain_service(), tombstone.id.clone()));
                            state_changed = true;
                        }
                    }

                    // 仅在磁盘确认落盘且仍在跨实例 `.storage.lock` 内时清理钥匙串凭据。
                    if let Some(tombstone) = removed.as_ref() {
                        let service = tombstone.keychain_service();

                        match self.secrets.try_remove_password(&service, &tombstone.id) {
                            Ok(()) => {
                                cleaned_active_id = Some(tombstone.id.clone());
                            }

                            Err(err) => {
                                self.secrets
                                    .invalidate_cached_password(&service, &tombstone.id);
                                emit_credential_store_failure(
                                    "remove_credential",
                                    err,
                                    &tombstone.id,
                                );
                                *secret_cleanup_error.borrow_mut() = Some(err);
                            }
                        }
                    }
                },
            );

            if let Some(cleaned_id) = cleaned_active_id {
                self.prune_pending_removals_locked(&[cleaned_id]);
                state_changed = true;
            }

            let cleanup_error = secret_cleanup_error.into_inner();

            let outcome = match status {
                DataUpdateStatus::Persisted => match cleanup_error {
                    Some(err) => Err(HostingAccountStoreError::CredentialCleanupFailed(err)),
                    None => Ok(true),
                },

                DataUpdateStatus::Unchanged => {
                    if let Some(records) = latest_records.into_inner() {
                        let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
                        let synced = guard.sync_records(records);
                        state_changed |= synced.changed;
                        stale_keys.extend(synced.stale_cache_keys);
                        synced_slots.extend(synced.cancelled_slots);

                        if let Some(pending) = latest_pending.into_inner() {
                            state_changed |= guard.sync_pending_removals(pending);
                        }
                    }

                    if conflict_detected {
                        Err(HostingAccountStoreError::Conflict)
                    } else if encode_failed {
                        Err(HostingAccountStoreError::StorageWriteFailed)
                    } else {
                        Ok(false)
                    }
                }

                DataUpdateStatus::Protected => Err(HostingAccountStoreError::CorruptedStorage),

                DataUpdateStatus::WriteFailed | DataUpdateStatus::Conflict => {
                    Err(HostingAccountStoreError::StorageWriteFailed)
                }
            };

            (
                outcome,
                state_changed,
                removed_slots,
                synced_slots,
                stale_keys,
            )
        };

        self.invalidate_secret_caches(&stale_cache_keys);

        for slot in removed_slots_to_cancel {
            slot.renewal_cancel.cancel();
        }

        for slot in synced_slots_to_cancel {
            slot.cancel_as_superseded();
        }

        if changed {
            self.notify_changed();
        }

        result
    }

    /// 重试清理单条已授权的待清理钥匙串旧凭据墓碑；仅处理存在于 `hostingPendingCredentialRemovals`
    /// 且不在活跃 `hostingAccounts` 中的记录，绝不触碰活跃账号凭据。
    pub fn retry_pending_credential_removal(
        &self,
        account_id: &str,
    ) -> Result<bool, HostingAccountStoreError> {
        let (result, changed, synced_slots_to_cancel, stale_cache_keys) = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let latest_records: RefCell<Option<Vec<PersistedHostingAccount>>> = RefCell::new(None);
            let latest_pending: RefCell<Option<Vec<PendingCredentialRemoval>>> = RefCell::new(None);
            let secret_cleanup_error: RefCell<Option<SecretStoreError>> = RefCell::new(None);
            let mut retried_tombstone_cleaned = false;
            let mut encode_failed = false;
            let mut synced_slots: Vec<RenewalSlot> = Vec::new();
            let mut stale_keys = Vec::new();
            let mut state_changed = false;

            let status = self.persistence.try_update_data_pair_with_settle(
                Self::KEY,
                Self::PENDING_REMOVALS_KEY,
                true,
                &mut |accounts_entry, pending_entry| {
                    let accounts_missing = matches!(accounts_entry, RawDataEntry::Missing);
                    let records = match decode_persisted_records(accounts_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    let mut pending_removals = match decode_pending_removals(pending_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    // 活跃账号受绝对保护，单条墓碑重试入口绝不得删掉任何活跃账号的凭据。
                    if records
                        .iter()
                        .any(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                    {
                        *latest_records.borrow_mut() = Some(records);
                        *latest_pending.borrow_mut() = Some(pending_removals);
                        return DataPairMutationDecision::Unchanged;
                    }

                    let Some(pos) = pending_removals
                        .iter()
                        .position(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                    else {
                        *latest_records.borrow_mut() = Some(records);
                        *latest_pending.borrow_mut() = Some(pending_removals);
                        return DataPairMutationDecision::Unchanged;
                    };

                    let tombstone = pending_removals[pos].clone();
                    let service = tombstone.keychain_service();

                    match self.secrets.try_remove_password(&service, &tombstone.id) {
                        Ok(()) => {
                            pending_removals.remove(pos);
                            retried_tombstone_cleaned = true;

                            let primary = if accounts_missing {
                                None
                            } else {
                                let Ok(encoded_records) = serde_json::to_vec(&records) else {
                                    encode_failed = true;
                                    return DataPairMutationDecision::Unchanged;
                                };
                                Some(encoded_records)
                            };

                            let Ok(encoded_pending) =
                                encode_pending_removals_opt(&pending_removals)
                            else {
                                encode_failed = true;
                                return DataPairMutationDecision::Unchanged;
                            };

                            *latest_records.borrow_mut() = Some(records);
                            *latest_pending.borrow_mut() = Some(pending_removals);

                            DataPairMutationDecision::Write {
                                primary,
                                secondary: encoded_pending,
                            }
                        }

                        Err(err) => {
                            self.secrets
                                .invalidate_cached_password(&service, &tombstone.id);
                            emit_credential_store_failure(
                                "retry_remove_credential",
                                err,
                                &tombstone.id,
                            );
                            *secret_cleanup_error.borrow_mut() = Some(err);
                            *latest_records.borrow_mut() = Some(records);
                            *latest_pending.borrow_mut() = Some(pending_removals);
                            DataPairMutationDecision::Unchanged
                        }
                    }
                },
                &mut |settled_status| {
                    if !matches!(
                        settled_status,
                        DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged
                    ) {
                        return;
                    }

                    let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

                    if let Some(records) = latest_records.borrow_mut().take() {
                        let synced = guard.sync_records(records);
                        stale_keys.extend(synced.stale_cache_keys);
                        synced_slots.extend(synced.cancelled_slots);
                        state_changed |= synced.changed;
                    }

                    if let Some(pending) = latest_pending.borrow_mut().take() {
                        state_changed |= guard.sync_pending_removals(pending);
                    }
                },
            );

            let cleanup_error = secret_cleanup_error.into_inner();

            let outcome = match status {
                DataUpdateStatus::Persisted => Ok(true),

                DataUpdateStatus::Unchanged => {
                    if let Some(err) = cleanup_error {
                        Err(HostingAccountStoreError::CredentialCleanupFailed(err))
                    } else if encode_failed {
                        Err(HostingAccountStoreError::StorageWriteFailed)
                    } else if retried_tombstone_cleaned {
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                }

                DataUpdateStatus::Protected => Err(HostingAccountStoreError::CorruptedStorage),

                DataUpdateStatus::WriteFailed | DataUpdateStatus::Conflict => {
                    Err(HostingAccountStoreError::StorageWriteFailed)
                }
            };

            (outcome, state_changed, synced_slots, stale_keys)
        };

        self.invalidate_secret_caches(&stale_cache_keys);

        for slot in synced_slots_to_cancel {
            slot.cancel_as_superseded();
        }

        if changed {
            self.notify_changed();
        }

        result
    }

    /// 移除指定账号并在同一 `.storage.lock` 边界内原子落盘墓碑、失效在途续期并清理安全凭据；
    /// 若 `account_id` 已在待清理墓碑中则重试清理其钥匙串凭据。
    ///
    /// - 账号或墓碑清理彻底完成返回 `Ok(true)`；
    /// - 活跃列表与墓碑中均不存在返回 `Ok(false)`；
    /// - 账号元数据已移除但钥匙串清理失败时保留磁盘墓碑并返回 `Err(CredentialCleanupFailed)`；
    /// - 存储损坏或写盘失败返回明确错误且不删钥匙串。
    pub fn remove(&self, account_id: &str) -> Result<bool, HostingAccountStoreError> {
        let (result, changed, slots_to_cancel, stale_cache_keys) = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let latest_records: RefCell<Option<Vec<PersistedHostingAccount>>> = RefCell::new(None);
            let latest_pending: RefCell<Option<Vec<PendingCredentialRemoval>>> = RefCell::new(None);
            let removed_from_active: RefCell<Option<PendingCredentialRemoval>> = RefCell::new(None);
            let mut retried_tombstone_cleaned = false;
            let secret_cleanup_error: RefCell<Option<SecretStoreError>> = RefCell::new(None);
            let mut cleaned_active_id: Option<String> = None;
            let mut cancelled_slots: Vec<RenewalSlot> = Vec::new();
            let mut stale_keys = Vec::new();
            let mut state_changed = false;

            let status = self.persistence.try_update_data_pair_with_settle(
                Self::KEY,
                Self::PENDING_REMOVALS_KEY,
                true,
                &mut |accounts_entry, pending_entry| {
                    let accounts_missing = matches!(accounts_entry, RawDataEntry::Missing);
                    let mut records = match decode_persisted_records(accounts_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    let mut pending_removals = match decode_pending_removals(pending_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    if let Some(pos) = records
                        .iter()
                        .position(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                    {
                        let removed = records.remove(pos).to_account();
                        let tombstone = PendingCredentialRemoval {
                            id: removed.id.clone(),
                            instance: removed.instance.clone(),
                            username: removed.username.clone(),
                        };

                        if !pending_removals
                            .iter()
                            .any(|item| uuid_eq_ignore_ascii_case(&item.id, &tombstone.id))
                        {
                            pending_removals.push(tombstone.clone());
                        }

                        let Ok(encoded_records) = serde_json::to_vec(&records) else {
                            return DataPairMutationDecision::Unchanged;
                        };
                        let Ok(encoded_pending) = encode_pending_removals_opt(&pending_removals)
                        else {
                            return DataPairMutationDecision::Unchanged;
                        };

                        *removed_from_active.borrow_mut() = Some(tombstone);
                        *latest_records.borrow_mut() = Some(records);
                        *latest_pending.borrow_mut() = Some(pending_removals);

                        return DataPairMutationDecision::Write {
                            primary: Some(encoded_records),
                            secondary: encoded_pending,
                        };
                    }

                    // 情况 B：账号已不在活跃列表中，但在待清理墓碑中（同进程连续重试或跨重启重试）。
                    if let Some(pos) = pending_removals
                        .iter()
                        .position(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                    {
                        let tombstone = pending_removals[pos].clone();
                        let service = tombstone.keychain_service();

                        match self.secrets.try_remove_password(&service, &tombstone.id) {
                            Ok(()) => {
                                pending_removals.remove(pos);
                                retried_tombstone_cleaned = true;

                                let primary = if accounts_missing {
                                    None
                                } else {
                                    let Ok(encoded_records) = serde_json::to_vec(&records) else {
                                        return DataPairMutationDecision::Unchanged;
                                    };
                                    Some(encoded_records)
                                };
                                let Ok(encoded_pending) =
                                    encode_pending_removals_opt(&pending_removals)
                                else {
                                    return DataPairMutationDecision::Unchanged;
                                };

                                *latest_records.borrow_mut() = Some(records);
                                *latest_pending.borrow_mut() = Some(pending_removals);

                                return DataPairMutationDecision::Write {
                                    primary,
                                    secondary: encoded_pending,
                                };
                            }

                            Err(err) => {
                                self.secrets
                                    .invalidate_cached_password(&service, &tombstone.id);
                                emit_credential_store_failure(
                                    "retry_remove_credential",
                                    err,
                                    &tombstone.id,
                                );
                                *secret_cleanup_error.borrow_mut() = Some(err);
                                *latest_records.borrow_mut() = Some(records);
                                *latest_pending.borrow_mut() = Some(pending_removals);
                                return DataPairMutationDecision::Unchanged;
                            }
                        }
                    }

                    *latest_records.borrow_mut() = Some(records);
                    *latest_pending.borrow_mut() = Some(pending_removals);
                    DataPairMutationDecision::Unchanged
                },
                &mut |settled_status| {
                    if settled_status != DataUpdateStatus::Persisted {
                        return;
                    }

                    let removed = removed_from_active.borrow();

                    // 先同步内存状态、推进代次并摘除在途续期，确保删除中的账号立即丧失认证与续期写回资格。
                    {
                        let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

                        if let Some(records) = latest_records.borrow_mut().take() {
                            let synced = guard.sync_records(records);
                            stale_keys = synced.stale_cache_keys;
                            cancelled_slots.extend(synced.cancelled_slots);
                            state_changed |= synced.changed;
                        }

                        if let Some(pending) = latest_pending.borrow_mut().take() {
                            state_changed |= guard.sync_pending_removals(pending);
                        }

                        if let Some(tombstone) = removed.as_ref() {
                            let key = tombstone.id.to_ascii_uppercase();
                            guard.bump_credential_version(&key);

                            if let Some(slot) = guard.renewals.remove(&key) {
                                cancelled_slots.push(slot);
                            }

                            guard.git_rejected_accounts.remove(&key);
                            stale_keys.push((tombstone.keychain_service(), tombstone.id.clone()));
                            state_changed = true;
                        }
                    }

                    // 仍在跨实例 `.storage.lock` 内清理钥匙串凭据；失败时墓碑已安全持久化在磁盘上。
                    if let Some(tombstone) = removed.as_ref() {
                        let service = tombstone.keychain_service();

                        match self.secrets.try_remove_password(&service, &tombstone.id) {
                            Ok(()) => {
                                cleaned_active_id = Some(tombstone.id.clone());
                            }

                            Err(err) => {
                                self.secrets
                                    .invalidate_cached_password(&service, &tombstone.id);
                                emit_credential_store_failure(
                                    "remove_credential",
                                    err,
                                    &tombstone.id,
                                );
                                *secret_cleanup_error.borrow_mut() = Some(err);
                            }
                        }
                    }
                },
            );

            if let Some(cleaned_id) = cleaned_active_id {
                self.prune_pending_removals_locked(&[cleaned_id]);
                state_changed = true;
            }

            let cleanup_error = secret_cleanup_error.into_inner();

            let outcome = match status {
                DataUpdateStatus::Persisted => match cleanup_error {
                    Some(err) => Err(HostingAccountStoreError::CredentialCleanupFailed(err)),
                    None => Ok(true),
                },

                DataUpdateStatus::Unchanged => {
                    if let Some(records) = latest_records.into_inner() {
                        let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
                        let synced = guard.sync_records(records);
                        state_changed |= synced.changed;
                        stale_keys.extend(synced.stale_cache_keys);
                        cancelled_slots.extend(synced.cancelled_slots);

                        if let Some(pending) = latest_pending.into_inner() {
                            state_changed |= guard.sync_pending_removals(pending);
                        }
                    }

                    if let Some(err) = cleanup_error {
                        Err(HostingAccountStoreError::CredentialCleanupFailed(err))
                    } else if retried_tombstone_cleaned {
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                }

                DataUpdateStatus::Protected => Err(HostingAccountStoreError::CorruptedStorage),

                DataUpdateStatus::WriteFailed | DataUpdateStatus::Conflict => {
                    Err(HostingAccountStoreError::StorageWriteFailed)
                }
            };

            (outcome, state_changed, cancelled_slots, stale_keys)
        };

        self.invalidate_secret_caches(&stale_cache_keys);

        for slot in slots_to_cancel {
            slot.renewal_cancel.cancel();
        }

        if changed {
            self.notify_changed();
        }

        result
    }

    /// 批量重试清理全部待清理钥匙串旧凭据墓碑：成功清理的立即从磁盘移除，仍失败的保留在墓碑中并返回 `Err(CredentialCleanupFailed)`。
    pub fn retry_pending_credential_removals(&self) -> Result<usize, HostingAccountStoreError> {
        let (result, changed) = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let mut cleaned_count = 0usize;
            let mut first_error: Option<SecretStoreError> = None;
            let latest_pending: RefCell<Option<Vec<PendingCredentialRemoval>>> = RefCell::new(None);
            let mut state_changed = false;

            let status = self.persistence.try_update_data_pair_with_settle(
                Self::KEY,
                Self::PENDING_REMOVALS_KEY,
                true,
                &mut |accounts_entry, pending_entry| {
                    let accounts_missing = matches!(accounts_entry, RawDataEntry::Missing);
                    let records = match decode_persisted_records(accounts_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    let pending_removals = match decode_pending_removals(pending_entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => {
                            return DataPairMutationDecision::ProtectCorrupted;
                        }
                    };

                    if pending_removals.is_empty() {
                        *latest_pending.borrow_mut() = Some(Vec::new());
                        return DataPairMutationDecision::Unchanged;
                    }

                    let active_ids: HashSet<String> = records
                        .iter()
                        .map(|record| record.id.to_ascii_uppercase())
                        .collect();

                    let mut remaining = Vec::new();

                    for entry in pending_removals {
                        if active_ids.contains(&entry.id.to_ascii_uppercase()) {
                            remaining.push(entry);
                            continue;
                        }

                        let service = entry.keychain_service();

                        match self.secrets.try_remove_password(&service, &entry.id) {
                            Ok(()) => {
                                cleaned_count += 1;
                            }

                            Err(err) => {
                                self.secrets.invalidate_cached_password(&service, &entry.id);
                                emit_credential_store_failure(
                                    "retry_pending_credential_removals",
                                    err,
                                    &entry.id,
                                );

                                if first_error.is_none() {
                                    first_error = Some(err);
                                }

                                remaining.push(entry);
                            }
                        }
                    }

                    if cleaned_count == 0 {
                        *latest_pending.borrow_mut() = Some(remaining);
                        return DataPairMutationDecision::Unchanged;
                    }

                    let primary = if accounts_missing {
                        None
                    } else {
                        let Ok(encoded_records) = serde_json::to_vec(&records) else {
                            return DataPairMutationDecision::Unchanged;
                        };
                        Some(encoded_records)
                    };
                    let Ok(encoded_pending) = encode_pending_removals_opt(&remaining) else {
                        return DataPairMutationDecision::Unchanged;
                    };

                    *latest_pending.borrow_mut() = Some(remaining);

                    DataPairMutationDecision::Write {
                        primary,
                        secondary: encoded_pending,
                    }
                },
                &mut |settled_status| {
                    if matches!(
                        settled_status,
                        DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged
                    ) && let Some(pending) = latest_pending.borrow_mut().take()
                    {
                        let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
                        state_changed |= guard.sync_pending_removals(pending);
                    }
                },
            );

            let outcome = match status {
                DataUpdateStatus::Protected => Err(HostingAccountStoreError::CorruptedStorage),

                DataUpdateStatus::WriteFailed | DataUpdateStatus::Conflict => {
                    Err(HostingAccountStoreError::StorageWriteFailed)
                }

                DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged => match first_error {
                    Some(err) => Err(HostingAccountStoreError::CredentialCleanupFailed(err)),
                    None => Ok(cleaned_count),
                },
            };

            (outcome, state_changed)
        };

        if changed {
            self.notify_changed();
        }

        result
    }

    /// 在已持有 `credential_write_lock` 时，从磁盘与内存中移除已成功清理的旧凭据墓碑 ID 列表。
    fn prune_pending_removals_locked(&self, cleaned_ids: &[String]) {
        if cleaned_ids.is_empty() {
            return;
        }

        let latest_pending: RefCell<Option<Vec<PendingCredentialRemoval>>> = RefCell::new(None);

        let _ = self.persistence.try_update_data_pair_with_settle(
            Self::KEY,
            Self::PENDING_REMOVALS_KEY,
            true,
            &mut |accounts_entry, pending_entry| {
                let accounts_missing = matches!(accounts_entry, RawDataEntry::Missing);
                let records = match decode_persisted_records(accounts_entry) {
                    DecodedLoad::Missing => Vec::new(),
                    DecodedLoad::Valid(records) => records,
                    DecodedLoad::Corrupted => return DataPairMutationDecision::ProtectCorrupted,
                };

                let mut pending_removals = match decode_pending_removals(pending_entry) {
                    DecodedLoad::Missing => return DataPairMutationDecision::Unchanged,
                    DecodedLoad::Valid(records) => records,
                    DecodedLoad::Corrupted => return DataPairMutationDecision::ProtectCorrupted,
                };

                let before = pending_removals.len();
                pending_removals.retain(|entry| {
                    !cleaned_ids
                        .iter()
                        .any(|cleaned| uuid_eq_ignore_ascii_case(&entry.id, cleaned))
                });

                if pending_removals.len() == before {
                    *latest_pending.borrow_mut() = Some(pending_removals);
                    return DataPairMutationDecision::Unchanged;
                }

                let primary = if accounts_missing {
                    None
                } else {
                    let Ok(encoded_records) = serde_json::to_vec(&records) else {
                        return DataPairMutationDecision::Unchanged;
                    };
                    Some(encoded_records)
                };
                let Ok(encoded_pending) = encode_pending_removals_opt(&pending_removals) else {
                    return DataPairMutationDecision::Unchanged;
                };

                *latest_pending.borrow_mut() = Some(pending_removals);

                DataPairMutationDecision::Write {
                    primary,
                    secondary: encoded_pending,
                }
            },
            &mut |settled_status| {
                if matches!(
                    settled_status,
                    DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged
                ) && let Some(pending) = latest_pending.borrow_mut().take()
                {
                    let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
                    let _ = guard.sync_pending_removals(pending);
                }
            },
        );
    }

    /// 标记指定账号需要重新认证并持久化；已标记、账号不存在或存储损坏时不做改动。
    pub fn mark_needs_reauthentication(&self, account_id: &str) {
        let synced = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let mut latest_records: Option<Vec<PersistedHostingAccount>> = None;

            let status = self
                .persistence
                .try_update_data(Self::KEY, true, &mut |entry| {
                    let mut records = match decode_persisted_records(entry) {
                        DecodedLoad::Missing => Vec::new(),
                        DecodedLoad::Valid(records) => records,
                        DecodedLoad::Corrupted => return DataMutationDecision::ProtectCorrupted,
                    };

                    if let Some(record) = records
                        .iter_mut()
                        .find(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                        && !record.needs_reauthentication
                    {
                        record.needs_reauthentication = true;

                        let Ok(encoded) = serde_json::to_vec(&records) else {
                            return DataMutationDecision::Unchanged;
                        };

                        latest_records = Some(records);
                        DataMutationDecision::Write(encoded)
                    } else {
                        latest_records = Some(records);
                        DataMutationDecision::Unchanged
                    }
                });

            match status {
                DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged => {
                    if let Some(records) = latest_records {
                        let mut guard = self.state.lock().expect("hosting accounts lock poisoned");
                        guard.sync_records(records)
                    } else {
                        SyncRecordsOutcome {
                            changed: false,
                            stale_cache_keys: Vec::new(),
                            cancelled_slots: Vec::new(),
                        }
                    }
                }

                DataUpdateStatus::Protected
                | DataUpdateStatus::WriteFailed
                | DataUpdateStatus::Conflict => SyncRecordsOutcome {
                    changed: false,
                    stale_cache_keys: Vec::new(),
                    cancelled_slots: Vec::new(),
                },
            }
        };

        for slot in synced.cancelled_slots {
            slot.cancel_as_superseded();
        }

        self.invalidate_secret_caches(&synced.stale_cache_keys);

        if synced.changed {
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

    /// 从持久化端口重新加载账号列表；存储损坏时保护内存镜像不被清空，变化时广播变更事件并刷新作用域。
    pub fn reload(&self) -> Vec<HostingAccount> {
        self.sync_and_notify_if_changed()
    }

    /// 同步磁盘持久化变更，并在可见列表变化时触发变更通知。
    fn sync_and_notify_if_changed(&self) -> Vec<HostingAccount> {
        let (changed, snapshot) = self.sync_from_persistence();

        if changed {
            self.notify_changed();
        }

        snapshot
    }

    /// 在释放 `state` 锁之后批量使进程内钥匙串缓存失效。
    fn invalidate_secret_caches(&self, keys: &[(String, String)]) {
        for (service, account_id) in keys {
            self.secrets.invalidate_cached_password(service, account_id);
        }
    }

    /// 从持久化端口读取最新持久化记录与待清理墓碑并按三态规则同步内存态；损坏时保持现有内存镜像不变。
    fn sync_from_persistence(&self) -> (bool, Vec<HostingAccount>) {
        Self::sync_state_from_persistence(
            &self.state,
            self.persistence.as_ref(),
            self.secrets.as_ref(),
        )
    }

    /// 供引擎实例与分桶结算观察者共用的持久化同步逻辑。
    fn sync_state_from_persistence(
        state: &Mutex<AccountsState>,
        persistence: &dyn PersistencePort,
        secrets: &dyn SecretStorePort,
    ) -> (bool, Vec<HostingAccount>) {
        let loaded = Self::load_persisted_records(persistence);
        let loaded_pending = Self::load_pending_removals(persistence);

        let (synced, pending_changed, snapshot) = {
            let mut guard = state.lock().expect("hosting accounts lock poisoned");

            let synced = match loaded {
                DecodedLoad::Valid(records) => guard.sync_records(records),
                DecodedLoad::Missing => guard.sync_records(Vec::new()),
                DecodedLoad::Corrupted => SyncRecordsOutcome {
                    changed: false,
                    stale_cache_keys: Vec::new(),
                    cancelled_slots: Vec::new(),
                },
            };

            let pending_changed = match loaded_pending {
                DecodedLoad::Valid(records) => guard.sync_pending_removals(records),
                DecodedLoad::Missing => guard.sync_pending_removals(Vec::new()),
                DecodedLoad::Corrupted => false,
            };

            (synced, pending_changed, guard.items.clone())
        };

        for slot in synced.cancelled_slots {
            slot.cancel_as_superseded();
        }

        for (service, account_id) in &synced.stale_cache_keys {
            secrets.invalidate_cached_password(service, account_id);
        }

        (synced.changed || pending_changed, snapshot)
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

                // 读取账号前先按文件指纹同步磁盘最新变更（未改盘时命中持久化内存缓存零开销）。
                let _ = engine.sync_and_notify_if_changed();

                let (account, observed_version, observed_persisted_revision) =
                    match engine.lookup_account_or_slot(&account_id, &key) {
                        TokenLookup::Join(slot) => {
                            return await_renewal_slot(&engine.state, key, slot, cancel).await;
                        }

                        TokenLookup::Missing => return Ok(None),

                        TokenLookup::Account {
                            account,
                            observed_version,
                            observed_persisted_revision,
                        } => (account, observed_version, observed_persisted_revision),
                    };

                let observed_secret =
                    match engine.read_and_validate_secret(&account, &key, observed_version) {
                        SecretReadStatus::Valid(secret) => secret,
                        SecretReadStatus::Missing => return Ok(None),
                        SecretReadStatus::Retry => continue,
                    };

                let now = (engine.clock)();

                match evaluate_stored_token(account.authentication, observed_secret, now) {
                    TokenEval::Usable(access_token) => return Ok(Some(access_token)),
                    TokenEval::Invalid => return Ok(None),
                    TokenEval::NeedsRefresh(_) => {}
                }

                // 准备发起网络续期前显式失效进程内钥匙串缓存并重读，避免他例刚轮换后仍误用过期缓存发起续期。
                engine
                    .secrets
                    .invalidate_cached_password(&account.keychain_service(), &account.id);

                let fresh_secret =
                    match engine.read_and_validate_secret(&account, &key, observed_version) {
                        SecretReadStatus::Valid(secret) => secret,
                        SecretReadStatus::Missing => return Ok(None),
                        SecretReadStatus::Retry => continue,
                    };

                let recheck_now = (engine.clock)();

                let refresh_token = match evaluate_stored_token(
                    account.authentication,
                    fresh_secret.clone(),
                    recheck_now,
                ) {
                    TokenEval::Usable(access_token) => return Ok(Some(access_token)),
                    TokenEval::Invalid => return Ok(None),
                    TokenEval::NeedsRefresh(refresh) => refresh,
                };

                let slot = match engine.acquire_or_spawn_renewal(
                    &account,
                    &key,
                    observed_version,
                    observed_persisted_revision,
                    fresh_secret,
                    refresh_token,
                ) {
                    SlotAcquisition::Removed => return Ok(None),
                    SlotAcquisition::Retry => continue,
                    SlotAcquisition::Slot(slot) => slot,
                };

                return await_renewal_slot(&engine.state, key, slot, cancel).await;
            }
        })
    }

    /// 在单次临界区内同步检查在途续期槽、读取账号快照并捕获当前凭据代次与持久化修订号。
    fn lookup_account_or_slot(&self, account_id: &str, key: &str) -> TokenLookup {
        let guard = self.state.lock().expect("hosting accounts lock poisoned");

        if let Some(slot) = guard.renewals.get(key) {
            slot.active_waiters.fetch_add(1, Ordering::AcqRel);
            return TokenLookup::Join(slot.clone());
        }

        if let Some(account) = guard
            .items
            .iter()
            .find(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
            .cloned()
        {
            return TokenLookup::Account {
                account,
                observed_version: guard.credential_version(key),
                observed_persisted_revision: guard.persisted_revision(key),
            };
        }

        TokenLookup::Missing
    }

    /// 从钥匙串读取凭据后立即核对持久化最新账号记录与代次，防止跨实例切换认证方式时误把 OAuth JSON 当令牌返回。
    fn read_and_validate_secret(
        &self,
        account: &HostingAccount,
        key: &str,
        observed_version: u64,
    ) -> SecretReadStatus {
        let secret = match self
            .secrets
            .read_password(&account.keychain_service(), &account.id)
        {
            Ok(secret) => secret,
            Err(_) => return SecretReadStatus::Missing,
        };

        // 若本地记录仍为 PAT 但钥匙串已出现 OAuth JSON，先失效缓存再同步持久化，关闭原子重命名窗口的泄露风险。
        let suspicious_pat_oauth_json = account.authentication
            == HostingAuthentication::PersonalAccessToken
            && secret.as_deref().is_some_and(is_encoded_oauth_token_json);

        if suspicious_pat_oauth_json {
            self.secrets
                .invalidate_cached_password(&account.keychain_service(), &account.id);
        }

        // 读钥匙串之后立即同步持久化，确保认证方式切换或修订号推进反映到当前代次。
        let _ = self.sync_and_notify_if_changed();

        let guard = self.state.lock().expect("hosting accounts lock poisoned");

        let Some(latest_account) = guard.items.iter().find(|item| item.id == account.id) else {
            return SecretReadStatus::Missing;
        };

        if suspicious_pat_oauth_json
            && latest_account.authentication != HostingAuthentication::PersonalAccessToken
        {
            return SecretReadStatus::Retry;
        }

        if guard.credential_version(key) != observed_version {
            return SecretReadStatus::Retry;
        }

        match secret {
            Some(value) => SecretReadStatus::Valid(value),
            None => SecretReadStatus::Missing,
        }
    }

    /// 核对持久化与代次一致后加入已有续期槽，或登记新槽并派发后台续期任务。
    fn acquire_or_spawn_renewal(
        self: &Arc<Self>,
        account: &HostingAccount,
        key: &str,
        observed_version: u64,
        observed_persisted_revision: u64,
        observed_secret: String,
        refresh_token: String,
    ) -> SlotAcquisition {
        let _ = self.sync_and_notify_if_changed();

        enum PendingSpawn {
            Removed,
            Retry,
            Join(RenewalSlot),
            Leader {
                slot: RenewalSlot,
                tx: watch::Sender<Option<Result<Option<String>, HostingError>>>,
            },
        }

        let decision = {
            let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

            if !guard.has_account(&account.id) {
                PendingSpawn::Removed
            } else if guard.credential_version(key) != observed_version {
                PendingSpawn::Retry
            } else if let Some(slot) = guard.renewals.get(key) {
                slot.active_waiters.fetch_add(1, Ordering::AcqRel);
                PendingSpawn::Join(slot.clone())
            } else {
                let generation = guard.allocate_generation();
                let (tx, rx) = watch::channel(None);
                let slot = RenewalSlot {
                    generation,
                    rx,
                    active_waiters: Arc::new(AtomicUsize::new(1)),
                    superseded_by_fresh_credential: Arc::new(AtomicBool::new(false)),
                    renewal_cancel: CancelToken::new(),
                };

                guard.renewals.insert(key.to_owned(), slot.clone());
                PendingSpawn::Leader { slot, tx }
            }
        };

        match decision {
            PendingSpawn::Removed => SlotAcquisition::Removed,
            PendingSpawn::Retry => SlotAcquisition::Retry,
            PendingSpawn::Join(slot) => SlotAcquisition::Slot(slot),

            PendingSpawn::Leader { slot, tx } => {
                let engine_for_task = Arc::clone(self);
                let account_for_task = account.clone();
                let key_for_task = key.to_owned();
                let generation = slot.generation;
                let active_waiters = Arc::clone(&slot.active_waiters);
                let superseded_by_fresh = Arc::clone(&slot.superseded_by_fresh_credential);
                let renewal_cancel = slot.renewal_cancel.clone();

                runtime::spawn(async move {
                    let outcome = engine_for_task
                        .run_renewal(
                            account_for_task,
                            key_for_task,
                            refresh_token,
                            generation,
                            observed_version,
                            observed_persisted_revision,
                            observed_secret,
                            active_waiters,
                            superseded_by_fresh,
                            renewal_cancel,
                        )
                        .await;

                    let _ = tx.send(Some(outcome));
                });

                SlotAcquisition::Slot(slot)
            }
        }
    }

    /// 为指定账号创建 `HostingClient`；账号不存在、缺少凭据或凭据不可用时返回 `None`。
    pub fn client_for_account(self: &Arc<Self>, account_id: &str) -> Option<HostingClient> {
        let key = account_id.to_ascii_uppercase();

        let account = loop {
            let _ = self.sync_and_notify_if_changed();

            // 仅读取账号快照与凭据代次，避免触碰在途续期槽的 `active_waiters` 引用计数。
            let (account, observed_version) = {
                let guard = self.state.lock().expect("hosting accounts lock poisoned");

                let account = guard
                    .items
                    .iter()
                    .find(|item| uuid_eq_ignore_ascii_case(&item.id, account_id))
                    .cloned()?;

                (account, guard.credential_version(&key))
            };

            match self.read_and_validate_secret(&account, &key, observed_version) {
                SecretReadStatus::Retry => continue,
                SecretReadStatus::Missing => return None,
                SecretReadStatus::Valid(secret) => {
                    if matches!(
                        evaluate_stored_token(account.authentication, secret, (self.clock)()),
                        TokenEval::Invalid
                    ) {
                        return None;
                    }

                    break account;
                }
            }
        };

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

    /// 执行单次续期并在跨实例目录锁内核对一致性条件，保护已轮换新令牌不因等待方取消而丢失，且落盘失败时不污染内存态。
    #[allow(clippy::too_many_arguments)]
    async fn run_renewal(
        self: Arc<Self>,
        account: HostingAccount,
        key: String,
        refresh_token: String,
        generation: u64,
        expected_credential_version: u64,
        observed_persisted_revision: u64,
        observed_secret: String,
        active_waiters: Arc<AtomicUsize>,
        superseded_by_fresh: Arc<AtomicBool>,
        cancel: CancelToken,
    ) -> Result<Option<String>, HostingError> {
        let renew_result = self
            .renewer
            .renew(account.instance.clone(), refresh_token, cancel.clone())
            .await;

        let (disposition, should_notify, stale_cache_keys, cancelled_slots) = {
            let _write_guard = self
                .credential_write_lock
                .lock()
                .expect("credential write lock poisoned");

            let (pre_is_current_gen, pre_version_matches) = {
                let guard = self.state.lock().expect("hosting accounts lock poisoned");

                (
                    guard
                        .renewals
                        .get(&key)
                        .is_some_and(|slot| slot.generation == generation),
                    guard.credential_version(&key) == expected_credential_version,
                )
            };

            let tx_ctx = RefCell::new(RenewalTransactionContext {
                latest_records: None,
                disposition: None,
                rotated_secret: false,
                marked_reauth: false,
            });

            let mut metadata_changed = false;
            let mut stale_cache_keys = Vec::new();
            let mut cancelled_slots = Vec::new();

            let status = self.persistence.try_update_data_with_settle(
                Self::KEY,
                true,
                &mut |entry| {
                    let mut ctx = tx_ctx.borrow_mut();

                    self.evaluate_renewal_in_transaction(
                        entry,
                        &account,
                        pre_is_current_gen,
                        pre_version_matches,
                        observed_persisted_revision,
                        &observed_secret,
                        &renew_result,
                        &cancel,
                        &mut ctx,
                    )
                },
                &mut |settled_status| {
                    let mut ctx = tx_ctx.borrow_mut();

                    // 仍在跨实例 `.storage.lock` 内推进本地代次并同步内存记录，确保续期写回与并发读写严格有序。
                    let mut guard = self.state.lock().expect("hosting accounts lock poisoned");

                    if guard
                        .renewals
                        .get(&key)
                        .is_some_and(|slot| slot.generation == generation)
                    {
                        guard.renewals.remove(&key);
                    }

                    // 仅在持久化成功或无变更时同步内存表；写盘失败时禁止把未落盘的 `latest_records` 写进内存。
                    if matches!(
                        settled_status,
                        DataUpdateStatus::Persisted | DataUpdateStatus::Unchanged
                    ) && let Some(records) = ctx.latest_records.take()
                    {
                        let synced = guard.sync_records(records);
                        metadata_changed = synced.changed;
                        stale_cache_keys = synced.stale_cache_keys;
                        cancelled_slots.extend(synced.cancelled_slots);
                    }

                    if ctx.rotated_secret {
                        // 新凭据已落盘钥匙串，推进代次使续期前读取旧令牌的迟到请求重读新凭据而非重复续期。
                        guard.bump_credential_version(&key);
                    }
                },
            );

            let tx_ctx = tx_ctx.into_inner();

            let final_disposition = match status {
                DataUpdateStatus::Protected => WritebackDisposition::Applied(Err(
                    HostingError::Incompatible("corrupted hosting accounts".to_owned()),
                )),

                DataUpdateStatus::WriteFailed | DataUpdateStatus::Conflict
                    if !tx_ctx.rotated_secret =>
                {
                    match renew_result {
                        Err(err) => WritebackDisposition::Applied(Err(err)),
                        Ok(_) => WritebackDisposition::Applied(Err(HostingError::Incompatible(
                            "failed to persist hosting accounts".to_owned(),
                        ))),
                    }
                }

                DataUpdateStatus::WriteFailed
                | DataUpdateStatus::Conflict
                | DataUpdateStatus::Persisted
                | DataUpdateStatus::Unchanged => tx_ctx
                    .disposition
                    .unwrap_or(WritebackDisposition::StaleKeepCurrent),
            };

            let notify =
                metadata_changed || (status == DataUpdateStatus::Persisted && tx_ctx.marked_reauth);
            (final_disposition, notify, stale_cache_keys, cancelled_slots)
        };

        for slot in cancelled_slots {
            slot.cancel_as_superseded();
        }

        self.invalidate_secret_caches(&stale_cache_keys);

        if should_notify {
            self.notify_changed();
        }

        match disposition {
            WritebackDisposition::StaleRemoved => Ok(None),

            WritebackDisposition::StaleKeepCurrent => {
                // 仅当旧续期是被有效新凭据替换且仍有活跃等待方（或未被取消）时，才重读最新凭据交回等待方；
                // 若是因凭据回滚故障或全员取消而终止，直接返回 `Cancelled`，绝不重读未回滚脏凭据。
                if active_waiters.load(Ordering::Acquire) == 0
                    || (cancel.is_cancelled() && !superseded_by_fresh.load(Ordering::Acquire))
                {
                    Err(HostingError::Cancelled)
                } else {
                    self.token_for_account(&account.id, CancelToken::new())
                        .await
                }
            }

            WritebackDisposition::Applied(result) => result,
        }
    }

    /// 在 `try_update_data` 持久化写锁事务内校验凭据不变量并决策钥匙串与磁盘账号记录更新。
    #[allow(clippy::too_many_arguments)]
    fn evaluate_renewal_in_transaction(
        &self,
        entry: RawDataEntry<'_>,
        account: &HostingAccount,
        pre_is_current_gen: bool,
        pre_version_matches: bool,
        observed_persisted_revision: u64,
        observed_secret: &str,
        renew_result: &Result<OAuthToken, HostingError>,
        cancel: &CancelToken,
        tx_ctx: &mut RenewalTransactionContext,
    ) -> DataMutationDecision {
        let mut records = match decode_persisted_records(entry) {
            DecodedLoad::Missing => Vec::new(),
            DecodedLoad::Valid(records) => records,
            DecodedLoad::Corrupted => return DataMutationDecision::ProtectCorrupted,
        };

        let Some(pos) = records
            .iter()
            .position(|item| uuid_eq_ignore_ascii_case(&item.id, &account.id))
        else {
            tx_ctx.latest_records = Some(records);
            tx_ctx.disposition = Some(WritebackDisposition::StaleRemoved);
            return DataMutationDecision::Unchanged;
        };

        let target = &records[pos];
        let metadata_matches = target.authentication == account.authentication
            && target.instance == account.instance
            && target.username == account.username;
        let revision_matches = target.credential_revision == observed_persisted_revision;

        // 代次、元数据或修订号已不匹配时立即短路，避免在凭据回滚失败后多余读盘重新填充已失效的本地凭据缓存。
        if !pre_version_matches || !metadata_matches || !revision_matches {
            tx_ctx.latest_records = Some(records);
            tx_ctx.disposition = Some(WritebackDisposition::StaleKeepCurrent);
            return DataMutationDecision::Unchanged;
        }

        // 核对真实钥匙串值前先显式使进程内缓存失效，并通过 `read_password` 区分缺失与底层读取故障。
        let service = account.keychain_service();
        self.secrets
            .invalidate_cached_password(&service, &account.id);
        let secret_matches = match self.secrets.read_password(&service, &account.id) {
            Ok(current) => current.as_deref() == Some(observed_secret),
            Err(_) => false,
        };

        if !secret_matches {
            tx_ctx.latest_records = Some(records);
            tx_ctx.disposition = Some(WritebackDisposition::StaleKeepCurrent);
            return DataMutationDecision::Unchanged;
        }

        match renew_result {
            // 服务端已轮换出新刷新令牌时，即使最后等待方在写回前取消退出，也必须落盘保活新令牌。
            Ok(new_token) => {
                self.apply_rotated_token_in_tx(account, pos, new_token, records, tx_ctx)
            }

            Err(HostingError::Unauthorized(message)) => {
                if !pre_is_current_gen || cancel.is_cancelled() {
                    tx_ctx.latest_records = Some(records);
                    tx_ctx.disposition =
                        Some(WritebackDisposition::Applied(Err(HostingError::Cancelled)));
                    return DataMutationDecision::Unchanged;
                }

                if !records[pos].needs_reauthentication {
                    records[pos].needs_reauthentication = true;

                    if let Ok(bytes) = serde_json::to_vec(&records) {
                        tx_ctx.marked_reauth = true;
                        tx_ctx.latest_records = Some(records);
                        tx_ctx.disposition = Some(WritebackDisposition::Applied(Err(
                            HostingError::Unauthorized(message.clone()),
                        )));
                        return DataMutationDecision::Write(bytes);
                    }
                }

                tx_ctx.latest_records = Some(records);
                tx_ctx.disposition = Some(WritebackDisposition::Applied(Err(
                    HostingError::Unauthorized(message.clone()),
                )));
                DataMutationDecision::Unchanged
            }

            // 网络不可达或服务端临时异常等错误原样上抛，不标记需要重新认证。
            Err(err) => {
                tx_ctx.latest_records = Some(records);
                tx_ctx.disposition = Some(WritebackDisposition::Applied(Err(err.clone())));
                DataMutationDecision::Unchanged
            }
        }
    }

    /// 在事务内编码并写入轮换后的新 OAuth 令牌，重置重认证标志并推进持久化修订号。
    fn apply_rotated_token_in_tx(
        &self,
        account: &HostingAccount,
        pos: usize,
        new_token: &OAuthToken,
        mut records: Vec<PersistedHostingAccount>,
        tx_ctx: &mut RenewalTransactionContext,
    ) -> DataMutationDecision {
        let encoded = match encode_oauth_token(new_token) {
            Ok(encoded) => encoded,

            Err(err) => {
                tx_ctx.latest_records = Some(records);
                tx_ctx.disposition = Some(WritebackDisposition::Applied(Err(
                    HostingError::Incompatible(err.to_string()),
                )));
                return DataMutationDecision::Unchanged;
            }
        };

        if let Err(err) =
            self.secrets
                .set_password(&encoded, &account.keychain_service(), &account.id)
        {
            tx_ctx.latest_records = Some(records);
            tx_ctx.disposition = Some(WritebackDisposition::Applied(Err(
                HostingError::Incompatible(err.to_string()),
            )));
            return DataMutationDecision::Unchanged;
        }

        tx_ctx.rotated_secret = true;
        records[pos].needs_reauthentication = false;
        records[pos].credential_revision = records[pos].credential_revision.saturating_add(1);
        tx_ctx.disposition = Some(WritebackDisposition::Applied(Ok(Some(
            new_token.access_token.clone(),
        ))));

        if let Ok(bytes) = serde_json::to_vec(&records) {
            tx_ctx.latest_records = Some(records);
            DataMutationDecision::Write(bytes)
        } else {
            tx_ctx.latest_records = Some(records);
            DataMutationDecision::Unchanged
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

    /// 从持久化端口按纯只读三态规则加载待清理旧凭据墓碑列表，绝不触发写锁或目录预建。
    fn load_pending_removals(
        persistence: &dyn PersistencePort,
    ) -> DecodedLoad<Vec<PendingCredentialRemoval>> {
        match persistence.data_load_state(Self::PENDING_REMOVALS_KEY) {
            DataLoadState::Missing => DecodedLoad::Missing,

            DataLoadState::Bytes(bytes) => {
                match serde_json::from_slice::<Vec<PendingCredentialRemoval>>(&bytes) {
                    Ok(records) => DecodedLoad::Valid(records),
                    Err(_) => DecodedLoad::Corrupted,
                }
            }

            DataLoadState::Unusable => DecodedLoad::Corrupted,
        }
    }

    /// 从持久化端口按纯只读三态规则加载账号记录列表，绝不触发写锁或目录预建。
    fn load_persisted_records(
        persistence: &dyn PersistencePort,
    ) -> DecodedLoad<Vec<PersistedHostingAccount>> {
        match persistence.data_load_state(Self::KEY) {
            DataLoadState::Missing => DecodedLoad::Missing,

            DataLoadState::Bytes(bytes) => {
                match serde_json::from_slice::<Vec<PersistedHostingAccount>>(&bytes) {
                    Ok(records) => DecodedLoad::Valid(records),
                    Err(_) => DecodedLoad::Corrupted,
                }
            }

            DataLoadState::Unusable => DecodedLoad::Corrupted,
        }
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

    /// 显式重新认证的目标账号在认证期间已被删除，拒绝复活已删账号。
    AccountRemoved,

    /// 读取或写入安全凭据存储失败。
    SecretStore(SecretStoreError),

    /// 元数据落盘失败后，回滚已写入的安全凭据本身也失败。
    SecretRollbackFailed(SecretStoreError),

    /// `hosting-accounts.json` 载荷损坏或分桶不可用，已保护原文件且未触碰钥匙串。
    CorruptedStorage,

    /// 目录锁或持久化文件写入失败（已写入的凭据已完成回滚）。
    StorageWriteFailed,
}

impl fmt::Display for HostingAccountSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hosting(err) => err.fmt(formatter),

            Self::ExistingAccount => {
                formatter.write_str("an account with this username already exists on this instance")
            }

            Self::AccountRemoved => {
                formatter.write_str("the account being re-authenticated was removed")
            }

            Self::SecretStore(err) => err.fmt(formatter),

            Self::SecretRollbackFailed(err) => {
                write!(formatter, "failed to roll back credential: {err}")
            }

            Self::CorruptedStorage => formatter.write_str("corrupted hosting accounts storage"),

            Self::StorageWriteFailed => formatter.write_str("failed to persist hosting accounts"),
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

impl From<HostingAccountStoreError> for HostingAccountSaveError {
    fn from(error: HostingAccountStoreError) -> Self {
        match error {
            HostingAccountStoreError::SecretStore(err) => Self::SecretStore(err),
            HostingAccountStoreError::SecretRollbackFailed(err) => Self::SecretRollbackFailed(err),
            HostingAccountStoreError::CredentialCleanupFailed(err) => Self::SecretStore(err),
            HostingAccountStoreError::Conflict => Self::StorageWriteFailed,
            HostingAccountStoreError::CorruptedStorage => Self::CorruptedStorage,
            HostingAccountStoreError::StorageWriteFailed => Self::StorageWriteFailed,
        }
    }
}

/// 上报安全凭据补偿回滚或清理失败的脱敏诊断日志，严禁记录任何令牌内容。
fn emit_credential_store_failure(operation: &str, error: SecretStoreError, account_id: &str) {
    let reason = match error {
        SecretStoreError::UnsupportedItem => "unsupported_item".to_owned(),
        SecretStoreError::Exit(code) => format!("exit_{code}"),
    };

    emit_diagnostic(
        HOSTING_ACCOUNTS_DIAGNOSTIC_CATEGORY,
        DiagnosticLevel::Error,
        "托管账号安全凭据补偿或清理失败",
        &[
            DiagnosticEntry {
                label: "operation".to_owned(),
                value: DiagnosticField::Public(operation.to_owned()),
            },
            DiagnosticEntry {
                label: "reason".to_owned(),
                value: DiagnosticField::Public(reason),
            },
            DiagnosticEntry {
                label: "accountId".to_owned(),
                value: DiagnosticField::Private(account_id.to_owned()),
            },
        ],
    );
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

        let client = HostingClient::with_static_token(
            instance.clone(),
            token.to_owned(),
            Arc::clone(self.accounts.runtime()),
        );

        let user = client.current_user(cancel.clone()).await?;

        if cancel.is_cancelled() {
            return Err(HostingAccountSaveError::Hosting(HostingError::Cancelled));
        }

        self.accounts.save_token_internal(
            &user,
            &instance,
            HostingAuthentication::PersonalAccessToken,
            token,
            Some(reauthenticating_id),
        )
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

        self.accounts.save_oauth_token_checked(
            &user,
            &instance,
            HostingAuthentication::Password,
            &token,
            reauthenticating_id,
        )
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

        self.accounts.save_oauth_token_checked(
            &user,
            &instance,
            HostingAuthentication::OAuth,
            &token,
            reauthenticating_id,
        )
    }
}

/// 账号或续期槽查找结果。
enum TokenLookup {
    /// 复用已经在途的共享续期槽。
    Join(RenewalSlot),

    /// 命中账号记录及捕获的代次与修订号快照。
    Account {
        /// 当前账号快照。
        account: HostingAccount,

        /// 捕获的凭据代次。
        observed_version: u64,

        /// 捕获的持久化修订号。
        observed_persisted_revision: u64,
    },

    /// 账号不存在。
    Missing,
}

/// 钥匙串凭据读取与持久化同步后的有效性状态。
enum SecretReadStatus {
    /// 账号有效且代次一致，成功读到原始凭据文本。
    Valid(String),

    /// 账号已删除或钥匙串条目缺失。
    Missing,

    /// 读取期间凭据代次已变更，需要重新按最新账号状态重试。
    Retry,
}

/// 读取到钥匙串文本后的令牌评估结果。
enum TokenEval {
    /// 令牌可直接用作访问令牌。
    Usable(String),

    /// 令牌损坏或无效，无法使用。
    Invalid,

    /// 令牌已接近或超过有效期且含刷新令牌，需要走续期流程。
    NeedsRefresh(String),
}

/// 续期槽登记决策。
enum SlotAcquisition {
    /// 账号已被删除。
    Removed,

    /// 登记前代次变化，需重头重试。
    Retry,

    /// 成功加入或建立续期槽。
    Slot(RenewalSlot),
}

/// 续期写回后的最终处置结果。
enum WritebackDisposition {
    /// 与并发修改冲突或非当前有效状态，需重读最新令牌。
    StaleKeepCurrent,

    /// 账号已被删除。
    StaleRemoved,

    /// 已生成本次调用的最终返回结果。
    Applied(Result<Option<String>, HostingError>),
}

/// 持久化写锁事务内收集的续期写回上下文。
struct RenewalTransactionContext {
    /// 最新账号记录列表（仅当持久化成功或无变更时同步进内存）。
    latest_records: Option<Vec<PersistedHostingAccount>>,

    /// 事务内决定的写回处置。
    disposition: Option<WritebackDisposition>,

    /// 是否已向钥匙串写入轮换后的新令牌。
    rotated_secret: bool,

    /// 是否在本轮标记了 `needs_reauthentication = true`。
    marked_reauth: bool,
}

/// 判断从钥匙串读出的字符串是否符合编码后的 `OAuthToken` JSON 格式。
fn is_encoded_oauth_token_json(secret: &str) -> bool {
    secret.trim_start().starts_with('{') && decode_oauth_token(secret).is_ok()
}

/// 根据账号认证方式与当前时间评估从钥匙串读出的令牌内容。
fn evaluate_stored_token(
    authentication: HostingAuthentication,
    observed_secret: String,
    now_secs: f64,
) -> TokenEval {
    let token = match authentication {
        HostingAuthentication::PersonalAccessToken => {
            // 严禁把尚未切换完成的 OAuth JSON（内含 `refresh_token`）当作明文 PAT 返回。
            if is_encoded_oauth_token_json(&observed_secret) {
                return TokenEval::Invalid;
            }

            return TokenEval::Usable(observed_secret);
        }

        HostingAuthentication::OAuth => match decode_oauth_token(&observed_secret) {
            Ok(parsed) => parsed,

            // GitHub OAuth 兼容旧版直接保存在钥匙串中的纯文本令牌。
            Err(_) => return TokenEval::Usable(observed_secret),
        },

        HostingAuthentication::Password => match decode_oauth_token(&observed_secret) {
            Ok(parsed) => parsed,

            // GitLab 密码登录令牌无法解码 JSON 时视为损坏，返回无效。
            Err(_) => return TokenEval::Invalid,
        },
    };

    if !token.needs_refresh_at(now_secs) {
        return TokenEval::Usable(token.access_token);
    }

    match token.refresh_token {
        Some(refresh_token) => TokenEval::NeedsRefresh(refresh_token),
        None => TokenEval::Usable(token.access_token),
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
