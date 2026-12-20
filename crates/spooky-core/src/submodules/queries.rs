//! 子模块只读查询（清单、工作区概况、远端地址、可检出版本与父仓库位置）及跨平台路径辅助。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::configuration::{config_non_empty, parse_config_records_matching};
use crate::files::strip_windows_verbatim_prefix;
use crate::git::{GitCommandResult, GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;
use crate::working_copy;

use super::parsing::{
    SETTINGS_PATTERN, STATUS_COMMAND, natural_cmp, parse_gitlinks, parse_revisions, parse_settings,
    parse_status, resolved_url,
};
use super::{
    StatusRecord, Submodule, SubmoduleProblem, SubmoduleRevision, SubmoduleServiceError,
    SubmoduleSettings, SubmoduleState, SubmoduleSummary,
};

/// 读取全部子模块，按路径自然顺序排序；配置不完整的子模块同样列出，并标出原因。
pub async fn list(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Vec<Submodule>, SubmoduleServiceError> {
    let shared_args = args([
        "config",
        "-z",
        "--file",
        ".gitmodules",
        "--get-regexp",
        SETTINGS_PATTERN,
    ]);
    let local_args = args(["config", "-z", "--local", "--get-regexp", SETTINGS_PATTERN]);
    let status_args = args(STATUS_COMMAND.iter().copied());

    let config_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..Default::default()
    };
    let status_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1, 128],
        ..Default::default()
    };

    // 并发读取 `.gitmodules`、本地配置与状态。
    let (shared_result, local_result, status_result) = tokio::try_join!(
        runner.execute(&shared_args, None, &config_options, None, cancel.clone()),
        runner.execute(&local_args, None, &config_options, None, cancel.clone()),
        runner.execute(&status_args, None, &status_options, None, cancel.clone()),
    )?;

    let shared = parse_settings(&shared_result.stdout)?;
    let local_entries = parse_settings(&local_result.stdout)?;
    let mut local: HashMap<String, SubmoduleSettings> = HashMap::with_capacity(local_entries.len());

    for (name, settings) in local_entries {
        local.entry(name).or_insert(settings);
    }

    let configured: Vec<(String, String, SubmoduleSettings)> = shared
        .iter()
        .filter_map(|(name, settings)| {
            settings
                .path
                .as_ref()
                .map(|path| (path.clone(), name.clone(), settings.clone()))
        })
        .collect();

    let configured_paths: Vec<String> =
        configured.iter().map(|(path, _, _)| path.clone()).collect();
    let shared_settings: Vec<SubmoduleSettings> =
        shared.into_iter().map(|(_, settings)| settings).collect();

    // 拿到共享/本地配置与初始状态后，并发读取索引指针及状态记录与相对地址基准。
    let ((gitlinks, records), base) = tokio::try_join!(
        read_gitlinks_and_records(runner, &status_result, &configured_paths, cancel.clone()),
        resolution_base(runner, &shared_settings, &local, cancel),
    )?;

    let mut submodules: Vec<Submodule> = configured
        .into_iter()
        .map(|(path, name, settings)| {
            build_submodule(
                &path,
                &name,
                settings,
                local.get(&name).cloned(),
                gitlinks.get(&path),
                records.get(&path),
                base.as_deref(),
            )
        })
        .collect();

    let unconfigured = gitlinks
        .into_iter()
        .filter(|(path, _)| !configured_paths.contains(path))
        .map(|(path, pointer)| Submodule {
            name: path.clone(),
            path,
            shared: None,
            local: None,
            pointer,
            checked_out: None,
            state: SubmoduleState::Uninitialized,
            problem: Some(SubmoduleProblem::MissingConfiguration),
            needs_synchronizing: false,
        });

    submodules.extend(unconfigured);
    submodules.sort_by(|left, right| natural_cmp(&left.path, &right.path));

    Ok(submodules)
}

