//! 文件历史分页、树条目检索、逐行 Blame、贡献者统计与路径规则的 UniFFI 导出层。

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use spooky_core::file_views::{
    BlameCommit, BlameGroup, FILE_PATH_OPTIONS, FileBlame, FileContributor, FileHistoryFilter,
    FileHistoryFilterScope, RepositoryContributors, RepositoryFileViews, STORED_PATH_OPTIONS,
    TreeEntry, directory_contains_path, file_pathspecs, needs_file_change_scope, parse_file_blame,
    parse_file_contributors, parse_repository_contributors, parse_tree_entries,
};
use spooky_core::history::DiffOptions;

use crate::git::FfiGitRunner;
use crate::history::{
    FfiCommitDiff, FfiDiffOptions, FfiHistoryError, FfiHistoryPage, run_history_task, to_usize,
};
use crate::runtime::FfiCancelToken;

/// 版本树中单个条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiTreeEntry {
    /// 六位八进制模式，例如 `100644`、`120000`、`160000`、`040000`。
    pub mode: String,

    /// 对象类型：`blob`、`commit` 或 `tree`。
    pub entry_type: String,

    /// 对象完整哈希。
    pub object_id: String,

    /// 仓库内相对路径，保留树中存储的 Unicode 形式。
    pub path: String,
}

impl From<TreeEntry> for FfiTreeEntry {
    fn from(entry: TreeEntry) -> Self {
        Self {
            mode: entry.mode,
            entry_type: entry.entry_type,
            object_id: entry.object_id,
            path: entry.path,
        }
    }
}

impl From<FfiTreeEntry> for TreeEntry {
    fn from(entry: FfiTreeEntry) -> Self {
        Self {
            mode: entry.mode,
            entry_type: entry.entry_type,
            object_id: entry.object_id,
            path: entry.path,
        }
    }
}

/// 文件历史搜索框匹配范围的 FFI 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiFileHistoryFilterScope {
    /// 提交说明，忽略大小写的字面匹配。
    Message,

    /// 提交哈希或其它版本表达式。
    Hash,

    /// 作者姓名或邮箱，忽略大小写的字面匹配。
    Author,

    /// 提交人姓名或邮箱，忽略大小写的字面匹配。
    Committer,
}

impl From<FileHistoryFilterScope> for FfiFileHistoryFilterScope {
    fn from(scope: FileHistoryFilterScope) -> Self {
        match scope {
            FileHistoryFilterScope::Message => Self::Message,
            FileHistoryFilterScope::Hash => Self::Hash,
            FileHistoryFilterScope::Author => Self::Author,
            FileHistoryFilterScope::Committer => Self::Committer,
        }
    }
}

impl From<FfiFileHistoryFilterScope> for FileHistoryFilterScope {
    fn from(scope: FfiFileHistoryFilterScope) -> Self {
        match scope {
            FfiFileHistoryFilterScope::Message => Self::Message,
            FfiFileHistoryFilterScope::Hash => Self::Hash,
            FfiFileHistoryFilterScope::Author => Self::Author,
            FfiFileHistoryFilterScope::Committer => Self::Committer,
        }
    }
}

/// 文件历史筛选条件的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileHistoryFilter {
    /// 搜索框的匹配范围。
    pub scope: FfiFileHistoryFilterScope,

    /// 搜索框的文本内容。
    pub text: String,
}

impl From<FileHistoryFilter> for FfiFileHistoryFilter {
    fn from(filter: FileHistoryFilter) -> Self {
        Self {
            scope: filter.scope.into(),
            text: filter.text,
        }
    }
}

impl From<FfiFileHistoryFilter> for FileHistoryFilter {
    fn from(filter: FfiFileHistoryFilter) -> Self {
        Self {
            scope: filter.scope.into(),
            text: filter.text,
        }
    }
}

/// 单名贡献者及其提交数的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileContributor {
    /// 作者姓名。
    pub name: String,

    /// 作者邮箱。
    pub email: String,

    /// 提交次数。
    pub commit_count: u64,
}

