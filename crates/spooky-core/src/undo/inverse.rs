//! 引用、远端、标签与分支发布的反向撤销操作及状态记录采集。

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use crate::configuration::{ConfigEntry, parse_config_entries};
use crate::git::{GitExecutionOptions, GitOperationSink, GitRunner, is_valid_object_id};
use crate::references::{ReferenceError, branches, names, remotes};
use crate::runtime::CancelToken;
use crate::sync::parse_push;

use super::{
    BranchDeletion, BranchDeletionUpstream, BranchPublication, BranchSetting, RemoteRemovalRecord,
    UndoError, snapshot,
};

/// 远端跟踪分支分类结果：普通引用指向的对象与符号引用指向的目标引用。
struct TrackingReferences {
    /// 普通远端跟踪分支指向的对象哈希，以完整引用名为键。
    objects: BTreeMap<String, String>,

    /// 符号远端跟踪分支指向的引用名，以完整引用名为键。
    symbolic: BTreeMap<String, String>,
}

// MARK: - References

/// 撤销把远端分支 `name` 改名为 `new_name`：再把它改回原名，两次推送照旧各带租约。
///
/// 前提是本机还有新名字的远端跟踪分支、没有原名字的；不符时返回 `UndoError::RepositoryChanged`，不连接远端。
pub async fn undo_rename_remote_branch(
    runner: &GitRunner,
    name: &str,
    remote: &str,
    new_name: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let name_owned = name.to_owned();
    let remote_owned = remote.to_owned();
    let new_name_owned = new_name.to_owned();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(undo_rename_remote_branch_locked(
                &tx,
                &name_owned,
                &remote_owned,
                &new_name_owned,
                sink,
                cancel,
            )
            .await)
        })
        .await?
}

/// 删除本地分支连同它跟踪的远端分支之前，记下撤销要重建的内容。
///
/// 有远端上游、本机却没有对应的远端跟踪分支时返回 `UndoError::RepositoryChanged`，这次删除撤销不了。
pub async fn branch_deletion(
    runner: &GitRunner,
    branch: &str,
    cancel: CancelToken,
) -> Result<BranchDeletion, UndoError> {
    let Some(name) = branch.strip_prefix("refs/heads/") else {
        return Err(UndoError::InvalidQuery);
    };

    let object = branches::resolve(runner, branch, cancel.clone()).await?;

    let settings: Vec<BranchSetting> = snapshot::branch_settings(runner, cancel.clone())
        .await?
        .into_iter()
        .filter(|setting| setting.branch == name)
        .collect();

    let Some(upstream) = branches::remote_upstream(runner, branch, cancel.clone()).await? else {
        return Ok(BranchDeletion {
            branch: branch.to_owned(),
            object,
            settings,
            upstream: None,
        });
    };

    // 远端分支按本机记录的提交重建。
    let upstream_short = upstream
        .branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&upstream.branch);

    let tracking = format!("refs/remotes/{}/{upstream_short}", upstream.remote);

    let remote_object = match branches::resolve(runner, &tracking, cancel).await {
        Ok(oid) => oid,

        Err(ReferenceError::Git(git_err)) if !git_err.is_cancelled() => {
            return Err(UndoError::RepositoryChanged);
        }

        Err(other) => return Err(other.into()),
    };

    Ok(BranchDeletion {
        branch: branch.to_owned(),
        object,
        settings,
        upstream: Some(BranchDeletionUpstream {
            remote: upstream.remote,
            branch: upstream.branch,
            object: remote_object,
        }),
    })
}

/// 撤销连同远端分支一起删除本地分支：先经推送在远端重建分支，再重建本地分支与它的配置段。
///
/// 本地已有同名分支时返回 `UndoError::RepositoryChanged`；本机已知远端有同名分支或推送租约未新建时返回
/// `UndoError::RemoteBranchExists`。这几种情况本地都不动。
pub async fn undo_delete_branch(
    runner: &GitRunner,
    deletion: &BranchDeletion,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let deletion_owned = deletion.clone();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(undo_delete_branch_locked(&tx, &deletion_owned, sink, cancel).await)
        })
        .await?
}