/// 读取已检出子模块的工作区概况；检出的提交与指针不同时并发数出两者之间的提交数。
pub async fn summary(
    runner: &GitRunner,
    path: &str,
    state: SubmoduleState,
    pointer: Option<&str>,
    cancel: CancelToken,
) -> Result<SubmoduleSummary, SubmoduleServiceError> {
    let status_args = args([
        "-C",
        path,
        "status",
        "--porcelain=v2",
        "-z",
        "--untracked-files=all",
    ]);

    if state == SubmoduleState::Updated
        && let Some(pointer_oid) = pointer
    {
        let range = format!("{pointer_oid}...HEAD");
        let rev_list_args = args(["-C", path, "rev-list", "--left-right", "--count", &range]);
        let rev_list_options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 128],
            ..Default::default()
        };

        let (status_output, counts_result) = tokio::try_join!(
            runner.run(&status_args, None, cancel.clone()),
            runner.execute(&rev_list_args, None, &rev_list_options, None, cancel),
        )?;

        let changes = working_copy::parse_status(&status_output)?.entries.len() as u64;
        let (ahead, behind) = parse_rev_list_counts(&counts_result);

        return Ok(SubmoduleSummary {
            changes,
            ahead,
            behind,
        });
    }

    let status_output = runner.run(&status_args, None, cancel).await?;
    let changes = working_copy::parse_status(&status_output)?.entries.len() as u64;

    Ok(SubmoduleSummary {
        changes,
        ahead: 0,
        behind: 0,
    })
}

/// 子模块仓库里远端的地址：优先 `origin`，没有时取按字典序排列的第一个远端；没有远端时返回 `None`。
pub async fn remote_url(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<Option<String>, SubmoduleServiceError> {
    let pattern = r"^remote\..*\.url$";
    let command = args([
        "-C",
        path,
        "config",
        "-z",
        "--local",
        "--get-regexp",
        pattern,
    ]);
    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..Default::default()
    };

    let result = runner
        .execute(&command, None, &options, None, cancel)
        .await?;
    let values = parse_config_records_matching(
        &result.stdout,
        |key| key.starts_with("remote.") && key.ends_with(".url"),
        "config",
    )?;

    if let Some(origin) = config_non_empty(values.get("remote.origin.url")) {
        return Ok(Some(origin));
    }

    let mut keys: Vec<&String> = values.keys().collect();
    keys.sort();

    Ok(keys
        .into_iter()
        .find_map(|key| config_non_empty(values.get(key))))
}

/// 读取子模块里可以检出的本地分支与标签，分支在前，各自按自然顺序排序。
pub async fn revisions(
    runner: &GitRunner,
    path: &str,
    checked_out: Option<&str>,
    cancel: CancelToken,
) -> Result<Vec<SubmoduleRevision>, SubmoduleServiceError> {
    let data = references(runner, path, cancel).await?;
    parse_revisions(&data, checked_out)
}

/// 子模块里称呼一个提交的名字：HEAD 停在分支上时返回分支名；分离 HEAD 时返回指向该提交且排序最前的标签名；否则为 `None`。
pub async fn revision_name(
    runner: &GitRunner,
    path: &str,
    commit: &str,
    cancel: CancelToken,
) -> Result<Option<String>, SubmoduleServiceError> {
    let items = revisions(runner, path, Some(commit), cancel).await?;
    Ok(items
        .into_iter()
        .find(|item| item.is_current)
        .map(|item| item.name().to_owned()))
}

/// 本仓库作为子模块时父仓库工作区的绝对路径；不是子模块时返回 `None`。
pub async fn superproject(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<String>, SubmoduleServiceError> {
    let output = runner
        .run(
            &args(["rev-parse", "--show-superproject-working-tree"]),
            None,
            cancel,
        )
        .await?;
    let path = trim_line_endings(&output);

    if path.is_empty() {
        Ok(None)
    } else {
        Ok(Some(path))
    }
}

/// 从索引读取子模块指针；路径列表为空时不执行命令。
pub(crate) async fn pointers(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<HashMap<String, Option<String>>, SubmoduleServiceError> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }

    let mut command = args(["--literal-pathspecs", "ls-files", "-s", "-z", "--"]);
    command.extend(paths.iter().cloned());

    let output = runner.run(&command, None, cancel).await?;
    parse_gitlinks(&output)
}

/// 校验路径是否为有效的绝对路径：远端要求以 `/` 开头，本机使用 `Path::is_absolute()`，并拒绝换行字符。
pub(crate) fn is_valid_absolute_path(path: &str, is_remote: bool) -> bool {
    if path.is_empty() || path.contains(['\r', '\n']) {
        return false;
    }

    if is_remote {
        path.starts_with('/')
    } else {
        Path::new(path).is_absolute()
    }
}

