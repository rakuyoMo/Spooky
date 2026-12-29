//! 可选 WinFsp / SSHFS-Win 程序探测、命令行组装与不挂 Job Object 的挂载进程执行器。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spooky_core::callback::CallbackHandler;
use spooky_core::engine::mount_state::LocalLocationFailureReason;
use spooky_core::git::LocalAuthSession;
use spooky_core::process::platform::{TargetPlatform, resolve_executable_for};
use spooky_core::runtime::CancelToken;
use spooky_core::ssh::{OutputRedactor, is_connectable_host_alias};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::task::JoinHandle;

/// 收集 `sshfs` 标准错误输出的最大字节上限（1 MiB）。
const MAX_SSHFS_STDERR_BYTES: usize = 1024 * 1024;

/// 写入诊断错误消息的 `stderr` 摘要字符上限，避免超大输出淹没界面且保留关键报错。
const MAX_SSHFS_STDERR_SUMMARY_CHARS: usize = 2048;

/// 失败退出后等待后台残留管道排空标准错误的最长宽限时长。
const STDERR_DRAIN_GRACE: Duration = Duration::from_millis(200);

/// 默认就绪等待的最大轮询次数（配合 50ms 间隔总预算 2 秒）。
const DEFAULT_READINESS_MAX_ATTEMPTS: usize = 40;

/// 默认就绪等待的轮询间隔。
const DEFAULT_READINESS_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// `sshfs` 进程以 0 退出后用于核实目录挂载点就绪的轮询策略钩子。
#[derive(Clone)]
pub(crate) struct SshfsReadinessProbe {
    /// 最大探测次数（至少 1 次）。
    pub max_attempts: usize,

    /// 两次探测之间的等待间隔；设为 `Duration::ZERO` 可在测试中实现零等待确定性步进。
    pub poll_interval: Duration,

    /// 判断本机挂载点当前是否已就绪的回调。
    pub is_ready: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
}

impl SshfsReadinessProbe {
    /// 构造默认宿主机就绪探测策略。
    pub(crate) fn default_for_host() -> Self {
        Self {
            max_attempts: DEFAULT_READINESS_MAX_ATTEMPTS,
            poll_interval: DEFAULT_READINESS_POLL_INTERVAL,
            is_ready: Arc::new(default_sshfs_mount_ready),
        }
    }
}

/// 在已存在的空挂载目录被临时让出给 WinFsp 后，于挂载失败、取消或提前丢弃时恢复原空目录的 RAII 守卫。
struct EmptyMountDirGuard {
    /// 需要按需恢复的原空目录路径；`None` 表示无需恢复或已提交成功。
    restore_path: Option<PathBuf>,
}

impl EmptyMountDirGuard {
    /// 构造未激活守卫（目标原本不存在或为盘符目标）。
    fn inactive() -> Self {
        Self { restore_path: None }
    }

    /// 武装空目录恢复守卫。
    fn armed(path: PathBuf) -> Self {
        Self {
            restore_path: Some(path),
        }
    }

    /// 挂载成功后撤防，不再恢复原空目录。
    fn commit(&mut self) {
        self.restore_path = None;
    }
}

impl Drop for EmptyMountDirGuard {
    fn drop(&mut self) {
        let Some(path) = self.restore_path.take() else {
            return;
        };

        // 仅当路径当前不存在时尽力恢复原空目录，绝不覆盖挂载点或其它文件。
        if matches!(
            std::fs::symlink_metadata(&path),
            Err(err) if err.kind() == ErrorKind::NotFound
        ) {
            let _ = std::fs::create_dir(&path);
        }
    }
}

/// 在提前 `Drop` 或返回时自动中止 `stderr` 后台读取任务的 RAII 守卫。
struct StderrTaskGuard {
    /// 后台读取任务句柄。
    task: Option<JoinHandle<()>>,
}

impl StderrTaskGuard {
    /// 包装可选后台读取任务。
    fn new(task: Option<JoinHandle<()>>) -> Self {
        Self { task }
    }

    /// 取出句柄供调用方按需等待。
    fn take(&mut self) -> Option<JoinHandle<()>> {
        self.task.take()
    }

