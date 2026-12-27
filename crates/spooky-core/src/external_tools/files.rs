//! 外部比较工具所需单文件、双侧目录与多版本内容读取服务。

use std::path::{Component, Path, PathBuf};

use crate::file_views::{RepositoryFileViews, STORED_PATH_OPTIONS};
use crate::files::RepositoryFiles;
use crate::git::{GitExecutionOptions, GitRunner, is_valid_object_id};
use crate::runtime::CancelToken;

use super::{
    ExternalToolServiceError, RepositoryFileCache, create_private_dir_all, io_error,
    join_repo_path, record_external_tool_outcome,
};

/// 交给外部比较工具的一侧文件版本。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileVersion {
    /// 某个提交里的文件，参数是提交的完整哈希。
    Commit(String),

    /// 当前 `HEAD` 里的文件；还没有提交时这一侧没有文件。
    Head,

    /// 暂存区里的文件。
    Index,

    /// 工作区里的文件。
    WorkingTree,

    /// 指定对象的内容，如冲突的某一方；`None` 表示这一侧没有文件。
    Blob(Option<String>),
}

/// 参与比较的一个文件：重命名时左侧按原路径读取。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ComparedFile {
    /// 右侧的路径，相对仓库根目录。
    pub path: String,

    /// 左侧的路径；没有重命名时为 `None`，与右侧相同。
    pub original_path: Option<String>,
}

impl ComparedFile {
    /// 创建一个比较文件描述。
    pub fn new(path: impl Into<String>, original_path: Option<String>) -> Self {
        Self {
            path: path.into(),
            original_path,
        }
    }

    /// 左侧读取时使用的相对路径（优先取重命名前路径）。
    pub fn left_path(&self) -> &str {
        self.original_path.as_deref().unwrap_or(&self.path)
    }
}

/// 把外部比较与合并工具要看的内容放到本机：各版本经 Git 取出写进会话缓存，工具只拿到本机路径。
#[derive(Debug, Clone, Copy)]
pub struct ExternalToolFiles<'a> {
    /// 与仓库会话共用的文件缓存，关闭仓库时随它删除。
    pub cache: &'a RepositoryFileCache,
}

impl<'a> ExternalToolFiles<'a> {
    /// 基于会话文件缓存创建外部工具文件准备服务，不立即访问仓库。
    pub fn new(cache: &'a RepositoryFileCache) -> Self {
        Self { cache }
    }

    /// 返回仓库所在机器上的命令执行器引用。
    pub fn runner(&self) -> &GitRunner {
        self.cache.runner()
    }

    /// 获取单个文件指定版本的本机路径；本机 `WorkingTree` 且磁盘存在时直接使用原路径，否则写入缓存。
    pub async fn file(
        &self,
        path: &str,
        version: &FileVersion,
        cancel: CancelToken,
    ) -> Result<PathBuf, ExternalToolServiceError> {
        let runner = self.runner();

        if *version == FileVersion::WorkingTree && !runner.is_remote() {
            let local_path = PathBuf::from(join_repo_path(runner.location().path(), path, false)?);

            if local_path.exists() {
                return Ok(local_path);
            }
        }

        let data = self
            .contents(path, version, cancel)
            .await?
            .unwrap_or_default();
        self.cache.store(&data, path)
    }