/// 在写事务锁内检查本机跟踪分支并执行远端分支改名回退。
async fn undo_rename_remote_branch_locked(
    tx: &GitRunner,
    name: &str,
    remote: &str,
    new_name: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let prefix = format!("refs/remotes/{remote}/");
    let expected_new = format!("{prefix}{new_name}");
    let expected_old = format!("{prefix}{name}");

    let output = tx
        .run(
            &[
                "for-each-ref".to_owned(),
                "--format=%(refname)".to_owned(),
                expected_new.clone(),
                expected_old.clone(),
            ],
            None,
            cancel.clone(),
        )
        .await?;

    // 模式按路径前缀匹配，会带出名字更长的引用，按完整引用名比较。
    let text = String::from_utf8_lossy(&output);

    let listed: HashSet<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty())
        .collect();

    if !listed.contains(expected_new.as_str()) || listed.contains(expected_old.as_str()) {
        return Err(UndoError::RepositoryChanged);
    }

    branches::rename_remote_branch(tx, new_name, remote, name, sink, cancel).await?;
    Ok(())
}

/// 在写事务锁内重建远端分支、本地分支引用与分支配置段。
async fn undo_delete_branch_locked(
    tx: &GitRunner,
    deletion: &BranchDeletion,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let local = tx
        .execute(
            &[
                "rev-parse".to_owned(),
                "--verify".to_owned(),
                "--quiet".to_owned(),
                "--end-of-options".to_owned(),
                deletion.branch.clone(),
            ],
            None,
            &options,
            None,
            cancel.clone(),
        )
        .await?;

    if local.exit_code() == Some(0) {
        return Err(UndoError::RepositoryChanged);
    }

    if let Some(upstream) = &deletion.upstream {
        recreate_remote_branch(tx, upstream, sink, cancel.clone()).await?;
    }

    // 空的旧值要求分支仍不存在。
    tx.run(
        &[
            "update-ref".to_owned(),
            "-m".to_owned(),
            "undo".to_owned(),
            deletion.branch.clone(),
            deletion.object.clone(),
            String::new(),
        ],
        None,
        cancel.clone(),
    )
    .await?;

    snapshot::restore_branch_settings(tx, &[], &deletion.settings, cancel).await?;
    Ok(())
}

/// 经推送在远端重建分支：本机已知远端有同名分支时拒绝，推送的租约要求远端分支仍不存在，推送没有新建它时同样拒绝。
async fn recreate_remote_branch(
    runner: &GitRunner,
    upstream: &BranchDeletionUpstream,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    names::validate_remote(runner, &upstream.remote, cancel.clone()).await?;

    let name = upstream
        .branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&upstream.branch);

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let existing = runner
        .execute(
            &[
                "rev-parse".to_owned(),
                "--verify".to_owned(),
                "--quiet".to_owned(),
                "--end-of-options".to_owned(),
                format!("refs/remotes/{}/{name}", upstream.remote),
            ],
            None,
            &options,
            None,
            cancel.clone(),
        )
        .await?;

    if existing.exit_code() == Some(0) {
        return Err(UndoError::RemoteBranchExists {
            name: name.to_owned(),
            remote: upstream.remote.clone(),
        });
    }

    let mut command = branches::push_command(&upstream.remote);

    command.extend([
        format!("--force-with-lease={}:", upstream.branch),
        "--".to_owned(),
        upstream.remote.clone(),
        format!("{}:{}", upstream.object, upstream.branch),
    ]);

    let result = runner
        .execute(
            &command,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    // 远端已有同名分支、又正好指向这个提交时推送只算 “已是最新”，租约拦不住。
    let created = parse_push(&result.stdout)?
        .into_iter()
        .find(|update| update.reference == upstream.branch)
        .is_some_and(|update| update.flag == '*');

    if !created {
        return Err(UndoError::RemoteBranchExists {
            name: name.to_owned(),
            remote: upstream.remote.clone(),
        });
    }

    Ok(())
}

// MARK: - Remotes

/// 这个远端在仓库配置里的全部项，按配置文件中的顺序；修改远端设置之前记下，撤销时整段换回。
pub async fn remote_settings(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<Vec<ConfigEntry>, UndoError> {
    let entries = local_remote_entries(runner, cancel).await?;

    Ok(entries
        .into_iter()
        .filter(|entry| remotes::remote_name(&entry.key) == Some(name))
        .collect())
}

/// 撤销添加远端：前提是这个远端还在。
pub async fn undo_add_remote(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let name_owned = name.to_owned();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(undo_add_remote_locked(&tx, &name_owned, cancel).await)
        })
        .await?
}

