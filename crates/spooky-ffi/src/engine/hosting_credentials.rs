//! 托管账号存储、OAuth 串行续期、认证编排与 Git 凭据匹配引擎的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use spooky_core::engine::credentials::{
    AccountGitCredentialsEngine, PullRequestAssociation, PullRequestAssociationError,
    PullRequestAssociations, PullRequestServices, PullRequestTarget,
};
use spooky_core::engine::hosting_accounts::{
    ClockFn, DefaultOAuthRenewer, HostingAccount, HostingAccountAuthService,
    HostingAccountSaveError, HostingAccountStoreError, HostingAccountsEngine, OAuthRenewer,
    PendingCredentialRemoval, parse_gitlab_instance, project_path_for_remote, remote_web_url,
};
use spooky_core::engine::ports::{PersistencePort, SecretStorePort};
use spooky_core::hosting::{DeviceFlowSleeper, HostingError, OAuthToken};
use spooky_core::runtime::CancelToken;
use tokio::sync::oneshot;

use crate::git::FfiGitRuntime;
use crate::hosting::{
    FfiDeviceAuthorization, FfiDeviceFlowSleeper, FfiDeviceFlowSleeperAdapter,
    FfiHostingAuthentication, FfiHostingClient, FfiHostingError, FfiHostingInstance,
    FfiHostingRuntime, FfiHostingService, FfiHostingUser, FfiOAuthToken,
};
use crate::runtime::FfiCancelToken;
use crate::ssh::FfiSshRuntime;

use super::{
    FfiEngineRepositoryLocation, FfiFilePersistence, FfiPersistenceAdapter,
    FfiPersistenceDisposition, FfiPersistencePort, FfiSecretStoreAdapter, FfiSecretStoreError,
    FfiSecretStorePort, take_sender,
};

/// 远端 PR / MR 手动关联写入错误的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Error)]
pub enum FfiPullRequestAssociationError {
    /// 磁盘分桶或业务 JSON 载荷损坏 / 类型不兼容，已保护原文件。
    CorruptedData,

    /// 提交携带的表单观察基准已过期。
    StaleBaseline,

    /// 该远端的离线待重放操作与磁盘最新状态冲突或目标账号已失效。
    ReplayConflict,

    /// 目标关联指向的托管账号不存在或已被移除。
    InvalidAccount,

    /// 持久化写入或序列化失败。
    WriteFailed,
}

impl fmt::Display for FfiPullRequestAssociationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        PullRequestAssociationError::from(*self).fmt(formatter)
    }
}

impl std::error::Error for FfiPullRequestAssociationError {}

impl From<PullRequestAssociationError> for FfiPullRequestAssociationError {
    fn from(error: PullRequestAssociationError) -> Self {
        match error {
            PullRequestAssociationError::CorruptedData => Self::CorruptedData,
            PullRequestAssociationError::StaleBaseline => Self::StaleBaseline,
            PullRequestAssociationError::ReplayConflict => Self::ReplayConflict,
            PullRequestAssociationError::InvalidAccount => Self::InvalidAccount,
            PullRequestAssociationError::WriteFailed => Self::WriteFailed,
        }
    }
}

impl From<FfiPullRequestAssociationError> for PullRequestAssociationError {
    fn from(error: FfiPullRequestAssociationError) -> Self {
        match error {
            FfiPullRequestAssociationError::CorruptedData => Self::CorruptedData,
            FfiPullRequestAssociationError::StaleBaseline => Self::StaleBaseline,
            FfiPullRequestAssociationError::ReplayConflict => Self::ReplayConflict,
            FfiPullRequestAssociationError::InvalidAccount => Self::InvalidAccount,
            FfiPullRequestAssociationError::WriteFailed => Self::WriteFailed,
        }
    }
}

/// 宿主时钟回调接口（便于在 Swift 侧注入可控时钟）。
#[uniffi::export(callback_interface)]
pub trait FfiEngineClock: Send + Sync {
    /// 返回当前 Unix 时间戳（秒）。
    fn now_epoch_secs(&self) -> f64;
}

/// 已登录托管账号的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiHostingAccount {
    /// 账号稳定大写 UUID。
    pub id: String,

    /// 账号所在的托管实例。
    pub instance: FfiHostingInstance,

    /// 托管服务用户名。
    pub username: String,

    /// 托管服务显示名。
    pub name: Option<String>,

    /// 认证方式。
    pub authentication: FfiHostingAuthentication,

    /// 令牌是否已被拒绝并需要重新认证。
    pub needs_reauthentication: bool,

    /// 跨实例凭据轮换单调修订号。
    pub credential_revision: u64,
}

impl From<HostingAccount> for FfiHostingAccount {
    fn from(account: HostingAccount) -> Self {
        Self {
            id: account.id,
            instance: account.instance.into(),
            username: account.username,
            name: account.name,
            authentication: account.authentication.into(),
            needs_reauthentication: account.needs_reauthentication,
            credential_revision: account.credential_revision,
        }
    }
}