impl From<FileContributor> for FfiFileContributor {
    fn from(contributor: FileContributor) -> Self {
        Self {
            name: contributor.name,
            email: contributor.email,
            commit_count: contributor.commit_count,
        }
    }
}

impl From<FfiFileContributor> for FileContributor {
    fn from(contributor: FfiFileContributor) -> Self {
        Self {
            name: contributor.name,
            email: contributor.email,
            commit_count: contributor.commit_count,
        }
    }
}

/// 仓库全部作者与提交人列表的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRepositoryContributors {
    /// 按首次出现顺序排列的作者列表。
    pub authors: Vec<FfiFileContributor>,

    /// 按首次出现顺序排列的提交人列表。
    pub committers: Vec<FfiFileContributor>,
}

impl From<RepositoryContributors> for FfiRepositoryContributors {
    fn from(contributors: RepositoryContributors) -> Self {
        Self {
            authors: contributors.authors.into_iter().map(Into::into).collect(),
            committers: contributors
                .committers
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// Blame 结果中单条提交元信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBlameCommit {
    /// 完整对象哈希。
    pub id: String,

    /// 作者姓名。
    pub author: String,

    /// 作者邮箱，不含尖括号。
    pub author_email: String,

    /// 作者 Unix 时间戳（秒）。
    pub author_timestamp: i64,

    /// 提交人姓名。
    pub committer: String,

    /// 提交人邮箱，不含尖括号。
    pub committer_email: String,

    /// 提交人 Unix 时间戳（秒）。
    pub commit_timestamp: i64,

    /// 提交标题。
    pub summary: String,
}

impl From<BlameCommit> for FfiBlameCommit {
    fn from(commit: BlameCommit) -> Self {
        Self {
            id: commit.id,
            author: commit.author,
            author_email: commit.author_email,
            author_timestamp: commit.author_timestamp,
            committer: commit.committer,
            committer_email: commit.committer_email,
            commit_timestamp: commit.commit_timestamp,
            summary: commit.summary,
        }
    }
}

/// 连续来自同一提交的一段 Blame 行的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiBlameGroup {
    /// 引入这些行的提交哈希。
    pub commit_id: String,

    /// 本段首行在当前版本中的行号，从 1 开始。
    pub first_line: u32,

    /// 本段包含的行数。
    pub line_count: u32,

    /// 本段首行在引入它的提交中的行号。
    pub original_line: u32,
}

impl From<BlameGroup> for FfiBlameGroup {
    fn from(group: BlameGroup) -> Self {
        Self {
            commit_id: group.commit_id,
            first_line: group.first_line,
            line_count: group.line_count,
            original_line: group.original_line,
        }
    }
}

/// 逐行 Blame 结果的紧凑 FFI 表示，将全部行原始字节拼接进连续缓冲区以消除逐行跨 FFI 分配。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiFileBlame {
    /// 出现在结果中的提交元信息列表，按哈希升序排列。
    pub commits: Vec<FfiBlameCommit>,

    /// 按行号顺序排列的 Blame 分组列表。
    pub groups: Vec<FfiBlameGroup>,

    /// 全部行原始 UTF-8 字节紧凑拼接缓冲区（不含换行符）。
    pub lines_bytes: Vec<u8>,

    /// 与每一行一一对应的 UTF-8 字节长度表。
    pub line_lengths: Vec<u32>,
}

impl TryFrom<FileBlame> for FfiFileBlame {
    type Error = FfiHistoryError;

    fn try_from(blame: FileBlame) -> Result<Self, Self::Error> {
        let mut commits: Vec<FfiBlameCommit> =
            blame.commits.into_values().map(Into::into).collect();
        commits.sort_by(|left, right| left.id.cmp(&right.id));

        let groups: Vec<FfiBlameGroup> = blame.groups.into_iter().map(Into::into).collect();

        // 预先统计字节总长，一次性分配紧凑行缓冲与长度索引。
        let total_bytes: usize = blame.lines.iter().map(String::len).sum();
        let mut lines_bytes = Vec::with_capacity(total_bytes);
        let mut line_lengths = Vec::with_capacity(blame.lines.len());

        for line in blame.lines {
            let len = u32::try_from(line.len()).map_err(|_| FfiHistoryError::MalformedOutput {
                context: "blame".to_owned(),
            })?;

            lines_bytes.extend_from_slice(line.as_bytes());
            line_lengths.push(len);
        }

        Ok(Self {
            commits,
            groups,
            lines_bytes,
            line_lengths,
        })
    }
}

