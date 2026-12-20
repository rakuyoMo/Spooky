//! 本机工作区与 `git-svn` 远端配置读取、获取、变基更新与分支状态检查。

use std::collections::BTreeMap;
use std::path::Path;

use crate::git::{GitExecutionOptions, GitRunner};
use crate::process::OutputMode;
use crate::runtime::CancelToken;
use crate::working_copy::{self, RepositoryOperationState};

use super::command::{self, normalize_url, require_available};
use super::publish;
use super::{SvnFailure, SvnMapping, SvnRemote};

/// 按 Git 的 NUL 记录及首个换行符切开配置，保留路径里的空格和额外换行；格式不完整时返回 `SvnFailure::Target`。
pub fn config_entries(data: &[u8]) -> Result<Vec<(String, String, String)>, SvnFailure> {
    let mut entries = Vec::new();

    for record in data
        .split(|&byte| byte == 0)
        .filter(|slice| !slice.is_empty())
    {
        let text = std::str::from_utf8(record).map_err(|_| SvnFailure::Target)?;
        let newline = text.find('\n').ok_or(SvnFailure::Target)?;
        let header = &text[..newline];
        let value = &text[newline + 1..];

        let rest = header
            .strip_prefix("svn-remote.")
            .ok_or(SvnFailure::Target)?;

        let dot = rest.rfind('.').ok_or(SvnFailure::Target)?;

        if dot == 0 {
            return Err(SvnFailure::Target);
        }

        let name = &rest[..dot];
        let key = &rest[dot + 1..];
        entries.push((name.to_owned(), key.to_owned(), value.to_owned()));
    }

    Ok(entries)
}

/// 从本地仓库配置读取 SVN 远端及其主线、分支、标签映射；远端仓库直接返回空列表。
pub async fn remotes(
    runner: &GitRunner,
    including_tracked_references: bool,
    cancel: CancelToken,
) -> Result<Vec<SvnRemote>, SvnFailure> {
    if runner.is_remote() {
        return Ok(Vec::new());
    }

    let args = [
        "config".to_owned(),
        "-z".to_owned(),
        "--local".to_owned(),
        "--get-regexp".to_owned(),
        r"^svn-remote\..*\.(url|fetch|branches|tags)$".to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner
        .execute(&args, None, &options, None, cancel.clone())
        .await?;

    let entries = config_entries(&result.stdout)?;

    // 使用 `BTreeMap` 按远端名称字典序稳定分组，同一小节允许带点号与多条分支或标签映射。
    let mut grouped: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    for (name, key, value) in entries {
        grouped.entry(name).or_default().push((key, value));
    }

    let mut parsed_remotes = Vec::new();

    for (name, group) in grouped {
        let urls: Vec<&str> = group
            .iter()
            .filter(|(key, _)| key == "url")
            .map(|(_, value)| value.as_str())
            .collect();

        if urls.len() != 1 {
            continue;
        }

        let Some(url) = normalize_url(urls[0], true) else {
            continue;
        };

        let mut mappings = Vec::new();

        for (key, value) in &group {
            if key == "url" {
                continue;
            }

            let Some((path, reference)) = value.rsplit_once(':') else {
                return Err(SvnFailure::Target);
            };

            if !reference.starts_with("refs/") {
                return Err(SvnFailure::Target);
            }

            mappings.push(SvnMapping {
                path: path.to_owned(),
                reference: reference.to_owned(),
            });
        }

        parsed_remotes.push(SvnRemote {
            id: name,
            url,
            mappings,
            tracked_references: Vec::new(),
        });
    }

    if !including_tracked_references || parsed_remotes.is_empty() {
        return Ok(parsed_remotes);
    }

    with_tracked_references(runner, parsed_remotes, cancel).await
}

/// 更新所选 SVN 远端的跟踪引用；工作区可以保留本地改动。
pub async fn fetch(
    runner: &GitRunner,
    remote: &str,
    cancel: CancelToken,
) -> Result<(), SvnFailure> {
    require_available(runner, cancel.clone()).await?;
    configured_remote(runner, remote, cancel.clone()).await?;

    let args = [
        "fetch".to_owned(),
        "--no-checkout".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
    ];

    command::run(runner, &args, OutputMode::Streamed, None, cancel).await?;
    Ok(())
}

/// 在写事务内从 SVN 变基更新当前分支；变基停在冲突上时吞掉命令错误，交由工作区横幅继续或中止。
pub async fn update(
    runner: &GitRunner,
    remote: &str,
    cancel: CancelToken,
) -> Result<(), SvnFailure> {
    if runner.is_remote() {
        return Err(SvnFailure::Target);
    }

    let tx = runner.begin_write_transaction(cancel.clone()).await?;
    let scoped = tx.runner();

    require_available(scoped, cancel.clone()).await?;
    clean_branch(scoped, cancel.clone()).await?;
    upstream(scoped, remote, cancel.clone()).await?;

    let rebase_args = ["rebase".to_owned(), "--merge".to_owned()];

    match command::run(
        scoped,
        &rebase_args,
        OutputMode::Streamed,
        None,
        cancel.clone(),
    )
    .await
    {
        Ok(_) => {}

        Err(SvnFailure::Command) => {
            // 变基停在冲突上时由工作区横幅接手，其余失败仍返回命令错误。
            let context = working_copy::context(scoped, None, cancel).await?;

            if context.operation != Some(RepositoryOperationState::Rebase) {
                return Err(SvnFailure::Command);
            }
        }

        Err(error) => return Err(error),
    }

    tx.finish();
    Ok(())
}

/// 有待核对的发布时返回其远端名，供重开窗口后恢复核对入口。
pub async fn pending_remote(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<String>, SvnFailure> {
    if runner.is_remote() {
        return Ok(None);
    }

    Ok(publish::pending_publish(runner, cancel)
        .await?
        .map(|pending| pending.plan.remote))
}

/// 返回 `git svn rebase --dry-run` 选定的上游引用与展示 URL，并核对它唯一属于用户选中的 SVN 远端。
pub(super) async fn upstream(
    runner: &GitRunner,
    remote: &str,
    cancel: CancelToken,
) -> Result<(String, String), SvnFailure> {
    let configured_remotes = remotes(runner, false, cancel.clone()).await?;
    let args = ["rebase".to_owned(), "--dry-run".to_owned()];
    let result = command::run(runner, &args, OutputMode::Buffered, None, cancel).await?;
    let text = String::from_utf8_lossy(&result.stdout);

    let ref_lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("Remote Branch: "))
        .collect();

    let url_lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("SVN URL: "))
        .collect();

    if ref_lines.len() != 1 || url_lines.len() != 1 {
        return Err(SvnFailure::Target);
    }

    let reference = &ref_lines[0]["Remote Branch: ".len()..];
    let raw_url = &url_lines[0]["SVN URL: ".len()..];
    let url = normalize_url(raw_url, true).ok_or(SvnFailure::Target)?;

    let matching_ids: Vec<&str> = configured_remotes
        .iter()
        .filter(|item| {
            item.mappings
                .iter()
                .any(|mapping| mapping.contains(reference))
        })
        .map(|item| item.id.as_str())
        .collect();

    if matching_ids != [remote] {
        return Err(SvnFailure::Target);
    }

    Ok((reference.to_owned(), url))
}