/// 撤销把 `name` 改成 `new_name`：前提是 `new_name` 还在、`name` 上没有远端；远端跟踪分支与跟踪设置随之改回。
pub async fn undo_rename_remote(
    runner: &GitRunner,
    name: &str,
    new_name: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let name_owned = name.to_owned();
    let new_name_owned = new_name.to_owned();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(undo_rename_remote_locked(&tx, &name_owned, &new_name_owned, cancel).await)
        })
        .await?
}

/// 把远端的配置段换回记下的项，撤销修改地址、refspec 与 “获取全部”；前提是这个远端还在。
pub async fn restore_remote_settings(
    runner: &GitRunner,
    settings: &[ConfigEntry],
    name: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let settings_owned = settings.to_vec();
    let name_owned = name.to_owned();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(restore_remote_settings_locked(&tx, &settings_owned, &name_owned, cancel).await)
        })
        .await?
}

/// 删除远端之前记下撤销要用的内容：配置段、远端跟踪分支、跟踪或推送到它们的分支段，以及 `remote.pushDefault`。
///
/// 远端名按字面比较，不拼进正则。
pub async fn remote_removal_record(
    runner: &GitRunner,
    names: &[String],
    cancel: CancelToken,
) -> Result<RemoteRemovalRecord, UndoError> {
    if names.is_empty() {
        return Err(UndoError::InvalidQuery);
    }

    // 三项读取互不依赖，并发获取远端配置、分支配置与远端跟踪分支。
    let (settings, all_branch_settings, references) = tokio::try_join!(
        local_remote_entries(runner, cancel.clone()),
        snapshot::branch_settings(runner, cancel.clone()),
        tracking_references(runner, names, cancel),
    )?;

    let wanted: HashSet<&str> = names.iter().map(String::as_str).collect();

    // 有一项指向这些远端的分支整段记下。
    let mut grouped: BTreeMap<&str, Vec<&BranchSetting>> = BTreeMap::new();

    for setting in &all_branch_settings {
        grouped
            .entry(setting.branch.as_str())
            .or_default()
            .push(setting);
    }

    let tracked_branches: HashSet<&str> = grouped
        .iter()
        .filter(|(_, section)| {
            section
                .iter()
                .any(|setting| RemoteRemovalRecord::is_tracking(setting, section, &wanted))
        })
        .map(|(branch, _)| *branch)
        .collect();

    // 同一个键出现多次时 Git 采用最后一个。
    let push_default = settings
        .iter()
        .rev()
        .find(|entry| entry.key == "remote.pushdefault")
        .and_then(|entry| entry.value.as_ref())
        .filter(|value| wanted.contains(value.as_str()))
        .cloned();

    let remote_entries = settings
        .into_iter()
        .filter(|entry| remotes::remote_name(&entry.key).is_some_and(|n| wanted.contains(n)))
        .collect();

    let tracked_branch_settings = all_branch_settings
        .iter()
        .filter(|setting| tracked_branches.contains(setting.branch.as_str()))
        .cloned()
        .collect();

    Ok(RemoteRemovalRecord {
        names: names.to_vec(),
        settings: remote_entries,
        references: references.objects,
        symbolic_references: references.symbolic,
        branch_settings: tracked_branch_settings,
        push_default,
    })
}

/// 撤销删除远端：建回远端跟踪分支，按原顺序写回配置段，再把相关的分支段与 `remote.pushDefault` 恢复原样。
///
/// 前提是这些名字上都没有远端，且相关的分支段只少了删除远端时去掉的项；只补现在缺少的引用。
pub async fn undo_remove_remotes(
    runner: &GitRunner,
    record: &RemoteRemovalRecord,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let record_owned = record.clone();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(undo_remove_remotes_locked(&tx, &record_owned, cancel).await)
        })
        .await?
}

/// 在写事务锁内确认远端存在后移除它。
async fn undo_add_remote_locked(
    tx: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    if remote_settings(tx, name, cancel.clone()).await?.is_empty() {
        return Err(UndoError::RepositoryChanged);
    }

    remotes::remove(tx, name, cancel).await?;
    Ok(())
}

