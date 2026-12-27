//! 交给外部编辑器打开的仓库文件副本与安全写回服务。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::files::RepositoryFiles;
use crate::runtime::CancelToken;

use super::{ExternalToolServiceError, RepositoryFileCache, io_error, join_repo_path};

/// 交给外部编辑器打开的仓库文件副本，记录最近一次与仓库所在机器一致的内容。
#[derive(Debug)]
pub struct EditingCopy {
    /// 原文件在仓库所在机器上的绝对路径。
    pub path: String,

    /// 本机缓存副本路径，交给编辑器打开。
    pub file: PathBuf,

    /// 最近一次取回或写回后，原文件应有的基准内容。
    base: Mutex<Vec<u8>>,
}

impl EditingCopy {
    /// 创建编辑器副本实例，记下原路径、本机缓存路径与基准内容。
    pub fn new(path: String, file: PathBuf, base: Vec<u8>) -> Self {
        Self {
            path,
            file,
            base: Mutex::new(base),
        }
    }

    /// 读取最近一次与仓库原文件一致的基准内容快照。
    pub fn base_content(&self) -> Vec<u8> {
        lock_mutex(&self.base).clone()
    }

    /// 在写回或强制覆盖成功后更新基准内容。
    pub fn update_base(&self, content: Vec<u8>) {
        *lock_mutex(&self.base) = content;
    }
}

impl RepositoryFileCache {
    /// 把仓库所在机器上的文件取到本机缓存，作为交给编辑器打开的副本。
    pub async fn editing_copy(
        &self,
        path: &str,
        cancel: CancelToken,
    ) -> Result<EditingCopy, ExternalToolServiceError> {
        let is_remote = self.runner().is_remote();

        let is_abs = if is_remote {
            path.starts_with('/')
        } else {
            Path::new(path).is_absolute()
        };

        let absolute = if is_abs {
            path.to_owned()
        } else {
            join_repo_path(self.runner().location().path(), path, is_remote)?
        };

        let entries = RepositoryFiles::new(self.runner().clone())
            .read(std::slice::from_ref(&absolute), cancel)
            .await?;

        let Some((_, data)) = entries
            .into_iter()
            .find(|(item_path, _)| item_path == &absolute)
        else {
            return Err(ExternalToolServiceError::FileNotFound { path: absolute });
        };

        let file = self.store(&data, &absolute)?;
        Ok(EditingCopy::new(absolute, file, data))
    }

    /// 编辑器保存后把副本内容写回仓库原文件；若副本未改动则跳过写入，若原文件已在别处变更则报错拦截。
    pub async fn write_back(
        &self,
        copy: &EditingCopy,
        overwrite: bool,
        cancel: CancelToken,
    ) -> Result<bool, ExternalToolServiceError> {
        let content = std::fs::read(&copy.file).map_err(|err| io_error(&err, &copy.file))?;
        let base = copy.base_content();

        if content == base {
            return Ok(false);
        }

        let tx = self
            .runner()
            .begin_write_transaction(cancel.clone())
            .await?;
        let scoped = tx.runner();
        let files_service = RepositoryFiles::new(scoped.clone());

        let entries = files_service
            .read(std::slice::from_ref(&copy.path), cancel.clone())
            .await?;

        let current = entries
            .into_iter()
            .find(|(item_path, _)| item_path == &copy.path)
            .map(|(_, data)| data);

        if !overwrite && current.as_deref() != Some(base.as_slice()) {
            tx.finish();
            return Err(ExternalToolServiceError::FileChanged);
        }

        files_service.write(&copy.path, &content, cancel).await?;
        copy.update_base(content);
        tx.finish();

        Ok(true)
    }
}

/// 统一恢复中毒互斥锁，保证基准内容快照读写不会二次崩溃。
fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