impl From<FfiHostingAccount> for HostingAccount {
    fn from(account: FfiHostingAccount) -> Self {
        Self {
            id: account.id,
            instance: account.instance.into(),
            username: account.username,
            name: account.name,
            authentication: account.authentication.into(),
            needs_reauthentication: account.needs_reauthentication,
            credential_revision: account.credential_revision,
        }
    }
}

/// 待清理钥匙串旧凭据墓碑记录的 FFI 表示（绝不携带令牌内容）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPendingCredentialRemoval {
    /// 待清理钥匙串凭据的旧账号标识。
    pub id: String,

    /// 所属托管服务实例。
    pub instance: FfiHostingInstance,

    /// 原账号用户名。
    pub username: String,
}

impl From<PendingCredentialRemoval> for FfiPendingCredentialRemoval {
    fn from(removal: PendingCredentialRemoval) -> Self {
        Self {
            id: removal.id,
            instance: removal.instance.into(),
            username: removal.username,
        }
    }
}

/// 托管账号持久化与凭据存储操作错误的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiHostingAccountStoreError {
    /// 读取或写入安全凭据存储失败。
    SecretStore {
        /// 底层凭据存储错误。
        error: FfiSecretStoreError,
    },

    /// 元数据落盘失败后，回滚已写入的安全凭据本身也失败。
    SecretRollbackFailed {
        /// 回滚凭据时遇到的底层错误。
        error: FfiSecretStoreError,
    },

    /// 账号元数据已从应用移除，但清理钥匙串旧令牌失败。
    CredentialCleanupFailed {
        /// 清理钥匙串凭据时遇到的底层错误。
        error: FfiSecretStoreError,
    },

    /// 目标账号已被并发删除或重新登录轮换凭据，基于过期快照的删除已被拒绝。
    Conflict,

    /// `hosting-accounts.json` 载荷损坏或分桶不可用，已保护原文件且未触碰钥匙串。
    CorruptedStorage,

    /// 目录锁或持久化文件写入失败（已写入的凭据已完成回滚）。
    StorageWriteFailed,
}

impl fmt::Display for FfiHostingAccountStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecretStore { error } => error.fmt(formatter),

            Self::SecretRollbackFailed { error } => {
                write!(formatter, "failed to roll back credential: {error}")
            }

            Self::CredentialCleanupFailed { error } => {
                write!(
                    formatter,
                    "failed to remove old credential from keychain: {error}"
                )
            }

            Self::Conflict => HostingAccountStoreError::Conflict.fmt(formatter),

            Self::CorruptedStorage => HostingAccountStoreError::CorruptedStorage.fmt(formatter),

            Self::StorageWriteFailed => HostingAccountStoreError::StorageWriteFailed.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiHostingAccountStoreError {}

impl From<HostingAccountStoreError> for FfiHostingAccountStoreError {
    fn from(error: HostingAccountStoreError) -> Self {
        match error {
            HostingAccountStoreError::SecretStore(err) => Self::SecretStore { error: err.into() },

            HostingAccountStoreError::SecretRollbackFailed(err) => {
                Self::SecretRollbackFailed { error: err.into() }
            }

            HostingAccountStoreError::CredentialCleanupFailed(err) => {
                Self::CredentialCleanupFailed { error: err.into() }
            }

            HostingAccountStoreError::Conflict => Self::Conflict,

            HostingAccountStoreError::CorruptedStorage => Self::CorruptedStorage,

            HostingAccountStoreError::StorageWriteFailed => Self::StorageWriteFailed,
        }
    }
}

/// 保存托管账号校验或持久化错误的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Error)]
pub enum FfiHostingAccountSaveError {
    /// 托管 API 或认证协议错误（含取消、不同用户等）。
    Hosting {
        /// 底层托管错误详情。
        error: FfiHostingError,
    },

    /// 同一实例上已存在同名账号。
    ExistingAccount,

    /// 显式重新认证的目标账号在认证期间已被删除。
    AccountRemoved,

    /// 读取或写入安全凭据存储失败。
    SecretStore {
        /// 底层凭据存储错误。
        error: FfiSecretStoreError,
    },

    /// 元数据落盘失败后，回滚已写入的安全凭据本身也失败。
    SecretRollbackFailed {
        /// 回滚凭据时遇到的底层错误。
        error: FfiSecretStoreError,
    },

    /// `hosting-accounts.json` 载荷损坏或分桶不可用，已保护原文件且未触碰钥匙串。
    CorruptedStorage,

    /// 目录锁或持久化文件写入失败（已写入的凭据已完成回滚）。
    StorageWriteFailed,
}

