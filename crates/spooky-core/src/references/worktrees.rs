//! 工作树清单、变更与修复前校验。

use std::path::Path;
use std::sync::Arc;

use crate::files::{PathInspection, RepositoryFileError, RepositoryFiles};
use crate::git::{
    GitErrorKind, GitExecutionError, GitExecutionOptions, GitOperationSink, GitRunner,
};
use crate::runtime::CancelToken;

use super::ReferenceError;

/// Git 登记的一棵工作树。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// 工作树在仓库所在机器上的绝对路径。
    pub path: String,

    /// 检出的对象。
    pub head: Option<String>,

    /// 检出的完整分支引用。
    pub branch: Option<String>,

    /// 是否为主工作树。
    pub is_main: bool,

    /// 是否为当前执行命令的工作树。
    pub is_current: bool,

    /// 是否为没有工作区的裸仓库。
    pub is_bare: bool,

    /// 锁定原因，锁定但未写原因时为空字符串。
    pub lock_reason: Option<String>,

    /// 失效原因，失效但未写原因时为空字符串。
    pub prunable_reason: Option<String>,
}

/// 工作树修复条件中第一条未满足的条件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeRepairProblem {
    /// 工作树已有效或已不在登记中。
    NotNeeded,

    /// 选定目录不存在。
    DirectoryMissing,

    /// 选定目录内没有 `.git` 文件。
    GitFileMissing,

    /// `.git` 文件无法读取或不含有效的 gitdir 行。
    GitFileUnreadable,

    /// `.git` 指向另一仓库的登记。
    OtherRepository,
}

/// 读取工作树清单并标记当前工作树，修正子模块主工作树的路径。
pub async fn list(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<Worktree>, ReferenceError> {
    let list_command = [
        "worktree".into(),
        "list".into(),
        "--porcelain".into(),
        "-z".into(),
    ];
    let location_command = [
        "rev-parse".into(),
        "--path-format=absolute".into(),
        "--git-dir".into(),
        "--git-common-dir".into(),
        "--show-toplevel".into(),
    ];

    let (listed, located) = tokio::join!(
        runner.run(&list_command, None, cancel.clone()),
        runner.run(&location_command, None, cancel.clone()),
    );

    let mut worktrees = parse_list(&listed?)?;
    let located = located?;
    let location_text = String::from_utf8_lossy(&located);
    let lines: Vec<_> = location_text
        .split_terminator('\n')
        .map(|path| git_path_line(runner, path))
        .collect();

    // 目录名可能含换行。这时单独运行每个查询，只去掉 Git 添加的行结束符。
    let (git_dir, common_dir, toplevel) = if let [git, common, root] = lines.as_slice()
        && [git, common, root]
            .iter()
            .all(|path| is_absolute(runner, path))
    {
        ((*git).to_owned(), (*common).to_owned(), (*root).to_owned())
    } else {
        let (git, common, root) = tokio::join!(
            read_git_path(runner, "--git-dir", cancel.clone()),
            read_git_path(runner, "--git-common-dir", cancel.clone()),
            read_git_path(runner, "--show-toplevel", cancel),
        );
        (git?, common?, root?)
    };

    // 子模块的主工作树在清单中写作 Git 目录，实际位置由 show-toplevel 给出。
    let is_main_repository = git_dir == common_dir;
    for worktree in &mut worktrees {
        worktree.is_current = if is_main_repository {
            worktree.is_main
        } else {
            worktree.path == toplevel
        };

        if worktree.is_current {
            worktree.path.clone_from(&toplevel);
        }
    }

    Ok(worktrees)
}

/// 以 NUL 读取清单中的属性，连续两个 NUL 结束一个工作树。
pub(super) fn parse_list(data: &[u8]) -> Result<Vec<Worktree>, ReferenceError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    let malformed = || ReferenceError::MalformedOutput("worktree".to_owned());
    let fields = data.strip_suffix(&[0, 0]).ok_or_else(malformed)?;
    let fields: Vec<_> = fields.split(|&byte| byte == 0).collect();

    fields
        .split(|field| field.is_empty())
        .enumerate()
        .map(|(index, record)| {
            let path = record
                .first()
                .and_then(|field| field.strip_prefix(b"worktree "))
                .filter(|path| !path.is_empty())
                .ok_or_else(malformed)?;

            Ok(Worktree {
                path: String::from_utf8_lossy(path).into_owned(),
                head: attribute(record, b"HEAD", false),
                branch: attribute(record, b"branch", false),
                is_main: index == 0,
                is_current: false,
                is_bare: record.contains(&b"bare".as_slice()),
                lock_reason: attribute(record, b"locked", true),
                prunable_reason: attribute(record, b"prunable", true),
            })
        })
        .collect()
}

