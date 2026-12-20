//! 主机级仓库克隆、连接检查、Git LFS 前置校验与本机 `git-svn` 原子克隆。

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::files::strip_windows_verbatim_prefix;
use crate::foundation::random_bytes;
use crate::git::{
    GitCommandResult, GitErrorKind, GitExecutionError, GitExecutionOptions, GitOperationEvent,
    GitOperationSink, GitOutputEvent, GitRunner,
};
use crate::process::OutputMode;
use crate::references::ReferenceError;
use crate::references::remotes::validate_url;
use crate::runtime::CancelToken;
use crate::ssh::{
    SshConnection, SshHostCommand, SshOperationEvent, SshOperationSink, redact_url_passwords_in_arg,
};
use crate::svn::SvnFailure;

use super::progress::{CloneProgress, CloneProgressParser};
use super::{
    HostOperationError, classify_local_io_error, normalize_host_path, parent_path,
    prepare_local_directory,
};

/// 仓库克隆行为的可选控制项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CloneOptions {
    /// 是否同时克隆并检出全部子模块（`--recurse-submodules`）。
    pub recurse_submodules: bool,

    /// 是否要求目标机器已安装并启用 Git LFS 过滤器。
    pub lfs: bool,
}

/// `git-svn` 克隆使用的仓库目录布局。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SvnCloneLayout {
    /// 单一路径导入（不附加布局选项）。
    Single,

    /// 标准 `trunk` / `branches` / `tags` 布局（`--stdlayout`）。
    Standard,

    /// 自定义主干、分支与标签相对路径。
    Custom {
        /// 主干路径（必填且非空）。
        trunk: String,

        /// 分支目录路径（空字符串时忽略）。
        branches: String,

        /// 标签目录路径（空字符串时忽略）。
        tags: String,
    },
}

/// 克隆操作的实时事件与进度接收端接口。
pub trait CloneOperationSink: Send + Sync {
    /// 转发底层 Git 生命周期与原始输出事件。
    fn on_event(&self, event: GitOperationEvent);

    /// 接收从流式输出解析出的最新克隆进度。
    fn on_progress(&self, progress: CloneProgress);
}

/// 从仓库地址提取默认目标目录名：去掉协议、结尾的 `/` 与 `.git`，取最后一个 `/` 或 `:` 之后的段。
pub fn directory_name_for_url(url: &str) -> Option<String> {
    let mut text = url.trim_matches(|ch: char| {
        ch.is_whitespace()
            && !matches!(
                ch,
                '\n' | '\r' | '\u{000b}' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
            )
    });

    if let Some(scheme_index) = text.find("://") {
        text = &text[scheme_index + 3..];
    }

    while text.ends_with('/') {
        text = &text[..text.len() - 1];
    }

    if let Some(stripped) = text.strip_suffix(".git") {
        text = stripped;
    }

    while text.ends_with('/') {
        text = &text[..text.len() - 1];
    }

    let name = text
        .split(['/', ':'])
        .rfind(|segment| !segment.is_empty())?;

    if name.is_empty() || name == "." || name == ".." {
        None
    } else {
        Some(name.to_owned())
    }
}

/// 构造 `git clone` 参数列表：地址放在 `--` 之后，避免以 `-` 开头的地址被解释为选项。
pub fn clone_arguments(url: &str, path: &str, options: &CloneOptions) -> Vec<String> {
    let mut arguments = vec!["clone".to_owned(), "--progress".to_owned()];

    if options.recurse_submodules {
        arguments.push("--recurse-submodules".to_owned());
    }

    arguments.push("--".to_owned());
    arguments.push(url.to_owned());
    arguments.push(path.to_owned());
    arguments
}

/// 在本机目标路径的上级目录执行 `ls-remote --heads` 确认源地址可达与认证通过。
pub async fn check_connection_local(
    runner: &GitRunner,
    url: &str,
    destination_path: &str,
    cancel: CancelToken,
) -> Result<(), HostOperationError> {
    validate_clone_url(url)?;

    let norm = normalize_host_path(destination_path, false)?;
    let parent = parent_path(&norm, false);
    let local_runner = runner.for_local_path(&parent);

    let arguments = [
        "ls-remote".to_owned(),
        "--heads".to_owned(),
        "--".to_owned(),
        url.to_owned(),
    ];

    local_runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            None,
            cancel,
        )
        .await?;

    Ok(())
}