/// 返回树中存储路径字面匹配所使用的 Git 前置全局参数。
#[uniffi::export]
pub fn file_views_stored_path_options() -> Vec<String> {
    STORED_PATH_OPTIONS
        .iter()
        .map(|option| (*option).to_owned())
        .collect()
}

/// 返回对象查询保留原始 Unicode 字节所使用的 Git 前置全局参数。
#[uniffi::export]
pub fn file_views_file_path_options() -> Vec<String> {
    FILE_PATH_OPTIONS
        .iter()
        .map(|option| (*option).to_owned())
        .collect()
}

/// 判断给定新旧路径之间是否互为祖先，从而需要完整变更集来构造精确排除规则。
#[uniffi::export]
pub fn file_views_needs_file_change_scope(paths: Vec<String>) -> bool {
    needs_file_change_scope(&paths)
}

/// 构造单文件补丁的字面包含与子项排除 pathspec 列表。
#[uniffi::export]
pub fn file_views_pathspecs(paths: Vec<String>, changed_paths: Vec<String>) -> Vec<String> {
    file_pathspecs(&paths, &changed_paths)
}

/// 按 UTF-8 字节与路径斜杠边界判断 `path` 是否等于或位于 `directory` 之内。
#[uniffi::export]
pub fn file_views_directory_contains(path: String, directory: String) -> bool {
    directory_contains_path(&path, &directory)
}

/// 解析 `git blame --porcelain` 输出并打包为紧凑字节缓冲区的 `FfiFileBlame`。
#[uniffi::export]
pub fn file_views_parse_blame(data: Vec<u8>) -> Result<FfiFileBlame, FfiHistoryError> {
    let blame = parse_file_blame(&data)?;
    FfiFileBlame::try_from(blame)
}

/// 解析 `git ls-tree -z` 输出为树条目列表。
#[uniffi::export]
pub fn file_views_parse_tree_entries(data: Vec<u8>) -> Result<Vec<FfiTreeEntry>, FfiHistoryError> {
    let entries = parse_tree_entries(&data)?;
    Ok(entries.into_iter().map(Into::into).collect())
}

/// 解析 `git shortlog -s -e` 输出为贡献者统计列表。
#[uniffi::export]
pub fn file_views_parse_file_contributors(
    data: Vec<u8>,
) -> Result<Vec<FfiFileContributor>, FfiHistoryError> {
    let contributors = parse_file_contributors(&data)?;
    Ok(contributors.into_iter().map(Into::into).collect())
}

/// 解析 `git log -z` 贡献者格式输出为作者与提交人列表。
#[uniffi::export]
pub fn file_views_parse_repository_contributors(
    data: Vec<u8>,
) -> Result<FfiRepositoryContributors, FfiHistoryError> {
    let contributors = parse_repository_contributors(&data)?;
    Ok(contributors.into())
}

/// 异步读取修改过指定文件的一页原始提交字节与 80 字节定长描述符表。
#[uniffi::export]
pub async fn file_views_page(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    filter: FfiFileHistoryFilter,
    offset: u64,
    limit: u64,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiHistoryPage, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let offset = to_usize(offset)?;
        let limit = to_usize(limit)?;
        let core_filter: FileHistoryFilter = filter.into();

        let page = RepositoryFileViews::new(core_runner)
            .page_raw(&path, &revision, &core_filter, offset, limit, cancel)
            .await?;

        Ok(page.into())
    })
    .await
}

/// 异步统计指定版本起符合筛选条件的文件历史提交总数。
#[uniffi::export]
pub async fn file_views_count(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    filter: FfiFileHistoryFilter,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<u64, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let core_filter: FileHistoryFilter = filter.into();

        RepositoryFileViews::new(core_runner)
            .count(&path, &revision, &core_filter, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 异步按树中存储的原始 UTF-8 字节路径精确查找指定版本中的条目。
#[uniffi::export]
pub async fn file_views_entry(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<FfiTreeEntry>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let entry = RepositoryFileViews::new(core_runner)
            .entry(&path, &revision, cancel)
            .await?;

        Ok(entry.map(Into::into))
    })
    .await
}

