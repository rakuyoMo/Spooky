//! 远端的配置读写、地址连接与增删改名。

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::configuration::parse_config_records_raw;
use crate::git::{GitExecutionOptions, GitOperationSink, GitRunner};
use crate::runtime::CancelToken;
use crate::ssh::connection::generate_uuid_v4;
use crate::ssh::redact_url_passwords_in_arg;

use super::{ReferenceError, args, names};

/// 一个远端的配置，重复的地址及 refspec 按 Git 输出顺序保留。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteConfiguration {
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

    /// 自动获取与获取全部远端时是否跳过本远端。
    pub skips_fetch_all: bool,
}

/// 从配置键取远端名，保留名字里的点并跳过 remote.pushDefault 之类的键。
pub fn remote_name(key: &str) -> Option<&str> {
    key.strip_prefix("remote.")?
        .rsplit_once('.')
        .map(|(name, _)| name)
}

/// 解析各远端的配置，未知变量保留远端名而不影响其它值。
pub fn parse_configurations(data: &[u8]) -> Result<Vec<RemoteConfiguration>, ReferenceError> {
    let mut remotes = BTreeMap::new();

    let entries = parse_config_records_raw(data, "remote config")
        .map_err(|_| ReferenceError::MalformedOutput("remote config".to_owned()))?;

    for entry in entries {
        if !entry.key.starts_with("remote.") {
            return Err(ReferenceError::MalformedOutput("remote config".to_owned()));
        }

        let Some(name) = remote_name(&entry.key) else {
            continue;
        };

        let remote = remotes
            .entry(name.to_owned())
            .or_insert_with(|| RemoteConfiguration {
                name: name.to_owned(),
                ..Default::default()
            });

        // 变量名不区分大小写。只有缺值的布尔项会参与计算。
        let variable = &entry.key["remote.".len() + name.len() + 1..];
        match variable.to_ascii_lowercase().as_str() {
            "url" => remote.urls.extend(entry.value),
            "pushurl" => remote.push_urls.extend(entry.value),
            "fetch" => remote.fetch_refspecs.extend(entry.value),
            "push" => remote.push_refspecs.extend(entry.value),
            "skipfetchall" => {
                let value = entry.value.unwrap_or_default();
                remote.skips_fetch_all = matches!(
                    value.to_ascii_lowercase().as_str(),
                    "" | "true" | "yes" | "on" | "1"
                );
            }
            _ => {}
        }
    }

    Ok(remotes.into_values().collect())
}

/// 地址由连接命令解析，这里检查选项形式、边缘空白和控制字符。
pub fn validate_url(url: &str) -> Result<(), ReferenceError> {
    // 沿用表单的横向空白字符范围，其中包含零宽空格。
    let trimmed = url.trim_matches(|ch: char| {
        ch == '\t'
            || matches!(
                ch,
                ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
                    ..='\u{200b}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
            )
    });
    if trimmed.is_empty()
        || trimmed != url
        || url.starts_with('-')
        || url.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(ReferenceError::InvalidUrl(redact_url_passwords_in_arg(url)));
    }

    Ok(())
}

/// 一次读取全部远端的配置。未配置远端时 Git 以 1 退出。
pub async fn configurations(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<RemoteConfiguration>, ReferenceError> {
    let result = runner
        .execute(
            &args(["config", "-z", "--get-regexp", "^remote\\."]),
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..Default::default()
            },
            None,
            cancel,
        )
        .await?;

    parse_configurations(&result.stdout)
}

