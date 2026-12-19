//! 标签服务的 UniFFI 接口。

use std::sync::Arc;

use spooky_core::references::tags;

use crate::git::{FfiGitOperationSink, FfiGitRunner, wrap_operation_sink};
use crate::runtime::FfiCancelToken;

use super::{FfiReferenceError, run_reference_task};

/// 在仓库所在的机器上创建轻量、附注或签名标签。
#[uniffi::export]
pub async fn tags_create(
    runner: Arc<FfiGitRunner>,
    name: String,
    revision: String,
    message: String,
    sign: bool,
    signing_key: Option<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        tags::create(
            &core,
            &name,
            &revision,
            &message,
            sign,
            signing_key.as_deref(),
            token,
        )
        .await
        .map_err(Into::into)
    })
    .await
}

/// 一次删除若干本地标签。
#[uniffi::export]
pub async fn tags_delete(
    runner: Arc<FfiGitRunner>,
    names: Vec<String>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();

    run_reference_task(runner.inner().clone(), move |core| async move {
        tags::delete(&core, names, token).await.map_err(Into::into)
    })
    .await
}

/// 一次推送删除若干远端标签。
#[uniffi::export]
pub async fn tags_delete_remote(
    runner: Arc<FfiGitRunner>,
    names: Vec<String>,
    remote: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();
    let sink = wrap_operation_sink(sink);

    run_reference_task(runner.inner().clone(), move |core| async move {
        tags::delete_remote(&core, names, &remote, sink, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 推送同名标签并记录逐条结果。
#[uniffi::export]
pub async fn tags_publish(
    runner: Arc<FfiGitRunner>,
    name: String,
    remote: String,
    skip_hooks: bool,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();
    let sink = wrap_operation_sink(sink);

    run_reference_task(runner.inner().clone(), move |core| async move {
        tags::publish(&core, &name, &remote, skip_hooks, sink, token)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 推送全部本地标签。
#[uniffi::export]
pub async fn tags_push_all(
    runner: Arc<FfiGitRunner>,
    remote: String,
    sink: Option<Box<dyn FfiGitOperationSink>>,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<(), FfiReferenceError> {
    let token = cancel_token.inner();
    let sink = wrap_operation_sink(sink);

    run_reference_task(runner.inner().clone(), move |core| async move {
        tags::push_all(&core, &remote, sink, token)
            .await
            .map_err(Into::into)
    })
    .await
}