    /// 生成目录对比的左右两侧本机目录，并发读取每对文件的左右侧内容并按相对路径安全写入。
    pub async fn directories(
        &self,
        files: &[ComparedFile],
        left_version: &FileVersion,
        left_name: &str,
        right_version: &FileVersion,
        right_name: &str,
        cancel: CancelToken,
    ) -> Result<(PathBuf, PathBuf), ExternalToolServiceError> {
        let left_directory = self.cache.directory(left_name)?;
        let right_directory = self.cache.directory(right_name)?;
        let runner = self.runner();

        for file in files {
            let child_cancel = CancelToken::new();
            let mut parent_cancelled = cancel.is_cancelled();

            if parent_cancelled {
                child_cancel.cancel();
            }

            // 将左右两侧读取派生到独立 Tokio 任务，使双侧子进程启动真正并行。
            let left_runner = runner.clone();
            let left_path = file.left_path().to_owned();
            let left_ver = left_version.clone();
            let left_cancel = child_cancel.clone();
            let mut left_handle = tokio::spawn(async move {
                read_version_contents(&left_runner, &left_path, &left_ver, left_cancel).await
            });

            let right_runner = runner.clone();
            let right_path = file.path.clone();
            let right_ver = right_version.clone();
            let right_cancel = child_cancel.clone();
            let mut right_handle = tokio::spawn(async move {
                read_version_contents(&right_runner, &right_path, &right_ver, right_cancel).await
            });

            let mut left_outcome = None;
            let mut right_outcome = None;
            let mut first_error: Option<ExternalToolServiceError> = None;

            // 任一侧出错或父取消到达时立即广播取消，并等待双侧任务均彻底结束。
            while left_outcome.is_none() || right_outcome.is_none() {
                tokio::select! {
                    joined = &mut left_handle, if left_outcome.is_none() => {
                        left_outcome = Some(record_external_tool_outcome(
                            joined,
                            &mut first_error,
                            &child_cancel,
                        ));
                    }

                    joined = &mut right_handle, if right_outcome.is_none() => {
                        right_outcome = Some(record_external_tool_outcome(
                            joined,
                            &mut first_error,
                            &child_cancel,
                        ));
                    }

                    _ = cancel.cancelled(), if !parent_cancelled => {
                        parent_cancelled = true;
                        child_cancel.cancel();
                    }
                }
            }

            if let Some(error) = first_error {
                return Err(error);
            }

            let left_data = left_outcome.expect("left task completed")?;
            let right_data = right_outcome.expect("right task completed")?;

            if let Some(data) = left_data {
                write_relative_file(&left_directory, file.left_path(), &data)?;
            }

            if let Some(data) = right_data {
                write_relative_file(&right_directory, &file.path, &data)?;
            }
        }

        Ok((left_directory, right_directory))
    }

    /// 读取指定版本里的文件内容；该版本里没有这个文件时返回 `None`。
    pub async fn contents(
        &self,
        path: &str,
        version: &FileVersion,
        cancel: CancelToken,
    ) -> Result<Option<Vec<u8>>, ExternalToolServiceError> {
        read_version_contents(self.runner(), path, version, cancel).await
    }

    /// 按对象哈希读取不可变 blob 内容，校验哈希合法后复用执行器缓存。
    pub async fn blob(
        &self,
        object: &str,
        cancel: CancelToken,
    ) -> Result<Vec<u8>, ExternalToolServiceError> {
        read_blob(self.runner(), object, cancel).await
    }
}

/// 读取指定版本里的文件内容，供本模块内并发任务直接复用而无需借用缓存生命周期。
pub(crate) async fn read_version_contents(
    runner: &GitRunner,
    path: &str,
    version: &FileVersion,
    cancel: CancelToken,
) -> Result<Option<Vec<u8>>, ExternalToolServiceError> {
    match version {
        FileVersion::Commit(commit) => committed_contents(runner, path, commit, cancel).await,

        FileVersion::Head => {
            let Some(head) = head_commit(runner, cancel.clone()).await? else {
                return Ok(None);
            };

            committed_contents(runner, path, &head, cancel).await
        }

        FileVersion::Index => index_contents(runner, path, cancel).await,

        FileVersion::WorkingTree => {
            let absolute = join_repo_path(runner.location().path(), path, runner.is_remote())?;

            let entries = RepositoryFiles::new(runner.clone())
                .read(std::slice::from_ref(&absolute), cancel)
                .await?;

            Ok(entries
                .into_iter()
                .find(|(item_path, _)| item_path == &absolute)
                .map(|(_, data)| data))
        }

        FileVersion::Blob(Some(object)) => read_blob(runner, object, cancel).await.map(Some),

        FileVersion::Blob(None) => Ok(None),
    }
}

/// 按对象哈希读取不可变 blob 内容，校验哈希合法后复用执行器缓存。
pub(crate) async fn read_blob(
    runner: &GitRunner,
    object: &str,
    cancel: CancelToken,
) -> Result<Vec<u8>, ExternalToolServiceError> {
    if !is_valid_object_id(object) {
        return Err(ExternalToolServiceError::InvalidQuery);
    }

    let args = vec!["cat-file".to_owned(), "blob".to_owned(), object.to_owned()];
    Ok(runner.immutable_run(&args, None, cancel).await?)
}