/// 在仓库所在的机器上确认连接与认证，输出通过操作接收器转发。
pub async fn check_connection(
    runner: &GitRunner,
    url: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    validate_url(url)?;

    runner
        .execute(
            &args(["ls-remote", "--heads", "--", url]),
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 先验证地址可用，再在同一个写事务内添加远端。
pub async fn add(
    runner: &GitRunner,
    name: &str,
    url: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let transaction = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = transaction.runner();

    names::validate_remote(scoped, name, cancel.clone()).await?;
    check_connection(scoped, url, sink, cancel.clone()).await?;
    scoped
        .run(&args(["remote", "add", "--", name, url]), None, cancel)
        .await?;

    Ok(())
}

/// 删除远端及其远端跟踪分支和本地分支跟踪配置。
pub async fn remove(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if name.is_empty() {
        return Err(ReferenceError::InvalidQuery);
    }

    runner
        .run(&args(["remote", "remove", "--", name]), None, cancel)
        .await?;
    Ok(())
}

/// 改名连同远端跟踪分支一起迁移，大小写变化经临时名字中转。
pub async fn rename(
    runner: &GitRunner,
    name: &str,
    new_name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let transaction = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = transaction.runner();

    names::validate_remote(scoped, new_name, cancel.clone()).await?;

    // 大小写不敏感的文件系统需要先腾出跟踪引用所占的目录。
    let mut current_name = name.to_owned();
    if name != new_name && name.to_lowercase() == new_name.to_lowercase() {
        let suffix =
            generate_uuid_v4().map_err(|error| ReferenceError::Internal(error.to_string()))?;
        current_name = format!("{new_name}-{suffix}");
        scoped
            .run(
                &args(["remote", "rename", "--", name, &current_name]),
                None,
                cancel.clone(),
            )
            .await?;
    }

    scoped
        .run(
            &args(["remote", "rename", "--", &current_name, new_name]),
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 确认新地址能连上后，一并替换该键的全部地址。
pub async fn set_url(
    runner: &GitRunner,
    url: &str,
    name: &str,
    push: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let transaction = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = transaction.runner();

    names::validate_remote(scoped, name, cancel.clone()).await?;
    check_connection(scoped, url, sink, cancel.clone()).await?;

    let variable = if push { "pushurl" } else { "url" };
    scoped
        .run(
            &args([
                "config",
                "--local",
                "--replace-all",
                &format!("remote.{name}.{variable}"),
                url,
            ]),
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 删除推送地址，此后推送使用获取地址。
pub async fn unset_push_url(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    unset(runner, format!("remote.{name}.pushurl"), None, cancel).await
}

/// 添加一条 refspec，排在已有的值之后。
pub async fn add_refspec(
    runner: &GitRunner,
    refspec: &str,
    name: &str,
    push: bool,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let transaction = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = transaction.runner();

    names::validate_refspec(scoped, refspec, push, cancel.clone()).await?;

    let variable = if push { "push" } else { "fetch" };
    scoped
        .run(
            &args([
                "config",
                "--local",
                "--add",
                &format!("remote.{name}.{variable}"),
                refspec,
            ]),
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 按完整旧值匹配并替换 refspec，保留其它 refspec。
pub async fn replace_refspec(
    runner: &GitRunner,
    refspec: &str,
    new_value: &str,
    name: &str,
    push: bool,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let transaction = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = transaction.runner();

    names::validate_refspec(scoped, new_value, push, cancel.clone()).await?;

    let variable = if push { "push" } else { "fetch" };
    scoped
        .run(
            &args([
                "config",
                "--local",
                "--fixed-value",
                "--replace-all",
                &format!("remote.{name}.{variable}"),
                new_value,
                refspec,
            ]),
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 按完整值匹配并删除 refspec。
pub async fn remove_refspec(
    runner: &GitRunner,
    refspec: &str,
    name: &str,
    push: bool,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let variable = if push { "push" } else { "fetch" };
    unset(
        runner,
        format!("remote.{name}.{variable}"),
        Some(refspec),
        cancel,
    )
    .await
}

/// 关闭排除项时清除配置键，恢复 Git 默认行为。
pub async fn set_skips_fetch_all(
    runner: &GitRunner,
    skips: bool,
    name: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let key = format!("remote.{name}.skipFetchAll");

    if !skips {
        return unset(runner, key, None, cancel).await;
    }

    runner
        .run(
            &[
                "config".into(),
                "--local".into(),
                "--bool".into(),
                key,
                "true".into(),
            ],
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 清除配置项，键或指定的值已不存在时视为成功。
async fn unset(
    runner: &GitRunner,
    key: String,
    value: Option<&str>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let mut arguments = vec!["config".into(), "--local".into()];
    if value.is_some() {
        arguments.push("--fixed-value".into());
    }

    arguments.extend(["--unset-all".into(), key]);
    arguments.extend(value.map(str::to_owned));

    runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 5],
                ..Default::default()
            },
            None,
            cancel,
        )
        .await?;

    Ok(())
}
