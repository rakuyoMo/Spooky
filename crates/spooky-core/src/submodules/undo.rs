//! 子模块结构变更（添加、删除、移动、改名）、本地设置修改与版本检出的撤销快照和反向操作。

use crate::configuration::{ConfigEntry, parse_config_entries};
use crate::files::RepositoryFiles;
use crate::git::{GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::runtime::CancelToken;

use super::operations::{
    delete_in_transaction, exists, git_directory, has_local_modifications, is_repository_root,
    move_in_transaction, rename_in_transaction, toplevel,
};
use super::parsing::{GITLINK_MODE, SETTINGS_PATTERN, is_setting_of, relative_path, staged_record};
use super::queries::{
    self, args, is_valid_absolute_path, join_repo_path, normalize_git_path, trim_line_endings,
};
use super::{
    Submodule, SubmoduleAddition, SubmoduleCheckout, SubmoduleFileState, SubmoduleHead,
    SubmoduleOption, SubmoduleRemoval, SubmoduleRemovalWorktree, SubmoduleRevision,
    SubmoduleServiceError, SubmoduleSettingChange,
};

/// 添加子模块之前记下 `.gitmodules` 状态。
pub async fn addition_record(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<SubmoduleAddition, SubmoduleServiceError> {
    let root = toplevel(runner, cancel.clone()).await?;
    let file = file_state(runner, &root, cancel).await?;

    Ok(SubmoduleAddition {
        path: path.to_owned(),
        file,
    })
}

/// 撤销添加子模块：删掉它，子模块的 Git 目录留在仓库里，再把 `.gitmodules` 整份换回添加之前。
///
/// 前提是这个路径上还是一个配置完整的子模块，`.gitmodules` 里别的段与添加之前相同；
/// 子模块里有改动或未跟踪的文件时返回 `SubmoduleServiceError::LocalModifications`，不做任何改动。
pub async fn undo_add(
    runner: &GitRunner,
    addition: &SubmoduleAddition,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let addition = addition.clone();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(undo_add_in_transaction(&scoped, &addition, cancel).await)
        })
        .await?
}

/// 删除子模块之前记下撤销要用的内容：指针、`.gitmodules`、本地配置里的段，以及会一起删掉的工作区。
///
/// 要删掉的工作区里有找不回的内容时拒绝记录：子模块里有改动或未跟踪文件报 `LocalModifications`，
/// Git 目录就在工作区里报 `UntrackedFiles`，指针处于冲突中报 `UnresolvedConflicts`。
pub async fn removal_record(
    runner: &GitRunner,
    name: &str,
    path: &str,
    keeps_working_tree: bool,
    cancel: CancelToken,
) -> Result<SubmoduleRemoval, SubmoduleServiceError> {
    let root = toplevel(runner, cancel.clone()).await?;
    let paths = [path.to_owned()];

    let (file, settings, gitlinks, worktree) = tokio::try_join!(
        file_state(runner, &root, cancel.clone()),
        local_settings(runner, name, cancel.clone()),
        queries::pointers(runner, &paths, cancel.clone()),
        async {
            if keeps_working_tree {
                Ok(None)
            } else {
                removed_worktree(runner, path, &root, cancel.clone()).await
            }
        },
    )?;

    let gitlink = gitlinks.get(path);

    // 冲突中的指针没有唯一的提交可以写回。
    if matches!(gitlink, Some(None)) {
        return Err(SubmoduleServiceError::UnresolvedConflicts);
    }

    let pointer = gitlink.and_then(|entry| entry.clone());

    Ok(SubmoduleRemoval {
        name: name.to_owned(),
        path: path.to_owned(),
        pointer,
        file,
        local_settings: settings,
        worktree,
    })
}

/// 撤销删除子模块：重新检出删掉的工作区，写回索引里的指针，把 `.gitmodules` 整份换回删除之前，再写回本地配置里的段。
pub async fn undo_delete(
    runner: &GitRunner,
    removal: &SubmoduleRemoval,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let removal = removal.clone();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(undo_delete_in_transaction(&scoped, &removal, cancel).await)
        })
        .await?
}

