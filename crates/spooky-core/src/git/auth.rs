//! 本机 Git 认证与签名回调会话管理：私有临时目录、回环 TCP 中继、包装器入口安装与 RAII 回收。

use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::callback::{
    CallbackHandler, TcpCallbackRelay, git_config_path_value, quote_git_shell_path_current,
};
use crate::process::EnvOverride;
use crate::process::platform::current_platform;
use crate::ssh::config::build_credential_scope_options;
use crate::ssh::connection::generate_uuid_v4;
use crate::ssh::{SshError, SshErrorKind};

/// 包装器在各平台上的入口文件名后缀集合（不含扩展名）。
const ENTRY_NAMES: [&str; 6] = [
    "callback",
    "callback-askpass",
    "callback-git-askpass",
    "callback-ssh-keygen",
    "callback-gpg",
    "callback-editor",
];

/// 本机进程经回调中继询问凭据、签名口令或编辑器内容的一次会话，离开作用域自动注销并清理临时目录。
pub struct LocalAuthSession {
    /// 私有临时会话目录（Unix 下权限为 `0700`）。
    directory: PathBuf,

    /// 监听本地回环 TCP 的回调中继实例。
    relay: TcpCallbackRelay,

    /// 本次会话登记的操作标识，经 `SPOOKY_OPERATION` 传递给包装器。
    operation: String,

    /// 包装器主入口路径（`callback` 或 `callback.exe`）。
    wrapper: String,

    /// `SSH_ASKPASS` 使用的包装器入口路径。
    askpass: String,

    /// `GIT_ASKPASS` 与 `core.askPass` 使用的包装器入口路径。
    git_askpass: String,

    /// `gpg.ssh.program` 使用的包装器入口路径。
    ssh_keygen: String,

    /// GPG 签名入口路径。
    gpg: String,

    /// 编辑器入口路径。
    editor: String,
}

impl LocalAuthSession {
    /// 启动本地回环回调中继、创建私有临时目录、安装包装器入口并原子写入 `session.json`。
    pub fn start(
        host_display: String,
        allows_interaction: bool,
        callback_executable: Option<&str>,
        handler: Arc<dyn CallbackHandler>,
    ) -> Result<Self, SshError> {
        let source_path = callback_executable
            .filter(|path| !path.is_empty())
            .map(Path::new)
            .filter(|path| path.is_file())
            .ok_or_else(|| SshError::new(SshErrorKind::Deployment))?;

        let dir_uuid = generate_uuid_v4()
            .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?;
        let operation = generate_uuid_v4()
            .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?;

        let directory = local_session_temp_root().join(format!("spooky-local-{dir_uuid}"));
        create_private_directory(&directory)?;

        let relay = match TcpCallbackRelay::start(host_display, handler) {
            Ok(relay) => relay,

            Err(err) => {
                let _ = std::fs::remove_dir_all(&directory);
                return Err(SshError::with_diagnostic(
                    SshErrorKind::Deployment,
                    err.to_string(),
                ));
            }
        };

        relay.register(operation.clone(), allows_interaction);

        let entry_paths = entry_paths(&directory);

        // 先构造 `LocalAuthSession` 再安装入口与会话文件，确保任何后续失败都能触发 `Drop` 完成回收。
        let session = Self {
            directory,
            relay,
            operation,
            wrapper: entry_paths[0].to_string_lossy().into_owned(),
            askpass: entry_paths[1].to_string_lossy().into_owned(),
            git_askpass: entry_paths[2].to_string_lossy().into_owned(),
            ssh_keygen: entry_paths[3].to_string_lossy().into_owned(),
            gpg: entry_paths[4].to_string_lossy().into_owned(),
            editor: entry_paths[5].to_string_lossy().into_owned(),
        };

        for target in &entry_paths {
            install_wrapper_entry(source_path, target)?;
        }

        write_session_file(
            &session.directory,
            session.relay.port(),
            session.relay.token(),
        )?;
        Ok(session)
    }

    /// 构造本机 Git 认证与签名回调所需的 `-c` 配置选项列表（不清空全局 `credential.helper`）。
    pub fn build_local_callback_options(
        &self,
        scopes: &[String],
        ssh_executable: &str,
    ) -> Vec<String> {
        let mut options =
            build_credential_scope_options(&quote_git_shell_path_current(&self.wrapper), scopes);

        let quoted_ssh = quote_git_shell_path_current(ssh_executable);
        let ssh_command = format!(
            "{quoted_ssh} -o BatchMode=no -o ForwardAgent=no -o StrictHostKeyChecking=yes -o AddKeysToAgent=yes"
        );

        options.extend([
            "-c".to_owned(),
            format!(
                "core.askPass={}",
                quote_git_shell_path_current(&self.git_askpass)
            ),
            "-c".to_owned(),
            format!("core.sshCommand={ssh_command}"),
            "-c".to_owned(),
            format!(
                "gpg.ssh.program={}",
                git_config_path_value(&self.ssh_keygen, current_platform())
            ),
        ]);

        options
    }

