//! 文件视图只读查询服务：文件历史分页、计数、树条目检索、Blame、原文读取、贡献者统计与单文件补丁。

use unicode_normalization::UnicodeNormalization;

use crate::git::{GitRunner, LOG_OPTIONS, is_full_object_id, is_valid_object_id};
use crate::history::commit::materialize_history_commits;
use crate::history::{
    CommitDiffRaw, CommitFileChange, DiffOptions, HISTORY_COMMIT_FORMAT, HistoryCommitIndex,
    HistoryError, HistoryPage, HistoryPageRaw, MergeDiffMode, RepositoryHistory,
    encode_history_records, parse_history_commits_indexed,
};
use crate::runtime::CancelToken;

use super::FileViewsError;
use super::blame::{FileBlame, parse_file_blame};
use super::path_rules::STORED_PATH_OPTIONS;
use super::types::{
    FileContributor, FileHistoryFilter, RepositoryContributors, TreeEntry, parse_file_contributors,
    parse_repository_contributors, parse_tree_entries,
};

/// 文件历史、Blame 与原文的只读查询服务，路径按树中存储的 Unicode 形式传给 Git。
#[derive(Debug, Clone)]
pub struct RepositoryFileViews {
    /// 共享的本机或远端 Git 执行器。
    runner: GitRunner,
}

impl RepositoryFileViews {
    /// 创建文件视图只读查询服务。
    pub fn new(runner: GitRunner) -> Self {
        Self { runner }
    }

    /// 返回关联的 Git 执行器引用。
    pub fn runner(&self) -> &GitRunner {
        &self.runner
    }

    /// 构造文件历史里指定路径在某提交中的合成改动项；不跨重命名追踪，原路径为空。
    pub fn synthetic_change(path: &str) -> CommitFileChange {
        CommitFileChange {
            path: path.to_owned(),
            original_path: None,
            status: "M".to_owned(),
            additions: None,
            deletions: None,
        }
    }

    /// 读取修改过该文件的一页原始提交字节与 80 字节小端序描述符表；存在下一页时截断末尾多余提交。
    pub async fn page_raw(
        &self,
        path: &str,
        revision: &str,
        filter: &FileHistoryFilter,
        offset: usize,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<HistoryPageRaw, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_page_indexed(path, revision, filter, offset, limit, cancel)
            .await?;

        Ok(HistoryPageRaw {
            raw_bytes,
            records: encode_history_records(&indices),
            has_more,
        })
    }

