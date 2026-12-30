//! 仓库本地与用户全局 Git 配置共用的单事务多键批写与逆序回滚底座。

use std::collections::{HashMap, HashSet};

use crate::git::{GitErrorKind, GitExecutionError, GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;

use super::records::parse_config_entries;

/// `git config` 批量写入的作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigScope {
    /// 仅操作当前仓库的 `.git/config`（`--local`）。
    Local,

    /// 仅操作当前用户的全局配置文件（`--global`）。
    Global,
}

impl ConfigScope {
    /// 返回传给 `git config` 的作用域标志。
    const fn flag(self) -> &'static str {
        match self {
            Self::Local => "--local",
            Self::Global => "--global",
        }
    }
}

/// 在单个 `write_transaction` 中依次写入或清除一组配置键；多键批写中途失败时在锁内按逆序回滚已改写的键。
pub(crate) async fn apply_config_batch(
    runner: &GitRunner,
    scope: ConfigScope,
    entries: &[(String, Option<String>)],
    cancel: CancelToken,
) -> Result<(), GitExecutionError> {
    if entries.is_empty() {
        return Ok(());
    }

    let owned_entries: Vec<(String, Option<String>)> = entries.to_vec();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            let previous_values = if owned_entries.len() > 1 {
                snapshot_config_keys(&scoped, scope, &owned_entries, cancel.clone()).await?
            } else {
                HashMap::new()
            };

            for (index, (key, value)) in owned_entries.iter().enumerate() {
                let result = write_single_config_entry(
                    &scoped,
                    scope,
                    key,
                    value.as_deref(),
                    cancel.clone(),
                )
                .await;

                if let Err(error) = result {
                    // 仅当已有前序写入落盘且非断线传输错误时执行逆序回滚。
                    if index > 0 && !is_connection_lost_error(&error) {
                        rollback_config_keys(
                            &scoped,
                            scope,
                            &owned_entries[..index],
                            &previous_values,
                        )
                        .await;
                    }

                    return Err(error);
                }
            }

            Ok(())
        })
        .await
}

/// 将配置键规范化为 Git 比较口径：节名与变量名转小写，中间子节名保持原大小写。
fn canonical_config_key(key: &str) -> String {
    let Some(first_dot) = key.find('.') else {
        return key.to_ascii_lowercase();
    };

    let Some(last_dot) = key.rfind('.') else {
        return key.to_ascii_lowercase();
    };

    if first_dot == last_dot {
        return key.to_ascii_lowercase();
    }

    format!(
        "{}{}{}",
        key[..first_dot].to_ascii_lowercase(),
        &key[first_dot..=last_dot],
        key[last_dot + 1..].to_ascii_lowercase()
    )
}

/// 一次性读取本次事务涉及键在目标作用域配置文件中的既有值列表，供中途失败时回滚恢复。
async fn snapshot_config_keys(
    scoped: &GitRunner,
    scope: ConfigScope,
    entries: &[(String, Option<String>)],
    cancel: CancelToken,
) -> Result<HashMap<String, Vec<Option<String>>>, GitExecutionError> {
    let targets: HashSet<String> = entries
        .iter()
        .map(|(key, _)| canonical_config_key(key))
        .collect();

    let args = vec![
        "config".to_owned(),
        scope.flag().to_owned(),
        "-z".to_owned(),
        "--list".to_owned(),
    ];

    let result = match scoped
        .execute(&args, None, &GitExecutionOptions::default(), None, cancel)
        .await
    {
        Ok(output) => output,

        // 全局配置文件尚未创建时视为空快照，后续写入将按 Git 语义自动新建文件。
        Err(error) if scope == ConfigScope::Global && is_missing_global_config_file(&error) => {
            return Ok(HashMap::new());
        }

        Err(error) => return Err(error),
    };

    let mut snapshot: HashMap<String, Vec<Option<String>>> = HashMap::new();

    for entry in parse_config_entries(&result.stdout) {
        let canonical = canonical_config_key(&entry.key);

        if targets.contains(&canonical) {
            snapshot.entry(canonical).or_default().push(entry.value);
        }
    }

    Ok(snapshot)
}