/// 将相对子路径拼接到仓库基准路径上：远端使用 `/` 拼接，本机按 `/` 逐段 `Path::join` 并剥离 Windows 逐字前缀。
pub(crate) fn join_repo_path(base: &str, relative: &str, is_remote: bool) -> String {
    if is_remote {
        let trimmed_base = base.trim_end_matches('/');
        let trimmed_rel = relative.trim_start_matches('/');

        if trimmed_rel.is_empty() {
            return trimmed_base.to_owned();
        }

        return format!("{trimmed_base}/{trimmed_rel}");
    }

    let mut joined = PathBuf::from(base);

    for segment in relative.split('/').filter(|part| !part.is_empty()) {
        joined.push(segment);
    }

    strip_windows_verbatim_prefix(&joined)
        .to_string_lossy()
        .into_owned()
}

/// 规范化 Git 返回或本地拼接的路径用于前缀与相等性比较：将 `\` 替换为 `/`、去除尾部 `/` 并统一 Windows 盘符大小写。
pub(crate) fn normalize_git_path(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");

    if normalized.len() > 1 {
        while normalized.ends_with('/') {
            normalized.pop();
        }
    }

    let bytes = normalized.as_bytes();

    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/')
    {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let mut buf = [0u8; 1];
        let lower = drive.encode_utf8(&mut buf);
        normalized.replace_range(0..1, lower);
    }

    normalized
}

/// 将字节输出按 UTF-8 宽容解码并去除末尾 `\r` / `\n`。
pub(crate) fn trim_line_endings(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches(['\r', '\n'])
        .to_owned()
}

/// 将静态或借用字符串切片构造为 `Vec<String>` 参数列表。
pub(crate) fn args<'a>(items: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    items.into_iter().map(str::to_owned).collect()
}

/// 综合 `submodule--helper status` 与 `ls-files` 获取子模块索引指针及状态记录。
async fn read_gitlinks_and_records(
    runner: &GitRunner,
    status_result: &GitCommandResult,
    configured_paths: &[String],
    cancel: CancelToken,
) -> Result<
    (
        HashMap<String, Option<String>>,
        HashMap<String, StatusRecord>,
    ),
    SubmoduleServiceError,
> {
    if status_result.exit_code() == Some(0)
        && let Ok(parsed) = parse_status(&status_result.stdout, configured_paths)
    {
        let paths: Vec<String> = parsed.keys().cloned().collect();
        let gitlinks = pointers(runner, &paths, cancel).await?;
        return Ok((gitlinks, parsed));
    }

    let ls_output = runner
        .run(&args(["ls-files", "-s", "-z"]), None, cancel.clone())
        .await?;
    let gitlinks = parse_gitlinks(&ls_output)?;
    let valid_paths: Vec<String> = configured_paths
        .iter()
        .filter(|path| gitlinks.contains_key(path.as_str()))
        .cloned()
        .collect();
    let records = status_records(runner, &valid_paths, cancel).await?;

    Ok((gitlinks, records))
}

/// 读取子模块里的本地分支与标签原始记录。
async fn references(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<Vec<u8>, SubmoduleServiceError> {
    let command = args([
        "-C",
        path,
        "for-each-ref",
        "--format=%(refname)%00%(HEAD)%00%(objectname)%00%(*objectname)",
        "refs/heads",
        "refs/tags",
    ]);

    Ok(runner.run(&command, None, cancel).await?)
}

/// 只对配置完整的路径读取状态；仍失败时按状态未知处理。
async fn status_records(
    runner: &GitRunner,
    paths: &[String],
    cancel: CancelToken,
) -> Result<HashMap<String, StatusRecord>, SubmoduleServiceError> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }

    let mut command = vec!["--literal-pathspecs".to_owned()];
    command.extend(STATUS_COMMAND.iter().map(|part| (*part).to_owned()));
    command.push("--".to_owned());
    command.extend(paths.iter().cloned());

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1, 128],
        ..Default::default()
    };

    let result = runner
        .execute(&command, None, &options, None, cancel)
        .await?;

    if result.exit_code() != Some(0) {
        return Ok(HashMap::new());
    }

    parse_status(&result.stdout, paths)
}