    /// 显式中止并释放后台读取任务。
    fn abort_now(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for StderrTaskGuard {
    fn drop(&mut self) {
        self.abort_now();
    }
}

/// 可选的本地 `SSH_ASKPASS` 回调会话配置，供交互式 SSHFS-Win 挂载询问私钥口令。
#[derive(Clone)]
pub struct SshfsCallbackAuth {
    /// 本机 `spooky-callback.exe`（或 Unix 下 `spooky-callback`）可执行文件路径。
    pub callback_executable: String,

    /// 处理私钥口令等交互提示的宿主回调处理器。
    pub handler: Arc<dyn CallbackHandler>,
}

/// 在给定候选安装路径与 `PATH` / `PATHEXT` 中查找 `sshfs.exe` 可执行文件。
pub fn find_sshfs_executable_in<F>(
    candidates: &[PathBuf],
    search_path: Option<&str>,
    pathext: Option<&str>,
    is_file: F,
) -> Option<PathBuf>
where
    F: Fn(&Path) -> bool,
{
    for candidate in candidates {
        if !candidate.as_os_str().is_empty() && is_file(candidate) {
            return Some(candidate.clone());
        }
    }

    resolve_executable_for(
        "sshfs.exe",
        search_path,
        pathext,
        TargetPlatform::Windows,
        |path| is_file(path),
    )
}

/// 构造 Windows 默认的 SSHFS-Win 候选安装路径列表（可选注册表目录 + Program Files 常见路径）。
pub fn default_sshfs_candidates(
    registry_install_dir: Option<&Path>,
    program_files: Option<&str>,
    program_files_x86: Option<&str>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(install_dir) = registry_install_dir {
        candidates.push(install_dir.join("bin").join("sshfs.exe"));
        candidates.push(install_dir.join("sshfs.exe"));
    }

    if let Some(root) = program_files.filter(|value| !value.is_empty()) {
        candidates.push(
            PathBuf::from(root)
                .join("SSHFS-Win")
                .join("bin")
                .join("sshfs.exe"),
        );
    }

    if let Some(root) = program_files_x86.filter(|value| !value.is_empty()) {
        candidates.push(
            PathBuf::from(root)
                .join("SSHFS-Win")
                .join("bin")
                .join("sshfs.exe"),
        );
    }

    candidates
}

/// 在当前宿主机上探测已安装的 SSHFS-Win（注册表、`%ProgramFiles%`、`%ProgramFiles(x86)%` 与 `PATH`）。
pub fn find_installed_sshfs_executable() -> Option<PathBuf> {
    #[cfg(windows)]
    let registry_dir = super::win32::query_sshfs_win_registry_dir();

    #[cfg(not(windows))]
    let registry_dir: Option<PathBuf> = None;

    let program_files = std::env::var("ProgramFiles").ok();
    let program_files_x86 = std::env::var("ProgramFiles(x86)").ok();
    let search_path = std::env::var("PATH").ok();
    let pathext = std::env::var("PATHEXT").ok();

    let candidates = default_sshfs_candidates(
        registry_dir.as_deref(),
        program_files.as_deref(),
        program_files_x86.as_deref(),
    );

    find_sshfs_executable_in(
        &candidates,
        search_path.as_deref(),
        pathext.as_deref(),
        |path| path.is_file(),
    )
}

/// 组装传给 `sshfs` 的参数列表（逐参数直传进程，不经 shell，开启严格主机密钥校验）。
pub fn build_sshfs_arguments(
    host: &str,
    remote_path: &str,
    local_folder: &Path,
    allows_interaction: bool,
) -> Vec<String> {
    let mut args = vec![
        format!("{host}:{remote_path}"),
        local_folder.to_string_lossy().into_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
    ];

    if !allows_interaction {
        args.push("-o".to_owned());
        args.push("BatchMode=yes".to_owned());
    }

    args
}

/// 执行 `sshfs` 挂载进程；不绑定 `KILL_ON_JOB_CLOSE` Job Object，以免前台退出后误杀后台挂载守护进程。
///
/// 调用方须显式解析并传入 `executable`；当 `allows_interaction` 为 `false` 时强制走 `BatchMode=yes` 且不启动交互认证会话。
pub async fn run_sshfs_mount(
    executable: Option<&Path>,
    host: &str,
    remote_path: &str,
    local_folder: &Path,
    allows_interaction: bool,
    callback_auth: Option<&SshfsCallbackAuth>,
    cancel: CancelToken,
) -> Result<(), LocalLocationFailureReason> {
    let default_probe = SshfsReadinessProbe::default_for_host();

    run_sshfs_mount_with_readiness(
        executable,
        host,
        remote_path,
        local_folder,
        allows_interaction,
        callback_auth,
        &default_probe,
        cancel,
    )
    .await
}

/// 使用自定义就绪探测钩子执行 `sshfs` 挂载进程，便于测试零等待验证守护进程建盘就绪、取消中断与失败恢复。
#[expect(
    clippy::too_many_arguments,
    reason = "挂载执行需透传可执行路径、目标位置、交互标记、回调认证与就绪探测钩子"
)]
pub(crate) async fn run_sshfs_mount_with_readiness(
    executable: Option<&Path>,
    host: &str,
    remote_path: &str,
    local_folder: &Path,
    allows_interaction: bool,
    callback_auth: Option<&SshfsCallbackAuth>,
    readiness: &SshfsReadinessProbe,
    cancel: CancelToken,
) -> Result<(), LocalLocationFailureReason> {
    if !is_connectable_host_alias(host) {
        return Err(LocalLocationFailureReason::Launch {
            description: "invalid SSH host alias".to_owned(),
        });
    }

    if !remote_path.starts_with('/') || remote_path.as_bytes().contains(&0) {
        return Err(LocalLocationFailureReason::Launch {
            description: "remote path must be an absolute POSIX path".to_owned(),
        });
    }

    // 校验本机挂载目录非空、不含控制字符且不以 `-` 开头，防止 FUSE `fuse_opt_parse` 将其误解析为选项。
    let folder_text = local_folder.to_string_lossy();

    if local_folder.as_os_str().is_empty()
        || folder_text.starts_with('-')
        || folder_text.bytes().any(|byte| byte < 0x20 || byte == 0x7F)
    {
        return Err(LocalLocationFailureReason::Launch {
            description: "invalid local mount folder path".to_owned(),
        });
    }

    if cancel.is_cancelled() {
        return Err(LocalLocationFailureReason::Launch {
            description: "sshfs mount cancelled".to_owned(),
        });
    }

    let resolved_executable = executable
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .ok_or_else(|| LocalLocationFailureReason::Launch {
            description: "sshfs.exe is not installed (install WinFsp and SSHFS-Win)".to_owned(),
        })?;

    let is_drive_target = is_drive_letter_mount_target(local_folder);

    // 非盘符目录挂载目标若为已存在的空目录，先安全让出路径供 WinFsp `CREATE_NEW` 创建挂载重解析点。
    let mut empty_dir_guard = if is_drive_target {
        EmptyMountDirGuard::inactive()
    } else {
        prepare_directory_mount_point(local_folder)?
    };

    // 仅在允许交互且提供回调认证配置时启动回环 `SSH_ASKPASS` 会话；后台模式严格禁止任何交互提示。
    let auth_session = if should_enable_sshfs_askpass(allows_interaction, callback_auth.is_some())
        && let Some(auth) = callback_auth
    {
        let session = LocalAuthSession::start(
            format!("{host}:{remote_path}"),
            true,
            Some(&auth.callback_executable),
            Arc::clone(&auth.handler),
        )
        .map_err(|err| LocalLocationFailureReason::Launch {
            description: err.to_string(),
        })?;

        Some(session)
    } else {
        None
    };

    let effective_interaction =
        should_enable_sshfs_askpass(allows_interaction, auth_session.is_some());
    let arguments = build_sshfs_arguments(host, remote_path, local_folder, effective_interaction);

    let mut command = Command::new(&resolved_executable);
    command
        .args(&arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    if let Some(session) = &auth_session {
        for entry in session.env_overrides("git") {
            match entry.value {
                Some(value) => {
                    command.env(&entry.key, value);
                }

                None => {
                    command.env_remove(&entry.key);
                }
            }
        }
    }

    let mut child = command
        .spawn()
        .map_err(|err| LocalLocationFailureReason::Launch {
            description: err.to_string(),
        })?;

    let captured_stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut stderr_guard = StderrTaskGuard::new(child.stderr.take().map(|mut stderr_pipe| {
        let sink = Arc::clone(&captured_stderr);

        tokio::spawn(async move {
            let mut chunk = [0u8; 4096];

            loop {
                match stderr_pipe.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,

                    Ok(count) => {
                        let mut guard =
                            sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

                        let remaining = MAX_SSHFS_STDERR_BYTES.saturating_sub(guard.len());

                        if remaining == 0 {
                            continue;
                        }

                        let to_copy = count.min(remaining);
                        guard.extend_from_slice(&chunk[..to_copy]);
                    }
                }
            }
        })
    }));

    let wait_outcome = tokio::select! {
        biased;

        () = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stderr_guard.abort_now();

            return Err(LocalLocationFailureReason::Launch {
                description: "sshfs mount cancelled".to_owned(),
            });
        }

        status = child.wait() => status,
    };

    let exit_status = match wait_outcome {
        Ok(status) => status,

        Err(err) => {
            stderr_guard.abort_now();

            return Err(LocalLocationFailureReason::Launch {
                description: err.to_string(),
            });
        }
    };

    if exit_status.success() {
        // 目录挂载点需短暂确认后台守护进程已建盘就绪；盘符挂载点直接完成。
        if !is_drive_target {
            match wait_for_mount_readiness(local_folder, readiness, &cancel).await {
                ReadinessOutcome::Ready => {}

                ReadinessOutcome::Cancelled => {
                    stderr_guard.abort_now();

                    return Err(LocalLocationFailureReason::Launch {
                        description: "sshfs mount cancelled".to_owned(),
                    });
                }

                ReadinessOutcome::TimedOut => {
                    stderr_guard.abort_now();

                    let summary =
                        extract_sanitized_stderr_summary(&captured_stderr, auth_session.as_ref());

                    let description = if summary.is_empty() {
                        "sshfs mount point did not become ready".to_owned()
                    } else {
                        format!("sshfs mount point did not become ready: {summary}")
                    };

                    return Err(LocalLocationFailureReason::Launch { description });
                }
            }
        }

        // 挂载就绪后后台守护进程可能仍持有 stderr 写入端，直接中止读取任务避免挂起。
        stderr_guard.abort_now();
        empty_dir_guard.commit();

        return Ok(());
    }

    if let Some(mut task) = stderr_guard.take() {
        tokio::select! {
            _ = &mut task => {}

            () = tokio::time::sleep(STDERR_DRAIN_GRACE) => {
                task.abort();
            }
        }
    }

    let status_code = exit_status.code().unwrap_or(-1);
    let standard_error = extract_sanitized_stderr_summary(&captured_stderr, auth_session.as_ref());

    tracing::warn!(
        target: "spooky.mount",
        exit_status = status_code,
        "sshfs 挂载进程非零退出"
    );

    Err(LocalLocationFailureReason::Sshfs {
        status: status_code,
        standard_error,
    })
}