/// 确认当前是已检出的具名分支，且暂存区、工作区及进行中的操作均不阻塞同步。
pub(super) async fn clean_branch(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<String, SvnFailure> {
    let status_args = [
        "status".to_owned(),
        "--porcelain=v1".to_owned(),
        "-z".to_owned(),
        "--untracked-files=all".to_owned(),
        "--ignore-submodules=none".to_owned(),
    ];

    let status_fut = async {
        runner
            .run(&status_args, None, cancel.clone())
            .await
            .map_err(SvnFailure::from)
    };

    let context_fut = async {
        working_copy::context(runner, None, cancel.clone())
            .await
            .map_err(SvnFailure::from)
    };

    let (changes, progress) = tokio::try_join!(status_fut, context_fut)?;

    if !changes.is_empty() || progress.operation.is_some() {
        return Err(SvnFailure::Dirty);
    }

    current_branch(runner, cancel)
        .await?
        .ok_or(SvnFailure::Target)
}

/// 获取当前具名分支的完整引用名；分离 HEAD 或变基停顿时返回 `None`。
pub(super) async fn current_branch(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<String>, SvnFailure> {
    let args = ["branch".to_owned(), "--show-current".to_owned()];
    let output = runner.run(&args, None, cancel).await?;
    let branch = String::from_utf8_lossy(&output)
        .trim_matches(['\r', '\n'])
        .to_owned();

    if branch.is_empty() {
        Ok(None)
    } else {
        Ok(Some(format!("refs/heads/{branch}")))
    }
}

/// 轮到命令执行时确认所选 SVN 远端仍存在于本地配置中。
pub(super) async fn configured_remote(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<SvnRemote, SvnFailure> {
    remotes(runner, false, cancel)
        .await?
        .into_iter()
        .find(|remote| remote.id == name)
        .ok_or(SvnFailure::Target)
}

/// SVN 的通配映射可能覆盖 Git 远端的同一命名空间，通过 `--git-path svn` 下的实际目录筛选真实跟踪引用。
async fn with_tracked_references(
    runner: &GitRunner,
    remotes: Vec<SvnRemote>,
    cancel: CancelToken,
) -> Result<Vec<SvnRemote>, SvnFailure> {
    let path_args = [
        "rev-parse".to_owned(),
        "--path-format=absolute".to_owned(),
        "--git-path".to_owned(),
        "svn".to_owned(),
    ];

    let path_bytes = runner.run(&path_args, None, cancel.clone()).await?;
    let metadata = String::from_utf8_lossy(&path_bytes)
        .trim_end_matches(['\r', '\n'])
        .to_owned();

    let ref_args = [
        "for-each-ref".to_owned(),
        "--format=%(refname)".to_owned(),
        "refs/heads".to_owned(),
        "refs/remotes".to_owned(),
        "refs/tags".to_owned(),
    ];

    let data = runner.run(&ref_args, None, cancel).await?;
    let text = String::from_utf8_lossy(&data);

    let tracked: Vec<String> = text
        .lines()
        .filter(|ref_name| {
            !ref_name.is_empty()
                && remotes.iter().any(|remote| {
                    remote
                        .mappings
                        .iter()
                        .any(|mapping| mapping.contains(ref_name))
                })
        })
        .filter(|ref_name| Path::new(&metadata).join(ref_name).is_dir())
        .map(str::to_owned)
        .collect();

    Ok(remotes
        .into_iter()
        .map(|remote| {
            let tracked_references = tracked
                .iter()
                .filter(|ref_name| {
                    remote
                        .mappings
                        .iter()
                        .any(|mapping| mapping.contains(ref_name))
                })
                .cloned()
                .collect();

            SvnRemote {
                id: remote.id,
                url: remote.url,
                mappings: remote.mappings,
                tracked_references,
            }
        })
        .collect())
}