/// 计算相对地址换算所需的基准地址；不存在已初始化的相对地址时不执行命令，返回 `None`。
async fn resolution_base(
    runner: &GitRunner,
    shared: &[SubmoduleSettings],
    local: &HashMap<String, SubmoduleSettings>,
    cancel: CancelToken,
) -> Result<Option<String>, SubmoduleServiceError> {
    let needs_base = shared.iter().any(|settings| {
        settings
            .url
            .as_deref()
            .is_some_and(|url| url.starts_with("./") || url.starts_with("../"))
    });

    if !needs_base || local.is_empty() {
        return Ok(None);
    }

    let pattern = r"^(remote\..*\.url|branch\..*\.remote)$";
    let branch_args = args(["branch", "--show-current"]);
    let toplevel_args = args(["rev-parse", "--show-toplevel"]);
    let config_args = args(["config", "-z", "--get-regexp", pattern]);
    let config_options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..Default::default()
    };

    let (branch_out, toplevel_out, config_result) = tokio::try_join!(
        runner.run(&branch_args, None, cancel.clone()),
        runner.run(&toplevel_args, None, cancel.clone()),
        runner.execute(&config_args, None, &config_options, None, cancel),
    )?;

    let branch = trim_line_endings(&branch_out);
    let toplevel = trim_line_endings(&toplevel_out);
    let values = parse_config_records_matching(
        &config_result.stdout,
        |key| {
            (key.starts_with("remote.") && key.ends_with(".url"))
                || (key.starts_with("branch.") && key.ends_with(".remote"))
        },
        "config",
    )?;

    let remotes: Vec<&str> = values
        .keys()
        .filter_map(|key| key.strip_prefix("remote.")?.strip_suffix(".url"))
        .collect();

    let branch_remote_key = format!("branch.{branch}.remote");
    let remote = config_non_empty(values.get(&branch_remote_key)).unwrap_or_else(|| {
        if remotes.len() == 1 {
            remotes[0].to_owned()
        } else {
            "origin".to_owned()
        }
    });

    let remote_url_key = format!("remote.{remote}.url");
    Ok(Some(
        config_non_empty(values.get(&remote_url_key)).unwrap_or(toplevel),
    ))
}

/// 解析 `rev-list --left-right --count <pointer>...HEAD` 输出；指针尚未获取进子模块时返回 `(0, 0)`。
fn parse_rev_list_counts(result: &GitCommandResult) -> (u64, u64) {
    if result.exit_code() != Some(0) {
        return (0, 0);
    }

    let text = String::from_utf8_lossy(&result.stdout);
    let values: Vec<u64> = text
        .split_whitespace()
        .filter_map(|token| token.parse::<u64>().ok())
        .collect();

    if values.len() == 2 {
        (values[1], values[0])
    } else {
        (0, 0)
    }
}

/// 由 `.gitmodules` 的一段与索引、本地配置、状态结果组装 `Submodule`。
fn build_submodule(
    path: &str,
    name: &str,
    settings: SubmoduleSettings,
    local: Option<SubmoduleSettings>,
    gitlink: Option<&Option<String>>,
    record: Option<&StatusRecord>,
    base: Option<&str>,
) -> Submodule {
    let problem = if gitlink.is_none() {
        Some(SubmoduleProblem::MissingPointer)
    } else {
        None
    };

    // 已检出时状态行给出的是检出的提交；未检出与冲突时没有检出的提交。
    let state = record.map(|rec| rec.state).unwrap_or_else(|| {
        if problem.is_none() {
            SubmoduleState::Unknown
        } else {
            SubmoduleState::Uninitialized
        }
    });

    let checked_out = if matches!(state, SubmoduleState::Clean | SubmoduleState::Updated) {
        record.map(|rec| rec.commit.clone())
    } else {
        None
    };

    // 本地地址与按同样规则换算后的共享地址不同时需要同步；换算不了的相对地址不提示。
    let mut needs_synchronizing = false;

    if let (Some(local_url), Some(shared_url)) = (
        local.as_ref().and_then(|item| item.url.as_deref()),
        settings.url.as_deref(),
    ) {
        let resolved = match base {
            Some(base_url) => resolved_url(shared_url, base_url),
            None => Some(shared_url.to_owned()),
        };

        needs_synchronizing = resolved.is_some_and(|value| value != local_url);
    }

    Submodule {
        name: name.to_owned(),
        path: path.to_owned(),
        shared: Some(settings),
        local,
        pointer: gitlink.and_then(|entry| entry.clone()),
        checked_out,
        state,
        problem,
        needs_synchronizing,
    }
}