impl fmt::Display for FfiHostingAccountSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hosting { error } => error.fmt(formatter),
            Self::ExistingAccount => HostingAccountSaveError::ExistingAccount.fmt(formatter),
            Self::AccountRemoved => HostingAccountSaveError::AccountRemoved.fmt(formatter),
            Self::SecretStore { error } => error.fmt(formatter),

            Self::SecretRollbackFailed { error } => {
                write!(formatter, "failed to roll back credential: {error}")
            }

            Self::CorruptedStorage => HostingAccountSaveError::CorruptedStorage.fmt(formatter),

            Self::StorageWriteFailed => HostingAccountSaveError::StorageWriteFailed.fmt(formatter),
        }
    }
}

impl std::error::Error for FfiHostingAccountSaveError {}

impl From<HostingAccountSaveError> for FfiHostingAccountSaveError {
    fn from(error: HostingAccountSaveError) -> Self {
        match error {
            HostingAccountSaveError::Hosting(err) => Self::Hosting { error: err.into() },
            HostingAccountSaveError::ExistingAccount => Self::ExistingAccount,
            HostingAccountSaveError::AccountRemoved => Self::AccountRemoved,
            HostingAccountSaveError::SecretStore(err) => Self::SecretStore { error: err.into() },

            HostingAccountSaveError::SecretRollbackFailed(err) => {
                Self::SecretRollbackFailed { error: err.into() }
            }

            HostingAccountSaveError::CorruptedStorage => Self::CorruptedStorage,

            HostingAccountSaveError::StorageWriteFailed => Self::StorageWriteFailed,
        }
    }
}

/// 宿主 OAuth 续期回调的幂等响应器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiOAuthRenewResponder {
    /// 一次性应答发送端。
    sender: Mutex<Option<oneshot::Sender<Result<OAuthToken, HostingError>>>>,
}

#[uniffi::export]
impl FfiOAuthRenewResponder {
    /// 回传续期得到的新 OAuth 令牌。
    pub fn succeed(&self, token: FfiOAuthToken) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Ok(token.into()));
        }
    }

    /// 回传续期失败错误。
    pub fn fail(&self, error: FfiHostingError) {
        if let Some(tx) = take_sender(&self.sender) {
            let _ = tx.send(Err(error.into()));
        }
    }
}

/// 宿主侧实现的异步 OAuth 令牌续期器回调接口，支持按请求编号取消。
#[uniffi::export(callback_interface)]
pub trait FfiOAuthRenewer: Send + Sync {
    /// 异步刷新指定实例的刷新令牌，完成后调用 `responder.succeed` 或 `responder.fail`。
    fn renew(
        &self,
        request_id: u64,
        instance: FfiHostingInstance,
        refresh_token: String,
        responder: Arc<FfiOAuthRenewResponder>,
    );

    /// 取消对应请求编号关联的续期请求。
    fn cancel(&self, request_id: u64);
}

/// 将 `FfiOAuthRenewer` 回调适配为 `OAuthRenewer`。
pub(crate) struct FfiOAuthRenewerAdapter {
    /// 宿主提供的 OAuth 续期器。
    inner: Arc<Box<dyn FfiOAuthRenewer>>,

    /// 递增请求编号计数器。
    next_request_id: AtomicU64,
}

impl FfiOAuthRenewerAdapter {
    /// 构造适配器。
    pub(crate) fn new(inner: Box<dyn FfiOAuthRenewer>) -> Self {
        Self {
            inner: Arc::new(inner),
            next_request_id: AtomicU64::new(1),
        }
    }
}

/// 异步续期等待提前退出时兜底触发一次宿主取消回调的守卫。
struct OAuthRenewCancelGuard {
    /// 宿主续期器引用。
    inner: Arc<Box<dyn FfiOAuthRenewer>>,

    /// 目标请求编号。
    request_id: u64,

    /// 是否仍需触发取消。
    armed: bool,
}

impl OAuthRenewCancelGuard {
    /// 收到正常响应后解除取消动作。
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OAuthRenewCancelGuard {
    fn drop(&mut self) {
        if self.armed {
            self.inner.cancel(self.request_id);
        }
    }
}

impl OAuthRenewer for FfiOAuthRenewerAdapter {
    fn renew(
        &self,
        instance: spooky_core::hosting::HostingInstance,
        refresh_token: String,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let inner = Arc::clone(&self.inner);

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            let (tx, rx) = oneshot::channel();
            let responder = Arc::new(FfiOAuthRenewResponder {
                sender: Mutex::new(Some(tx)),
            });

            inner.renew(request_id, instance.into(), refresh_token, responder);

            let mut guard = OAuthRenewCancelGuard {
                inner,
                request_id,
                armed: true,
            };

            tokio::select! {
                biased;

                () = cancel.cancelled() => Err(HostingError::Cancelled),

                res = rx => {
                    guard.disarm();

                    match res {
                        Ok(result) => result,
                        Err(_) => Err(HostingError::Cancelled),
                    }
                }
            }
        })
    }
}

