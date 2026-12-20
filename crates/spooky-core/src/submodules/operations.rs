//! 子模块增删改移、初始化、更新、同步、配置写入、获取、检出与修复操作。

use std::path::Path;
use std::sync::Arc;

use crate::files::{PathInspection, RepositoryFiles};
use crate::git::{GitExecutionError, GitExecutionOptions, GitOperationSink, GitRunner};
use crate::runtime::CancelToken;

use super::parsing::{SETTINGS_PATTERN, parse_settings, relative_path};
use super::queries::{
    self, args, is_valid_absolute_path, join_repo_path, normalize_git_path, trim_line_endings,
};
use super::{
    SubmoduleConfigurationScope, SubmoduleOption, SubmoduleProblem, SubmoduleRevision,
    SubmoduleServiceError,
};

/// 添加子模块：克隆到工作区里的路径，登记进 `.gitmodules` 并暂存子模块指针。
///
/// 已有同名 Git 目录且未选择复用时返回 `SubmoduleServiceError::GitDirectoryExists`。
pub async fn add(
    runner: &GitRunner,
    url: &str,
    path: &str,
    reuses_git_directory: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let mut arguments = args(["submodule", "add", "--progress"]);

    if reuses_git_directory {
        arguments.push("--force".to_owned());
    }

    arguments.extend(["--".to_owned(), url.to_owned(), path.to_owned()]);

    match runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await
    {
        Ok(_) => Ok(()),

        Err(GitExecutionError::Git(git_err))
            if String::from_utf8_lossy(&git_err.result.stderr).contains("is found locally") =>
        {
            Err(SubmoduleServiceError::GitDirectoryExists {
                name: path.to_owned(),
            })
        }

        Err(err) => Err(err.into()),
    }
}

/// 删掉父仓库 Git 目录里指定名称的子模块 Git 目录，之后添加同名子模块时会重新克隆。
pub async fn remove_git_directory(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let directory = git_directory(runner, name, cancel.clone()).await?;
    RepositoryFiles::new(runner.clone())
        .remove_tree(&directory, cancel)
        .await?;

    Ok(())
}

/// 初始化子模块：把 `.gitmodules` 里的地址等设置复制进仓库本地配置。
pub async fn initialize(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let mut arguments = args(["--literal-pathspecs", "submodule", "init", "--"]);
    arguments.extend(paths.iter().cloned());

    runner.run(&arguments, None, cancel).await?;
    Ok(())
}

/// 更新子模块：未初始化的先初始化，再检出指针所指的提交；`paths` 为 `None` 表示全部子模块。
pub async fn update(
    runner: &GitRunner,
    paths: Option<&[String]>,
    recursive: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let mut arguments = args([
        "--literal-pathspecs",
        "submodule",
        "update",
        "--init",
        "--progress",
    ]);

    if recursive {
        arguments.push("--recursive".to_owned());
    }

    if let Some(selected) = paths {
        arguments.push("--".to_owned());
        arguments.extend(selected.iter().cloned());
    }

    runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 同步子模块的地址：按 `.gitmodules` 改写本地配置与子模块仓库里远端的地址；`paths` 为 `None` 表示全部子模块。
pub async fn synchronize(
    runner: &GitRunner,
    paths: Option<&[String]>,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let mut arguments = args(["--literal-pathspecs", "submodule", "sync"]);

    if let Some(selected) = paths {
        arguments.push("--".to_owned());
        arguments.extend(selected.iter().cloned());
    }

    runner.run(&arguments, None, cancel).await?;
    Ok(())
}

/// 修改子模块的地址，`.gitmodules` 的改动不自动暂存。
pub async fn set_url(
    runner: &GitRunner,
    name: &str,
    url: &str,
    scope: SubmoduleConfigurationScope,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let mut arguments = config_command(scope);
    arguments.push(format!("submodule.{name}.url"));
    arguments.push(url.to_owned());

    runner.run(&arguments, None, cancel).await?;
    Ok(())
}

/// 修改或删除子模块的一个选项；删除未设置的选项不算失败。
pub async fn set_option(
    runner: &GitRunner,
    name: &str,
    option: SubmoduleOption,
    value: Option<&str>,
    scope: SubmoduleConfigurationScope,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let key = format!("submodule.{name}.{}", option.as_str());
    let mut arguments = config_command(scope);

    let Some(text) = value else {
        // 键不存在时 `git config --unset` 以退出码 5 结束。
        arguments.push("--unset".to_owned());
        arguments.push(key);

        let options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 5],
            ..Default::default()
        };

        runner
            .execute(&arguments, None, &options, None, cancel)
            .await?;
        return Ok(());
    };

    arguments.push(key);
    arguments.push(text.to_owned());

    runner.run(&arguments, None, cancel).await?;
    Ok(())
}

