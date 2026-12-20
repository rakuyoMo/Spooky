//! 本机废纸篓端口抽象与统一的跨平台废纸篓移入 / 移回操作。

use crate::git::{GitLocation, TrashedItem};
use crate::runtime::CancelToken;

use super::{RepositoryFileError, RepositoryFiles, cancelled_error, remote_unavailable_error};

/// 把整个仓库目录移进废纸篓的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RepositoryTrashResult {
    /// 已移进废纸篓。
    Moved,

    /// 目录已不存在，跳过。
    Missing,

    /// 是家目录、它的上级目录，或是卷、挂载点的顶层，没有移动。
    Protected,
}

/// 本机废纸篓访问端口，由宿主平台层提供具体实现（例如 macOS 的 `FileManager.trashItem`）。
pub trait LocalTrashPort: Send + Sync {
    /// 把本机文件或目录移进废纸篓，返回与输入路径一一对应的转移记录。
    fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError>;

    /// 把废纸篓中的项移回原处；缺少的上级目录由实现一并建出。
    fn put_back(&self, items: &[TrashedItem]) -> Result<(), RepositoryFileError>;
}

impl RepositoryFiles {
    /// 把文件或目录移进工作区所在机器的废纸篓，并记进当前写操作的 `TrashLog`。
    pub async fn move_to_trash(
        &self,
        paths: &[String],
        cancel: &CancelToken,
    ) -> Result<Vec<TrashedItem>, RepositoryFileError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }

        if cancel.is_cancelled() {
            return Err(cancelled_error("trash"));
        }

        let items = if let Some(remote) = self.runner.remote() {
            remote
                .move_to_trash(paths, self.runner.active_remote_transaction_id(), cancel)
                .await?
        } else if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        } else {
            let port = self
                .runner
                .runtime()
                .local_trash_port()
                .ok_or(RepositoryFileError::TrashUnavailable)?;

            let paths_owned = paths.to_vec();

            // 经阻塞线程池调度宿主平台文件 API，避免阻塞 Tokio 工作线程。
            tokio::task::spawn_blocking(move || port.move_to_trash(&paths_owned))
                .await
                .map_err(|error| RepositoryFileError::Io {
                    message: format!("local trash task failed: {error}"),
                    path: None,
                })??
        };

        if let Some(trash_log) = self.runner.trash_log() {
            trash_log.append(items.clone());
        }

        Ok(items)
    }

    /// 把废纸篓里的项移回原处，缺少的上级目录一并建出；任何一项位置不明时返回 `TrashedItemsUnavailable`。
    pub async fn put_back(
        &self,
        items: &[TrashedItem],
        cancel: &CancelToken,
    ) -> Result<(), RepositoryFileError> {
        let mut moves = Vec::with_capacity(items.len());

        for item in items {
            let Some(location) = &item.location else {
                return Err(RepositoryFileError::TrashedItemsUnavailable);
            };

            moves.push((location.clone(), item.path.clone()));
        }

        if moves.is_empty() {
            return Ok(());
        }

        if cancel.is_cancelled() {
            return Err(cancelled_error("put-back"));
        }

        if let Some(remote) = self.runner.remote() {
            return remote
                .put_back(&moves, self.runner.active_remote_transaction_id(), cancel)
                .await;
        }

        if matches!(self.runner.location(), GitLocation::Remote { .. }) {
            return Err(remote_unavailable_error());
        }

        let port = self
            .runner
            .runtime()
            .local_trash_port()
            .ok_or(RepositoryFileError::TrashUnavailable)?;

        let items_owned = items.to_vec();

        // 经阻塞线程池调度宿主平台恢复操作，避免阻塞 Tokio 工作线程。
        tokio::task::spawn_blocking(move || port.put_back(&items_owned))
            .await
            .map_err(|error| RepositoryFileError::Io {
                message: format!("local put-back task failed: {error}"),
                path: None,
            })??;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crate::git::{GitErrorKind, GitExecutionError, GitRunner, GitRuntime, TrashLog};

    use super::*;

    /// 内存模拟本机废纸篓端口，记录收到的调用参数并支持预设返回结果。
    struct MockLocalTrashPort {
        /// 记录每次 `move_to_trash` 收到的路径列表。
        moved_calls: Mutex<Vec<Vec<String>>>,

        /// 记录每次 `put_back` 收到的条目列表。
        put_back_calls: Mutex<Vec<Vec<TrashedItem>>>,

        /// 控制 `move_to_trash` 失败时的预设错误。
        move_error: Option<RepositoryFileError>,

        /// 控制 `put_back` 失败时的预设错误。
        put_back_error: Option<RepositoryFileError>,
    }

    impl MockLocalTrashPort {
        /// 创建默认成功的内存废纸篓桩实现。
        fn new() -> Self {
            Self {
                moved_calls: Mutex::new(Vec::new()),
                put_back_calls: Mutex::new(Vec::new()),
                move_error: None,
                put_back_error: None,
            }
        }
    }

    impl LocalTrashPort for MockLocalTrashPort {
        fn move_to_trash(&self, paths: &[String]) -> Result<Vec<TrashedItem>, RepositoryFileError> {
            self.moved_calls.lock().unwrap().push(paths.to_vec());

            if let Some(error) = &self.move_error {
                return Err(error.clone());
            }

            Ok(paths
                .iter()
                .enumerate()
                .map(|(index, path)| TrashedItem {
                    path: path.clone(),
                    location: Some(format!("/Trash/item-{index}")),
                })
                .collect())
        }

        fn put_back(&self, items: &[TrashedItem]) -> Result<(), RepositoryFileError> {
            self.put_back_calls.lock().unwrap().push(items.to_vec());

            if let Some(error) = &self.put_back_error {
                return Err(error.clone());
            }

            Ok(())
        }
    }

    #[tokio::test]
    async fn move_to_trash_records_trash_log_and_requires_local_port() {
        let runtime = Arc::new(GitRuntime::new());
        let trash_log = TrashLog::new();
        let runner = GitRunner::new_local("/repo", Arc::clone(&runtime))
            .recording(Some(trash_log.clone()), None);
        let files = RepositoryFiles::new(runner);
        let cancel = CancelToken::new();

        // 空列表短路返回空记录，不依赖废纸篓端口。
        let empty = files
            .move_to_trash(&[], &cancel)
            .await
            .expect("empty move_to_trash should succeed");
        assert!(empty.is_empty());
        assert!(trash_log.items().is_empty());

        // 未注册本机废纸篓端口时返回 TrashUnavailable。
        let missing_port_err = files
            .move_to_trash(&["/repo/a.txt".to_owned()], &cancel)
            .await
            .expect_err("missing port should fail");
        assert_eq!(missing_port_err, RepositoryFileError::TrashUnavailable);

        // 注册端口后成功委派并写入当前 TrashLog。
        let port = Arc::new(MockLocalTrashPort::new());
        runtime.set_local_trash_port(Some(Arc::clone(&port) as Arc<dyn LocalTrashPort>));

        let paths = vec!["/repo/a.txt".to_owned(), "/repo/b.txt".to_owned()];
        let items = files
            .move_to_trash(&paths, &cancel)
            .await
            .expect("move_to_trash should succeed");

        let expected = vec![
            TrashedItem {
                path: "/repo/a.txt".to_owned(),
                location: Some("/Trash/item-0".to_owned()),
            },
            TrashedItem {
                path: "/repo/b.txt".to_owned(),
                location: Some("/Trash/item-1".to_owned()),
            },
        ];

        assert_eq!(items, expected);
        assert_eq!(trash_log.items(), expected);
        assert_eq!(*port.moved_calls.lock().unwrap(), vec![paths]);
    }

    #[tokio::test]
    async fn put_back_validates_locations_short_circuits_empty_and_forwards_to_port() {
        let runtime = Arc::new(GitRuntime::new());
        let runner = GitRunner::new_local("/repo", Arc::clone(&runtime));
        let files = RepositoryFiles::new(runner);
        let cancel = CancelToken::new();

        // 缺少 location 时在接触端口前即返回 TrashedItemsUnavailable。
        let missing_loc = vec![
            TrashedItem {
                path: "/repo/a.txt".to_owned(),
                location: Some("/Trash/a.txt".to_owned()),
            },
            TrashedItem {
                path: "/repo/b.txt".to_owned(),
                location: None,
            },
        ];

        let err = files
            .put_back(&missing_loc, &cancel)
            .await
            .expect_err("missing location should fail");
        assert_eq!(err, RepositoryFileError::TrashedItemsUnavailable);

        // 空列表短路返回成功，不要求端口存在。
        files
            .put_back(&[], &cancel)
            .await
            .expect("empty put_back should succeed");

        let valid = vec![TrashedItem {
            path: "/repo/a.txt".to_owned(),
            location: Some("/Trash/a.txt".to_owned()),
        }];

        // 未注册本机端口时返回 TrashUnavailable。
        let no_port = files
            .put_back(&valid, &cancel)
            .await
            .expect_err("missing port should fail");
        assert_eq!(no_port, RepositoryFileError::TrashUnavailable);

        // 注册端口后完整透传给本机实现。
        let port = Arc::new(MockLocalTrashPort::new());
        runtime.set_local_trash_port(Some(Arc::clone(&port) as Arc<dyn LocalTrashPort>));

        files
            .put_back(&valid, &cancel)
            .await
            .expect("put_back should succeed");
        assert_eq!(*port.put_back_calls.lock().unwrap(), vec![valid.clone()]);

        // 已取消的令牌短路返回 Cancelled。
        let cancelled = CancelToken::new();
        cancelled.cancel();

        let cancel_err = files
            .put_back(&valid, &cancelled)
            .await
            .expect_err("cancelled put_back should fail");
        assert!(matches!(
            cancel_err,
            RepositoryFileError::Execution(GitExecutionError::Git(git_err))
                if git_err.kind == GitErrorKind::Cancelled
        ));
    }
}