/// 撤销把子模块移到 `new_path`：从新路径移回原路径，移动时同时改了名称的再改回原名。
pub async fn undo_move(
    runner: &GitRunner,
    name: &str,
    path: &str,
    new_path: &str,
    renames_submodule: bool,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let name = name.to_owned();
    let path = path.to_owned();
    let new_path = new_path.to_owned();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(undo_move_in_transaction(
                &scoped,
                &name,
                &path,
                &new_path,
                renames_submodule,
                cancel,
            )
            .await)
        })
        .await?
}

/// 撤销把子模块改名为 `new_name`：改回原名；前提是新名称的子模块还在原来的路径上，原名称空着。
pub async fn undo_rename(
    runner: &GitRunner,
    name: &str,
    path: &str,
    new_name: &str,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let name = name.to_owned();
    let path = path.to_owned();
    let new_name = new_name.to_owned();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(undo_rename_in_transaction(&scoped, &name, &path, &new_name, cancel).await)
        })
        .await?
}

/// 修改本地配置里的子模块地址之前记下原值；新值与原值相同时返回 `None`。
pub async fn local_url_change(
    runner: &GitRunner,
    name: &str,
    url: &str,
    cancel: CancelToken,
) -> Result<Option<SubmoduleSettingChange>, SubmoduleServiceError> {
    local_setting_change(runner, name, "url", Some(url), cancel).await
}

/// 修改或删除本地配置里子模块的一个选项之前记下原值；新值与原值相同时返回 `None`。
pub async fn local_option_change(
    runner: &GitRunner,
    name: &str,
    option: SubmoduleOption,
    value: Option<&str>,
    cancel: CancelToken,
) -> Result<Option<SubmoduleSettingChange>, SubmoduleServiceError> {
    local_setting_change(runner, name, option.as_str(), value, cancel).await
}

/// 撤销修改本地配置里子模块的一项设置：写回原值，原来没有设置的删掉；前提是这一项仍是修改之后的值。
pub async fn undo_setting_change(
    runner: &GitRunner,
    change: &SubmoduleSettingChange,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let change = change.clone();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(undo_setting_change_in_transaction(&scoped, &change, cancel).await)
        })
        .await?
}

/// 在子模块里检出别的版本之前记下子模块的 HEAD，以及检出之后应有的 HEAD。
pub async fn checkout_record(
    runner: &GitRunner,
    path: &str,
    revision: &SubmoduleRevision,
    cancel: CancelToken,
) -> Result<SubmoduleCheckout, SubmoduleServiceError> {
    let previous = head(runner, path, cancel.clone()).await?;

    if !revision.is_tag() {
        return Ok(SubmoduleCheckout {
            path: path.to_owned(),
            previous,
            current: SubmoduleHead::Branch(revision.name().to_owned()),
        });
    }

    // 检出标签会以分离 HEAD 停在它所指的提交上。
    let tagged = commit(runner, &revision.reference, path, cancel).await?;

    Ok(SubmoduleCheckout {
        path: path.to_owned(),
        previous,
        current: SubmoduleHead::Detached(tagged),
    })
}

/// 撤销在子模块里检出别的版本：检出回原来的分支，原来是分离 HEAD 的以分离 HEAD 检出原来的提交。
pub async fn undo_checkout(
    runner: &GitRunner,
    checkout: &SubmoduleCheckout,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let checkout = checkout.clone();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(undo_checkout_in_transaction(&scoped, &checkout, cancel).await)
        })
        .await?
}

/// 在写事务内执行撤销本地设置修改。
async fn undo_setting_change_in_transaction(
    runner: &GitRunner,
    change: &SubmoduleSettingChange,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    if local_value(runner, &change.key, cancel.clone()).await? != change.current {
        return Err(SubmoduleServiceError::RepositoryChanged);
    }

    match &change.previous {
        None => {
            runner
                .run(
                    &args(["config", "--local", "--unset", &change.key]),
                    None,
                    cancel,
                )
                .await?;
        }

        Some(previous) => {
            runner
                .run(
                    &args(["config", "--local", &change.key, previous]),
                    None,
                    cancel,
                )
                .await?;
        }
    }

    Ok(())
}