/// 托管账号存储与串行续期引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiHostingAccountsEngine {
    /// 底层托管账号引擎。
    inner: Arc<HostingAccountsEngine>,
}

impl FfiHostingAccountsEngine {
    /// 包装已有账号引擎句柄。
    pub(crate) fn from_inner(inner: Arc<HostingAccountsEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiHostingAccountsEngine {
    /// 独立构造托管账号引擎（支持可选自定义续期器与时钟）。
    #[uniffi::constructor]
    pub fn new(
        persistence: Box<dyn FfiPersistencePort>,
        secrets: Box<dyn FfiSecretStorePort>,
        runtime: Arc<FfiHostingRuntime>,
        github_client_id: Option<String>,
        oauth_renewer: Option<Box<dyn FfiOAuthRenewer>>,
        clock: Option<Box<dyn FfiEngineClock>>,
    ) -> Arc<Self> {
        let core_persistence: Arc<dyn PersistencePort> =
            Arc::new(FfiPersistenceAdapter::new(persistence));
        let core_secrets: Arc<dyn SecretStorePort> = Arc::new(FfiSecretStoreAdapter::new(secrets));
        let core_runtime = runtime.inner();

        let renewer: Arc<dyn OAuthRenewer> = match oauth_renewer {
            Some(custom) => Arc::new(FfiOAuthRenewerAdapter::new(custom)),
            None => Arc::new(DefaultOAuthRenewer::new(
                Arc::clone(&core_runtime),
                github_client_id,
            )),
        };

        let clock_fn: ClockFn = match clock {
            Some(custom) => Arc::new(move || custom.now_epoch_secs()),
            None => Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs_f64())
                    .unwrap_or(0.0)
            }),
        };

        Arc::new(Self {
            inner: Arc::new(HostingAccountsEngine::with_dependencies(
                core_persistence,
                core_secrets,
                core_runtime,
                renewer,
                clock_fn,
                None,
            )),
        })
    }

    /// 返回共用的 `FfiHostingRuntime`。
    pub fn runtime(&self) -> Arc<FfiHostingRuntime> {
        FfiHostingRuntime::from_inner(Arc::clone(self.inner.runtime()))
    }

    /// 返回全部已登录账号拷贝。
    pub fn items(&self) -> Vec<FfiHostingAccount> {
        self.inner.items().into_iter().map(Into::into).collect()
    }

    /// 返回元数据已移除但钥匙串旧令牌待重试清理的墓碑列表。
    pub fn pending_credential_removals(&self) -> Vec<FfiPendingCredentialRemoval> {
        self.inner
            .pending_credential_removals()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 批量重试清理全部待清理钥匙串旧凭据墓碑，返回成功清理的条数。
    pub fn retry_pending_credential_removals(&self) -> Result<u64, FfiHostingAccountStoreError> {
        self.inner
            .retry_pending_credential_removals()
            .map(|count| count as u64)
            .map_err(Into::into)
    }

    /// 按账号标识查找账号。
    pub fn account(&self, account_id: String) -> Option<FfiHostingAccount> {
        self.inner.account(&account_id).map(Into::into)
    }

    /// 返回属于指定实例的账号列表。
    pub fn accounts_on(&self, instance: FfiHostingInstance) -> Vec<FfiHostingAccount> {
        self.inner
            .accounts_on(&instance.into())
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// 返回本会话中被 Git 拒绝过令牌的账号 ID 列表。
    pub fn git_rejected_accounts(&self) -> Vec<String> {
        self.inner.git_rejected_accounts().into_iter().collect()
    }

    /// 判断指定账号是否曾被 Git 拒绝过令牌。
    pub fn is_git_token_rejected(&self, account_id: String) -> bool {
        self.inner.is_git_token_rejected(&account_id)
    }

    /// 保存校验过的令牌原文。
    pub fn save_token(
        &self,
        user: FfiHostingUser,
        instance: FfiHostingInstance,
        authentication: FfiHostingAuthentication,
        token: String,
    ) -> Result<FfiHostingAccount, FfiHostingAccountStoreError> {
        self.inner
            .save_token(
                &user.into(),
                &instance.into(),
                authentication.into(),
                &token,
            )
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 保存 OAuth 令牌结构到钥匙串并登记账号。
    pub fn save_oauth_token(
        &self,
        user: FfiHostingUser,
        instance: FfiHostingInstance,
        authentication: FfiHostingAuthentication,
        token: FfiOAuthToken,
    ) -> Result<FfiHostingAccount, FfiHostingAccountStoreError> {
        self.inner
            .save_oauth_token(
                &user.into(),
                &instance.into(),
                authentication.into(),
                &token.into(),
            )
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 移除指定账号并在同一写锁边界内删除其安全凭据；成功移除返回 `Ok(true)`，不存在返回 `Ok(false)`。
    pub fn remove(&self, account_id: String) -> Result<bool, FfiHostingAccountStoreError> {
        self.inner.remove(&account_id).map_err(Into::into)
    }

    /// 按确认时刻观察到的凭据修订号原子移除活跃账号；若账号已删除或已重新登录轮换凭据则返回 `Conflict`。
    pub fn remove_account(
        &self,
        account_id: String,
        expected_credential_revision: u64,
    ) -> Result<bool, FfiHostingAccountStoreError> {
        self.inner
            .remove_account(&account_id, expected_credential_revision)
            .map_err(Into::into)
    }

    /// 重试清理单条已授权的待清理钥匙串旧凭据墓碑；绝不触碰活跃账号凭据。
    pub fn retry_pending_credential_removal(
        &self,
        account_id: String,
    ) -> Result<bool, FfiHostingAccountStoreError> {
        self.inner
            .retry_pending_credential_removal(&account_id)
            .map_err(Into::into)
    }

    /// 标记指定账号需要重新认证。
    pub fn mark_needs_reauthentication(&self, account_id: String) {
        self.inner.mark_needs_reauthentication(&account_id);
    }

    /// 记录指定账号的令牌在 Git 操作中被拒绝。
    pub fn mark_git_token_rejected(&self, account_id: String) {
        self.inner.mark_git_token_rejected(&account_id);
    }

    /// 从持久化端口重新加载账号列表。
    pub fn reload(&self) -> Vec<FfiHostingAccount> {
        self.inner.reload().into_iter().map(Into::into).collect()
    }

    /// 异步读取账号可用访问令牌（即将过期时自动同账号串行续期）。
    pub async fn token_for_account(
        &self,
        account_id: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<Option<String>, FfiHostingError> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            engine
                .token_for_account(&account_id, cancel)
                .await
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingError::Incompatible {
                message: format!("token_for_account task failed: {error}"),
            })
        })
    }

    /// 为指定账号创建带动态续期的 `FfiHostingClient`。
    pub fn client_for_account(&self, account_id: String) -> Option<Arc<FfiHostingClient>> {
        self.inner
            .client_for_account(&account_id)
            .map(|client| FfiHostingClient::from_inner(Arc::new(client)))
    }
}