/// 清洗标准错误中的控制字符与 ANSI 转义序列并按字符上限截断，保留可读换行与核心报错。
pub(crate) fn sanitize_stderr_summary(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_SSHFS_STDERR_SUMMARY_CHARS));
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        // 剥离常见 ANSI CSI 转义序列（`ESC [ ... <final>`）。
        if ch == '\x1B' {
            if chars.peek() == Some(&'[') {
                chars.next();

                for esc_ch in chars.by_ref() {
                    if ('@'..='~').contains(&esc_ch) {
                        break;
                    }
                }
            }

            continue;
        }

        if ch == '\r' {
            if chars.peek() != Some(&'\n') {
                cleaned.push('\n');
            }

            continue;
        }

        if ch == '\n' || ch == '\t' || (!ch.is_control()) {
            cleaned.push(ch);
        }
    }

    let trimmed = cleaned.trim();

    if trimmed.chars().count() <= MAX_SSHFS_STDERR_SUMMARY_CHARS {
        return trimmed.to_owned();
    }

    let mut truncated: String = trimmed
        .chars()
        .take(MAX_SSHFS_STDERR_SUMMARY_CHARS)
        .collect();
    truncated.push('…');
    truncated
}

/// 判断当前挂载请求是否应启用交互式 `SSH_ASKPASS`（仅在允许交互且存在回调认证处理器时启用）。
pub(crate) const fn should_enable_sshfs_askpass(
    allows_interaction: bool,
    has_callback_auth: bool,
) -> bool {
    allows_interaction && has_callback_auth
}