/// 读取提交里的普通文件内容；目录与子模块没有文件内容，返回 `None`。
async fn committed_contents(
    runner: &GitRunner,
    path: &str,
    commit: &str,
    cancel: CancelToken,
) -> Result<Option<Vec<u8>>, ExternalToolServiceError> {
    let views = RepositoryFileViews::new(runner.clone());

    let Some(entry) = views.stored_entry(path, commit, cancel.clone()).await? else {
        return Ok(None);
    };

    if entry.entry_type != "blob" {
        return Ok(None);
    }

    let data = views.contents(&entry, cancel).await?;
    Ok(Some(data))
}

/// 解析当前 `HEAD` 指向的提交哈希；空仓库尚无提交时返回 `None`。
async fn head_commit(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<Option<String>, ExternalToolServiceError> {
    let args = vec![
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "--quiet".to_owned(),
        "HEAD^{commit}".to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;

    let hash_text = String::from_utf8_lossy(&result.stdout);
    let hash = hash_text.trim();

    if result.exit_code() == Some(0) && is_valid_object_id(hash) {
        Ok(Some(hash.to_owned()))
    } else {
        Ok(None)
    }
}

/// 读取暂存区里的文件内容，仅取 stage `0` 条目；不在暂存区或仍处于冲突中时返回 `None`。
async fn index_contents(
    runner: &GitRunner,
    path: &str,
    cancel: CancelToken,
) -> Result<Option<Vec<u8>>, ExternalToolServiceError> {
    let mut args: Vec<String> = STORED_PATH_OPTIONS
        .iter()
        .map(|option| (*option).to_owned())
        .collect();

    args.extend([
        "ls-files".to_owned(),
        "--stage".to_owned(),
        "-z".to_owned(),
        "--".to_owned(),
        path.to_owned(),
    ]);

    let output = runner.run(&args, None, cancel.clone()).await?;

    // 每条记录格式为 “<模式> <哈希> <stage>\t<路径>”。
    for record in output.split(|&byte| byte == 0) {
        if record.is_empty() {
            continue;
        }

        let text = String::from_utf8_lossy(record);
        let Some((meta, _)) = text.split_once('\t') else {
            continue;
        };

        let fields: Vec<&str> = meta.split(' ').filter(|part| !part.is_empty()).collect();

        if fields.len() == 3 && fields[2] == "0" {
            let data = read_blob(runner, fields[1], cancel).await?;
            return Ok(Some(data));
        }
    }

    Ok(None)
}

/// 按安全相对路径把内容写进目标对比目录；过滤 `""`、`"."`、`".."` 等越界分段，中间目录设为 `0o700`。
fn write_relative_file(
    directory: &Path,
    relative_path: &str,
    data: &[u8],
) -> Result<(), ExternalToolServiceError> {
    #[cfg(windows)]
    let segments = relative_path.split(['/', '\\']);

    #[cfg(not(windows))]
    let segments = relative_path.split('/');

    let components: Vec<&str> = segments
        .filter(|segment| !matches!(*segment, "" | "." | ".."))
        .filter(|segment| {
            let mut parts = Path::new(segment).components();
            matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
        })
        .collect();

    if components.is_empty() {
        return Ok(());
    }

    let mut target = directory.to_path_buf();

    for component in components {
        target.push(component);
    }

    if let Some(parent) = target.parent() {
        create_private_dir_all(parent)?;
    }

    std::fs::write(&target, data).map_err(|err| io_error(&err, &target))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_relative_file_sanitizes_traversal_segments() {
        let base = std::env::temp_dir().join(format!("spooky-ext-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        create_private_dir_all(&base).expect("create base");

        write_relative_file(&base, "../a/./sub//hello.txt", b"ok").expect("write sanitized");

        let written = base.join("a").join("sub").join("hello.txt");
        assert_eq!(std::fs::read(&written).expect("read written"), b"ok");

        // 若全部路径段均无效则不落盘。
        write_relative_file(&base, "./../..", b"ignored").expect("skip empty");

        let _ = std::fs::remove_dir_all(&base);
    }
}