/// 在远端主机目标路径的上级目录执行 `ls-remote --heads` 确认源地址可达与认证通过。
pub async fn check_connection_remote(
    conn: &SshConnection,
    url: &str,
    destination_path: &str,
    cancel: CancelToken,
) -> Result<(), HostOperationError> {
    validate_clone_url(url)?;

    let norm = normalize_host_path(destination_path, true)?;
    let parent = parent_path(&norm, true);

    let command = SshHostCommand::Git(vec![
        "ls-remote".to_owned(),
        "--heads".to_owned(),
        "--".to_owned(),
        url.to_owned(),
    ]);

    conn.execute_host(command, &parent, false, &[0], None, cancel)
        .await
        .map_err(|error| {
            HostOperationError::Execution(GitExecutionError::from_ssh_operation_error(error))
        })?;

    Ok(())
}

/// 在本机克隆 Git 或 SVN 仓库；若本次新建了目标目录且克隆失败或被取消，自动清理新建目录。
#[allow(clippy::too_many_arguments)]
pub async fn clone_local(
    runner: &GitRunner,
    url: &str,
    destination_path: &str,
    options: &CloneOptions,
    svn_layout: Option<&SvnCloneLayout>,
    sink: Option<Arc<dyn CloneOperationSink>>,
    cancel: CancelToken,
) -> Result<GitCommandResult, HostOperationError> {
    let norm = normalize_host_path(destination_path, false)?;

    if let Some(layout) = svn_layout {
        return clone_svn(runner, url, &norm, layout, sink, cancel).await;
    }

    let created = prepare_local_directory(&norm)?;
    let local_runner = runner.for_local_path(&norm);

    let outcome = run_local_git_clone(&local_runner, url, &norm, options, sink, cancel).await;

    if outcome.is_err() && created {
        let _ = std::fs::remove_dir_all(&norm);
    }

    outcome
}

/// 在远端主机克隆 Git 仓库（不支持远端 SVN 克隆）。
#[allow(clippy::too_many_arguments)]
pub async fn clone_remote(
    conn: &SshConnection,
    url: &str,
    destination_path: &str,
    options: &CloneOptions,
    svn_layout: Option<&SvnCloneLayout>,
    sink: Option<Arc<dyn CloneOperationSink>>,
    cancel: CancelToken,
) -> Result<GitCommandResult, HostOperationError> {
    let norm = normalize_host_path(destination_path, true)?;

    if svn_layout.is_some() {
        return Err(HostOperationError::Svn(SvnFailure::Target));
    }

    if options.lfs {
        require_lfs_remote(conn, &norm, cancel.clone()).await?;
    }

    let ssh_sink = sink.map(|clone_sink| {
        Arc::new(RemoteCloneSink {
            parser: Mutex::new(CloneProgressParser::new()),
            sink: clone_sink,
        }) as Arc<dyn SshOperationSink>
    });

    let command = SshHostCommand::Git(clone_arguments(url, &norm, options));

    let remote_result = conn
        .execute_host(command, &norm, true, &[0], ssh_sink, cancel)
        .await
        .map_err(|error| {
            HostOperationError::Execution(GitExecutionError::from_ssh_operation_error(error))
        })?;

    Ok(GitCommandResult::from(remote_result))
}

/// 使用共享地址校验规则验证克隆 URL，非法时返回已脱敏密码的 `InvalidUrl`。
fn validate_clone_url(url: &str) -> Result<(), HostOperationError> {
    validate_url(url).map_err(|error| match error {
        ReferenceError::InvalidUrl(redacted) => HostOperationError::InvalidUrl(redacted),
        _ => HostOperationError::InvalidUrl(redact_url_passwords_in_arg(url)),
    })
}

/// 在已建好的本机目录上校验 LFS 并执行 `git clone`。
async fn run_local_git_clone(
    local_runner: &GitRunner,
    url: &str,
    norm: &str,
    options: &CloneOptions,
    sink: Option<Arc<dyn CloneOperationSink>>,
    cancel: CancelToken,
) -> Result<GitCommandResult, HostOperationError> {
    if options.lfs {
        require_lfs_local(local_runner, cancel.clone()).await?;
    }

    let git_sink = sink.map(|clone_sink| {
        Arc::new(LocalCloneSink {
            parser: Mutex::new(CloneProgressParser::new()),
            sink: clone_sink,
        }) as Arc<dyn GitOperationSink>
    });

    let arguments = clone_arguments(url, norm, options);

    local_runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            git_sink,
            cancel,
        )
        .await
        .map_err(HostOperationError::Execution)
}

