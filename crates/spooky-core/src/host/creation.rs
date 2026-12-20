//! 主机级仓库初始化：在本机或远端主机路径执行 `git init`，并在本机失败时清理新建目录。

use crate::git::{GitExecutionError, GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;
use crate::ssh::{SshConnection, SshHostCommand};

use super::{HostOperationError, normalize_host_path, prepare_local_directory};

/// 在本机目标路径初始化空 Git 仓库；目录不存在时一并创建，初始化失败或取消时清理本次新建的目录。
pub async fn initialize_local(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<String, HostOperationError> {
    let norm = normalize_host_path(path, false)?;
    let created = prepare_local_directory(&norm)?;
    let local_runner = runner.for_local_path(&norm);
    let arguments = ["init".to_owned()];

    let outcome = local_runner
        .execute(
            &arguments,
            None,
            &GitExecutionOptions::default(),
            None,
            cancel,
        )
        .await;

    match outcome {
        Ok(_) => Ok(norm),

        Err(error) => {
            if created {
                let _ = std::fs::remove_dir_all(&norm);
            }

            Err(HostOperationError::Execution(error))
        }
    }
}

/// 在远端主机目标路径初始化空 Git 仓库，成功时返回规范化后的远端绝对路径。
pub async fn initialize_remote(
    conn: &SshConnection,
    path: &str,
    cancel: CancelToken,
) -> Result<String, HostOperationError> {
    let norm = normalize_host_path(path, true)?;
    let command = SshHostCommand::Git(vec!["init".to_owned(), "--".to_owned(), norm.clone()]);

    conn.execute_host(command, &norm, true, &[0], None, cancel)
        .await
        .map_err(|error| {
            HostOperationError::Execution(GitExecutionError::from_ssh_operation_error(error))
        })?;

    Ok(norm)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::git::GitRuntime;

    use super::*;

    #[tokio::test]
    async fn local_initialization_creates_directory_and_rejects_invalid_paths() {
        let base = std::env::temp_dir().join(format!("spooky-host-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let runtime = Arc::new(GitRuntime::new());
        let runner = GitRunner::new_local(base.to_string_lossy().into_owned(), runtime);

        let target = base.join("nested").join("repo");
        let target_input = format!("{}/", target.to_string_lossy());
        let initialized = initialize_local(&runner, &target_input, CancelToken::new())
            .await
            .expect("initialize local repo");

        assert_eq!(initialized, target.to_string_lossy());
        assert!(target.join(".git").join("HEAD").exists());

        let file_path = base.join("plain-file");
        std::fs::write(&file_path, b"x").expect("write plain file");

        let file_err = initialize_local(&runner, &file_path.to_string_lossy(), CancelToken::new())
            .await
            .expect_err("file path must fail");
        assert!(matches!(file_err, HostOperationError::NotDirectory(None)));

        let rel_err = initialize_local(&runner, "relative/path", CancelToken::new())
            .await
            .expect_err("relative path must fail");
        assert_eq!(rel_err, HostOperationError::AbsolutePathRequired);

        let _ = std::fs::remove_dir_all(&base);
    }
}
