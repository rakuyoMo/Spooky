//! 本机与远端交互式变基编辑器会话管理，以及 Git 变基命令行参数构造。

use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::callback::quote_git_shell_path;
use crate::files::strip_windows_verbatim_prefix;
use crate::process::EnvOverride;
use crate::process::platform::current_platform;
use crate::runtime::CancelToken;
use crate::ssh::connection::generate_uuid_v4;
use crate::ssh::{
    SshConnection, SshError, SshErrorKind, SshOperationError, SshStdin, posix_shell_quote,
};

use super::{RebaseInstruction, RewriteAction, RewritePlan, SEQUENCE_CHANGED_MARKER};

/// 本机与远端 `rewrite-sequence` / `rewrite-message` 回调共用的 JSON 规格载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewriteEditorSpec {
    /// 期望出现在 Git todo 中的提交哈希序列。
    pub expected: Vec<String>,

    /// 核对通过后替换 todo 的指令行列表；Autosquash 场景为空。
    pub instructions: Vec<String>,

    /// 是否要求 todo 中的提交与 `expected` 保持严格一致的顺序。
    pub ordered: bool,

    /// 提交序列改变时写入标准错误的固定中止标记。
    pub marker: String,

    /// 改写提交信息时写入的目标正文；为 `None` 时保留原文件不动。
    pub message: Option<String>,
}

impl RewriteEditorSpec {
    /// 从已核对的 `RewritePlan` 构造编辑器 JSON 规格。
    pub fn from_plan(plan: &RewritePlan) -> Self {
        let autosquash = matches!(plan.action, RewriteAction::Autosquash);

        let message = match &plan.action {
            RewriteAction::Reword { message, .. } => Some(message.clone()),
            _ => None,
        };

        Self {
            expected: plan
                .commits
                .iter()
                .map(|commit| commit.id.clone())
                .collect(),
            instructions: plan
                .instructions
                .iter()
                .map(RebaseInstruction::line)
                .collect(),
            ordered: !autosquash,
            marker: SEQUENCE_CHANGED_MARKER.to_owned(),
            message,
        }
    }
}

/// 本机交互式变基编辑器临时会话：在系统临时目录放置 `spec.json` 并在 `Drop` 时自动清理。
pub struct LocalRewriteEditorSession {
    /// 私有临时目录路径（Unix 下权限为 `0700`）。
    directory: PathBuf,

    /// 传给 Git `-c sequence.editor=` 的完整 shell 命令串。
    sequence_editor: String,

    /// 传给 Git `-c core.editor=` 的完整 shell 命令串。
    message_editor: String,

    /// 执行本机 Git 时需要追加的环境变量覆盖（清除可能干扰子命令解析的 `SPOOKY_CALLBACK_MODE`）。
    extra_env: Vec<EnvOverride>,
}

impl LocalRewriteEditorSession {
    /// 校验 `callback_executable`、写入私有 `spec.json` 并生成本机交互式变基编辑器命令串。
    pub fn create(
        callback_executable: Option<&str>,
        spec: &RewriteEditorSpec,
    ) -> Result<Self, SshError> {
        let callback = callback_executable
            .filter(|path| !path.is_empty())
            .filter(|path| Path::new(path).is_file())
            .ok_or_else(|| SshError::new(SshErrorKind::Deployment))?;

        let uuid = generate_uuid_v4()
            .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?;

        let directory = std::env::temp_dir().join(format!("spooky-rewrite-{uuid}"));
        create_private_directory(&directory)?;

        let spec_path = directory.join("spec.json");

        if let Err(err) = write_private_spec_file(&spec_path, spec) {
            let _ = std::fs::remove_dir_all(&directory);
            return Err(err);
        }

        let platform = current_platform();
        let callback_clean = strip_windows_verbatim_prefix(Path::new(callback));
        let callback_str = callback_clean.to_string_lossy();
        let spec_clean = strip_windows_verbatim_prefix(&spec_path);
        let spec_path_str = spec_clean.to_string_lossy();
        let quoted_callback = quote_git_shell_path(&callback_str, platform);
        let quoted_spec = quote_git_shell_path(&spec_path_str, platform);

        let sequence_editor = format!("{quoted_callback} 'rewrite-sequence' {quoted_spec}");

        let message_editor = if spec.message.is_some() {
            format!("{quoted_callback} 'rewrite-message' {quoted_spec}")
        } else {
            ":".to_owned()
        };

        let extra_env = vec![EnvOverride {
            key: "SPOOKY_CALLBACK_MODE".to_owned(),
            value: None,
        }];

        Ok(Self {
            directory,
            sequence_editor,
            message_editor,
            extra_env,
        })
    }