    /// 生成注入本机认证与签名包装器所需的子进程环境变量覆盖项。
    pub fn env_overrides(&self, git_executable: &str) -> Vec<EnvOverride> {
        vec![
            EnvOverride {
                key: "SPOOKY_SESSION".to_owned(),
                value: Some(self.directory.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_OPERATION".to_owned(),
                value: Some(self.operation.clone()),
            },
            EnvOverride {
                key: "SSH_ASKPASS".to_owned(),
                value: Some(self.askpass.clone()),
            },
            EnvOverride {
                key: "SSH_ASKPASS_REQUIRE".to_owned(),
                value: Some("force".to_owned()),
            },
            EnvOverride {
                key: "DISPLAY".to_owned(),
                value: Some("spooky:0".to_owned()),
            },
            EnvOverride {
                key: "GIT_ASKPASS".to_owned(),
                value: Some(self.git_askpass.clone()),
            },
            EnvOverride {
                key: "SPOOKY_GIT_EXECUTABLE".to_owned(),
                value: Some(git_executable.to_owned()),
            },
            EnvOverride {
                key: "GIT_SSH".to_owned(),
                value: None,
            },
            EnvOverride {
                key: "GIT_SSH_COMMAND".to_owned(),
                value: None,
            },
            EnvOverride {
                key: "SPOOKY_SIGNING".to_owned(),
                value: None,
            },
        ]
    }

    /// 读取本次会话已收集的敏感口令字节集合，供输出实时与终态脱敏使用。
    pub fn sensitive_values(&self) -> Vec<Vec<u8>> {
        self.relay.sensitive_values(&self.operation)
    }

    /// 返回私有临时会话目录路径。
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// 返回本次会话登记的操作标识。
    pub fn operation(&self) -> &str {
        &self.operation
    }

    /// 返回包装器主入口路径。
    pub fn wrapper(&self) -> &str {
        &self.wrapper
    }

    /// 返回 askpass 入口路径。
    pub fn askpass(&self) -> &str {
        &self.askpass
    }

    /// 返回 git-askpass 入口路径。
    pub fn git_askpass(&self) -> &str {
        &self.git_askpass
    }

    /// 返回 ssh-keygen 入口路径。
    pub fn ssh_keygen(&self) -> &str {
        &self.ssh_keygen
    }

    /// 返回 gpg 入口路径。
    pub fn gpg(&self) -> &str {
        &self.gpg
    }

    /// 返回 editor 入口路径。
    pub fn editor(&self) -> &str {
        &self.editor
    }

    /// 返回底层 TCP 回调中继引用。
    pub fn relay(&self) -> &TcpCallbackRelay {
        &self.relay
    }
}

impl Drop for LocalAuthSession {
    fn drop(&mut self) {
        self.relay.unregister(&self.operation);
        self.relay.stop();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// 生成会话目录内 6 个包装器入口的完整路径。
fn entry_paths(directory: &Path) -> [PathBuf; 6] {
    ENTRY_NAMES.map(|name| {
        #[cfg(windows)]
        {
            directory.join(format!("{name}.exe"))
        }

        #[cfg(not(windows))]
        {
            directory.join(name)
        }
    })
}

/// 创建仅当前用户可访问的私有临时会话目录。
fn create_private_directory(path: &Path) -> Result<(), SshError> {
    let mut builder = DirBuilder::new();
    builder.recursive(false);

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        builder.mode(0o700);
    }

    builder
        .create(path)
        .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))
}

/// 安装单个指向 `spooky-callback` 的入口：Unix 使用符号链接保留签名，Windows 使用硬链接并回退复制。
fn install_wrapper_entry(source: &Path, target: &Path) -> Result<(), SshError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(source, target)
            .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))
    }

    #[cfg(windows)]
    {
        if std::fs::hard_link(source, target).is_ok() {
            return Ok(());
        }

        std::fs::copy(source, target)
            .map(|_| ())
            .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))
    }
}

/// 原子创建 `session.json` 并写入回环端口与会话认证令牌（Unix 下以 `0600` 权限创建）。
fn write_session_file(directory: &Path, port: u16, token: &str) -> Result<(), SshError> {
    let payload = serde_json::json!({
        "port": port,
        "token": token,
    });

    let bytes = serde_json::to_vec(&payload)
        .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?;

    let session_file = directory.join("session.json");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.mode(0o600);
    }

    let mut file = options
        .open(&session_file)
        .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?;

    file.write_all(&bytes)
        .and_then(|()| file.flush())
        .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))
}

/// 返回本机认证会话目录的父目录：Unix 使用 `/tmp` 以保持路径简短且不含空格，其他平台使用系统临时目录。
fn local_session_temp_root() -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from("/tmp")
    }

    #[cfg(not(unix))]
    {
        std::env::temp_dir()
    }
}