/// 在子模块里获取全部远端，不连带获取更深一层的子模块。
pub async fn fetch(
    runner: &GitRunner,
    path: &str,
    prunes: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let mut arguments = args([
        "-C",
        path,
        "fetch",
        "--all",
        "--progress",
        "--no-recurse-submodules",
    ]);

    if prunes {
        arguments.push("--prune".to_owned());
    }

    runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            sink,
            cancel,
        )
        .await?;

    Ok(())
}

/// 在子模块里检出一个分支，或以分离 HEAD 检出一个标签。
pub async fn checkout(
    runner: &GitRunner,
    path: &str,
    revision: &SubmoduleRevision,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let mut arguments = args(["-C", path, "checkout"]);

    if revision.is_tag() {
        arguments.push("--detach".to_owned());
        arguments.push(revision.reference.clone());
    } else {
        arguments.push(revision.name().to_owned());
    }

    arguments.push("--".to_owned());

    runner.run(&arguments, None, cancel).await?;
    Ok(())
}

/// 移动子模块到工作区里的新路径，`.gitmodules` 的路径随之更新并暂存；可同时把名称改成新路径。
pub async fn move_submodule(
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
            Ok(
                move_in_transaction(&scoped, &name, &path, &new_path, renames_submodule, cancel)
                    .await,
            )
        })
        .await?
}

/// 修改子模块名称：改两处配置里的段名，并把父仓库 Git 目录里的子模块 Git 目录搬到新名称下。
pub async fn rename(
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
            let root = match toplevel(&scoped, cancel.clone()).await {
                Ok(root) => root,
                Err(error) => return Ok(Err(error)),
            };

            Ok(rename_in_transaction(&scoped, &name, &path, &new_name, &root, cancel).await)
        })
        .await?
}

/// 删除子模块；本地配置里的段一并删除，父仓库 Git 目录里的子模块 Git 目录保留，重新添加时可复用。
pub async fn delete(
    runner: &GitRunner,
    name: &str,
    path: &str,
    problem: Option<SubmoduleProblem>,
    keeps_working_tree: bool,
    force: bool,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let name = name.to_owned();
    let path = path.to_owned();

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(delete_in_transaction(
                &scoped,
                &name,
                &path,
                problem,
                keeps_working_tree,
                force,
                cancel,
            )
            .await)
        })
        .await?
}

/// 修复配置不完整的子模块：缺少配置时补上 `.gitmodules` 段并吸收 Git 目录，缺少指针时按 `.gitmodules` 重新添加。
pub async fn repair(
    runner: &GitRunner,
    name: &str,
    path: &str,
    problem: Option<SubmoduleProblem>,
    shared_url: Option<&str>,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let name = name.to_owned();
    let path = path.to_owned();
    let shared_url = shared_url.map(str::to_owned);

    runner
        .write_transaction(cancel.clone(), |scoped| async move {
            Ok(repair_in_transaction(
                &scoped,
                &name,
                &path,
                problem,
                shared_url.as_deref(),
                sink,
                cancel,
            )
            .await)
        })
        .await?
}

/// 在已持有的写事务锁内执行子模块移动及可选改名。
pub(crate) async fn move_in_transaction(
    runner: &GitRunner,
    name: &str,
    path: &str,
    new_path: &str,
    renames_submodule: bool,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let root = toplevel(runner, cancel.clone()).await?;

    // `git mv` 不会主动创建目标路径的上级目录。
    if let Some((parent, _)) = new_path.rsplit_once('/') {
        let parent_dir = join_repo_path(&root, parent, runner.is_remote());

        RepositoryFiles::new(runner.clone())
            .create_directory(&parent_dir, cancel.clone())
            .await?;
    }

    runner
        .run(
            &args(["--literal-pathspecs", "mv", "--", path, new_path]),
            None,
            cancel.clone(),
        )
        .await?;

    if renames_submodule && new_path != name {
        rename_in_transaction(runner, name, new_path, new_path, &root, cancel).await?;
    }

    Ok(())
}