/// 在写事务锁内确认当前远端名状态后将远端改回原名。
async fn undo_rename_remote_locked(
    tx: &GitRunner,
    name: &str,
    new_name: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let entries = local_remote_entries(tx, cancel.clone()).await?;

    let names: HashSet<&str> = entries
        .iter()
        .filter_map(|entry| remotes::remote_name(&entry.key))
        .collect();

    if !names.contains(new_name) || names.contains(name) {
        return Err(UndoError::RepositoryChanged);
    }

    remotes::rename(tx, new_name, name, cancel).await?;
    Ok(())
}

/// 在写事务锁内删掉现有远端段并逐项写回旧配置。
async fn restore_remote_settings_locked(
    tx: &GitRunner,
    settings: &[ConfigEntry],
    name: &str,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    if remote_settings(tx, name, cancel.clone()).await?.is_empty() {
        return Err(UndoError::RepositoryChanged);
    }

    tx.run(
        &[
            "config".to_owned(),
            "--local".to_owned(),
            "--remove-section".to_owned(),
            format!("remote.{name}"),
        ],
        None,
        cancel.clone(),
    )
    .await?;

    add_config_entries(tx, settings, cancel).await
}

/// 在写事务锁内重建缺失的远端跟踪分支、远端配置段、分支跟踪段与 `remote.pushDefault`。
async fn undo_remove_remotes_locked(
    tx: &GitRunner,
    record: &RemoteRemovalRecord,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let wanted: HashSet<&str> = record.names.iter().map(String::as_str).collect();
    let entries = local_remote_entries(tx, cancel.clone()).await?;
    let current = snapshot::branch_settings(tx, cancel.clone()).await?;

    let has_conflicting_remote = entries
        .iter()
        .any(|entry| remotes::remote_name(&entry.key).is_some_and(|n| wanted.contains(n)));

    if has_conflicting_remote || !record.can_restore_branch_settings(&current) {
        return Err(UndoError::RepositoryChanged);
    }

    // 引用的对象可能已被清理，最容易失败，先在一个事务里建回；整批失败时配置不动。
    restore_remote_references(tx, record, cancel.clone()).await?;
    add_config_entries(tx, &record.settings, cancel.clone()).await?;

    let branches: HashSet<&str> = record
        .branch_settings
        .iter()
        .map(|setting| setting.branch.as_str())
        .collect();

    let current_relevant: Vec<BranchSetting> = current
        .into_iter()
        .filter(|setting| branches.contains(setting.branch.as_str()))
        .collect();

    snapshot::restore_branch_settings(
        tx,
        &current_relevant,
        &record.branch_settings,
        cancel.clone(),
    )
    .await?;

    if let Some(push_default) = &record.push_default
        && !entries
            .iter()
            .any(|entry| entry.key == "remote.pushdefault")
    {
        tx.run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "remote.pushDefault".to_owned(),
                push_default.clone(),
            ],
            None,
            cancel,
        )
        .await?;
    }

    Ok(())
}

/// 现在缺少的远端跟踪分支在一个 `update-ref --stdin` 事务里建回，符号引用随后指回原处。
async fn restore_remote_references(
    runner: &GitRunner,
    record: &RemoteRemovalRecord,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let existing = tracking_references(runner, &record.names, cancel.clone()).await?;
    let mut commands = Vec::new();

    for (name, object) in &record.references {
        if !existing.objects.contains_key(name) {
            commands.extend_from_slice(format!("create {name}\0{object}\0").as_bytes());
        }
    }

    if !commands.is_empty() {
        runner
            .run(
                &[
                    "update-ref".to_owned(),
                    "-m".to_owned(),
                    "undo".to_owned(),
                    "-z".to_owned(),
                    "--stdin".to_owned(),
                ],
                Some(&commands),
                cancel.clone(),
            )
            .await?;
    }

    for (name, target) in &record.symbolic_references {
        if !existing.symbolic.contains_key(name) && !existing.objects.contains_key(name) {
            runner
                .run(
                    &[
                        "symbolic-ref".to_owned(),
                        "-m".to_owned(),
                        "undo".to_owned(),
                        name.clone(),
                        target.clone(),
                    ],
                    None,
                    cancel.clone(),
                )
                .await?;
        }
    }

    Ok(())
}