/// 异步列出指定版本树中的全部文件与子模块条目。
#[uniffi::export]
pub async fn file_views_files(
    runner: Arc<FfiGitRunner>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiTreeEntry>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let entries = RepositoryFileViews::new(core_runner)
            .files(&revision, cancel)
            .await?;

        Ok(entries.into_iter().map(Into::into).collect())
    })
    .await
}

/// 异步展开单层树对象条目，并在需要时拼接所属目录前缀。
#[uniffi::export]
pub async fn file_views_entries(
    runner: Arc<FfiGitRunner>,
    tree: String,
    directory: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiTreeEntry>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let entries = RepositoryFileViews::new(core_runner)
            .entries(&tree, &directory, cancel)
            .await?;

        Ok(entries.into_iter().map(Into::into).collect())
    })
    .await
}

/// 异步按 Unicode 规范等价查找版本中的条目，并保留树中原始存储路径编码。
#[uniffi::export]
pub async fn file_views_stored_entry(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Option<FfiTreeEntry>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let entry = RepositoryFileViews::new(core_runner)
            .stored_entry(&path, &revision, cancel)
            .await?;

        Ok(entry.map(Into::into))
    })
    .await
}

/// 异步读取普通文件条目的原始内容字节；目录与子模块拒绝读取。
#[uniffi::export]
pub async fn file_views_contents(
    runner: Arc<FfiGitRunner>,
    entry: FfiTreeEntry,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<u8>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let core_entry: TreeEntry = entry.into();

        RepositoryFileViews::new(core_runner)
            .contents(&core_entry, cancel)
            .await
            .map_err(Into::into)
    })
    .await
}

/// 异步读取指定版本中文件的逐行 Blame 追溯并编码为紧凑缓冲区结构。
#[uniffi::export]
pub async fn file_views_blame(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiFileBlame, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let blame = RepositoryFileViews::new(core_runner)
            .blame(&path, &revision, cancel)
            .await?;

        FfiFileBlame::try_from(blame)
    })
    .await
}

/// 异步查询修改过指定路径的作者及其提交数。
#[uniffi::export]
pub async fn file_views_contributors_of_path(
    runner: Arc<FfiGitRunner>,
    path: String,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<Vec<FfiFileContributor>, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let contributors = RepositoryFileViews::new(core_runner)
            .contributors_of_path(&path, &revision, cancel)
            .await?;

        Ok(contributors.into_iter().map(Into::into).collect())
    })
    .await
}

/// 异步查询指定版本可达历史中的全部作者与提交人。
#[uniffi::export]
pub async fn file_views_contributors_at(
    runner: Arc<FfiGitRunner>,
    revision: String,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiRepositoryContributors, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        RepositoryFileViews::new(core_runner)
            .contributors_at(&revision, cancel)
            .await
            .map(Into::into)
            .map_err(Into::into)
    })
    .await
}