/// 托管账号无 UI 认证编排服务的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiHostingAccountAuthService {
    /// 底层认证编排服务。
    inner: Arc<HostingAccountAuthService>,
}

#[uniffi::export]
impl FfiHostingAccountAuthService {
    /// 使用账号引擎构造认证编排服务。
    #[uniffi::constructor]
    pub fn new(accounts: Arc<FfiHostingAccountsEngine>) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(HostingAccountAuthService::new(Arc::clone(&accounts.inner))),
        })
    }

    /// 校验并保存个人访问令牌账号。
    pub async fn verify_and_save_pat(
        &self,
        token: String,
        instance: FfiHostingInstance,
        reauthenticating_id: Option<String>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHostingAccount, FfiHostingAccountSaveError> {
        let service = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            service
                .verify_and_save_pat(
                    &token,
                    instance.into(),
                    reauthenticating_id.as_deref(),
                    cancel,
                )
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingAccountSaveError::Hosting {
                error: FfiHostingError::Incompatible {
                    message: format!("verify_and_save_pat task failed: {error}"),
                },
            })
        })
    }

    /// 使用 GitLab 用户名与密码换取 OAuth 令牌并保存账号。
    pub async fn sign_in_and_save_gitlab(
        &self,
        username: String,
        password: String,
        instance: FfiHostingInstance,
        reauthenticating_id: Option<String>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHostingAccount, FfiHostingAccountSaveError> {
        let service = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            service
                .sign_in_and_save_gitlab(
                    &username,
                    &password,
                    instance.into(),
                    reauthenticating_id.as_deref(),
                    cancel,
                )
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingAccountSaveError::Hosting {
                error: FfiHostingError::Incompatible {
                    message: format!("sign_in_and_save_gitlab task failed: {error}"),
                },
            })
        })
    }

    /// 启动 GitHub Device Flow 申请一次性设备验证码。
    pub async fn start_github_device_flow(
        &self,
        client_id: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiDeviceAuthorization, FfiHostingError> {
        let service = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            service
                .start_github_device_flow(&client_id, cancel)
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingError::Incompatible {
                message: format!("start_github_device_flow task failed: {error}"),
            })
        })
    }

    /// 轮询完成 GitHub Device Flow 授权、校验用户并保存账号。
    pub async fn complete_github_device_flow(
        &self,
        client_id: String,
        authorization: FfiDeviceAuthorization,
        reauthenticating_id: Option<String>,
        sleeper: Option<Box<dyn FfiDeviceFlowSleeper>>,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Result<FfiHostingAccount, FfiHostingAccountSaveError> {
        let service = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();
        let sleeper_adapter: Option<Arc<dyn DeviceFlowSleeper>> = sleeper
            .map(|s| Arc::new(FfiDeviceFlowSleeperAdapter::new(s)) as Arc<dyn DeviceFlowSleeper>);

        spooky_core::runtime::spawn(async move {
            service
                .complete_github_device_flow(
                    &client_id,
                    &authorization.into(),
                    reauthenticating_id.as_deref(),
                    sleeper_adapter,
                    cancel,
                )
                .await
                .map(Into::into)
                .map_err(Into::into)
        })
        .await
        .unwrap_or_else(|error| {
            Err(FfiHostingAccountSaveError::Hosting {
                error: FfiHostingError::Incompatible {
                    message: format!("complete_github_device_flow task failed: {error}"),
                },
            })
        })
    }
}