/// 这些远端的远端跟踪分支：普通引用指向的对象，与符号引用指向的引用名。
///
/// 引用名里不会有换行与 NUL，所以每行一个引用，字段以 NUL 分隔。
async fn tracking_references(
    runner: &GitRunner,
    names: &[String],
    cancel: CancelToken,
) -> Result<TrackingReferences, UndoError> {
    let mut args = vec![
        "for-each-ref".to_owned(),
        "--format=%(refname)%00%(objectname)%00%(symref)".to_owned(),
    ];

    args.extend(names.iter().map(|name| format!("refs/remotes/{name}/")));

    let output = runner.run(&args, None, cancel).await?;
    let mut objects = BTreeMap::new();
    let mut symbolic = BTreeMap::new();

    for raw_line in output
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);

        let fields: Vec<String> = line
            .split(|&byte| byte == 0)
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
            .collect();

        if fields.len() != 3
            || !fields[0].starts_with("refs/remotes/")
            || !is_valid_object_id(&fields[1])
        {
            return Err(UndoError::MalformedOutput("for-each-ref".to_owned()));
        }

        if fields[2].is_empty() {
            objects.insert(fields[0].clone(), fields[1].clone());
        } else {
            symbolic.insert(fields[0].clone(), fields[2].clone());
        }
    }

    Ok(TrackingReferences { objects, symbolic })
}

/// 仓库自己的配置文件里 `remote.` 开头的全部项，按配置文件中的顺序。
async fn local_remote_entries(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<ConfigEntry>, UndoError> {
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner
        .execute(
            &[
                "config".to_owned(),
                "-z".to_owned(),
                "--local".to_owned(),
                "--get-regexp".to_owned(),
                r"^remote\.".to_owned(),
            ],
            None,
            &options,
            None,
            cancel,
        )
        .await?;

    Ok(parse_config_entries(&result.stdout))
}

/// 按顺序把配置项加进仓库自己的配置文件；只写键不写值的项写回为 `true`，Git 对布尔项按同样的意思读取。
async fn add_config_entries(
    runner: &GitRunner,
    entries: &[ConfigEntry],
    cancel: CancelToken,
) -> Result<(), UndoError> {
    for entry in entries {
        let value = entry.value.clone().unwrap_or_else(|| "true".to_owned());

        runner
            .run(
                &[
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--add".to_owned(),
                    entry.key.clone(),
                    value,
                ],
                None,
                cancel.clone(),
            )
            .await?;
    }

    Ok(())
}

// MARK: - Tags

/// 发布标签之前读出撤销时的租约：本地标签指向的对象，附注标签是标签对象本身；只读本机，不连接远端。
pub async fn tag_publication_lease(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<String, UndoError> {
    if name.is_empty() {
        return Err(UndoError::InvalidQuery);
    }

    snapshot::object_id(
        runner,
        &[
            "rev-parse".to_owned(),
            "--verify".to_owned(),
            "--end-of-options".to_owned(),
            format!("refs/tags/{name}"),
        ],
        cancel,
    )
    .await
}

/// 撤销发布标签：在远端删掉它，远端标签必须仍指向发布时的对象，被别人改过时推送被拒绝，原样报错。
///
/// 前提是这个远端还在；不在时返回 `UndoError::RepositoryChanged`，不连接远端。
pub async fn undo_publish_tag(
    runner: &GitRunner,
    name: &str,
    remote: &str,
    object: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    if name.is_empty() || !is_valid_object_id(object) {
        return Err(UndoError::InvalidQuery);
    }

    let name_owned = name.to_owned();
    let remote_owned = remote.to_owned();
    let object_owned = object.to_owned();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(undo_publish_tag_locked(
                &tx,
                &name_owned,
                &remote_owned,
                &object_owned,
                sink,
                cancel,
            )
            .await)
        })
        .await?
}

/// 在写事务锁内确认远端存在并带租约删除远端标签。
async fn undo_publish_tag_locked(
    tx: &GitRunner,
    name: &str,
    remote: &str,
    object: &str,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    if remote_settings(tx, remote, cancel.clone())
        .await?
        .is_empty()
    {
        return Err(UndoError::RepositoryChanged);
    }

    let reference = format!("refs/tags/{name}");
    let mut command = branches::push_command(remote);

    command.extend([
        format!("--force-with-lease={reference}:{object}"),
        "--".to_owned(),
        remote.to_owned(),
        format!(":{reference}"),
    ]);

    tx.execute(
        &command,
        None,
        &GitExecutionOptions::default(),
        sink,
        cancel,
    )
    .await?;

    Ok(())
}