/// 就绪等待的三种确定性结果。
enum ReadinessOutcome {
    /// 挂载点已就绪。
    Ready,

    /// 等待期间收到调用方取消信号。
    Cancelled,

    /// 达到最大探测轮次仍未就绪。
    TimedOut,
}

/// 在进程退出后对目录挂载点做有界就绪等待，每次步进均响应 `CancelToken`。
async fn wait_for_mount_readiness(
    local_folder: &Path,
    probe: &SshfsReadinessProbe,
    cancel: &CancelToken,
) -> ReadinessOutcome {
    let attempts = probe.max_attempts.max(1);

    for attempt in 0..attempts {
        if cancel.is_cancelled() {
            return ReadinessOutcome::Cancelled;
        }

        if (probe.is_ready)(local_folder) {
            return ReadinessOutcome::Ready;
        }

        if attempt + 1 >= attempts {
            break;
        }

        if probe.poll_interval.is_zero() {
            tokio::task::yield_now().await;
            continue;
        }

        tokio::select! {
            biased;

            () = cancel.cancelled() => return ReadinessOutcome::Cancelled,

            () = tokio::time::sleep(probe.poll_interval) => {}
        }
    }

    if cancel.is_cancelled() {
        ReadinessOutcome::Cancelled
    } else {
        ReadinessOutcome::TimedOut
    }
}