/// 在本机目标机器上确认已安装 `git-lfs` 且配置中已登记 `filter.lfs` 过滤器。
async fn require_lfs_local(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<(), HostOperationError> {
    let version_args = ["lfs".to_owned(), "version".to_owned()];

    match runner
        .execute(
            &version_args,
            None,
            &GitExecutionOptions::default(),
            None,
            cancel.clone(),
        )
        .await
    {
        Ok(_) => {}

        Err(GitExecutionError::Git(git_err))
            if !git_err.is_cancelled() && git_err.kind != GitErrorKind::Cancelled =>
        {
            return Err(HostOperationError::LfsUnavailable(git_err.result));
        }

        Err(error) => return Err(HostOperationError::Execution(error)),
    }

    let filter_args = [
        "config".to_owned(),
        "-z".to_owned(),
        "--get-regexp".to_owned(),
        r"^filter\.lfs\.".to_owned(),
    ];

    let filters = runner
        .execute(
            &filter_args,
            None,
            &GitExecutionOptions {
                accepted_exit_codes: vec![0, 1],
                ..Default::default()
            },
            None,
            cancel,
        )
        .await?;

    if filters.exit_code() != Some(0) {
        return Err(HostOperationError::LfsUnavailable(filters));
    }

    Ok(())
}

/// 在远端目标主机上确认已安装 `git-lfs` 且配置中已登记 `filter.lfs` 过滤器。
async fn require_lfs_remote(
    conn: &SshConnection,
    at_path: &str,
    cancel: CancelToken,
) -> Result<(), HostOperationError> {
    let version_cmd = SshHostCommand::Git(vec!["lfs".to_owned(), "version".to_owned()]);

    match conn
        .execute_host(version_cmd, at_path, false, &[0], None, cancel.clone())
        .await
        .map_err(GitExecutionError::from_ssh_operation_error)
    {
        Ok(_) => {}

        Err(GitExecutionError::Git(git_err))
            if !git_err.is_cancelled() && git_err.kind != GitErrorKind::Cancelled =>
        {
            return Err(HostOperationError::LfsUnavailable(git_err.result));
        }

        Err(error) => return Err(HostOperationError::Execution(error)),
    }

    let filter_cmd = SshHostCommand::Git(vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--get-regexp".to_owned(),
        r"^filter\.lfs\.".to_owned(),
    ]);

    let filters = conn
        .execute_host(filter_cmd, at_path, false, &[0, 1], None, cancel)
        .await
        .map_err(GitExecutionError::from_ssh_operation_error)?;

    let result = GitCommandResult::from(filters);

    if result.exit_code() != Some(0) {
        return Err(HostOperationError::LfsUnavailable(result));
    }

    Ok(())
}

/// 在本机执行 `git-svn` 克隆：先写入同父目录临时目录，完成后原子发布到空目标目录。
async fn clone_svn(
    runner: &GitRunner,
    url: &str,
    path: &str,
    layout: &SvnCloneLayout,
    sink: Option<Arc<dyn CloneOperationSink>>,
    cancel: CancelToken,
) -> Result<GitCommandResult, HostOperationError> {
    let address =
        crate::svn::normalize_url(url, false).ok_or(HostOperationError::Svn(SvnFailure::Target))?;

    let layout_options = svn_layout_options(layout)?;
    let created = prepare_local_directory(path)?;

    let outcome =
        run_svn_clone_in_prepared_dir(runner, &address, path, &layout_options, sink, cancel).await;

    if outcome.is_err() && created {
        let _ = std::fs::remove_dir(path);
    }

    outcome
}

/// 生成 `git svn clone` 所需的布局参数列表，校验自定义布局中的 `trunk` 非空。
fn svn_layout_options(layout: &SvnCloneLayout) -> Result<Vec<String>, HostOperationError> {
    match layout {
        SvnCloneLayout::Single => Ok(Vec::new()),

        SvnCloneLayout::Standard => Ok(vec!["--stdlayout".to_owned()]),

        SvnCloneLayout::Custom {
            trunk,
            branches,
            tags,
        } => {
            if trunk.is_empty() {
                return Err(HostOperationError::Svn(SvnFailure::Target));
            }

            let mut options = vec![format!("--trunk={trunk}")];

            if !branches.is_empty() {
                options.push(format!("--branches={branches}"));
            }

            if !tags.is_empty() {
                options.push(format!("--tags={tags}"));
            }

            Ok(options)
        }
    }
}