/// 新建工作树，检出指定分支或版本，并流出 Git 进度。
pub async fn add(
    runner: &GitRunner,
    path: &str,
    revision: &str,
    detach: bool,
    force: bool,
    sink: Option<Arc<dyn GitOperationSink>>,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let mut arguments = vec!["worktree".into(), "add".into()];

    arguments.extend(detach.then(|| "--detach".into()));
    arguments.extend(force.then(|| "--force".into()));
    arguments.extend(["--".into(), path.into(), revision.into()]);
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

/// 移动链接工作树，保留工作区内容。
pub async fn move_worktree(
    runner: &GitRunner,
    path: &str,
    destination: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    runner
        .run(
            &[
                "worktree".into(),
                "move".into(),
                "--".into(),
                path.into(),
                destination.into(),
            ],
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 删除工作树，目录已不存在时由 Git 清除登记。
pub async fn remove(
    runner: &GitRunner,
    path: &str,
    force: bool,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let mut arguments = vec!["worktree".into(), "remove".into()];
    arguments.extend(force.then(|| "--force".into()));
    arguments.extend(["--".into(), path.into()]);

    runner.run(&arguments, None, cancel).await?;

    Ok(())
}

/// 修复手动移走的工作树。
pub async fn repair(
    runner: &GitRunner,
    location: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    runner
        .run(
            &[
                "worktree".into(),
                "repair".into(),
                "--".into(),
                location.into(),
            ],
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 核对候选目录中的 gitdir 是否指向本仓库的工作树登记。
pub async fn validate_repair(
    runner: &GitRunner,
    path: &str,
    directory: &str,
    cancel: CancelToken,
) -> Result<(), ReferenceError> {
    let (worktrees, common_directory) = tokio::join!(
        list(runner, cancel.clone()),
        read_git_path(runner, "--git-common-dir", cancel.clone()),
    );

    let worktrees = worktrees?;
    let common_directory = common_directory?;

    // 有效或已移除的工作树没有待修复的链接。
    if !worktrees
        .iter()
        .any(|tree| tree.path == path && (tree.is_bare || tree.prunable_reason.is_some()))
    {
        return Err(ReferenceError::WorktreeRepair(
            WorktreeRepairProblem::NotNeeded,
        ));
    }

    // 路径属于 Git 所在的机器，服务器仓库经远端文件服务探测并读取。
    let files = RepositoryFiles::new(runner.clone());
    if files
        .inspect(
            &[directory.to_owned()],
            PathInspection::Exists,
            cancel.clone(),
        )
        .await
        .map_err(ReferenceError::File)?
        != [true]
    {
        return Err(ReferenceError::WorktreeRepair(
            WorktreeRepairProblem::DirectoryMissing,
        ));
    }

    let contents = match files.read(&[format!("{directory}/.git")], cancel).await {
        Ok(contents) => contents,
        Err(error @ RepositoryFileError::Execution(GitExecutionError::Ssh(_))) => {
            return Err(ReferenceError::File(error));
        }
        Err(RepositoryFileError::Execution(GitExecutionError::Git(error)))
            if error.kind == GitErrorKind::Cancelled =>
        {
            return Err(ReferenceError::Git(error));
        }
        Err(_) => {
            return Err(ReferenceError::WorktreeRepair(
                WorktreeRepairProblem::GitFileUnreadable,
            ));
        }
    };
    let (_, data) = contents.first().ok_or(ReferenceError::WorktreeRepair(
        WorktreeRepairProblem::GitFileMissing,
    ))?;

    // 相对地址以选中的工作树目录为基准，比较时清理路径中的点分量。
    let contents = String::from_utf8_lossy(data);
    let gitdir = contents
        .trim()
        .strip_prefix("gitdir: ")
        .filter(|path| !path.is_empty() && !path.contains('\n'))
        .ok_or(ReferenceError::WorktreeRepair(
            WorktreeRepairProblem::GitFileUnreadable,
        ))?;
    let resolved = if is_absolute(runner, gitdir) {
        gitdir.to_owned()
    } else {
        format!("{directory}/{gitdir}")
    };
    let resolved = files.normalized(&resolved);
    let worktrees_dir = files.normalized(&format!("{common_directory}/worktrees"));

    let is_registered = if runner.location().host().is_some() {
        resolved
            .strip_prefix(&worktrees_dir)
            .is_some_and(|tail| tail.starts_with('/') && tail.len() > 1)
    } else {
        Path::new(&resolved)
            .strip_prefix(&worktrees_dir)
            .is_ok_and(|tail| !tail.as_os_str().is_empty())
    };

    if !is_registered {
        return Err(ReferenceError::WorktreeRepair(
            WorktreeRepairProblem::OtherRepository,
        ));
    }

    Ok(())
}

/// 取属性值，允许无值的锁定与失效标记使用空字符串。
fn attribute(record: &[&[u8]], name: &[u8], flag: bool) -> Option<String> {
    record.iter().find_map(|field| {
        if flag && *field == name {
            return Some(String::new());
        }

        field
            .strip_prefix(name)?
            .strip_prefix(b" ")
            .map(|value| String::from_utf8_lossy(value).into_owned())
    })
}

/// 仓库路径按目标机器的语义判断，远端路径遵循 POSIX。
fn is_absolute(runner: &GitRunner, path: &str) -> bool {
    if runner.location().host().is_some() {
        path.starts_with('/')
    } else {
        Path::new(path).is_absolute()
    }
}

/// Windows 本机 Git 可能写出 CRLF；POSIX 文件名末尾的 CR 属于路径。
fn git_path_line<'a>(runner: &GitRunner, path: &'a str) -> &'a str {
    if cfg!(windows) && runner.location().host().is_none() {
        path.strip_suffix('\r').unwrap_or(path)
    } else {
        path
    }
}

/// 读取单个绝对 Git 路径，保留文件名中的换行。
async fn read_git_path(
    runner: &GitRunner,
    query: &str,
    cancel: CancelToken,
) -> Result<String, ReferenceError> {
    let output = runner
        .run(
            &[
                "rev-parse".into(),
                "--path-format=absolute".into(),
                query.into(),
            ],
            None,
            cancel,
        )
        .await?;
    let line = String::from_utf8_lossy(output.strip_suffix(b"\n").unwrap_or(&output));
    let path = git_path_line(runner, &line);

    if is_absolute(runner, path) {
        Ok(path.to_owned())
    } else {
        Err(ReferenceError::MalformedOutput("rev-parse".to_owned()))
    }
}
