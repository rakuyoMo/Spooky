//! 标签的创建、删除与推送。

use std::sync::Arc;

use crate::configuration::SigningFormat;
use crate::git::{GitExecutionOptions, GitOperationSink, GitRunner, PushLogEntry};
use crate::runtime::CancelToken;

use super::{ReferenceError, branches, names};

/// 创建轻量、附注或签名标签，说明经标准输入写入并保留以 “#” 开头的行。
pub async fn create(
    runner: &GitRunner,
    name: &str,
    revision: &str,
    message: &str,
    sign: bool,
    signing_key: Option<&str>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let text = message.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{200b}');
    if sign && text.is_empty() {
        return Err(ReferenceError::InvalidQuery);
    }

    // 在同一写事务内校验名称、解析目标提交并写入标签。
    let transaction = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = transaction.runner();
    names::validate_tag(scoped, name, cancel.clone()).await?;
    let object = branches::resolve(scoped, revision, cancel.clone()).await?;

    if text.is_empty() {
        scoped
            .run(
                &[
                    "tag".into(),
                    "--no-sign".into(),
                    "--".into(),
                    name.into(),
                    object,
                ],
                None,
                cancel,
            )
            .await?;

        return Ok(());
    }

    // 显式选定密钥时由密钥决定签名格式，否则沿用仓库配置。
    let mut arguments = Vec::new();
    if let Some(key) = signing_key {
        let format = SigningFormat::infer_from_key(key);
        arguments.extend(["-c".into(), format!("gpg.format={}", format.as_str())]);
    }

    arguments.push("tag".into());
    if sign {
        arguments.push("-s".into());

        if let Some(key) = signing_key {
            arguments.extend(["-u".into(), key.into()]);
        }
    } else {
        arguments.extend(["-a".into(), "--no-sign".into()]);
    }

    arguments.extend([
        "--cleanup=whitespace".into(),
        "-F".into(),
        "-".into(),
        "--".into(),
        name.into(),
        object,
    ]);
    let input = format!("{text}\n");
    scoped
        .run(&arguments, Some(input.as_bytes()), cancel)
        .await?;

    Ok(())
}

/// 一条命令删除指定的本地标签，名称作为字面参数传递。
pub async fn delete(
    runner: &GitRunner,
    names: Vec<String>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    validate_selection(&names)?;
    let mut arguments = vec!["tag".into(), "-d".into(), "--".into()];
    arguments.extend(names);
    runner.run(&arguments, None, cancel).await?;

    Ok(())
}

/// 一次推送删除指定的远端标签。
pub async fn delete_remote(
    runner: &GitRunner,
    names: Vec<String>,
    remote: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    validate_selection(&names)?;
    let refspecs = names
        .iter()
        .map(|name| format!(":refs/tags/{name}"))
        .collect();
    push(runner, remote, None, refspecs, false, sink, cancel).await
}

/// 推送同名标签，写操作的推送日志记录 Git 返回的逐引用结果。
pub async fn publish(
    runner: &GitRunner,
    name: &str,
    remote: &str,
    skip_hooks: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    if name.is_empty() {
        return Err(ReferenceError::InvalidQuery);
    }

    let option = skip_hooks.then_some("--no-verify");
    let refspecs = vec![format!("refs/tags/{name}:refs/tags/{name}")];
    push(runner, remote, option, refspecs, true, sink, cancel).await
}

/// 推送全部本地标签。
pub async fn push_all(
    runner: &GitRunner,
    remote: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    push(
        runner,
        remote,
        Some("--tags"),
        Vec::new(),
        false,
        sink,
        cancel,
    )
    .await
}

/// 删除操作至少要选中一个现有的非空标签名。
fn validate_selection(names: &[String]) -> Result<(), ReferenceError> {
    if names.is_empty() || names.iter().any(String::is_empty) {
        return Err(ReferenceError::InvalidQuery);
    }

    Ok(())
}

/// 先校验远端名，再以显式标签 refspec 推送，按需记录逐条结果。
async fn push(
    runner: &GitRunner,
    remote: &str,
    option: Option<&str>,
    refspecs: Vec<String>,
    record: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let transaction = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = transaction.runner();

    names::validate_remote(scoped, remote, cancel.clone()).await?;

    let mut arguments = branches::push_command(remote);
    arguments.extend(option.map(str::to_owned));
    arguments.extend(["--".into(), remote.into()]);
    arguments.extend(refspecs);

    let result = scoped
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    if record && let Some(log) = scoped.push_log() {
        log.record(parse_push(&result.stdout, remote)?);
    }

    Ok(())
}

/// 解析标准输出的推送协议行，略过 Git 写出的连接抬头与收尾。
pub(super) fn parse_push(data: &[u8], remote: &str) -> Result<Vec<PushLogEntry>, ReferenceError> {
    let malformed = || ReferenceError::MalformedOutput("push --porcelain".to_owned());
    let output = String::from_utf8_lossy(data);
    let mut updates = Vec::new();

    for line in output.lines().filter(|line| !line.is_empty()) {
        if line.starts_with("To ") || line == "Done" || line.starts_with("branch '") {
            continue;
        }

        // refspec 的来源可以为空（删除），目标始终要存在。
        let mut fields = line.splitn(3, '\t');
        let flag = fields
            .next()
            .filter(|flag| matches!(*flag, " " | "*" | "+" | "-" | "=" | "!"))
            .ok_or_else(malformed)?;
        let (source, reference) = fields
            .next()
            .and_then(|value| value.split_once(':'))
            .filter(|(_, reference)| !reference.is_empty())
            .ok_or_else(malformed)?;
        let summary = fields.next().ok_or_else(malformed)?;

        updates.push(PushLogEntry {
            remote: remote.to_owned(),
            flag: flag.to_owned(),
            reference: reference.to_owned(),
            source: Some(source.to_owned()),
            summary: Some(summary.to_owned()),
            old_object: None,
            new_object: None,
        });
    }

    Ok(updates)
}