/// 在已确认存在的空目录上完成 `git-svn` 临时克隆与原子发布。
async fn run_svn_clone_in_prepared_dir(
    runner: &GitRunner,
    address: &str,
    path: &str,
    layout_options: &[String],
    sink: Option<Arc<dyn CloneOperationSink>>,
    cancel: CancelToken,
) -> Result<GitCommandResult, HostOperationError> {
    let mut entries =
        std::fs::read_dir(path).map_err(|error| classify_local_io_error(&error, path))?;

    if entries.next().is_some() {
        return Err(HostOperationError::Svn(SvnFailure::Destination));
    }

    let canonical =
        std::fs::canonicalize(path).map_err(|error| classify_local_io_error(&error, path))?;
    let destination = strip_windows_verbatim_prefix(&canonical);

    let parent = destination.parent().ok_or_else(|| HostOperationError::Io {
        message: "destination directory has no parent".to_owned(),
        path: Some(path.to_owned()),
    })?;

    let random_suffix = random_hex_16()?;
    let staging = parent.join(format!(".spooky-svn-{random_suffix}"));
    let staging_str = staging.to_string_lossy().into_owned();

    std::fs::create_dir(&staging).map_err(|error| classify_local_io_error(&error, &staging_str))?;

    let mut staging_guard = StagingDirGuard::new(staging.clone());
    let local_runner = runner.for_local_path(path);

    crate::svn::require_available(&local_runner, cancel.clone()).await?;

    let mut svn_arguments = Vec::with_capacity(5 + layout_options.len());
    svn_arguments.push("clone".to_owned());
    svn_arguments.push("--prefix=svn/".to_owned());
    svn_arguments.extend(layout_options.iter().cloned());
    svn_arguments.push("--".to_owned());
    svn_arguments.push(address.to_owned());
    svn_arguments.push(staging_str);

    let svn_sink = sink.map(|clone_sink| {
        Arc::new(SvnCloneSink {
            parser: Mutex::new(CloneProgressParser::new()),
            sink: clone_sink,
        }) as Arc<dyn GitOperationSink>
    });

    let result = crate::svn::run(
        &local_runner,
        &svn_arguments,
        OutputMode::Streamed,
        svn_sink,
        cancel.clone(),
    )
    .await?;

    if cancel.is_cancelled() {
        return Err(HostOperationError::Svn(SvnFailure::Cancelled));
    }

    publish_staging_directory(&staging, &destination)?;
    staging_guard.disarm();

    Ok(GitCommandResult::new(
        vec!["svn".to_owned(), "clone".to_owned()],
        Vec::new(),
        Vec::new(),
        result.termination,
        false,
    ))
}

/// 生成 16 字节安全随机数的小写十六进制字符串（32 字符）。
fn random_hex_16() -> Result<String, HostOperationError> {
    let bytes = random_bytes(16).map_err(|error| HostOperationError::Io {
        message: error.to_string(),
        path: None,
    })?;

    let mut hex = String::with_capacity(32);

    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }

    Ok(hex)
}

/// Unix 平台直接通过 `rename` 将临时目录原子替换空目标目录。
#[cfg(unix)]
fn publish_staging_directory(
    staging: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), HostOperationError> {
    let dest_str = destination.to_string_lossy();

    std::fs::rename(staging, destination)
        .map_err(|error| classify_local_io_error(&error, &dest_str))
}

/// Windows 平台先移除空目标目录再重命名临时目录完成发布。
#[cfg(windows)]
fn publish_staging_directory(
    staging: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), HostOperationError> {
    let dest_str = destination.to_string_lossy();

    std::fs::remove_dir(destination).map_err(|error| classify_local_io_error(&error, &dest_str))?;

    std::fs::rename(staging, destination)
        .map_err(|error| classify_local_io_error(&error, &dest_str))
}

/// 临时克隆目录的 RAII 守卫：未显式解除时在离开作用域后自动递归清理临时目录。
struct StagingDirGuard {
    /// 待清理的临时目录路径；解除后置为 `None`。
    path: Option<PathBuf>,
}

impl StagingDirGuard {
    /// 为新建临时目录创建清理守卫。
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    /// 发布成功后解除清理责任。
    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// 本机 Git 克隆事件适配器：原样转发事件并从 `Stderr` 解析进度。
struct LocalCloneSink {
    /// 受互斥锁保护的跨块进度解析器。
    parser: Mutex<CloneProgressParser>,

    /// 上层克隆事件与进度接收端。
    sink: Arc<dyn CloneOperationSink>,
}

impl GitOperationSink for LocalCloneSink {
    fn on_event(&self, event: GitOperationEvent) {
        let progress = match &event {
            GitOperationEvent::Output(GitOutputEvent::Stderr(data)) => {
                let mut guard = self
                    .parser
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());

                guard.receive(data)
            }

            _ => None,
        };