    /// 返回传给 `sequence.editor` 的命令串。
    pub fn sequence_editor(&self) -> &str {
        &self.sequence_editor
    }

    /// 返回传给 `core.editor` 的命令串。
    pub fn message_editor(&self) -> &str {
        &self.message_editor
    }

    /// 返回仅限本机 Git 子进程附加的环境变量覆盖列表。
    pub fn extra_env(&self) -> &[EnvOverride] {
        &self.extra_env
    }
}

impl Drop for LocalRewriteEditorSession {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// 远端交互式变基编辑器会话：在活跃远端会话目录写入临时规格文件并在执行后尽力删除。
pub struct RemoteRewriteEditorSession {
    /// 所属远端 SSH 连接句柄。
    remote: Arc<SshConnection>,

    /// 当前写事务 ID（用于清理阶段重入仓库写锁）。
    tx_id: Option<u64>,

    /// 远端会话目录内的临时规格 JSON 文件绝对路径。
    spec_path: String,

    /// 传给远端 Git `-c sequence.editor=` 的 POSIX shell 命令串。
    sequence_editor: String,

    /// 传给远端 Git `-c core.editor=` 的 POSIX shell 命令串。
    message_editor: String,
}

impl RemoteRewriteEditorSession {
    /// 读取活跃远端包装器与会话目录、写入临时规格文件并构造远端编辑器命令串。
    pub async fn create(
        remote: &Arc<SshConnection>,
        tx_id: Option<u64>,
        spec: &RewriteEditorSpec,
        cancel: CancelToken,
    ) -> Result<Self, SshOperationError> {
        let (wrapper, session_dir) = remote.active_wrapper_and_session().ok_or_else(|| {
            SshOperationError::Connection(SshError::new(SshErrorKind::Unavailable))
        })?;

        let uuid = generate_uuid_v4().map_err(|err| {
            SshOperationError::Connection(SshError::with_diagnostic(
                SshErrorKind::Deployment,
                err.to_string(),
            ))
        })?;

        let spec_path = format!("{session_dir}/rewrite-{uuid}.json");

        let bytes = serde_json::to_vec(spec).map_err(|err| {
            SshOperationError::Connection(SshError::with_diagnostic(
                SshErrorKind::Deployment,
                err.to_string(),
            ))
        })?;

        remote
            .replace_file(
                &spec_path,
                bytes.len() as u64,
                SshStdin::Bytes(bytes),
                tx_id,
                cancel,
            )
            .await?;

        let quoted_wrapper = posix_shell_quote(&wrapper);
        let quoted_spec = posix_shell_quote(&spec_path);

        let sequence_editor = format!("{quoted_wrapper} 'rewrite-sequence' {quoted_spec}");

        let message_editor = if spec.message.is_some() {
            format!("{quoted_wrapper} 'rewrite-message' {quoted_spec}")
        } else {
            ":".to_owned()
        };

        Ok(Self {
            remote: Arc::clone(remote),
            tx_id,
            spec_path,
            sequence_editor,
            message_editor,
        })
    }

    /// 返回传给 `sequence.editor` 的远端命令串。
    pub fn sequence_editor(&self) -> &str {
        &self.sequence_editor
    }

    /// 返回传给 `core.editor` 的远端命令串。
    pub fn message_editor(&self) -> &str {
        &self.message_editor
    }

    /// 尽力清理远端会话目录中的临时规格文件，忽略清理期错误。
    pub async fn cleanup(self) {
        let _ = self
            .remote
            .remove_files(&[self.spec_path], self.tx_id, CancelToken::new())
            .await;
    }
}

/// 生成交互式变基的完整 Git 参数，固定会改变 todo 形态与注释字符的配置项。
pub fn build_rebase_arguments(
    plan: &RewritePlan,
    skip_hooks: bool,
    sequence_editor: &str,
    message_editor: &str,
) -> Vec<String> {
    let autosquash = matches!(plan.action, RewriteAction::Autosquash);

    let mut arguments = vec![
        "-c".to_owned(),
        "core.trustctime=false".to_owned(),
        "-c".to_owned(),
        "core.commentChar=#".to_owned(),
        "-c".to_owned(),
        "rebase.updateRefs=false".to_owned(),
        "-c".to_owned(),
        "rebase.rebaseMerges=false".to_owned(),
        "-c".to_owned(),
        format!("sequence.editor={sequence_editor}"),
        "-c".to_owned(),
        format!("core.editor={message_editor}"),
    ];

    // 新信息已按提交区规则整理过注释行，仅整理空白避免误删 `#` 行。
    if matches!(plan.action, RewriteAction::Reword { .. }) {
        arguments.push("-c".to_owned());
        arguments.push("commit.cleanup=whitespace".to_owned());
    }

    arguments.extend([
        "rebase".to_owned(),
        "--interactive".to_owned(),
        if autosquash {
            "--autosquash"
        } else {
            "--no-autosquash"
        }
        .to_owned(),
        "--no-autostash".to_owned(),
    ]);

    if skip_hooks {
        arguments.push("--no-verify".to_owned());
    }

    if let Some(onto) = &plan.onto {
        arguments.push("--onto".to_owned());
        arguments.push(onto.clone());
    }

    arguments.push(plan.base.clone().unwrap_or_else(|| "--root".to_owned()));
    arguments
}

/// 创建仅当前用户可访问的私有临时目录。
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

/// 独占创建并写入本机 `spec.json`（Unix 下以 `0600` 权限创建）。
fn write_private_spec_file(path: &Path, spec: &RewriteEditorSpec) -> Result<(), SshError> {
    let bytes = serde_json::to_vec(spec)
        .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?;

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.mode(0o600);
    }