/// 在写事务内执行撤销子模块版本检出。
async fn undo_checkout_in_transaction(
    runner: &GitRunner,
    checkout: &SubmoduleCheckout,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    if head(runner, &checkout.path, cancel.clone()).await? != checkout.current {
        return Err(SubmoduleServiceError::RepositoryChanged);
    }

    let mut arguments = args(["-C", &checkout.path, "checkout"]);

    match &checkout.previous {
        SubmoduleHead::Branch(name) => arguments.push(name.clone()),

        SubmoduleHead::Detached(oid) => {
            arguments.push("--detach".to_owned());
            arguments.push(oid.clone());
        }
    }

    arguments.push("--".to_owned());

    runner.run(&arguments, None, cancel).await?;
    Ok(())
}

/// 在写事务内执行撤销添加。
async fn undo_add_in_transaction(
    runner: &GitRunner,
    addition: &SubmoduleAddition,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let root = toplevel(runner, cancel.clone()).await?;

    let (file, submodules) = tokio::try_join!(
        file_state(runner, &root, cancel.clone()),
        queries::list(runner, cancel.clone()),
    )?;

    let Some(submodule) = submodules
        .into_iter()
        .find(|item| item.path == addition.path && item.is_valid())
    else {
        return Err(SubmoduleServiceError::RepositoryChanged);
    };

    if file.entries_excluding(&submodule.name) != addition.file.entries_excluding(&submodule.name) {
        return Err(SubmoduleServiceError::RepositoryChanged);
    }

    delete_in_transaction(
        runner,
        &submodule.name,
        &submodule.path,
        submodule.problem,
        false,
        false,
        cancel.clone(),
    )
    .await?;

    restore_gitmodules(runner, &addition.file, &root, cancel).await
}

/// 在写事务内执行撤销删除。
async fn undo_delete_in_transaction(
    runner: &GitRunner,
    removal: &SubmoduleRemoval,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let root = toplevel(runner, cancel.clone()).await?;

    if !can_restore(runner, removal, &root, cancel.clone()).await? {
        return Err(SubmoduleServiceError::RepositoryChanged);
    }

    restore_worktree(runner, removal, &root, cancel.clone()).await?;

    if let Some(pointer) = &removal.pointer {
        let record = format!("{GITLINK_MODE} {pointer}\t{}\0", removal.path);
        runner
            .run(
                &args(["update-index", "-z", "--index-info"]),
                Some(record.as_bytes()),
                cancel.clone(),
            )
            .await?;
    }

    restore_gitmodules(runner, &removal.file, &root, cancel.clone()).await?;

    // 只写键不写值的项写回为 `true`，Git 对布尔项按同样的意思读取。
    for entry in &removal.local_settings {
        let value = entry.value.as_deref().unwrap_or("true");
        runner
            .run(
                &args(["config", "--local", "--add", &entry.key, value]),
                None,
                cancel.clone(),
            )
            .await?;
    }

    Ok(())
}

/// 在写事务内执行撤销移动。
async fn undo_move_in_transaction(
    runner: &GitRunner,
    name: &str,
    path: &str,
    new_path: &str,
    renames_submodule: bool,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let root = toplevel(runner, cancel.clone()).await?;
    let moved_name = if renames_submodule { new_path } else { name };
    let old_worktree = join_repo_path(&root, path, runner.is_remote());

    let (current, occupied) = tokio::try_join!(
        queries::list(runner, cancel.clone()),
        exists(runner, &old_worktree, cancel.clone()),
    )?;

    let name_taken = if moved_name == name {
        false
    } else {
        is_name_taken(runner, name, &current, cancel.clone()).await?
    };

    let Some(moved) = current
        .iter()
        .find(|item| item.path == new_path && item.is_valid())
    else {
        return Err(SubmoduleServiceError::RepositoryChanged);
    };

    if moved.name != moved_name
        || current.iter().any(|item| item.path == path)
        || occupied
        || name_taken
    {
        return Err(SubmoduleServiceError::RepositoryChanged);
    }

    // 改名对 `.gitmodules` 的改动没有暂存，`git mv` 遇到它会拒绝，所以先改回名称再移回原路径。
    if moved_name != name {
        rename_in_transaction(runner, moved_name, new_path, name, &root, cancel.clone()).await?;
    }

    move_in_transaction(runner, name, new_path, path, false, cancel).await
}