    /// 读取修改过该文件的一页结构化提交，从指定提交开始向前；不跨越重命名追踪。
    pub async fn page(
        &self,
        path: &str,
        revision: &str,
        filter: &FileHistoryFilter,
        offset: usize,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<HistoryPage, HistoryError> {
        let (raw_bytes, indices, has_more) = self
            .fetch_page_indexed(path, revision, filter, offset, limit, cancel)
            .await?;

        Ok(HistoryPage {
            commits: materialize_history_commits(&raw_bytes, &indices),
            has_more,
        })
    }

    /// 统计指定版本起符合筛选条件的提交总数；受 `.git/shallow` 浅克隆边界影响，直接执行读取。
    pub async fn count(
        &self,
        path: &str,
        revision: &str,
        filter: &FileHistoryFilter,
        cancel: CancelToken,
    ) -> Result<u64, FileViewsError> {
        if !is_valid_object_id(revision) || path.is_empty() {
            return Err(FileViewsError::InvalidQuery);
        }

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.push("rev-list".to_owned());
        args.push("--count".to_owned());
        args.extend(filter.arguments());
        args.push(revision.to_owned());
        args.push("--".to_owned());
        args.push(path.to_owned());

        let output = self.runner.run(&args, None, cancel).await?;
        let text = String::from_utf8_lossy(&output);

        text.trim()
            .parse::<u64>()
            .map_err(|_| FileViewsError::MalformedOutput("rev-list".to_owned()))
    }

    /// 按树中存储的原始 UTF-8 字节路径精确查找指定版本里的条目。
    pub async fn entry(
        &self,
        path: &str,
        revision: &str,
        cancel: CancelToken,
    ) -> Result<Option<TreeEntry>, FileViewsError> {
        if !is_valid_object_id(revision) || path.is_empty() {
            return Err(FileViewsError::InvalidQuery);
        }

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.extend([
            "ls-tree".to_owned(),
            "-z".to_owned(),
            "--full-tree".to_owned(),
            revision.to_owned(),
            "--".to_owned(),
            path.to_owned(),
        ]);

        let output = self.runner.immutable_run(&args, None, cancel).await?;
        let entries = parse_tree_entries(&output)?;

        Ok(entries
            .into_iter()
            .find(|entry| entry.path.as_bytes() == path.as_bytes()))
    }

    /// 列出指定版本树中的全部文件与子模块条目，不包含目录条目。
    pub async fn files(
        &self,
        revision: &str,
        cancel: CancelToken,
    ) -> Result<Vec<TreeEntry>, FileViewsError> {
        if !is_valid_object_id(revision) {
            return Err(FileViewsError::InvalidQuery);
        }

        let args = vec![
            "ls-tree".to_owned(),
            "-r".to_owned(),
            "-z".to_owned(),
            "--full-tree".to_owned(),
            revision.to_owned(),
        ];

        let output = self.runner.immutable_run(&args, None, cancel).await?;
        parse_tree_entries(&output)
    }

    /// 展开单层树对象条目，并在需要时于条目前拼接所属目录路径。
    pub async fn entries(
        &self,
        tree: &str,
        directory: &str,
        cancel: CancelToken,
    ) -> Result<Vec<TreeEntry>, FileViewsError> {
        if !is_valid_object_id(tree) {
            return Err(FileViewsError::InvalidQuery);
        }

        let args = vec!["ls-tree".to_owned(), "-z".to_owned(), tree.to_owned()];
        let output = self.runner.immutable_run(&args, None, cancel).await?;
        let mut entries = parse_tree_entries(&output)?;

        if !directory.is_empty() {
            for entry in &mut entries {
                entry.path = format!("{directory}/{}", entry.path);
            }
        }

        Ok(entries)
    }

    /// 按 Unicode 规范等价查找版本中的条目，并保留返回条目在树中原始存储的编码形式。
    pub async fn stored_entry(
        &self,
        path: &str,
        revision: &str,
        cancel: CancelToken,
    ) -> Result<Option<TreeEntry>, FileViewsError> {
        if let Some(exact) = self.entry(path, revision, cancel.clone()).await? {
            return Ok(Some(exact));
        }

        // 精确字节未命中时遍历含目录在内的完整树，按 Unicode NFC 规范等价找回原始存储路径。
        let args = vec![
            "ls-tree".to_owned(),
            "-r".to_owned(),
            "-t".to_owned(),
            "-z".to_owned(),
            "--full-tree".to_owned(),
            revision.to_owned(),
        ];

        let output = self.runner.immutable_run(&args, None, cancel).await?;
        let entries = parse_tree_entries(&output)?;

        Ok(entries
            .into_iter()
            .find(|entry| entry.path.nfc().eq(path.nfc())))
    }

    /// 读取普通文件条目的原始内容字节；目录、子模块与非完整哈希拒绝读取。
    pub async fn contents(
        &self,
        entry: &TreeEntry,
        cancel: CancelToken,
    ) -> Result<Vec<u8>, FileViewsError> {
        if entry.entry_type != "blob" || !is_full_object_id(&entry.object_id) {
            return Err(FileViewsError::InvalidQuery);
        }

        let args = vec![
            "cat-file".to_owned(),
            "blob".to_owned(),
            entry.object_id.clone(),
        ];

        Ok(self.runner.immutable_run(&args, None, cancel).await?)
    }

    /// 读取指定版本中文件的逐行 Blame 追溯；受工作区 `.mailmap` 影响，不进入不可变缓存。
    pub async fn blame(
        &self,
        path: &str,
        revision: &str,
        cancel: CancelToken,
    ) -> Result<FileBlame, FileViewsError> {
        if !is_valid_object_id(revision) || path.is_empty() {
            return Err(FileViewsError::InvalidQuery);
        }

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.extend([
            "-c".to_owned(),
            "blame.ignoreRevsFile=".to_owned(),
            "blame".to_owned(),
            "--porcelain".to_owned(),
            revision.to_owned(),
            "--".to_owned(),
            path.to_owned(),
        ]);

        let output = self.runner.run(&args, None, cancel).await?;
        parse_file_blame(&output)
    }

    /// 查询修改过指定路径的作者及其提交数，经 `.mailmap` 合并后按提交数降序排列。
    pub async fn contributors_of_path(
        &self,
        path: &str,
        revision: &str,
        cancel: CancelToken,
    ) -> Result<Vec<FileContributor>, FileViewsError> {
        if !is_valid_object_id(revision) || path.is_empty() {
            return Err(FileViewsError::InvalidQuery);
        }

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.extend(owned_slice(LOG_OPTIONS));
        args.extend([
            "shortlog".to_owned(),
            "-n".to_owned(),
            "-s".to_owned(),
            "-e".to_owned(),
            revision.to_owned(),
            "--".to_owned(),
            path.to_owned(),
        ]);

        let output = self.runner.run(&args, None, cancel).await?;
        parse_file_contributors(&output)
    }

    /// 查询指定版本可达历史中全部作者与提交人，经 `.mailmap` 合并并按首次出现顺序排列。
    pub async fn contributors_at(
        &self,
        revision: &str,
        cancel: CancelToken,
    ) -> Result<RepositoryContributors, FileViewsError> {
        if !is_valid_object_id(revision) {
            return Err(FileViewsError::InvalidQuery);
        }

        let mut args = owned_slice(LOG_OPTIONS);
        args.extend([
            "log".to_owned(),
            "-z".to_owned(),
            "--format=%aN%x00%aE%x00%cN%x00%cE".to_owned(),
            revision.to_owned(),
            "--".to_owned(),
        ]);

        let output = self.runner.run(&args, None, cancel).await?;
        parse_repository_contributors(&output)
    }

    /// 读取该文件在指定提交中与第一父提交比较的补丁。
    pub async fn diff(
        &self,
        path: &str,
        commit: &str,
        options: &DiffOptions,
        warning_kilobytes: usize,
        show_large: bool,
        cancel: CancelToken,
    ) -> Result<CommitDiffRaw, HistoryError> {
        RepositoryHistory::new(self.runner.clone())
            .diff(
                commit,
                &Self::synthetic_change(path),
                MergeDiffMode::FirstParent,
                options,
                warning_kilobytes,
                show_large,
                cancel,
            )
            .await
    }

    /// 共用的文件历史分页查询，多读取一条判断是否还有下一页并在超限时截断原始字节。
    async fn fetch_page_indexed(
        &self,
        path: &str,
        revision: &str,
        filter: &FileHistoryFilter,
        offset: usize,
        limit: usize,
        cancel: CancelToken,
    ) -> Result<(Vec<u8>, Vec<HistoryCommitIndex>, bool), HistoryError> {
        if !(1..=1000).contains(&limit) || !is_valid_object_id(revision) || path.is_empty() {
            return Err(HistoryError::InvalidQuery);
        }

        let mut args = owned_slice(STORED_PATH_OPTIONS);
        args.extend(owned_slice(LOG_OPTIONS));
        args.extend([
            "log".to_owned(),
            "--no-color".to_owned(),
            "--no-decorate".to_owned(),
            "--no-patch".to_owned(),
            "-z".to_owned(),
            HISTORY_COMMIT_FORMAT.to_owned(),
            format!("--max-count={}", limit + 1),
            format!("--skip={offset}"),
        ]);
        args.extend(filter.arguments());
        args.push(revision.to_owned());
        args.push("--".to_owned());
        args.push(path.to_owned());

        let mut raw_bytes = self.runner.run(&args, None, cancel).await?;
        let mut indices = parse_history_commits_indexed(&raw_bytes)?;
        let has_more = indices.len() > limit;

        if has_more {
            indices.truncate(limit);
            let byte_end = indices.last().map_or(0, |index| index.record_end);
            raw_bytes.truncate(byte_end);
        }

        Ok((raw_bytes, indices, has_more))
    }
}

/// 将静态字符串切片转换为拥有所有权的 `Vec<String>`。
fn owned_slice(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}
