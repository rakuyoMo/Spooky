//! 交给本机程序打开的会话级私有文件缓存：按需懒建 `0o700` 目录，远端文件下载到本机。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::files::RepositoryFiles;
use crate::foundation::random_bytes;
use crate::git::GitRunner;
use crate::runtime::CancelToken;

use super::{
    ExternalToolServiceError, create_private_dir, create_private_dir_all, io_error, join_repo_path,
    safe_filename,
};

/// 交给本机程序打开的文件副本缓存：本机工作区文件直接使用原路径，远端与历史版本写入私有缓存目录。
#[derive(Debug)]
pub struct RepositoryFileCache {
    /// 与仓库会话共用的命令执行器；外部工具与编辑器副本经它读写仓库所在机器上的文件。
    runner: GitRunner,

    /// 宿主机传入的临时缓存根目录，绝不在核心库内硬编码平台路径。
    base_directory: PathBuf,

    /// 首次写入时懒创建的本缓存根目录。
    root: Mutex<Option<PathBuf>>,
}

impl RepositoryFileCache {
    /// 建立文件缓存，不立即访问磁盘或网络。
    pub fn new(runner: GitRunner, base_directory: PathBuf) -> Self {
        Self {
            runner,
            base_directory,
            root: Mutex::new(None),
        }
    }

    /// 返回关联的 `GitRunner` 引用。
    pub fn runner(&self) -> &GitRunner {
        &self.runner
    }

    /// 返回宿主机配置的基础缓存父目录。
    pub fn base_directory(&self) -> &Path {
        &self.base_directory
    }

    /// 返回或按需创建 `0o700` 权限的缓存根目录。
    pub fn root_directory(&self) -> Result<PathBuf, ExternalToolServiceError> {
        let mut guard = lock_mutex(&self.root);

        if let Some(existing) = guard.as_ref() {
            return Ok(existing.clone());
        }

        create_private_dir_all(&self.base_directory)?;

        let suffix = random_hex_32()?;
        let directory = self.base_directory.join(format!("spooky-files-{suffix}"));

        create_private_dir(&directory)?;
        *guard = Some(directory.clone());

        Ok(directory)
    }

    /// 为单个副本分配独占的 `0o700` 子目录并返回带安全文件名的目标路径，避免同名副本互相覆盖。
    pub fn slot(&self, named: &str) -> Result<PathBuf, ExternalToolServiceError> {
        let root = self.root_directory()?;
        let slot_dir = root.join(random_hex_32()?);

        create_private_dir(&slot_dir)?;
        Ok(slot_dir.join(safe_filename(named)))
    }

    /// 把内容写成缓存中的同名文件，如某个历史版本的原文。
    pub fn store(&self, data: &[u8], named: &str) -> Result<PathBuf, ExternalToolServiceError> {
        let destination = self.slot(named)?;

        if let Err(err) = std::fs::write(&destination, data) {
            cleanup_slot_parent(&destination);
            return Err(io_error(&err, &destination));
        }

        Ok(destination)
    }

    /// 在缓存中新建一个空目录，供目录对比放入多个文件。
    pub fn directory(&self, named: &str) -> Result<PathBuf, ExternalToolServiceError> {
        let directory = self.slot(named)?;

        if let Err(err) = create_private_dir(&directory) {
            cleanup_slot_parent(&directory);
            return Err(err);
        }

        Ok(directory)
    }

    /// 返回工作区文件的本机路径：本机仓库直接返回原路径，远端仓库下载到缓存后返回副本路径。
    pub async fn working_tree_file(
        &self,
        path: &str,
        cancel: CancelToken,
    ) -> Result<PathBuf, ExternalToolServiceError> {
        if !self.runner.is_remote() {
            let joined = join_repo_path(self.runner.location().path(), path, false)?;
            return Ok(PathBuf::from(joined));
        }

        let remote_path = join_repo_path(self.runner.location().path(), path, true)?;
        let destination = self.slot(path)?;

        let result = RepositoryFiles::new(self.runner.clone())
            .download(&remote_path, &destination, cancel)
            .await;

        if let Err(err) = result {
            // 下载失败时回收刚刚创建的独占 slot 父目录，不留下空目录。
            cleanup_slot_parent(&destination);
            return Err(err.into());
        }

        Ok(destination)
    }

    /// 删除本缓存创建的全部副本；之后仍可继续使用，目录会按需重建。
    pub fn remove_all(&self) {
        let directory = lock_mutex(&self.root).take();

        if let Some(dir) = directory {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

impl Drop for RepositoryFileCache {
    fn drop(&mut self) {
        self.remove_all();
    }
}

/// 生成 32 位小写十六进制随机字符串。
fn random_hex_32() -> Result<String, ExternalToolServiceError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let bytes = random_bytes(16)?;
    let mut hex = String::with_capacity(bytes.len() * 2);

    for byte in bytes {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }

    Ok(hex)
}

/// 清理失败副本对应的独占 slot 目录。
fn cleanup_slot_parent(target: &Path) {
    if let Some(parent) = target.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

/// 统一恢复中毒互斥锁，保证缓存状态读写与清理不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::git::GitRuntime;

    use super::*;

    #[test]
    fn store_directory_and_remove_all_manage_private_cache_lifecycle() {
        let base = std::env::temp_dir().join(format!("spooky-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let runtime = Arc::new(GitRuntime::new());
        let runner = GitRunner::new_local("/tmp/nonexistent-repo", runtime);
        let cache = RepositoryFileCache::new(runner, base.clone());

        let stored = cache
            .store(b"hello world", "dir/../evil/note.txt")
            .expect("store should succeed");
        assert_eq!(
            stored.file_name().and_then(|name| name.to_str()),
            Some("note.txt")
        );
        assert_eq!(std::fs::read(&stored).expect("read stored"), b"hello world");

        let dir = cache.directory("v1.0/../../abc").expect("create directory");
        assert!(dir.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let root = cache.root_directory().expect("root exists");
            let root_mode = std::fs::metadata(&root).unwrap().permissions().mode() & 0o777;
            assert_eq!(root_mode, 0o700);
        }

        let root = cache.root_directory().expect("root exists");
        cache.remove_all();
        assert!(!root.exists());

        // 清理后再写入应能按需重建新根目录。
        let stored_again = cache.store(b"rebuilt", "a.txt").expect("rebuild cache");
        assert!(stored_again.exists());
        cache.remove_all();

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dropping_repository_file_cache_cleans_up_private_root_directory() {
        let base = std::env::temp_dir().join(format!(
            "spooky-cache-drop-{}-{}",
            std::process::id(),
            random_hex_32().expect("random suffix")
        ));
        let _ = std::fs::remove_dir_all(&base);

        let runtime = Arc::new(GitRuntime::new());
        let runner = GitRunner::new_local("/tmp/nonexistent-repo", runtime);

        let created_root = {
            let cache = RepositoryFileCache::new(runner, base.clone());
            let stored = cache.store(b"secret content", "draft.txt").expect("store");
            assert!(stored.is_file());
            cache.root_directory().expect("root exists")
        };

        assert!(
            !created_root.exists(),
            "dropping RepositoryFileCache without explicit remove_all must clean up its 0700 cache root"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