/// 在写事务内执行撤销改名。
async fn undo_rename_in_transaction(
    runner: &GitRunner,
    name: &str,
    path: &str,
    new_name: &str,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let current = queries::list(runner, cancel.clone()).await?;

    if !current
        .iter()
        .any(|item| item.name == new_name && item.path == path && item.is_valid())
        || is_name_taken(runner, name, &current, cancel.clone()).await?
    {
        return Err(SubmoduleServiceError::RepositoryChanged);
    }

    let root = toplevel(runner, cancel.clone()).await?;
    rename_in_transaction(runner, new_name, path, name, &root, cancel).await
}

/// 核对撤销删除的前提是否满足。
async fn can_restore(
    runner: &GitRunner,
    removal: &SubmoduleRemoval,
    root: &str,
    cancel: CancelToken,
) -> Result<bool, SubmoduleServiceError> {
    let tracked_args = args(["--literal-pathspecs", "ls-files", "-z", "--", &removal.path]);

    let (file, settings, tracked) = tokio::try_join!(
        file_state(runner, root, cancel.clone()),
        local_settings(runner, &removal.name, cancel.clone()),
        async {
            runner
                .run(&tracked_args, None, cancel.clone())
                .await
                .map_err(SubmoduleServiceError::from)
        },
    )?;

    if file.entries != removal.file.entries_excluding(&removal.name)
        || !settings.is_empty()
        || !tracked.is_empty()
    {
        return Ok(false);
    }

    match &removal.worktree {
        None => Ok(true),

        Some(SubmoduleRemovalWorktree::Directory) => is_vacant(runner, &removal.path, cancel).await,

        Some(SubmoduleRemovalWorktree::Repository { git_directory }) => {
            let (vacant, dir_exists) = tokio::try_join!(
                is_vacant(runner, &removal.path, cancel.clone()),
                exists(runner, git_directory, cancel),
            )?;

            Ok(vacant && dir_exists)
        }
    }
}

/// 重新检出删掉的工作区：按 Git 的写法以相对路径写回 `.git` 文件，再按子模块仓库自己的 HEAD 检出全部文件。
async fn restore_worktree(
    runner: &GitRunner,
    removal: &SubmoduleRemoval,
    root: &str,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let files = RepositoryFiles::new(runner.clone());
    let worktree = join_repo_path(root, &removal.path, runner.is_remote());

    match &removal.worktree {
        None => Ok(()),

        Some(SubmoduleRemovalWorktree::Directory) => {
            files.create_directory(&worktree, cancel).await?;
            Ok(())
        }

        Some(SubmoduleRemovalWorktree::Repository { git_directory }) => {
            files.create_directory(&worktree, cancel.clone()).await?;

            let gitfile = format!("gitdir: {}\n", relative_path(&worktree, git_directory));
            let dot_git = join_repo_path(&worktree, ".git", runner.is_remote());
            files
                .write(&dot_git, gitfile.as_bytes(), cancel.clone())
                .await?;

            // HEAD 与 `core.worktree` 都在 Git 目录里，删掉工作区时没有改变。
            runner
                .run(
                    &args(["-C", &removal.path, "checkout", "-f", "-q"]),
                    None,
                    cancel,
                )
                .await?;

            Ok(())
        }
    }
}