/// 远端手动关联记录的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPullRequestAssociation {
    /// 关联账号稳定 UUID。
    pub account: String,

    /// 可选手动项目路径。
    pub project: Option<String>,
}

impl From<PullRequestAssociation> for FfiPullRequestAssociation {
    fn from(value: PullRequestAssociation) -> Self {
        Self {
            account: value.account,
            project: value.project,
        }
    }
}

impl From<FfiPullRequestAssociation> for PullRequestAssociation {
    fn from(value: FfiPullRequestAssociation) -> Self {
        Self {
            account: value.account,
            project: value.project,
        }
    }
}

/// 远端在托管服务上匹配结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiPullRequestTarget {
    /// 已唯一确定账号与项目路径。
    Resolved {
        /// 对应账号。
        account: FfiHostingAccount,

        /// 规范项目路径。
        project: String,
    },

    /// 远端属于已知公开实例，但尚未登录账号。
    NoAccount {
        /// 所属已知托管实例。
        instance: FfiHostingInstance,
    },

    /// 同一实例有多个候选账号，需择一或手动关联。
    ChooseAccount {
        /// 候选账号列表。
        accounts: Vec<FfiHostingAccount>,

        /// 解析出的项目路径。
        project: String,
    },

    /// 远端不属于支持的托管服务或缺少手动关联。
    Unsupported,
}

impl From<PullRequestTarget> for FfiPullRequestTarget {
    fn from(target: PullRequestTarget) -> Self {
        match target {
            PullRequestTarget::Resolved { account, project } => Self::Resolved {
                account: account.into(),
                project,
            },
            PullRequestTarget::NoAccount(instance) => Self::NoAccount {
                instance: instance.into(),
            },
            PullRequestTarget::ChooseAccount { accounts, project } => Self::ChooseAccount {
                accounts: accounts.into_iter().map(Into::into).collect(),
                project,
            },
            PullRequestTarget::Unsupported => Self::Unsupported,
        }
    }
}

/// 托管账号 Git 凭据助手引擎的 UniFFI 对象。
#[derive(uniffi::Object)]
pub struct FfiAccountGitCredentialsEngine {
    /// 底层凭据助手引擎。
    inner: Arc<AccountGitCredentialsEngine>,
}