// MARK: - Sync

/// 发布分支之前读出撤销要用的内容：要推的提交与本地分支的配置段，只读本机，不连接远端。
pub async fn branch_publication(
    runner: &GitRunner,
    branch: &str,
    remote: &str,
    destination: &str,
    sets_upstream: bool,
    cancel: CancelToken,
) -> Result<BranchPublication, UndoError> {
    let commit = branches::resolve(runner, &format!("refs/heads/{branch}"), cancel.clone()).await?;

    let branch_settings = snapshot::branch_settings(runner, cancel)
        .await?
        .into_iter()
        .filter(|setting| setting.branch == branch)
        .collect();

    Ok(BranchPublication {
        branch: branch.to_owned(),
        remote: remote.to_owned(),
        destination: destination.to_owned(),
        commit,
        sets_upstream,
        branch_settings,
    })
}

/// 撤销发布分支：在远端删掉它，远端分支必须仍指向发布的提交，被别人推进过时推送被拒绝，原样报错；
/// 发布时建立了跟踪、本地分支现在仍跟踪它时，再把配置段换回发布前。
///
/// 前提是这个远端还在，且要换回的配置段除跟踪设置外没有改动；不符时返回 `UndoError::RepositoryChanged`，不连接远端。
pub async fn undo_publish_branch(
    runner: &GitRunner,
    publication: &BranchPublication,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let publication_owned = publication.clone();

    runner
        .write_transaction(cancel.clone(), |tx| async move {
            Ok(undo_publish_branch_locked(&tx, &publication_owned, sink, cancel).await)
        })
        .await?
}

/// 在写事务锁内校验远端及分支配置状态，带租约删除远端分支并按需恢复配置段。
async fn undo_publish_branch_locked(
    tx: &GitRunner,
    publication: &BranchPublication,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), UndoError> {
    let remote = &publication.remote;

    if remote_settings(tx, remote, cancel.clone())
        .await?
        .is_empty()
    {
        return Err(UndoError::RepositoryChanged);
    }

    let section: Vec<BranchSetting> = snapshot::branch_settings(tx, cancel.clone())
        .await?
        .into_iter()
        .filter(|setting| setting.branch == publication.branch)
        .collect();

    // 跟踪已被改到别处时不动配置段；仍跟踪它时，段里的其它项要与发布前相同才能整段换回。
    let restores_section = publication.sets_upstream && publication.is_tracked(&section);

    if restores_section
        && publication.other_settings(&section)
            != publication.other_settings(&publication.branch_settings)
    {
        return Err(UndoError::RepositoryChanged);
    }

    let reference = format!("refs/heads/{}", publication.destination);
    let mut command = branches::push_command(remote);

    command.extend([
        format!("--force-with-lease={reference}:{}", publication.commit),
        "--".to_owned(),
        remote.clone(),
        format!(":{reference}"),
    ]);

    tx.execute(
        &command,
        None,
        &GitExecutionOptions::default(),
        sink,
        cancel.clone(),
    )
    .await?;

    if restores_section {
        snapshot::restore_branch_settings(tx, &section, &publication.branch_settings, cancel)
            .await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_support::TempGitRepo;

    #[tokio::test]
    async fn remote_removal_record_and_undo_remove_round_trip() {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();

        repo.write_file("file.txt", b"hello\n");
        repo.commit_all("initial");

        runner
            .run(
                &[
                    "remote".to_owned(),
                    "add".to_owned(),
                    "origin".to_owned(),
                    "https://example.com/repo.git".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("add remote");

        let record = remote_removal_record(&runner, &["origin".to_owned()], cancel.clone())
            .await
            .expect("capture removal record");
        assert_eq!(record.names, vec!["origin"]);
        assert!(!record.settings.is_empty());

        remotes::remove(&runner, "origin", cancel.clone())
            .await
            .expect("remove remote");

        assert!(
            remote_settings(&runner, "origin", cancel.clone())
                .await
                .expect("read settings")
                .is_empty()
        );

        undo_remove_remotes(&runner, &record, cancel.clone())
            .await
            .expect("undo remove remote");

        assert_eq!(
            remote_settings(&runner, "origin", cancel)
                .await
                .expect("read restored settings"),
            record.settings
        );
    }
}