/// 把 `.gitmodules` 的工作区内容与索引记录换回记下的样子；原来没有的从工作区与索引里删掉。
async fn restore_gitmodules(
    runner: &GitRunner,
    file: &SubmoduleFileState,
    root: &str,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let files = RepositoryFiles::new(runner.clone());
    let path = join_repo_path(root, ".gitmodules", runner.is_remote());

    if let Some(content) = &file.content {
        files.write(&path, content, cancel.clone()).await?;
    } else if exists(runner, &path, cancel.clone()).await? {
        files.remove(&[path], cancel.clone()).await?;
    }

    if let Some(staged) = &file.staged {
        let record = format!("{staged}\t.gitmodules\0");
        runner
            .run(
                &args(["update-index", "-z", "--index-info"]),
                Some(record.as_bytes()),
                cancel.clone(),
            )
            .await?;
    } else {
        runner
            .run(
                &args(["update-index", "-z", "--force-remove", "--stdin"]),
                Some(b".gitmodules\0"),
                cancel.clone(),
            )
            .await?;
    }

    // 写回的索引记录没有 stat 信息，刷新后内容相同的文件不再显示为改动。
    let refresh_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..Default::default()
    };

    runner
        .execute(
            &args(["update-index", "-q", "--refresh"]),
            None,
            &refresh_options,
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 分析删除时会一起删掉的工作区；存在不可恢复的改动或内嵌 Git 目录时返回错误。
async fn removed_worktree(
    runner: &GitRunner,
    path: &str,
    root: &str,
    cancel: CancelToken,
) -> Result<Option<SubmoduleRemovalWorktree>, SubmoduleServiceError> {
    if !is_repository_root(runner, path, root, cancel.clone()).await? {
        let worktree = join_repo_path(root, path, runner.is_remote());

        return if exists(runner, &worktree, cancel).await? {
            Ok(Some(SubmoduleRemovalWorktree::Directory))
        } else {
            Ok(None)
        };
    }

    // 子模块里的改动与未跟踪文件随工作区删掉后无法找回。
    if has_local_modifications(runner, path, root, cancel.clone()).await? {
        return Err(SubmoduleServiceError::LocalModifications);
    }

    let output = runner
        .run(
            &args(["-C", path, "rev-parse", "--absolute-git-dir"]),
            None,
            cancel,
        )
        .await?;
    let git_dir = trim_line_endings(&output);

    if !is_valid_absolute_path(&git_dir, runner.is_remote()) {
        return Err(SubmoduleServiceError::MalformedOutput(
            "rev-parse".to_owned(),
        ));
    }

    // Git 目录就在工作区里时随工作区一起删掉，仓库历史无法找回。
    let worktree = join_repo_path(root, path, runner.is_remote());
    let embedded_prefix = format!("{}/", normalize_git_path(&worktree));

    if normalize_git_path(&git_dir).starts_with(&embedded_prefix) {
        return Err(SubmoduleServiceError::UntrackedFiles);
    }

    Ok(Some(SubmoduleRemovalWorktree::Repository {
        git_directory: git_dir,
    }))
}

/// 读出 `.gitmodules` 现在在索引与工作区里的样子。
async fn file_state(
    runner: &GitRunner,
    root: &str,
    cancel: CancelToken,
) -> Result<SubmoduleFileState, SubmoduleServiceError> {
    let path = join_repo_path(root, ".gitmodules", runner.is_remote());
    let staged_args = args([
        "--literal-pathspecs",
        "ls-files",
        "-s",
        "-z",
        "--",
        ".gitmodules",
    ]);
    let settings_args = args(["config", "-z", "--file", ".gitmodules", "--get-regexp", "."]);
    let settings_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..Default::default()
    };
    let read_paths = [path];
    let files = RepositoryFiles::new(runner.clone());

    let (staged_out, settings_res, contents) = tokio::try_join!(
        async {
            runner
                .run(&staged_args, None, cancel.clone())
                .await
                .map_err(SubmoduleServiceError::from)
        },
        async {
            runner
                .execute(
                    &settings_args,
                    None,
                    &settings_options,
                    None,
                    cancel.clone(),
                )
                .await
                .map_err(SubmoduleServiceError::from)
        },
        async {
            files
                .read(&read_paths, cancel.clone())
                .await
                .map_err(SubmoduleServiceError::from)
        },
    )?;

    Ok(SubmoduleFileState {
        staged: staged_record(&staged_out)?,
        content: contents.into_iter().next().map(|(_, data)| data),
        entries: parse_config_entries(&settings_res.stdout),
    })
}