    let mut file = options
        .open(path)
        .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))?;

    file.write_all(&bytes)
        .and_then(|()| file.flush())
        .map_err(|err| SshError::with_diagnostic(SshErrorKind::Deployment, err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::platform::TargetPlatform;
    use std::collections::HashSet;

    #[test]
    fn quote_git_shell_path_handles_windows_backslashes_for_spec_argument() {
        let quoted = quote_git_shell_path(
            r"C:\Users\Ada\AppData\Local\Temp\spooky-rewrite-1\spec.json",
            TargetPlatform::Windows,
        );
        assert_eq!(
            quoted,
            "'C:/Users/Ada/AppData/Local/Temp/spooky-rewrite-1/spec.json'"
        );
    }

    #[test]
    fn build_rebase_arguments_covers_reword_autosquash_onto_and_root() {
        let base_plan = RewritePlan {
            action: RewriteAction::Reword {
                commit: "11111111".to_owned(),
                message: "Updated\n# kept".to_owned(),
            },
            head: "22222222".to_owned(),
            base: None,
            onto: Some("33333333".to_owned()),
            commits: Vec::new(),
            instructions: Vec::new(),
            pushed: HashSet::new(),
            merged: HashSet::new(),
        };

        let args = build_rebase_arguments(&base_plan, true, "seq-ed", "msg-ed");
        assert!(args.contains(&"sequence.editor=seq-ed".to_owned()));
        assert!(args.contains(&"core.editor=msg-ed".to_owned()));
        assert!(args.contains(&"commit.cleanup=whitespace".to_owned()));
        assert!(args.contains(&"--no-autosquash".to_owned()));
        assert!(args.contains(&"--no-verify".to_owned()));
        assert!(args.contains(&"--onto".to_owned()));
        assert!(args.contains(&"33333333".to_owned()));
        assert_eq!(args.last().map(String::as_str), Some("--root"));

        let auto_plan = RewritePlan {
            action: RewriteAction::Autosquash,
            base: Some("00000000".to_owned()),
            onto: None,
            ..base_plan
        };
        let auto_args = build_rebase_arguments(&auto_plan, false, "seq-ed", ":");
        assert!(!auto_args.contains(&"commit.cleanup=whitespace".to_owned()));
        assert!(auto_args.contains(&"--autosquash".to_owned()));
        assert!(!auto_args.contains(&"--no-verify".to_owned()));
        assert_eq!(auto_args.last().map(String::as_str), Some("00000000"));
    }

    #[test]
    fn local_editor_session_writes_and_cleans_up_private_spec_file() {
        let dir = std::env::temp_dir().join(format!("spooky-cb-dummy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_cb = dir.join("spooky-callback");
        std::fs::write(&fake_cb, b"").unwrap();

        let spec = RewriteEditorSpec {
            expected: vec!["11111111".to_owned()],
            instructions: vec!["pick 11111111 # First".to_owned()],
            ordered: true,
            marker: SEQUENCE_CHANGED_MARKER.to_owned(),
            message: Some("Hello".to_owned()),
        };

        let session_dir = {
            let session = LocalRewriteEditorSession::create(Some(fake_cb.to_str().unwrap()), &spec)
                .expect("create session");
            assert!(session.sequence_editor().contains("'rewrite-sequence'"));
            assert!(session.message_editor().contains("'rewrite-message'"));
            assert_eq!(
                session.extra_env(),
                &[EnvOverride {
                    key: "SPOOKY_CALLBACK_MODE".to_owned(),
                    value: None,
                }]
            );
            assert!(session.directory.join("spec.json").is_file());
            session.directory.clone()
        };

        assert!(!session_dir.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