impl FfiAccountGitCredentialsEngine {
    /// 包装已有凭据引擎句柄。
    pub(crate) fn from_inner(inner: Arc<AccountGitCredentialsEngine>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl FfiAccountGitCredentialsEngine {
    /// 独立构造托管账号 Git 凭据助手引擎。
    #[uniffi::constructor]
    pub fn new(
        accounts: Arc<FfiHostingAccountsEngine>,
        persistence: Box<dyn FfiPersistencePort>,
    ) -> Arc<Self> {
        let port: Arc<dyn PersistencePort> = Arc::new(FfiPersistenceAdapter::new(persistence));

        Arc::new(Self {
            inner: Arc::new(AccountGitCredentialsEngine::new(
                Arc::clone(&accounts.inner),
                port,
                None,
            )),
        })
    }

    /// 绑定底层 `FfiGitRuntime` 与 `FfiSshRuntime` 并立即同步凭据作用域。
    pub fn bind_runtimes(
        &self,
        git_runtime: Option<Arc<FfiGitRuntime>>,
        ssh_runtime: Option<Arc<FfiSshRuntime>>,
    ) {
        self.inner.bind_runtimes(
            git_runtime.map(|rt| rt.inner()),
            ssh_runtime.map(|rt| rt.inner()),
        );
    }

    /// 重新计算并同步凭据作用域，同时在磁盘载荷完好时清理挂起的远端关联冲突。
    pub fn reload(&self) -> Vec<String> {
        self.inner.reload()
    }

    /// 仅重新计算并同步凭据作用域，不清理任何挂起的远端关联冲突。
    pub fn reload_scopes_only(&self) -> Vec<String> {
        self.inner.reload_scopes_only()
    }

    /// 返回当前生效的 HTTPS 凭据作用域列表。
    pub fn scopes(&self) -> Vec<String> {
        self.inner.scopes()
    }

    /// 设置或删除指定远端地址的手动关联并同步作用域。
    pub fn set_association(
        &self,
        association: Option<FfiPullRequestAssociation>,
        remote_url: String,
    ) -> Result<FfiPersistenceDisposition, FfiPullRequestAssociationError> {
        self.inner
            .set_association(association.map(Into::into), &remote_url)
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 携带观察基准设置或删除指定远端地址的手动关联并同步作用域。
    pub fn set_association_based_on(
        &self,
        expected_base: Option<FfiPullRequestAssociation>,
        association: Option<FfiPullRequestAssociation>,
        remote_url: String,
    ) -> Result<FfiPersistenceDisposition, FfiPullRequestAssociationError> {
        self.inner
            .set_association_based_on(
                expected_base.map(Into::into),
                association.map(Into::into),
                &remote_url,
            )
            .map(Into::into)
            .map_err(Into::into)
    }

    /// 查找 HTTPS 地址对应的托管账号。
    pub fn account_for_address(&self, address: String) -> Option<FfiHostingAccount> {
        self.inner.account_for_address(&address).map(Into::into)
    }

    /// 异步回答 Git 凭据助手 `get` / `erase` 请求。
    pub async fn respond(
        &self,
        prompt: String,
        content: Option<String>,
        operation: String,
        cancel_token: Arc<FfiCancelToken>,
    ) -> Option<String> {
        let engine = Arc::clone(&self.inner);
        let cancel = cancel_token.inner();

        spooky_core::runtime::spawn(async move {
            engine
                .respond(&prompt, content.as_deref(), &operation, cancel)
                .await
        })
        .await
        .ok()
        .flatten()
    }

    /// 从 askpass 提示文本识别 Git 拒绝过令牌的账号。
    pub fn rejected_account_for_prompt(&self, prompt: String) -> Option<FfiHostingAccount> {
        self.inner
            .rejected_account_for_prompt(&prompt)
            .map(Into::into)
    }
}

/// 解析私有部署 GitLab 实例地址。
#[uniffi::export]
pub fn ffi_hosting_parse_gitlab_instance(address: String) -> Option<FfiHostingInstance> {
    parse_gitlab_instance(&address).map(Into::into)
}

/// 解析远端地址在指定托管实例上的项目路径。
#[uniffi::export]
pub fn ffi_hosting_project_path_for_remote(
    instance: FfiHostingInstance,
    remote_url: String,
) -> Option<String> {
    project_path_for_remote(&instance.into(), &remote_url)
}

/// 由远端 Git 地址换算规范化网页地址。
#[uniffi::export]
pub fn ffi_remote_web_url(remote_url: String) -> Option<String> {
    remote_web_url(&remote_url)
}

/// 判断同一实例下是否已存在同名账号。
#[uniffi::export]
pub fn ffi_hosting_is_existing_account(
    username: String,
    instance: FfiHostingInstance,
    reauthenticating_id: Option<String>,
    accounts: Vec<FfiHostingAccount>,
) -> bool {
    let core_accounts: Vec<HostingAccount> = accounts.into_iter().map(Into::into).collect();

    HostingAccountAuthService::is_existing(
        &username,
        &instance.into(),
        reauthenticating_id.as_deref(),
        &core_accounts,
    )
}

/// 核对读回的托管用户是否可保存（重认证用户名一致性与同实例重名检查）。
#[uniffi::export]
pub fn ffi_hosting_require_savable(
    user: FfiHostingUser,
    instance: FfiHostingInstance,
    reauthenticating: Option<FfiHostingAccount>,
    accounts: Vec<FfiHostingAccount>,
) -> Result<(), FfiHostingAccountSaveError> {
    let core_reauth = reauthenticating.map(HostingAccount::from);
    let core_accounts: Vec<HostingAccount> = accounts.into_iter().map(Into::into).collect();

    HostingAccountAuthService::require_savable(
        &user.into(),
        &instance.into(),
        core_reauth.as_ref(),
        &core_accounts,
    )
    .map_err(Into::into)
}

/// 解析远端地址在托管服务上对应的账号与项目目标。
#[uniffi::export]
pub fn ffi_pull_request_target_resolve(
    remote_url: String,
    accounts: Vec<FfiHostingAccount>,
    associations: HashMap<String, FfiPullRequestAssociation>,
) -> FfiPullRequestTarget {
    let core_accounts: Vec<HostingAccount> = accounts.into_iter().map(Into::into).collect();
    let core_associations: HashMap<String, PullRequestAssociation> = associations
        .into_iter()
        .map(|(k, v)| (k, v.into()))
        .collect();

    PullRequestTarget::resolve(&remote_url, &core_accounts, &core_associations).into()
}

/// 从持久化端口读取全部手动关联记录。
#[uniffi::export]
pub fn ffi_pull_request_associations_load(
    persistence: Box<dyn FfiPersistencePort>,
) -> HashMap<String, FfiPullRequestAssociation> {
    let adapter = FfiPersistenceAdapter::new(persistence);

    PullRequestAssociations::load(&adapter)
        .into_iter()
        .map(|(k, v)| (k, v.into()))
        .collect()
}

/// 从 Rust 原生 `FfiFilePersistence` 读取全部手动关联记录。
#[uniffi::export]
pub fn ffi_pull_request_associations_load_in_file(
    persistence: Arc<FfiFilePersistence>,
) -> HashMap<String, FfiPullRequestAssociation> {
    PullRequestAssociations::load(persistence.inner().as_ref())
        .into_iter()
        .map(|(k, v)| (k, v.into()))
        .collect()
}

/// 保存或删除指定远端地址的手动关联记录。
#[uniffi::export]
pub fn ffi_pull_request_associations_set(
    association: Option<FfiPullRequestAssociation>,
    remote_url: String,
    persistence: Box<dyn FfiPersistencePort>,
) -> Result<FfiPersistenceDisposition, FfiPullRequestAssociationError> {
    let adapter = FfiPersistenceAdapter::new(persistence);
    PullRequestAssociations::set(association.map(Into::into), &remote_url, &adapter)
        .map(Into::into)
        .map_err(Into::into)
}

/// 向 Rust 原生 `FfiFilePersistence` 保存或删除指定远端地址的手动关联记录。
#[uniffi::export]
pub fn ffi_pull_request_associations_set_in_file(
    association: Option<FfiPullRequestAssociation>,
    remote_url: String,
    persistence: Arc<FfiFilePersistence>,
) -> Result<FfiPersistenceDisposition, FfiPullRequestAssociationError> {
    PullRequestAssociations::set(
        association.map(Into::into),
        &remote_url,
        persistence.inner().as_ref(),
    )
    .map(Into::into)
    .map_err(Into::into)
}

/// 携带观察基准保存或删除指定远端地址的手动关联记录。
#[uniffi::export]
pub fn ffi_pull_request_associations_set_based_on(
    expected_base: Option<FfiPullRequestAssociation>,
    association: Option<FfiPullRequestAssociation>,
    remote_url: String,
    persistence: Box<dyn FfiPersistencePort>,
) -> Result<FfiPersistenceDisposition, FfiPullRequestAssociationError> {
    let adapter = FfiPersistenceAdapter::new(persistence);
    PullRequestAssociations::set_based_on(
        expected_base.map(Into::into),
        association.map(Into::into),
        &remote_url,
        &adapter,
    )
    .map(Into::into)
    .map_err(Into::into)
}

/// 携带观察基准向 Rust 原生 `FfiFilePersistence` 保存或删除指定远端地址的手动关联记录。
#[uniffi::export]
pub fn ffi_pull_request_associations_set_based_on_in_file(
    expected_base: Option<FfiPullRequestAssociation>,
    association: Option<FfiPullRequestAssociation>,
    remote_url: String,
    persistence: Arc<FfiFilePersistence>,
) -> Result<FfiPersistenceDisposition, FfiPullRequestAssociationError> {
    PullRequestAssociations::set_based_on(
        expected_base.map(Into::into),
        association.map(Into::into),
        &remote_url,
        persistence.inner().as_ref(),
    )
    .map(Into::into)
    .map_err(Into::into)
}

/// 读取指定仓库上次识别出的托管服务类型。
#[uniffi::export]
pub fn ffi_pull_request_services_stored(
    repository: FfiEngineRepositoryLocation,
    persistence: Box<dyn FfiPersistencePort>,
) -> Option<FfiHostingService> {
    let adapter = FfiPersistenceAdapter::new(persistence);
    PullRequestServices::stored(&repository.into(), &adapter).map(Into::into)
}

/// 从 Rust 原生 `FfiFilePersistence` 读取指定仓库上次识别出的托管服务类型。
#[uniffi::export]
pub fn ffi_pull_request_services_stored_in_file(
    repository: FfiEngineRepositoryLocation,
    persistence: Arc<FfiFilePersistence>,
) -> Option<FfiHostingService> {
    PullRequestServices::stored(&repository.into(), persistence.inner().as_ref()).map(Into::into)
}

/// 记录指定仓库识别出的托管服务类型（值未变时不写存储）。
#[uniffi::export]
pub fn ffi_pull_request_services_store(
    service: Option<FfiHostingService>,
    repository: FfiEngineRepositoryLocation,
    persistence: Box<dyn FfiPersistencePort>,
) {
    let adapter = FfiPersistenceAdapter::new(persistence);
    PullRequestServices::store(service.map(Into::into), &repository.into(), &adapter);
}

/// 向 Rust 原生 `FfiFilePersistence` 记录指定仓库识别出的托管服务类型。
#[uniffi::export]
pub fn ffi_pull_request_services_store_in_file(
    service: Option<FfiHostingService>,
    repository: FfiEngineRepositoryLocation,
    persistence: Arc<FfiFilePersistence>,
) {
    PullRequestServices::store(
        service.map(Into::into),
        &repository.into(),
        persistence.inner().as_ref(),
    );
}