/// 判断名称是否已被别的子模块或留在仓库里的 Git 目录占用。
async fn is_name_taken(
    runner: &GitRunner,
    name: &str,
    submodules: &[Submodule],
    cancel: CancelToken,
) -> Result<bool, SubmoduleServiceError> {
    if submodules.iter().any(|item| item.name == name) {
        return Ok(true);
    }

    let directory = git_directory(runner, name, cancel.clone()).await?;
    exists(runner, &directory, cancel).await
}

/// 检查路径上是否没有未跟踪的文件或仓库；空目录不算。
async fn is_vacant(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<bool, SubmoduleServiceError> {
    let output = runner
        .run(
            &args([
                "--literal-pathspecs",
                "ls-files",
                "-z",
                "--others",
                "--",
                path,
            ]),
            None,
            cancel,
        )
        .await?;

    Ok(output.is_empty())
}

/// 记下本地配置里一项设置的原值；新值与原值相同时返回 `None`。
async fn local_setting_change(
    runner: &GitRunner,
    name: &str,
    variable: &str,
    value: Option<&str>,
    cancel: CancelToken,
) -> Result<Option<SubmoduleSettingChange>, SubmoduleServiceError> {
    let key = format!("submodule.{name}.{variable}");
    let previous = local_value(runner, &key, cancel).await?;

    if previous.as_deref() == value {
        return Ok(None);
    }

    Ok(Some(SubmoduleSettingChange {
        key,
        previous,
        current: value.map(str::to_owned),
    }))
}

/// 读取本地配置里一个键现在的值；仅对最后一个 `.` 后的变量名做小写化，同键取最后一条、无值布尔键按 `“true”`。
async fn local_value(
    runner: &GitRunner,
    key: &str,
    cancel: CancelToken,
) -> Result<Option<String>, SubmoduleServiceError> {
    let target = match key.rfind('.') {
        Some(dot) => format!("{}{}", &key[..dot + 1], key[dot + 1..].to_ascii_lowercase()),
        None => key.to_owned(),
    };

    let entries = local_entries(runner, cancel).await?;

    Ok(entries
        .into_iter()
        .rfind(|entry| entry.key == target)
        .map(|entry| entry.value.unwrap_or_else(|| "true".to_owned())))
}

/// 读取本地配置里指定名称的子模块段，按配置文件中的顺序。
async fn local_settings(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<Vec<ConfigEntry>, SubmoduleServiceError> {
    let entries = local_entries(runner, cancel).await?;

    Ok(entries
        .into_iter()
        .filter(|entry| is_setting_of(entry, name))
        .collect())
}

/// 读取本地配置里子模块各段的全部项，按配置文件中的顺序。
async fn local_entries(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<ConfigEntry>, SubmoduleServiceError> {
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..Default::default()
    };

    let result = runner
        .execute(
            &args(["config", "-z", "--local", "--get-regexp", SETTINGS_PATTERN]),
            None,
            &options,
            None,
            cancel,
        )
        .await?;

    Ok(parse_config_entries(&result.stdout))
}

/// 读取子模块现在的 HEAD：停在分支上时返回分支短名，否则返回检出的提交。
async fn head(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<SubmoduleHead, SubmoduleServiceError> {
    let output = runner
        .run(
            &args(["-C", path, "branch", "--show-current"]),
            None,
            cancel.clone(),
        )
        .await?;
    let branch = trim_line_endings(&output);

    if !branch.is_empty() {
        return Ok(SubmoduleHead::Branch(branch));
    }

    Ok(SubmoduleHead::Detached(
        commit(runner, "HEAD", path, cancel).await?,
    ))
}

/// 解析子模块里一个版本所指的提交；附注标签剥离到其指向的提交。
async fn commit(
    runner: &GitRunner,
    revision: &str,
    path: &str,
    cancel: CancelToken,
) -> Result<String, SubmoduleServiceError> {
    let spec = format!("{revision}^{{commit}}");
    let output = runner
        .run(
            &args([
                "-C",
                path,
                "rev-parse",
                "--verify",
                "--end-of-options",
                &spec,
            ]),
            None,
            cancel,
        )
        .await?;
    let oid = trim_line_endings(&output);

    if !is_valid_object_id(&oid) {
        return Err(SubmoduleServiceError::MalformedOutput(
            "rev-parse".to_owned(),
        ));
    }

    Ok(oid)
}
