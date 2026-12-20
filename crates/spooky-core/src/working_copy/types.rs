//! 工作区 Diff、补丁请求、索引条目与忽略规则共用的纯领域类型及辅助函数。

use std::collections::HashSet;

use super::{
    FileChange, MatchLineInput, ParsedDiff, PatchHunkInput, StatusEntry, StatusEntryKind,
    WorkingCopyServiceError,
};

/// 批量路径写命令共用的 NUL 分隔路径输入参数。
pub const PATH_INPUT_OPTIONS: &[&str] = &["--pathspec-from-file=-", "--pathspec-file-nul"];

/// 单文件 Diff 的固定参数：完整哈希、固定前缀、禁用外部扩展与文本转换，输出可直接写回。
pub const DIFF_ARGUMENTS: &[&str] = &[
    "--no-color",
    "--word-diff=none",
    "--no-ext-diff",
    "--no-textconv",
    "--full-index",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--no-relative",
    "--diff-algorithm=myers",
    "-C",
    "-M",
];

/// 工作区详情的两个比较方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffSide {
    /// 暂存区相对 HEAD。
    Staged,

    /// 工作区相对暂存区。
    Unstaged,
}

/// 工作区 Diff 的显示选项：上下文行数、显示整个文件与忽略空白。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffOptions {
    /// 改动前后保留的上下文行数；不足 1 行按 1 行处理，避免补丁无法按块写回。
    pub context_lines: u32,

    /// 显示整个文件；为 `true` 时忽略 `context_lines`。
    pub shows_entire_file: bool,

    /// 忽略所有空白差异。
    pub ignores_whitespace: bool,
}

impl DiffOptions {
    /// 未指定偏好时的默认上下文行数。
    pub const DEFAULT_CONTEXT_LINES: u32 = 7;

    /// 显示整个文件时传给 Git 的上下文行数上限。
    pub const ENTIRE_FILE_CONTEXT: u32 = 100_000;

    /// 按单次补丁计算的大 Diff 默认警告阈值，单位为 kB（按 1000 字节换算）。
    pub const DEFAULT_WARNING_KILOBYTES: usize = 20_000;

    /// 传给 `git diff` 的上下文与空白参数。
    pub fn arguments(&self) -> Vec<String> {
        let context = if self.shows_entire_file {
            Self::ENTIRE_FILE_CONTEXT
        } else {
            self.context_lines.max(1)
        };

        let mut args = vec![format!("--unified={context}")];

        if self.ignores_whitespace {
            args.push("--ignore-all-space".to_owned());
        }

        args
    }
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            context_lines: Self::DEFAULT_CONTEXT_LINES,
            shows_entire_file: false,
            ignores_whitespace: false,
        }
    }
}

/// 从工作区删除文件的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileRemoval {
    /// 移进工作区所在机器的废纸篓。
    Trash,

    /// 永久删除；远端没有可用的废纸篓、用户确认后才使用。
    Permanent,
}

/// 一次状态取样的真实文件记录与两侧路径范围，不跨快照缓存。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopyDiffScope {
    /// 保留顺序、重命名双 NUL 路径与重复项的完整原始记录字节。
    pub status: Vec<u8>,

    /// 暂存侧包含重命名新旧路径与旁支排除项的 pathspec 列表。
    pub staged: Vec<String>,

    /// 未暂存侧仅比较当前新路径的 pathspec 列表。
    pub unstaged: Vec<String>,
}

impl WorkingCopyDiffScope {
    /// 路径计划严格按原始 UTF-8 字节比较，不折叠规范等价的不同 Git 路径。
    pub fn has_same_paths(&self, other: &Self) -> bool {
        self.staged.len() == other.staged.len()
            && self.unstaged.len() == other.unstaged.len()
            && self
                .staged
                .iter()
                .zip(&other.staged)
                .all(|(left, right)| left.as_bytes() == right.as_bytes())
            && self
                .unstaged
                .iter()
                .zip(&other.unstaged)
                .all(|(left, right)| left.as_bytes() == right.as_bytes())
    }
}