/// 在已持有的写事务锁内执行子模块改名。
pub(crate) async fn rename_in_transaction(
    runner: &GitRunner,
    name: &str,
    path: &str,
    new_name: &str,
    root: &str,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let shared_args = args([
        "config",
        "-z",
        "--file",
        ".gitmodules",
        "--get-regexp",
        SETTINGS_PATTERN,
    ]);
    let shared_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..Default::default()
    };

    // 并发检查 `.gitmodules` 现有段名并解析新旧子模块 Git 目录路径。
    let (shared_result, current, target) = tokio::try_join!(
        async {
            runner
                .execute(&shared_args, None, &shared_options, None, cancel.clone())
                .await
                .map_err(SubmoduleServiceError::from)
        },
        git_directory(runner, name, cancel.clone()),
        git_directory(runner, new_name, cancel.clone()),
    )?;

    if parse_settings(&shared_result.stdout)?
        .iter()
        .any(|(entry_name, _)| entry_name == new_name)
    {
        return Err(SubmoduleServiceError::NameInUse(new_name.to_owned()));
    }

    let files = RepositoryFiles::new(runner.clone());
    let inspected = files
        .inspect(
            &[target.clone(), current.clone()],
            PathInspection::Exists,
            cancel.clone(),
        )
        .await?;

    if inspected[0] {
        return Err(SubmoduleServiceError::NameInUse(new_name.to_owned()));
    }

    if inspected[1] {
        let worktree = join_repo_path(root, path, runner.is_remote());
        let populated = is_repository_root(runner, path, root, cancel.clone()).await?;

        if let Some(parent) = parent_directory(&target, runner.is_remote()) {
            files.create_directory(&parent, cancel.clone()).await?;
        }

        files.move_file(&current, &target, cancel.clone()).await?;

        // 搬迁 Git 目录后原有 `core.worktree` 已失效，须按相对路径同时更新 `.git` 与 `core.worktree`。
        if populated {
            let gitfile = format!("gitdir: {}\n", relative_path(&worktree, &target));
            let dot_git = join_repo_path(&worktree, ".git", runner.is_remote());
            let target_config = join_repo_path(&target, "config", runner.is_remote());

            files
                .write(&dot_git, gitfile.as_bytes(), cancel.clone())
                .await?;

            let worktree_rel = relative_path(&target, &worktree);
            runner
                .run(
                    &args([
                        "config",
                        "--file",
                        &target_config,
                        "core.worktree",
                        &worktree_rel,
                    ]),
                    None,
                    cancel.clone(),
                )
                .await?;
        }
    }

    let old_section = format!("submodule.{name}");
    let new_section = format!("submodule.{new_name}");

    runner
        .run(
            &args([
                "config",
                "--file",
                ".gitmodules",
                "--rename-section",
                &old_section,
                &new_section,
            ]),
            None,
            cancel.clone(),
        )
        .await?;

    // 未初始化的子模块在本地配置里没有该段，此时 `git config` 以退出码 128 结束。
    let local_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 128],
        ..Default::default()
    };

    runner
        .execute(
            &args([
                "config",
                "--local",
                "--rename-section",
                &old_section,
                &new_section,
            ]),
            None,
            &local_options,
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 在已持有的写事务锁内执行子模块删除。
pub(crate) async fn delete_in_transaction(
    runner: &GitRunner,
    name: &str,
    path: &str,
    problem: Option<SubmoduleProblem>,
    keeps_working_tree: bool,
    force: bool,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    if !keeps_working_tree && !force {
        let root = toplevel(runner, cancel.clone()).await?;

        if has_local_modifications(runner, path, &root, cancel.clone()).await? {
            return Err(SubmoduleServiceError::LocalModifications);
        }
    }

    match (problem, keeps_working_tree) {
        (None, true) => {
            runner
                .run(
                    &args([
                        "--literal-pathspecs",
                        "rm",
                        "-q",
                        "-f",
                        "--cached",
                        "--",
                        path,
                    ]),
                    None,
                    cancel.clone(),
                )
                .await?;
            remove_shared_section(runner, name, cancel.clone()).await?;
        }

        (None, false) => {
            runner
                .run(
                    &args(["--literal-pathspecs", "rm", "-q", "-f", "--", path]),
                    None,
                    cancel.clone(),
                )
                .await?;
        }

        (Some(issue), _) => {
            // 缺少指针或配置时 `git rm` 不识别该子模块，需分别清理共享段或索引记录及工作区。
            if issue == SubmoduleProblem::MissingPointer {
                remove_shared_section(runner, name, cancel.clone()).await?;
            } else {
                runner
                    .run(
                        &args([
                            "--literal-pathspecs",
                            "rm",
                            "-q",
                            "-f",
                            "--cached",
                            "--",
                            path,
                        ]),
                        None,
                        cancel.clone(),
                    )
                    .await?;
            }

            if !keeps_working_tree {
                runner
                    .run(
                        &args([
                            "--literal-pathspecs",
                            "clean",
                            "-f",
                            "-f",
                            "-d",
                            "-q",
                            "--",
                            path,
                        ]),
                        None,
                        cancel.clone(),
                    )
                    .await?;
            }
        }
    }

    // 本地配置里的段不随 `git rm` 删除；段不存在时 `git config` 以退出码 128 退出。
    let section = format!("submodule.{name}");
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 128],
        ..Default::default()
    };

    runner
        .execute(
            &args(["config", "--local", "--remove-section", &section]),
            None,
            &options,
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 在已持有的写事务锁内执行子模块修复。
async fn repair_in_transaction(
    runner: &GitRunner,
    name: &str,
    path: &str,
    problem: Option<SubmoduleProblem>,
    shared_url: Option<&str>,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    match problem {
        None => Ok(()),

        Some(SubmoduleProblem::MissingConfiguration) => {
            let root = toplevel(runner, cancel.clone()).await?;

            if !is_repository_root(runner, path, &root, cancel.clone()).await? {
                return Err(SubmoduleServiceError::MissingRemoteUrl);
            }

            let Some(url) = queries::remote_url(runner, path, cancel.clone()).await? else {
                return Err(SubmoduleServiceError::MissingRemoteUrl);
            };

            let path_key = format!("submodule.{path}.path");
            let url_key = format!("submodule.{path}.url");
            let mut path_command = config_command(SubmoduleConfigurationScope::Shared);
            path_command.extend([path_key, path.to_owned()]);
            let mut url_command = config_command(SubmoduleConfigurationScope::Shared);
            url_command.extend([url_key, url]);

            runner.run(&path_command, None, cancel.clone()).await?;
            runner.run(&url_command, None, cancel.clone()).await?;
            runner
                .run(
                    &args(["--literal-pathspecs", "add", "--", ".gitmodules"]),
                    None,
                    cancel.clone(),
                )
                .await?;
            runner
                .run(
                    &args(["--literal-pathspecs", "submodule", "init", "--", path]),
                    None,
                    cancel.clone(),
                )
                .await?;
            runner
                .run(
                    &args([
                        "--literal-pathspecs",
                        "submodule",
                        "absorbgitdirs",
                        "--",
                        path,
                    ]),
                    None,
                    cancel,
                )
                .await?;

            Ok(())
        }

        Some(SubmoduleProblem::MissingPointer) => {
            let Some(url) = shared_url else {
                return Err(SubmoduleServiceError::MissingRemoteUrl);
            };

            runner
                .execute(
                    &args([
                        "submodule",
                        "add",
                        "--progress",
                        "--force",
                        "--name",
                        name,
                        "--",
                        url,
                        path,
                    ]),
                    None,
                    &GitExecutionOptions::default(),
                    sink,
                    cancel,
                )
                .await?;

            Ok(())
        }
    }
}

/// 读写子模块设置的 `git config` 命令前缀。
pub(crate) fn config_command(scope: SubmoduleConfigurationScope) -> Vec<String> {
    match scope {
        SubmoduleConfigurationScope::Shared => args(["config", "--file", ".gitmodules"]),
        SubmoduleConfigurationScope::Local => args(["config", "--local"]),
    }
}

/// 父仓库 Git 目录里存放指定名称子模块 Git 目录的绝对路径。
pub(crate) async fn git_directory(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<String, SubmoduleServiceError> {
    let output = runner
        .run(
            &args(["rev-parse", "--path-format=absolute", "--git-common-dir"]),
            None,
            cancel,
        )
        .await?;
    let common = trim_line_endings(&output);

    if !is_valid_absolute_path(&common, runner.is_remote()) {
        return Err(SubmoduleServiceError::MalformedOutput(
            "rev-parse".to_owned(),
        ));
    }

    Ok(join_repo_path(
        &common,
        &format!("modules/{name}"),
        runner.is_remote(),
    ))
}

/// 父仓库工作区根目录的绝对路径。
pub(crate) async fn toplevel(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<String, SubmoduleServiceError> {
    let output = runner
        .run(&args(["rev-parse", "--show-toplevel"]), None, cancel)
        .await?;
    let path = trim_line_endings(&output);

    if !is_valid_absolute_path(&path, runner.is_remote()) {
        return Err(SubmoduleServiceError::MalformedOutput(
            "rev-parse".to_owned(),
        ));
    }

    Ok(path)
}

/// 判断路径上是否为独立仓库的工作区根目录；若不是，则在该路径执行的 Git 会回溯到父仓库。
pub(crate) async fn is_repository_root(
    runner: &GitRunner,
    path: &str,
    root: &str,
    cancel: CancelToken,
) -> Result<bool, SubmoduleServiceError> {
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 128],
        ..Default::default()
    };

    let result = runner
        .execute(
            &args(["-C", path, "rev-parse", "--show-toplevel"]),
            None,
            &options,
            None,
            cancel,
        )
        .await?;

    if result.exit_code() != Some(0) {
        return Ok(false);
    }

    let found_root = trim_line_endings(&result.stdout);
    let expected = join_repo_path(root, path, runner.is_remote());

    Ok(normalize_git_path(&found_root) == normalize_git_path(&expected))
}

/// 判断路径上的独立仓库里是否有改动或未跟踪文件；路径上没有仓库时返回 `false`。
pub(crate) async fn has_local_modifications(
    runner: &GitRunner,
    path: &str,
    root: &str,
    cancel: CancelToken,
) -> Result<bool, SubmoduleServiceError> {
    if !is_repository_root(runner, path, root, cancel.clone()).await? {
        return Ok(false);
    }

    let output = runner
        .run(
            &args([
                "-C",
                path,
                "status",
                "--porcelain=v2",
                "-z",
                "--untracked-files=all",
            ]),
            None,
            cancel,
        )
        .await?;

    Ok(!output.is_empty())
}

/// 检查仓库所在机器上的路径是否存在。
pub(crate) async fn exists(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<bool, SubmoduleServiceError> {
    let flags = RepositoryFiles::new(runner.clone())
        .inspect(&[path.to_owned()], PathInspection::Exists, cancel)
        .await?;

    Ok(flags == [true])
}

/// 删掉 `.gitmodules` 里的一段并暂存；段不存在时 `git config` 以退出码 128 退出。
async fn remove_shared_section(
    runner: &GitRunner,
    name: &str,
    cancel: CancelToken,
) -> Result<(), SubmoduleServiceError> {
    let section = format!("submodule.{name}");
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 128],
        ..Default::default()
    };

    runner
        .execute(
            &args([
                "config",
                "--file",
                ".gitmodules",
                "--remove-section",
                &section,
            ]),
            None,
            &options,
            None,
            cancel.clone(),
        )
        .await?;

    runner
        .run(
            &args(["--literal-pathspecs", "add", "--", ".gitmodules"]),
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 提取路径的父目录：远端按 `/` 切分，本机交由 `Path::parent` 兼容正反斜杠与盘符根。
fn parent_directory(path: &str, is_remote: bool) -> Option<String> {
    if is_remote {
        return path
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_owned())
            .filter(|parent| !parent.is_empty());
    }

    Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
}