/// 异步读取指定文件在某次提交中与第一父提交比较的补丁与解析结果。
#[uniffi::export]
pub async fn file_views_diff(
    runner: Arc<FfiGitRunner>,
    path: String,
    commit: String,
    options: FfiDiffOptions,
    warning_kilobytes: u64,
    show_large: bool,
    cancel_token: Arc<FfiCancelToken>,
) -> Result<FfiCommitDiff, FfiHistoryError> {
    let cancel = cancel_token.inner();

    run_history_task(runner.inner().clone(), move |core_runner| async move {
        let warning_kb = to_usize(warning_kilobytes)?;
        let core_options: DiffOptions = options.into();

        let raw = RepositoryFileViews::new(core_runner)
            .diff(
                &path,
                &commit,
                &core_options,
                warning_kb,
                show_large,
                cancel,
            )
            .await?;

        FfiCommitDiff::try_from(raw)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证 `FfiFileBlame` 对 `blame --porcelain` 紧凑字节缓冲与长度数组的往返重建。
    #[test]
    fn file_blame_encodes_compact_lines_buffer_and_rejects_malformed() {
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let porcelain = format!(
            "{oid} 1 1 2\n\
            author Ada\n\
            author-mail <ada@example.com>\n\
            author-time 1700000000\n\
            author-tz +0000\n\
            committer Ada\n\
            committer-mail <ada@example.com>\n\
            committer-time 1700000000\n\
            committer-tz +0000\n\
            summary Initial\n\
            filename a.txt\n\
            \tfirst line\n\
            {oid} 2 2\n\
            \tsecond line 👋\n"
        )
        .into_bytes();

        let blame = file_views_parse_blame(porcelain).expect("valid blame");
        assert_eq!(blame.commits.len(), 1);
        assert_eq!(blame.commits[0].author_email, "ada@example.com");
        assert_eq!(blame.groups.len(), 1);
        assert_eq!(blame.groups[0].line_count, 2);
        assert_eq!(blame.line_lengths.len(), 2);

        // 按 `line_lengths` 切分 `lines_bytes` 应精确还原逐行文本。
        let mut cursor = 0usize;
        let mut decoded = Vec::new();

        for len in blame.line_lengths {
            let end = cursor + len as usize;
            decoded.push(String::from_utf8(blame.lines_bytes[cursor..end].to_vec()).unwrap());
            cursor = end;
        }

        assert_eq!(cursor, blame.lines_bytes.len());
        assert_eq!(decoded, vec!["first line", "second line 👋"]);

        assert!(matches!(
            file_views_parse_blame(b"not-a-blame".to_vec()),
            Err(FfiHistoryError::MalformedOutput { context }) if context == "blame"
        ));
    }

    /// 验证路径规则函数及树条目、贡献者同步解析的 FFI 往返行为。
    #[test]
    fn path_rules_and_sync_parsers_preserve_core_semantics() {
        assert!(file_views_stored_path_options().contains(&"--literal-pathspecs".to_owned()));
        assert!(file_views_file_path_options().contains(&"--no-literal-pathspecs".to_owned()));
        assert!(file_views_needs_file_change_scope(vec![
            "dir".to_owned(),
            "dir/file.txt".to_owned(),
        ]));
        assert!(file_views_directory_contains(
            "dir/sub/a.txt".to_owned(),
            "dir".to_owned(),
        ));
        assert!(!file_views_directory_contains(
            "dir2/a.txt".to_owned(),
            "dir".to_owned(),
        ));

        let specs = file_views_pathspecs(
            vec!["dir".to_owned(), "dir/keep.txt".to_owned()],
            vec!["dir/keep.txt".to_owned(), "dir/other.txt".to_owned()],
        );
        assert!(specs.contains(&":(top,literal)dir".to_owned()));
        assert!(specs.contains(&":(top,exclude,literal)dir/other.txt".to_owned()));

        let oid = "0123456789abcdef0123456789abcdef01234567";
        let ls_tree = format!("100644 blob {oid}\tsrc/lib.rs\0").into_bytes();
        let entries = file_views_parse_tree_entries(ls_tree).expect("parse tree entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "src/lib.rs");

        let shortlog = b"  12\tAda <ada@example.com>\n".to_vec();
        let file_contribs =
            file_views_parse_file_contributors(shortlog).expect("parse file contributors");
        assert_eq!(file_contribs.len(), 1);
        assert_eq!(file_contribs[0].commit_count, 12);

        let log_contribs = b"Ada\0ada@example.com\0Bob\0bob@example.com\0".to_vec();
        let repo_contribs = file_views_parse_repository_contributors(log_contribs)
            .expect("parse repository contributors");
        assert_eq!(repo_contribs.authors.len(), 1);
        assert_eq!(repo_contribs.committers.len(), 1);

        let filter = FfiFileHistoryFilter {
            scope: FfiFileHistoryFilterScope::Author,
            text: "Ada".to_owned(),
        };
        let core_filter = FileHistoryFilter::from(filter.clone());
        assert_eq!(FfiFileHistoryFilter::from(core_filter), filter);
    }
}