/// 一次快照读到的补丁：显示用的两侧、逐字节的两侧与联合摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffContents {
    /// 显示用的暂存区补丁，忽略空白时不含空白差异。
    pub staged: Vec<u8>,

    /// 显示用的工作区补丁。
    pub unstaged: Vec<u8>,

    /// 逐字节的暂存区补丁。
    pub exact_staged: Vec<u8>,

    /// 逐字节的工作区补丁。
    pub exact_unstaged: Vec<u8>,

    /// 状态、全部补丁与显示选项的 SHA-256 联合摘要。
    pub fingerprint: [u8; 32],
}

/// 加载单文件工作区 Diff 的结果，大 Diff 未展开时不解析也不复制整段补丁字节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSnapshotResult {
    /// 快照的 SHA-256 联合摘要。
    pub fingerprint: [u8; 32],

    /// 所选一侧补丁的字节长度。
    pub byte_count: usize,

    /// 忽略空白后该侧没有剩下任何改动，但逐字节比较仍有差异。
    pub only_whitespace_changes: bool,

    /// 是否包含 `\nBinary files ` 二进制差异标记。
    pub is_binary: bool,

    /// 阈值内、显式展开或二进制 Diff 的解析结果；大 Diff 未展开时为 `None`。
    pub parsed_diff: Option<ParsedDiff>,

    /// 解析时保留的补丁原始字节；大 Diff 未展开时为 `None`。
    pub patch_bytes: Option<Vec<u8>>,
}

/// 按块或行应用补丁请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyPatchRequest {
    /// 用户选择的原始状态条目。
    pub entry: StatusEntry,

    /// 当前显示的暂存侧。
    pub side: DiffSide,

    /// 生成快照时使用的显示选项，写入前按同一选项重新核对。
    pub options: DiffOptions,

    /// 快照的 SHA-256 指纹。
    pub fingerprint: Vec<u8>,

    /// 已解析 Diff 中的文件段数量（必须为 1 才允许写回）。
    pub file_count: usize,

    /// 所选文件索引与块索引在原 Diff 中是否均有效。
    pub has_valid_target: bool,

    /// 目标块重组补丁所需的原始块内容与文件模式上下文。
    pub hunk_input: Option<PatchHunkInput>,

    /// 忽略空白时界面显示出的改动行或块内全量行。
    pub shown_lines: Vec<MatchLineInput>,

    /// 选中的块内行序号；为空时表示整块应用。
    pub selected_lines: Vec<i64>,

    /// 为 `true` 时丢弃未暂存的工作区改动，否则在暂存区与工作区之间移动改动。
    pub discard: bool,
}

/// 暂存区里的一个文件，供工作区列表补出未改动与 assume-unchanged 条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFile {
    /// 文件路径，相对仓库根目录。
    pub path: String,

    /// 是否标记了 assume-unchanged：Git 不再检查它在工作区里的改动。
    pub assume_unchanged: bool,
}

/// 一组路径下已跟踪文件的索引项与 assume-unchanged 标记，撤销删除时据此原样恢复暂存区。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackedIndexEntries {
    /// `ls-files -s` 的记录（模式、对象、阶段与路径），可原样交给 `update-index --index-info`。
    pub records: Vec<String>,

    /// 各记录对应的路径，与 `records` 一一对应。
    pub paths: Vec<String>,

    /// 其中标为 assume-unchanged 的路径。
    pub assumed_unchanged: Vec<String>,
}

/// 忽略规则写入的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoreFile {
    /// 仓库根目录的 `.gitignore`，随仓库提交共享。
    Gitignore,

    /// Git 目录下的 `info/exclude`，只在本仓库生效，不随提交共享。
    Exclude,
}

/// 由所选文件生成忽略规则的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnorePatternScope {
    /// 只匹配所选的这几项。
    Items,

    /// 匹配所有同名的文件或目录。
    Name,

    /// 匹配所有扩展名相同的文件。
    Type,
}

/// 按 NUL 切分以 NUL 结尾的记录；截断的输出不能当作完整清单。
pub fn parse_nul_paths(output: &[u8]) -> Result<Vec<String>, WorkingCopyServiceError> {
    if output.is_empty() {
        return Ok(Vec::new());
    }

    if output.last() != Some(&0) {
        return Err(WorkingCopyServiceError::MalformedOutput(
            "ls-files".to_owned(),
        ));
    }

    let body = &output[..output.len() - 1];

    Ok(body
        .split(|&byte| byte == 0)
        .map(|segment| String::from_utf8_lossy(segment).into_owned())
        .collect())
}

