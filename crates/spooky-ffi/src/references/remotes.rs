//! 远端配置服务的 UniFFI 接口。

use std::sync::Arc;

use spooky_core::references::remotes::{self, RemoteConfiguration};

use crate::git::{FfiGitOperationSink, FfiGitRunner, wrap_operation_sink};
use crate::runtime::FfiCancelToken;

use super::{FfiReferenceError, run_reference_task};

/// 一个远端的配置。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRemoteConfiguration {
    /// 远端名。
    pub name: String,

    /// 获取地址。
    pub urls: Vec<String>,

    /// 推送地址。
    pub push_urls: Vec<String>,

    /// 获取用的 refspec。
    pub fetch_refspecs: Vec<String>,

    /// 推送用的 refspec。
    pub push_refspecs: Vec<String>,

    /// 获取全部时是否跳过这一远端。
    pub skips_fetch_all: bool,
}

impl From<RemoteConfiguration> for FfiRemoteConfiguration {
    fn from(value: RemoteConfiguration) -> Self {
        Self {
            name: value.name,
            urls: value.urls,
            push_urls: value.push_urls,
            fetch_refspecs: value.fetch_refspecs,
            push_refspecs: value.push_refspecs,
            skips_fetch_all: value.skips_fetch_all,
        }
    }
}

impl From<FfiRemoteConfiguration> for RemoteConfiguration {
    fn from(value: FfiRemoteConfiguration) -> Self {
        Self {
            name: value.name,
            urls: value.urls,
            push_urls: value.push_urls,
            fetch_refspecs: value.fetch_refspecs,
            push_refspecs: value.push_refspecs,
            skips_fetch_all: value.skips_fetch_all,
        }
    }
}

/// 对远端地址进行本地语法检查。
#[uniffi::export]
pub fn reference_validate_url(url: String) -> Result<(), FfiReferenceError> {
    remotes::validate_url(&url).map_err(Into::into)
}

/// 读出配置键所属的远端名。
#[uniffi::export]
pub fn remote_name_in_key(key: String) -> Option<String> {
    remotes::remote_name(&key).map(str::to_owned)
}

/// 一次读取各远端的配置。
#[uniffi::export]
pub async fn remotes_configurations(
    runner: Arc<FfiGitRunner>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiRemoteConfiguration>, FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::configurations(&core, token)
            .await
            .map(|items| items.into_iter().map(Into::into).collect())
            .map_err(Into::into)
    })
    .await
}

/// 在仓库所在的机器上检查远端连接。
#[uniffi::export]
pub async fn remotes_check_connection(
    runner: Arc<FfiGitRunner>,
    url: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();
    let sink = wrap_operation_sink(sink);

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::check_connection(&core, &url, sink, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 确认远端可连接后添加远端。
#[uniffi::export]
pub async fn remotes_add(
    runner: Arc<FfiGitRunner>,
    name: String,
    url: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();
    let sink = wrap_operation_sink(sink);

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::add(&core, &name, &url, sink, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 删除远端。
#[uniffi::export]
pub async fn remotes_remove(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::remove(&core, &name, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 重命名远端与跟踪引用。
#[uniffi::export]
pub async fn remotes_rename(
    runner: Arc<FfiGitRunner>,
    name: String,
    new_name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::rename(&core, &name, &new_name, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 检查连接并替换远端地址。
#[uniffi::export]
pub async fn remotes_set_url(
    runner: Arc<FfiGitRunner>,
    url: String,
    name: String,
    push: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();
    let sink = wrap_operation_sink(sink);

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::set_url(&core, &url, &name, push, sink, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 清除远端推送地址。
#[uniffi::export]
pub async fn remotes_unset_push_url(
    runner: Arc<FfiGitRunner>,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::unset_push_url(&core, &name, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 添加远端 refspec。
#[uniffi::export]
pub async fn remotes_add_refspec(
    runner: Arc<FfiGitRunner>,
    refspec: String,
    name: String,
    push: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::add_refspec(&core, &refspec, &name, push, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 按完整值替换远端 refspec。
#[uniffi::export]
pub async fn remotes_replace_refspec(
    runner: Arc<FfiGitRunner>,
    refspec: String,
    new_value: String,
    name: String,
    push: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::replace_refspec(&core, &refspec, &new_value, &name, push, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 按完整值清除远端 refspec。
#[uniffi::export]
pub async fn remotes_remove_refspec(
    runner: Arc<FfiGitRunner>,
    refspec: String,
    name: String,
    push: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::remove_refspec(&core, &refspec, &name, push, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 设置远端是否跳过获取全部。
#[uniffi::export]
pub async fn remotes_set_skips_fetch_all(
    runner: Arc<FfiGitRunner>,
    skips: bool,
    name: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        remotes::set_skips_fetch_all(&core, skips, &name, token)
            .await
            .map_err(Into::into)
    })
    .await
}