/// 在调用 `sshfs` 前校验并准备目录挂载点：拒绝文件、符号链接、卷根与非空目录；若为空目录则临时让出路径。
fn prepare_directory_mount_point(
    local_folder: &Path,
) -> Result<EmptyMountDirGuard, LocalLocationFailureReason> {
    let folder_text = local_folder.to_string_lossy();

    if folder_text == "/" || super::is_windows_volume_root_syntax(&folder_text) {
        return Err(LocalLocationFailureReason::Launch {
            description: "local mount folder cannot be an existing volume root".to_owned(),
        });
    }

    let metadata = match std::fs::symlink_metadata(local_folder) {
        Ok(meta) => meta,

        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(EmptyMountDirGuard::inactive());
        }

        Err(err) => {
            return Err(LocalLocationFailureReason::Launch {
                description: format!("failed to inspect local mount folder: {err}"),
            });
        }
    };

    if super::is_symlink_or_reparse(&metadata) {
        return Err(LocalLocationFailureReason::Launch {
            description: "local mount folder is a symlink or existing mount point".to_owned(),
        });
    }

    if !metadata.is_dir() {
        return Err(LocalLocationFailureReason::Launch {
            description: "local mount folder exists and is not a directory".to_owned(),
        });
    }

    if super::probe_volume_root(local_folder) {
        return Err(LocalLocationFailureReason::Launch {
            description: "local mount folder is an existing volume root".to_owned(),
        });
    }

    let mut entries =
        std::fs::read_dir(local_folder).map_err(|err| LocalLocationFailureReason::Launch {
            description: format!("failed to read local mount folder: {err}"),
        })?;

    if entries.next().is_some() {
        return Err(LocalLocationFailureReason::Launch {
            description: "local mount folder must be empty".to_owned(),
        });
    }

    drop(entries);

    // 移除已存在的空目录，供 WinFsp 使用 `CREATE_NEW` 原语创建挂载重解析点；失败时由守卫自动恢复。
    std::fs::remove_dir(local_folder).map_err(|err| LocalLocationFailureReason::Launch {
        description: format!("failed to prepare empty local mount folder: {err}"),
    })?;

    Ok(EmptyMountDirGuard::armed(local_folder.to_path_buf()))
}

/// 判断目标路径是否为 Windows 盘符挂载目标（如 `Z:`、`Z:\`、`Z:/`）。
fn is_drive_letter_mount_target(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();

    match bytes.len() {
        2 => bytes[0].is_ascii_alphabetic() && bytes[1] == b':',
        3 => bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/'),
        _ => false,
    }
}

/// 宿主机默认的 `sshfs` 目录挂载就绪检测逻辑。
fn default_sshfs_mount_ready(folder: &Path) -> bool {
    #[cfg(windows)]
    {
        super::win32::is_windows_volume_root(folder)
    }

    #[cfg(not(windows))]
    {
        super::probe_volume_root(folder)
            || std::fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir())
    }
}

/// 从已采集的标准错误缓冲区提取脱敏、清洗控制字符并限长截断的诊断摘要文本。
fn extract_sanitized_stderr_summary(
    captured_stderr: &Mutex<Vec<u8>>,
    auth_session: Option<&LocalAuthSession>,
) -> String {
    let raw_stderr = captured_stderr
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();

    let redacted = redact_sensitive_bytes(&raw_stderr, auth_session);
    sanitize_stderr_summary(&String::from_utf8_lossy(&redacted))
}

/// 若挂载过程启用了回调认证会话，使用其已收集的敏感口令对标准错误进行脱敏。
fn redact_sensitive_bytes(raw: &[u8], auth_session: Option<&LocalAuthSession>) -> Vec<u8> {
    let Some(session) = auth_session else {
        return raw.to_vec();
    };

    let secrets = session.sensitive_values();

    if secrets.is_empty() {
        return raw.to_vec();
    }

    let redactor = OutputRedactor::new(&[]);
    redactor.redact_bytes_with(raw, &secrets)
}