/// 解析 `git ls-files -z -v`：每条记录是 “标记字母 + 空格 + 路径”，小写字母表示 assume-unchanged。
///
/// 冲突文件的每个 stage 各占一条记录，按路径去重并保留首次出现的顺序。
pub fn parse_ls_files_verbose(output: &[u8]) -> Result<Vec<IndexFile>, WorkingCopyServiceError> {
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut files = Vec::new();

    for record in parse_nul_paths(output)? {
        let bytes = record.as_bytes();

        // 标记只有一个 ASCII 字母，后面固定跟一个空格，路径里的空格原样保留。
        if bytes.len() <= 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b' ' {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        }

        let path = &record[2..];

        if !seen.insert(path.as_bytes().to_vec()) {
            continue;
        }

        files.push(IndexFile {
            path: path.to_owned(),
            assume_unchanged: bytes[0].is_ascii_lowercase(),
        });
    }

    Ok(files)
}

/// 解析 `git ls-files -s -v -z` 的输出：每条记录为 “标记、空格、模式、对象、阶段、制表符、路径”。
pub fn parse_tracked_index_entries(
    output: &[u8],
) -> Result<TrackedIndexEntries, WorkingCopyServiceError> {
    let mut records = Vec::new();
    let mut paths = Vec::new();
    let mut assumed_unchanged = Vec::new();

    for raw in output
        .split(|&byte| byte == 0)
        .filter(|seg| !seg.is_empty())
    {
        let text = String::from_utf8_lossy(raw);
        let mut chars = text.chars();

        let Some(tag) = chars.next() else {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        };

        if chars.next() != Some(' ') {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        }

        let Some(tab) = text.find('\t') else {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        };

        let path = &text[tab + 1..];
        records.push(chars.as_str().to_owned());
        paths.push(path.to_owned());

        if tag.is_lowercase() {
            assumed_unchanged.push(path.to_owned());
        }
    }

    Ok(TrackedIndexEntries {
        records,
        paths,
        assumed_unchanged,
    })
}

/// 冲突不视为普通的已暂存改动。
pub fn has_staged_changes(entry: &StatusEntry) -> bool {
    entry.kind == StatusEntryKind::Tracked && entry.staged.is_some()
}

/// 未跟踪与冲突同样需要暂存动作。
pub fn has_unstaged_changes(entry: &StatusEntry) -> bool {
    entry.kind == StatusEntryKind::Untracked
        || entry.kind == StatusEntryKind::Conflicted
        || entry.unstaged.is_some()
}

/// 重命名必须包含原路径，复制只处理新文件。
pub fn operation_paths(entry: &StatusEntry) -> Vec<String> {
    if (entry.staged == Some(FileChange::Renamed) || entry.unstaged == Some(FileChange::Renamed))
        && let Some(original_path) = &entry.original_path
    {
        return vec![original_path.clone(), entry.path.clone()];
    }

    vec![entry.path.clone()]
}

/// 不规范化实际路径字节，构造 NUL 分隔的标准输入负载；字面路径语义由 Git 全局开关保证。
pub fn path_input(paths: &[String]) -> Vec<u8> {
    let capacity = paths.iter().map(|path| path.len() + 1).sum();
    let mut buffer = Vec::with_capacity(capacity);

    for path in paths {
        buffer.extend_from_slice(path.as_bytes());
        buffer.push(0);
    }

    buffer
}

/// 保持首次出现顺序，按 Git 使用的原始 UTF-8 字节去重。
pub(crate) fn unique_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen: HashSet<&'a [u8]> = HashSet::new();
    let mut result = Vec::new();

    for path in paths {
        if seen.insert(path.as_bytes()) {
            result.push(path.to_owned());
        }
    }

    result
}

/// 按 ASCII 空格忽略空段切分，最多切分 `max_splits` 次（对齐 Swift `split(separator: " ", maxSplits:)`）。
pub(crate) fn split_spaces_max(input: &str, max_splits: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = input.as_bytes();
    let mut index = 0usize;

    while index < bytes.len() {
        while index < bytes.len() && bytes[index] == b' ' {
            index += 1;
        }

        if index == bytes.len() {
            break;
        }

        if parts.len() == max_splits {
            parts.push(&input[index..]);
            break;
        }

        let start = index;

        while index < bytes.len() && bytes[index] != b' ' {
            index += 1;
        }

        parts.push(&input[start..index]);
    }

    parts
}