        self.sink.on_event(event);

        if let Some(latest) = progress {
            self.sink.on_progress(latest);
        }
    }
}

/// 远端 SSH 克隆事件适配器：转换事件为 `GitOperationEvent` 并从 `Stderr` 解析进度。
struct RemoteCloneSink {
    /// 受互斥锁保护的跨块进度解析器。
    parser: Mutex<CloneProgressParser>,

    /// 上层克隆事件与进度接收端。
    sink: Arc<dyn CloneOperationSink>,
}

impl SshOperationSink for RemoteCloneSink {
    fn on_event(&self, event: SshOperationEvent) {
        let (mapped, progress) = match event {
            SshOperationEvent::Started => (GitOperationEvent::Started, None),

            SshOperationEvent::Stdout(data) => (
                GitOperationEvent::Output(GitOutputEvent::Stdout(data)),
                None,
            ),

            SshOperationEvent::Stderr(data) => {
                let latest = {
                    let mut guard = self
                        .parser
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());

                    guard.receive(&data)
                };

                (
                    GitOperationEvent::Output(GitOutputEvent::Stderr(data)),
                    latest,
                )
            }
        };

        self.sink.on_event(mapped);

        if let Some(latest) = progress {
            self.sink.on_progress(latest);
        }
    }
}

/// 本机 `git-svn` 克隆事件适配器：转发 `Started` 并将 `Stdout` 解析为修订进度，丢弃原始输出。
struct SvnCloneSink {
    /// 受互斥锁保护的跨块进度解析器。
    parser: Mutex<CloneProgressParser>,

    /// 上层克隆事件与进度接收端。
    sink: Arc<dyn CloneOperationSink>,
}

impl GitOperationSink for SvnCloneSink {
    fn on_event(&self, event: GitOperationEvent) {
        match event {
            GitOperationEvent::Started => {
                self.sink.on_event(GitOperationEvent::Started);
            }

            GitOperationEvent::Output(GitOutputEvent::Stdout(data)) => {
                let latest = {
                    let mut guard = self
                        .parser
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());

                    guard.receive(&data)
                };

                if let Some(progress) = latest {
                    self.sink.on_progress(progress);
                }
            }

            GitOperationEvent::Output(GitOutputEvent::Stderr(_)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_directory_names_and_builds_clone_arguments() {
        assert_eq!(
            directory_name_for_url("git@github.com:rakuyoMo/Spooky.git").as_deref(),
            Some("Spooky")
        );
        assert_eq!(
            directory_name_for_url("https://example.com/team/app/").as_deref(),
            Some("app")
        );
        assert_eq!(
            directory_name_for_url("ssh://host/srv/仓库 名/.git").as_deref(),
            Some("仓库 名")
        );
        assert_eq!(
            directory_name_for_url("/Users/me/source 源").as_deref(),
            Some("source 源")
        );
        assert_eq!(directory_name_for_url("host:repo").as_deref(), Some("repo"));
        assert_eq!(directory_name_for_url("https://"), None);
        assert_eq!(directory_name_for_url(".."), None);
        assert_eq!(directory_name_for_url("."), None);

        let args = clone_arguments(
            "--upload-pack=touch /tmp/x",
            "/srv/x",
            &CloneOptions {
                recurse_submodules: true,
                lfs: false,
            },
        );
        assert_eq!(
            args,
            vec![
                "clone",
                "--progress",
                "--recurse-submodules",
                "--",
                "--upload-pack=touch /tmp/x",
                "/srv/x",
            ]
        );
    }

    #[test]
    fn validates_svn_layout_options_and_rejects_empty_custom_trunk() {
        assert!(
            svn_layout_options(&SvnCloneLayout::Single)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            svn_layout_options(&SvnCloneLayout::Standard).unwrap(),
            vec!["--stdlayout"]
        );
        assert_eq!(
            svn_layout_options(&SvnCloneLayout::Custom {
                trunk: "trunk".to_owned(),
                branches: "branches".to_owned(),
                tags: String::new(),
            })
            .unwrap(),
            vec!["--trunk=trunk", "--branches=branches"]
        );
        assert_eq!(
            svn_layout_options(&SvnCloneLayout::Custom {
                trunk: String::new(),
                branches: "branches".to_owned(),
                tags: String::new(),
            }),
            Err(HostOperationError::Svn(SvnFailure::Target))
        );
    }
}
