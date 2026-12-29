//! 可选 WinFsp / SSHFS-Win 程序探测、命令行组装与不挂 Job Object 的挂载进程执行器。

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

/// 失败退出后等待后台残留管道排空标准错误的最长宽限时长。
const STDERR_DRAIN_GRACE: Duration = Duration::from_millis(200);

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
/// 调用方须显式解析并传入 `executable`；当为 `None` 时不再隐式重新扫描系统安装路径。
pub async fn run_sshfs_mount(
    executable: Option<&Path>,
    host: &str,
    remote_path: &str,
    local_folder: &Path,
    callback_auth: Option<&SshfsCallbackAuth>,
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

    // 若配置了回调认证，在挂载前台进程生命周期内启动回环 `SSH_ASKPASS` 会话。
    let auth_session = if let Some(auth) = callback_auth {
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

    let allows_interaction = auth_session.is_some();
    let arguments = build_sshfs_arguments(host, remote_path, local_folder, allows_interaction);

    let mut command = Command::new(&resolved_executable);
    command
        .args(&arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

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
        // 挂载成功后后台守护进程可能仍持有 stderr 写入端，直接中止读取任务避免挂起。
        stderr_guard.abort_now();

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

    let raw_stderr = captured_stderr
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();

    let sanitized_bytes = redact_sensitive_bytes(&raw_stderr, auth_session.as_ref());
    let standard_error = String::from_utf8_lossy(&sanitized_bytes).trim().to_owned();

    Err(LocalLocationFailureReason::Sshfs {
        status: exit_status.code().unwrap_or(-1),
        standard_error,
    })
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