/// 在持有写事务锁的 `scoped` 执行器上写入或清除单条配置键；删除尚不存在的键按退出码 5 视为成功。
async fn write_single_config_entry(
    scoped: &GitRunner,
    scope: ConfigScope,
    key: &str,
    value: Option<&str>,
    cancel: CancelToken,
) -> Result<(), GitExecutionError> {
    if let Some(val) = value {
        let args = vec![
            "config".to_owned(),
            scope.flag().to_owned(),
            "--replace-all".to_owned(),
            "--".to_owned(),
            key.to_owned(),
            val.to_owned(),
        ];

        scoped.run(&args, None, cancel).await?;
        return Ok(());
    }

    let args = vec![
        "config".to_owned(),
        scope.flag().to_owned(),
        "--unset-all".to_owned(),
        "--".to_owned(),
        key.to_owned(),
    ];

    // 键尚未配置时 `git config --unset-all` 返回退出码 5。
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 5],
        ..GitExecutionOptions::default()
    };

    scoped.execute(&args, None, &options, None, cancel).await?;
    Ok(())
}

/// 在事务锁内按逆序恢复已改写键的快照值；仅当 `--unset-all` 成功或键本不存在（退出码 5）时才执行 `--add`。
async fn rollback_config_keys(
    scoped: &GitRunner,
    scope: ConfigScope,
    written: &[(String, Option<String>)],
    previous_values: &HashMap<String, Vec<Option<String>>>,
) {
    let rollback_cancel = CancelToken::new();
    let mut restored = HashSet::new();

    for (key, _) in written.iter().rev() {
        let canonical = canonical_config_key(key);

        if !restored.insert(canonical.clone()) {
            continue;
        }

        // 先清除当前值；非退出码 0 / 5 失败时中止该键恢复，避免继续 `--add` 制造重复值。
        if let Err(error) =
            write_single_config_entry(scoped, scope, key, None, rollback_cancel.clone()).await
        {
            if is_rollback_abort_error(&error) {
                break;
            }

            continue;
        }

        let Some(values) = previous_values.get(&canonical) else {
            continue;
        };

        for value in values {
            let restored_val = value.as_deref().unwrap_or("true");
            let args = vec![
                "config".to_owned(),
                scope.flag().to_owned(),
                "--add".to_owned(),
                "--".to_owned(),
                key.clone(),
                restored_val.to_owned(),
            ];

            if let Err(error) = scoped.run(&args, None, rollback_cancel.clone()).await {
                if is_rollback_abort_error(&error) {
                    return;
                }

                break;
            }
        }
    }
}

/// 判断 `git config --global -z --list` 的失败是否仅因全局配置文件尚未创建。
fn is_missing_global_config_file(error: &GitExecutionError) -> bool {
    let GitExecutionError::Git(git_err) = error else {
        return false;
    };

    if git_err.exit_code() != Some(128) {
        return false;
    }

    let stderr = String::from_utf8_lossy(&git_err.result.stderr).to_ascii_lowercase();
    stderr.contains("unable to read config file") && stderr.contains("no such file or directory")
}

/// 判断错误是否表明传输连接已断开，继续向远端发送回滚写命令已无意义。
fn is_connection_lost_error(error: &GitExecutionError) -> bool {
    match error {
        GitExecutionError::Ssh(_) => true,

        GitExecutionError::Git(git_err) => matches!(
            git_err.kind,
            GitErrorKind::ConnectionUnavailable | GitErrorKind::ConnectionTimedOut
        ),
    }
}

/// 判断回滚单步失败是否应立即中止剩余键的回滚（断线或取消）。
fn is_rollback_abort_error(error: &GitExecutionError) -> bool {
    is_connection_lost_error(error)
        || matches!(
            error,
            GitExecutionError::Git(git_err)
                if git_err.is_cancelled() || git_err.kind == GitErrorKind::Cancelled
        )
}
