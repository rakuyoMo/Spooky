use std::collections::BTreeMap;
use std::fmt;

use crate::foundation::crypto::sha256_hex;

/// 工作区状态：当前分支信息以及所有有变化的文件条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopyStatus {
    /// 当前分支。
    pub branch: BranchStatus,

    /// 有变化的文件，顺序与 Git 的输出一致。
    pub entries: Vec<StatusEntry>,
}

/// `git status --branch` 给出的分支信息。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchStatus {
    /// 当前分支名；分离 HEAD 时为 `None`。
    pub head: Option<String>,

    /// HEAD 指向的提交；仓库还没有任何提交时为 `None`。
    pub oid: Option<String>,

    /// 上游分支，如 `origin/main`；没有设置上游时为 `None`。
    pub upstream: Option<String>,

    /// 领先上游的提交数。
    pub ahead: u64,

    /// 落后上游的提交数。
    pub behind: u64,
}

/// 文件的一种变化：暂存区相对 HEAD，或工作区相对暂存区。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileChange {
    /// 内容修改（`M`）。
    Modified,

    /// 文件类型变化（`T`）。
    TypeChanged,

    /// 新增（`A`）。
    Added,

    /// 删除（`D`）。
    Deleted,

    /// 重命名（`R`）。
    Renamed,

    /// 复制（`C`）。
    Copied,

    /// 未合并（`U`）。
    Unmerged,
}

impl FileChange {
    /// 从 porcelain v2 单字节状态码解析文件变化类型。
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            b'M' => Some(Self::Modified),
            b'T' => Some(Self::TypeChanged),
            b'A' => Some(Self::Added),
            b'D' => Some(Self::Deleted),
            b'R' => Some(Self::Renamed),
            b'C' => Some(Self::Copied),
            b'U' => Some(Self::Unmerged),
            _ => None,
        }
    }
}

/// 状态条目的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusEntryKind {
    /// 已跟踪的文件，包括重命名与复制。
    Tracked,

    /// 处于合并冲突中的文件。
    Conflicted,

    /// 未跟踪的文件。
    Untracked,

    /// 被忽略的文件。
    Ignored,

    /// 暂存区与工作区都没有变化的已跟踪文件；`git status` 不列出，由索引清单补出。
    Unchanged,
}

/// 一个有变化的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    /// 条目的类别。
    pub kind: StatusEntryKind,

    /// 文件路径，相对仓库根目录。
    pub path: String,

    /// 重命名或复制之前的路径。
    pub original_path: Option<String>,

    /// 暂存区里的变化；没有变化时为 `None`。
    pub staged: Option<FileChange>,

    /// 工作区里尚未暂存的变化；没有变化时为 `None`。
    pub unstaged: Option<FileChange>,

    /// 冲突文件在索引中的三方版本；不是冲突时为 `None`。
    pub conflict: Option<ConflictStages>,
}

/// 冲突文件在索引中的三方版本，取自 porcelain v2 的 `u` 记录；stage 1 / 2 / 3 依次是共同祖先、我方与对方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictStages {
    /// 共同祖先版本的对象哈希；两侧各自新增同名文件时没有共同祖先。
    pub base: Option<String>,

    /// 我方版本的对象哈希；我方删除了文件时为 `None`。
    pub ours: Option<String>,

    /// 对方版本的对象哈希；对方删除了文件时为 `None`。
    pub theirs: Option<String>,

    /// 工作区里是否还有这个文件。
    pub exists_in_worktree: bool,

    /// 共同祖先版本的文件模式，如 `100644`；没有共同祖先时为 `None`。
    pub base_mode: Option<String>,

    /// 我方版本的文件模式；我方删除了文件时为 `None`。
    pub ours_mode: Option<String>,

    /// 对方版本的文件模式；对方删除了文件时为 `None`。
    pub theirs_mode: Option<String>,
}

/// 冲突一侧的版本相对共同祖先的改动。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictChange {
    /// 共同祖先里没有这个文件。
    Added,

    /// 两边都有，内容或模式变了。
    Modified,

    /// 这一侧删除了文件。
    Deleted,
}

/// 冲突的类型，对应 porcelain 记录里未合并文件的七种 `XY`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictKind {
    /// `UU`：两侧都修改了文件。
    BothModified,

    /// `AA`：两侧各自新增了同名文件。
    BothAdded,

    /// `DD`：两侧都删除了文件。
    BothDeleted,

    /// `AU`：只有我方新增了文件。
    AddedByUs,

    /// `UA`：只有对方新增了文件。
    AddedByThem,

    /// `DU`：我方删除了文件，对方修改了它。
    DeletedByUs,

    /// `UD`：对方删除了文件，我方修改了它。
    DeletedByThem,
}

/// `git status` 的输出不符合 porcelain v2 格式时返回的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusParseError {
    /// 无法解析的那条记录原文。
    pub record: String,
}

impl StatusParseError {
    /// 构造包含失败记录的解析错误。
    pub fn new(record: impl Into<String>) -> Self {
        Self {
            record: record.into(),
        }
    }
}

impl fmt::Display for StatusParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "无法解析 git status 记录：{}", self.record)
    }
}

impl std::error::Error for StatusParseError {}

/// 一条完整的原始状态记录切片偏移；重命名的第二个 NUL 路径属于同一记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedStatusRecord {
    /// 原始记录在输入缓冲区中的起始字节偏移。
    pub raw_start: u32,

    /// 原始记录的字节长度，包含末尾 NUL（重命名与复制包含两个 NUL）。
    pub raw_len: u32,

    /// 分支头没有文件条目，其余记录保留严格解析后的条目。
    pub entry: Option<StatusEntry>,
}

/// 带原始记录偏移的完整状态解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedStatusRecords {
    /// 当前分支信息。
    pub branch: BranchStatus,

    /// 按输出顺序排列的原始记录偏移与条目。
    pub records: Vec<ParsedStatusRecord>,
}

/// 校验 Git 对象 ID：拒绝空值、选项和修订表达式，仅允许长度 ≥ 4 的小写十六进制串。
pub fn is_valid_object_id(value: &str) -> bool {
    value.len() >= 4
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// 校验 Git 索引文件模式：必须是 6 位八进制数字。
fn is_valid_octal_mode(mode: &str) -> bool {
    mode.len() == 6 && mode.bytes().all(|byte| matches!(byte, b'0'..=b'7'))
}

/// 暂存区相对 `HEAD` 的规范条目变化，用于构建确定性的提交前基准指纹。
#[derive(Debug, Clone, PartialEq, Eq)]
enum StagedEntryDelta {
    /// 该路径在暂存区已被删除（包含暂存删除与重命名后的原路径）。
    Deleted,

    /// 该路径在暂存区存在变更后的内容或模式（包含新增、修改、类型变化、重命名新路径与复制目标）。
    Present {
        /// 暂存区中的 6 位八进制文件模式（含 `160000` 子模块 gitlink）。
        mode: String,

        /// 暂存区中的对象哈希（SHA-1 或 SHA-256）。
        oid: String,
    },

    /// 该路径处于未合并冲突态，完整记录三方阶段模式与对象哈希。
    Conflicted {
        /// stage 1（共同祖先）模式。
        m1: String,

        /// stage 2（我方）模式。
        m2: String,

        /// stage 3（对方）模式。
        m3: String,

        /// stage 1（共同祖先）对象哈希。
        h1: String,

        /// stage 2（我方）对象哈希。
        h2: String,

        /// stage 3（对方）对象哈希。
        h3: String,
    },
}

/// 从 `git status --porcelain=v2 -z --branch` 原始输出计算规范暂存索引基准指纹。
///
/// 返回 `(branch_oid, baseline_hex)`：
/// - 必须实际包含 `# branch.oid` 头，否则返回 `Err(StatusParseError)`。
/// - 忽略分支名、上游与领先 / 落后计数，以及未跟踪、被忽略和仅工作区未暂存的条目。
/// - 完整覆盖已暂存路径、文件模式、对象哈希、重命名 / 复制与冲突阶段，使
///   `--untracked-files=normal` 与 `--untracked-files=no` 产出完全一致的指纹。
pub fn compute_staged_index_baseline(
    porcelain: &[u8],
) -> Result<(Option<String>, String), StatusParseError> {
    if porcelain.is_empty() || porcelain.last() != Some(&0) {
        return Err(StatusParseError::new(
            String::from_utf8_lossy(porcelain).into_owned(),
        ));
    }

    let body = &porcelain[..porcelain.len() - 1];
    let mut segments = body.split(|&byte| byte == 0);
    let mut branch = BranchStatus::default();
    let mut saw_branch_oid = false;
    let mut deltas: BTreeMap<String, StagedEntryDelta> = BTreeMap::new();

    while let Some(bytes) = segments.next() {
        let record = String::from_utf8_lossy(bytes);

        match bytes.first() {
            Some(b'#') => {
                let parts = split_spaces_omitting_empty_max(&record, 2);
                apply_branch_header(&mut branch, &record)?;

                if parts.len() == 3 && parts[1] == "branch.oid" {
                    saw_branch_oid = true;
                }
            }

            Some(b'1') => {
                record_ordinary_staged_delta(&record, &mut deltas)?;
            }

            Some(b'2') => {
                let Some(original_bytes) = segments.next() else {
                    return Err(StatusParseError::new(record.into_owned()));
                };

                if original_bytes.is_empty() {
                    return Err(StatusParseError::new(record.into_owned()));
                }

                let original_path = String::from_utf8_lossy(original_bytes).into_owned();
                record_renamed_or_copied_staged_delta(&record, original_path, &mut deltas)?;
            }

            Some(b'u') => {
                record_unmerged_staged_delta(&record, &mut deltas)?;
            }

            Some(b'?') => {
                let _ = parse_simple_entry(StatusEntryKind::Untracked, &record)?;
            }

            Some(b'!') => {
                let _ = parse_simple_entry(StatusEntryKind::Ignored, &record)?;
            }

            _ => return Err(StatusParseError::new(record.into_owned())),
        }
    }

    if !saw_branch_oid {
        return Err(StatusParseError::new("missing # branch.oid header"));
    }

    let baseline = encode_staged_index_baseline(branch.oid.as_deref(), &deltas);
    Ok((branch.oid, baseline))
}

/// 写入普通条目（`1` 记录）的暂存变化；仅工作区未暂存改动（`X == '.'`）直接忽略。
fn record_ordinary_staged_delta(
    record: &str,
    deltas: &mut BTreeMap<String, StagedEntryDelta>,
) -> Result<(), StatusParseError> {
    let fields = split_fixed_fields(record, 9)?;
    let _ = parse_changes(fields[1], record)?;
    let x = fields[1].as_bytes()[0];

    if x == b'.' {
        return Ok(());
    }

    let mode = fields[4];
    let oid = fields[7];

    if !is_valid_octal_mode(mode) || !is_valid_object_id(oid) {
        return Err(StatusParseError::new(record));
    }

    let path = fields[8].to_owned();

    if x == b'D' {
        insert_deleted_delta(deltas, path);
    } else {
        deltas.insert(
            path,
            StagedEntryDelta::Present {
                mode: mode.to_owned(),
                oid: oid.to_owned(),
            },
        );
    }

    Ok(())
}

/// 写入重命名 / 复制条目（`2` 记录）的暂存变化；重命名同时标记原路径删除与新路径存在。
fn record_renamed_or_copied_staged_delta(
    record: &str,
    original_path: String,
    deltas: &mut BTreeMap<String, StagedEntryDelta>,
) -> Result<(), StatusParseError> {
    let fields = split_fixed_fields(record, 10)?;
    let _ = parse_changes(fields[1], record)?;
    let x = fields[1].as_bytes()[0];

    if x == b'.' {
        return Ok(());
    }

    let mode = fields[4];
    let oid = fields[7];

    if !is_valid_octal_mode(mode) || !is_valid_object_id(oid) {
        return Err(StatusParseError::new(record));
    }

    let path = fields[9].to_owned();

    if x == b'R' {
        insert_deleted_delta(deltas, original_path);
    }

    deltas.insert(
        path,
        StagedEntryDelta::Present {
            mode: mode.to_owned(),
            oid: oid.to_owned(),
        },
    );

    Ok(())
}

/// 写入冲突条目（`u` 记录）的完整三方模式与对象哈希。
fn record_unmerged_staged_delta(
    record: &str,
    deltas: &mut BTreeMap<String, StagedEntryDelta>,
) -> Result<(), StatusParseError> {
    let fields = split_fixed_fields(record, 11)?;
    let _ = parse_changes(fields[1], record)?;
    let _ = parse_conflict_stages(&fields, record)?;

    deltas.insert(
        fields[10].to_owned(),
        StagedEntryDelta::Conflicted {
            m1: fields[3].to_owned(),
            m2: fields[4].to_owned(),
            m3: fields[5].to_owned(),
            h1: fields[7].to_owned(),
            h2: fields[8].to_owned(),
            h3: fields[9].to_owned(),
        },
    );

    Ok(())
}

/// 仅当该路径尚未被 `Present` 或 `Conflicted` 占据时登记 `Deleted`，确保同路径重建时新内容优先。
fn insert_deleted_delta(deltas: &mut BTreeMap<String, StagedEntryDelta>, path: String) {
    deltas.entry(path).or_insert(StagedEntryDelta::Deleted);
}

/// 按长度前缀与类型标签规范编码 `HEAD` 与有序暂存条目并计算 64 位小写 SHA-256 指纹。
fn encode_staged_index_baseline(
    branch_oid: Option<&str>,
    deltas: &BTreeMap<String, StagedEntryDelta>,
) -> String {
    let mut payload = Vec::new();
    payload.extend_from_slice(b"HEAD\0");
    payload.extend_from_slice(branch_oid.unwrap_or("(initial)").as_bytes());
    payload.push(0);

    for (path, delta) in deltas {
        match delta {
            StagedEntryDelta::Deleted => {
                payload.extend_from_slice(b"D\0");
                push_length_prefixed(&mut payload, path.as_bytes());
            }

            StagedEntryDelta::Present { mode, oid } => {
                payload.extend_from_slice(b"P\0");
                push_length_prefixed(&mut payload, path.as_bytes());
                push_length_prefixed(&mut payload, mode.as_bytes());
                push_length_prefixed(&mut payload, oid.as_bytes());
            }

            StagedEntryDelta::Conflicted {
                m1,
                m2,
                m3,
                h1,
                h2,
                h3,
            } => {
                payload.extend_from_slice(b"U\0");
                push_length_prefixed(&mut payload, path.as_bytes());
                push_length_prefixed(&mut payload, m1.as_bytes());
                push_length_prefixed(&mut payload, m2.as_bytes());
                push_length_prefixed(&mut payload, m3.as_bytes());
                push_length_prefixed(&mut payload, h1.as_bytes());
                push_length_prefixed(&mut payload, h2.as_bytes());
                push_length_prefixed(&mut payload, h3.as_bytes());
            }
        }
    }

    sha256_hex(&[payload.as_slice()])
}

/// 向指纹缓冲区追加带字节长度前缀与终止 NUL 的无歧义字段。
fn push_length_prefixed(buffer: &mut Vec<u8>, field: &[u8]) {
    let prefix = format!("{}:", field.len());
    buffer.extend_from_slice(prefix.as_bytes());
    buffer.extend_from_slice(field);
    buffer.push(0);
}

/// 解析 `git status --porcelain=v2 -z --branch` 的输出，只产出分支信息与文件条目。
pub fn parse_status(output: &[u8]) -> Result<WorkingCopyStatus, StatusParseError> {
    let mut entries = Vec::new();

    let branch = parse_status_with(output, |_, _, entry| {
        if let Some(item) = entry {
            entries.push(item);
        }

        Ok(())
    })?;

    Ok(WorkingCopyStatus { branch, entries })
}

/// 解析状态输出并保留每条记录在输入中的零拷贝字节偏移。
pub fn parse_status_records(output: &[u8]) -> Result<ParsedStatusRecords, StatusParseError> {
    if output.len() > u32::MAX as usize {
        return Err(StatusParseError::new(
            "status 输出长度超过 u32::MAX 字节限制",
        ));
    }

    let mut records = Vec::new();

    let branch = parse_status_with(output, |raw_start, raw_len, entry| {
        records.push(ParsedStatusRecord {
            raw_start: raw_start as u32,
            raw_len: raw_len as u32,
            entry,
        });

        Ok(())
    })?;

    Ok(ParsedStatusRecords { branch, records })
}

/// 解析 `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>` 的模式与哈希；模式为 `000000` 的一侧不存在。
pub fn parse_conflict_stages(
    unmerged: &[&str],
    record: &str,
) -> Result<ConflictStages, StatusParseError> {
    if unmerged.len() < 10 {
        return Err(StatusParseError::new(record));
    }

    let modes = &unmerged[3..=6];
    let hashes = &unmerged[7..=9];

    // 模式是 6 位八进制数；哈希长度随仓库的对象格式变化，按小写十六进制校验。
    let modes_valid = modes
        .iter()
        .all(|mode| mode.len() == 6 && mode.bytes().all(|b| matches!(b, b'0'..=b'7')));

    let hashes_valid = hashes.iter().all(|hash| is_valid_object_id(hash));

    if !modes_valid || !hashes_valid {
        return Err(StatusParseError::new(record));
    }

    let stage = |index: usize| -> Option<String> {
        if modes[index] == "000000" {
            None
        } else {
            Some(hashes[index].to_owned())
        }
    };

    let mode = |index: usize| -> Option<String> {
        if modes[index] == "000000" {
            None
        } else {
            Some(modes[index].to_owned())
        }
    };

    Ok(ConflictStages {
        base: stage(0),
        ours: stage(1),
        theirs: stage(2),
        exists_in_worktree: modes[3] != "000000",
        base_mode: mode(0),
        ours_mode: mode(1),
        theirs_mode: mode(2),
    })
}

/// 核心状态解析循环：校验终止 NUL 并逐条解析分支头或文件条目，通过回调产出每条记录的字节范围。
fn parse_status_with<F>(output: &[u8], mut on_record: F) -> Result<BranchStatus, StatusParseError>
where
    F: FnMut(usize, usize, Option<StatusEntry>) -> Result<(), StatusParseError>,
{
    if output.is_empty() {
        return Ok(BranchStatus::default());
    }

    if output.last() != Some(&0) {
        return Err(StatusParseError::new(
            String::from_utf8_lossy(output).into_owned(),
        ));
    }

    // 去掉末尾终止 NUL 后按 NUL 切分（保留空段以拒绝多余 NUL）。
    let body = &output[..output.len() - 1];
    let mut segments = body.split(|&byte| byte == 0);
    let mut branch = BranchStatus::default();
    let mut cursor: usize = 0;

    while let Some(bytes) = segments.next() {
        let raw_start = cursor;
        cursor += bytes.len() + 1;

        let record = String::from_utf8_lossy(bytes);
        let mut raw_len = bytes.len() + 1;

        let entry = match bytes.first() {
            Some(b'#') => {
                apply_branch_header(&mut branch, &record)?;
                None
            }

            Some(b'1') => Some(parse_ordinary_entry(&record)?),

            Some(b'2') => {
                let Some(original_bytes) = segments.next() else {
                    return Err(StatusParseError::new(record.into_owned()));
                };

                if original_bytes.is_empty() {
                    return Err(StatusParseError::new(record.into_owned()));
                }

                cursor += original_bytes.len() + 1;
                raw_len += original_bytes.len() + 1;

                let original_path = String::from_utf8_lossy(original_bytes).into_owned();
                Some(parse_renamed_or_copied_entry(&record, original_path)?)
            }

            Some(b'u') => Some(parse_unmerged_entry(&record)?),

            Some(b'?') => Some(parse_simple_entry(StatusEntryKind::Untracked, &record)?),

            Some(b'!') => Some(parse_simple_entry(StatusEntryKind::Ignored, &record)?),

            _ => return Err(StatusParseError::new(record.into_owned())),
        };

        on_record(raw_start, raw_len, entry)?;
    }

    Ok(branch)
}

/// 吸收一条 `# branch.*` 头信息；不认识的头（如 `# stash`）直接忽略。
fn apply_branch_header(branch: &mut BranchStatus, record: &str) -> Result<(), StatusParseError> {
    let parts = split_spaces_omitting_empty_max(record, 2);

    if parts.len() < 2 {
        return Err(StatusParseError::new(record));
    }

    // porcelain 允许增加新的头字段；只严格验证当前使用的分支字段。
    if !matches!(
        parts[1],
        "branch.oid" | "branch.head" | "branch.upstream" | "branch.ab"
    ) {
        return Ok(());
    }

    if parts.len() != 3 {
        return Err(StatusParseError::new(record));
    }

    let value = parts[2];

    match parts[1] {
        "branch.oid" => {
            let valid = value == "(initial)"
                || (!value.is_empty() && value.bytes().all(|b| b.is_ascii_hexdigit()));

            if !valid {
                return Err(StatusParseError::new(record));
            }

            branch.oid = if value == "(initial)" {
                None
            } else {
                Some(value.to_owned())
            };
        }

        "branch.head" => {
            branch.head = if value == "(detached)" {
                None
            } else {
                Some(value.to_owned())
            };
        }

        "branch.upstream" => {
            branch.upstream = Some(value.to_owned());
        }

        "branch.ab" => {
            // 形如 `+3 -1`：领先 3 个、落后 1 个。
            let counts: Vec<&str> = value.split(' ').filter(|s| !s.is_empty()).collect();

            if counts.len() != 2 || !counts[0].starts_with('+') || !counts[1].starts_with('-') {
                return Err(StatusParseError::new(record));
            }

            let Ok(ahead) = counts[0][1..].parse::<i64>() else {
                return Err(StatusParseError::new(record));
            };

            let Ok(behind) = counts[1][1..].parse::<i64>() else {
                return Err(StatusParseError::new(record));
            };

            if ahead < 0 || behind < 0 {
                return Err(StatusParseError::new(record));
            }

            branch.ahead = ahead as u64;
            branch.behind = behind as u64;
        }

        _ => {}
    }

    Ok(())
}

/// 只有类别与路径的条目：未跟踪或被忽略的文件。
fn parse_simple_entry(
    kind: StatusEntryKind,
    record: &str,
) -> Result<StatusEntry, StatusParseError> {
    let bytes = record.as_bytes();

    if bytes.len() <= 2 || bytes[1] != b' ' {
        return Err(StatusParseError::new(record));
    }

    Ok(StatusEntry {
        kind,
        path: record[2..].to_owned(),
        original_path: None,
        staged: None,
        unstaged: None,
        conflict: None,
    })
}

/// 普通变化：`1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>`。
fn parse_ordinary_entry(record: &str) -> Result<StatusEntry, StatusParseError> {
    let fields = split_fixed_fields(record, 9)?;
    let (staged, unstaged) = parse_changes(fields[1], record)?;

    Ok(StatusEntry {
        kind: StatusEntryKind::Tracked,
        path: fields[8].to_owned(),
        original_path: None,
        staged,
        unstaged,
        conflict: None,
    })
}

/// 重命名或复制：`2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>`，原路径在下一段记录里。
fn parse_renamed_or_copied_entry(
    record: &str,
    original_path: String,
) -> Result<StatusEntry, StatusParseError> {
    let fields = split_fixed_fields(record, 10)?;
    let (staged, unstaged) = parse_changes(fields[1], record)?;

    Ok(StatusEntry {
        kind: StatusEntryKind::Tracked,
        path: fields[9].to_owned(),
        original_path: Some(original_path),
        staged,
        unstaged,
        conflict: None,
    })
}

/// 合并冲突：`u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>`。
fn parse_unmerged_entry(record: &str) -> Result<StatusEntry, StatusParseError> {
    let fields = split_fixed_fields(record, 11)?;
    let (staged, unstaged) = parse_changes(fields[1], record)?;
    let conflict = parse_conflict_stages(&fields, record)?;

    Ok(StatusEntry {
        kind: StatusEntryKind::Conflicted,
        path: fields[10].to_owned(),
        original_path: None,
        staged,
        unstaged,
        conflict: Some(conflict),
    })
}

/// 按空格切出固定个数的字段；路径在最后一个字段，里面的空格原样保留，所有字段必须非空。
fn split_fixed_fields<'a>(record: &'a str, count: usize) -> Result<Vec<&'a str>, StatusParseError> {
    let fields: Vec<&'a str> = record.splitn(count, ' ').collect();

    if fields.len() != count || fields.iter().any(|field| field.is_empty()) {
        return Err(StatusParseError::new(record));
    }

    Ok(fields)
}

/// 解析 `XY` 两个字符：`X` 是暂存区的变化，`Y` 是工作区的变化，`.` 表示没有变化。
fn parse_changes(
    xy: &str,
    record: &str,
) -> Result<(Option<FileChange>, Option<FileChange>), StatusParseError> {
    let bytes = xy.as_bytes();

    if bytes.len() != 2 {
        return Err(StatusParseError::new(record));
    }

    let parse_code = |code: u8| -> Result<Option<FileChange>, StatusParseError> {
        if code == b'.' {
            return Ok(None);
        }

        FileChange::from_byte(code)
            .map(Some)
            .ok_or_else(|| StatusParseError::new(record))
    };

    Ok((parse_code(bytes[0])?, parse_code(bytes[1])?))
}

/// 按 ASCII 空格切分字符串并忽略空子串，最多切分 `max_splits` 次（对齐 Swift `split(separator: " ", maxSplits:)`）。
fn split_spaces_omitting_empty_max(input: &str, max_splits: usize) -> Vec<&str> {
    let mut result = Vec::new();
    let bytes = input.as_bytes();
    let mut index = 0;

    while index < bytes.len() {
        while index < bytes.len() && bytes[index] == b' ' {
            index += 1;
        }

        if index == bytes.len() {
            break;
        }

        if result.len() == max_splits {
            result.push(&input[index..]);
            break;
        }

        let start = index;

        while index < bytes.len() && bytes[index] != b' ' {
            index += 1;
        }

        result.push(&input[start..index]);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join_nul(records: &[&str]) -> Vec<u8> {
        let mut buf = Vec::new();

        for record in records {
            buf.extend_from_slice(record.as_bytes());
            buf.push(0);
        }

        buf
    }

    #[test]
    fn empty_input_returns_default_status() {
        let status = parse_status(&[]).expect("empty input should succeed");
        assert_eq!(status.branch, BranchStatus::default());
        assert!(status.entries.is_empty());

        let parsed = parse_status_records(&[]).expect("empty input should succeed");
        assert_eq!(parsed.branch, BranchStatus::default());
        assert!(parsed.records.is_empty());
    }

    #[test]
    fn branch_headers_and_unknown_headers() {
        let input = join_nul(&[
            "# branch.oid 0123456789abcdef0123456789abcdef01234567",
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +3 -1",
            "# stash 2",
        ]);

        let status = parse_status(&input).expect("valid headers should parse");
        assert_eq!(
            status.branch,
            BranchStatus {
                head: Some("main".to_owned()),
                oid: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
                upstream: Some("origin/main".to_owned()),
                ahead: 3,
                behind: 1,
            }
        );
        assert!(status.entries.is_empty());

        let initial_detached = join_nul(&["# branch.oid (initial)", "# branch.head (detached)"]);
        let detached_status =
            parse_status(&initial_detached).expect("initial/detached should parse");
        assert_eq!(detached_status.branch.oid, None);
        assert_eq!(detached_status.branch.head, None);
    }

    #[test]
    fn ordinary_rename_untracked_ignored_and_record_slices() {
        let input = join_nul(&[
            "# branch.head main",
            "1 M. N... 100644 100644 100644 aaaa bbbb dir/my file.txt",
            "2 R. N... 100644 100644 100644 aaaa aaaa R100 新 café\t\nname",
            "old\tname\n[*]",
            "?  leading-space.txt",
            "! ignored.log",
        ]);

        let parsed = parse_status_records(&input).expect("valid status should parse");
        let status = parse_status(&input).expect("parse_status should match");

        assert_eq!(parsed.branch, status.branch);

        let collected: Vec<StatusEntry> = parsed
            .records
            .iter()
            .filter_map(|r| r.entry.clone())
            .collect();
        assert_eq!(collected, status.entries);

        // 拼接所有原始记录切片必须与原始输出字节完全相等。
        let mut reconstructed = Vec::new();

        for record in &parsed.records {
            let start = record.raw_start as usize;
            let end = start + record.raw_len as usize;
            reconstructed.extend_from_slice(&input[start..end]);
        }

        assert_eq!(reconstructed, input);

        // 重命名记录必须包含两个 NUL 字节，且路径保留控制字符与空格。
        let rename_record = &parsed.records[2];
        let rename_slice = &input[rename_record.raw_start as usize
            ..(rename_record.raw_start + rename_record.raw_len) as usize];
        assert_eq!(rename_slice.iter().filter(|&&b| b == 0).count(), 2);

        let rename_entry = rename_record.entry.as_ref().expect("rename entry");
        assert_eq!(rename_entry.path, "新 café\t\nname");
        assert_eq!(
            rename_entry.original_path.as_deref(),
            Some("old\tname\n[*]")
        );
        assert_eq!(rename_entry.staged, Some(FileChange::Renamed));

        assert_eq!(status.entries[0].path, "dir/my file.txt");
        assert_eq!(status.entries[2].path, " leading-space.txt");
        assert_eq!(status.entries[2].kind, StatusEntryKind::Untracked);
        assert_eq!(status.entries[3].kind, StatusEntryKind::Ignored);
    }

    #[test]
    fn unmerged_conflict_stages_and_kinds() {
        let sha256 = "ab".repeat(32);
        let zero = "0".repeat(40);
        let r1 = "u UU N... 100644 100644 100644 100644 aaaa bbbb cccc 冲突 'x' [*]? 文件.txt";
        let r2 =
            format!("u DU N... 100644 000000 100644 000000 aaaa {zero} cccc deleted-by-us.txt");
        let r3 =
            format!("u AA N... 000000 100644 100755 100644 {zero} {sha256} dddd both-added.sh");
        let input = join_nul(&[r1, &r2, &r3]);

        let status = parse_status(&input).expect("conflict records should parse");
        assert_eq!(status.entries.len(), 3);
        assert_eq!(status.entries[0].path, "冲突 'x' [*]? 文件.txt");
        assert_eq!(status.entries[0].kind, StatusEntryKind::Conflicted);

        let c1 = status.entries[1].conflict.as_ref().expect("c1");
        assert_eq!(c1.ours, None);
        assert_eq!(c1.ours_mode, None);
        assert!(!c1.exists_in_worktree);

        let c2 = status.entries[2].conflict.as_ref().expect("c2");
        assert_eq!(c2.base, None);
        assert_eq!(c2.base_mode, None);
        assert_eq!(c2.ours.as_deref(), Some(sha256.as_str()));
        assert_eq!(c2.theirs_mode.as_deref(), Some("100755"));

        let all_xy = [
            ("UU", FileChange::Unmerged, FileChange::Unmerged),
            ("AA", FileChange::Added, FileChange::Added),
            ("DD", FileChange::Deleted, FileChange::Deleted),
            ("AU", FileChange::Added, FileChange::Unmerged),
            ("UA", FileChange::Unmerged, FileChange::Added),
            ("DU", FileChange::Deleted, FileChange::Unmerged),
            ("UD", FileChange::Unmerged, FileChange::Deleted),
        ];

        for (xy, expected_staged, expected_unstaged) in all_xy {
            let line = format!("u {xy} N... 100644 100644 100644 100644 aaaa bbbb cccc file.txt");
            let parsed = parse_status(&join_nul(&[&line])).expect("valid conflict XY");
            assert_eq!(parsed.entries[0].kind, StatusEntryKind::Conflicted);
            assert_eq!(parsed.entries[0].staged, Some(expected_staged));
            assert_eq!(parsed.entries[0].unstaged, Some(expected_unstaged));
        }
    }

    #[test]
    fn rejects_malformed_records_and_invalid_utf8_is_lossy() {
        let malformed_inputs: Vec<&[u8]> = vec![
            b"? missing terminator",
            b"?\0",
            b"? \0",
            b"?file\0",
            b"? file\0\0",
            b"\0",
            b"#\0",
            b"# branch.ab +x -1\0",
            b"# branch.ab +1\0",
            b"# branch.ab 1 -2\0",
            b"# branch.ab +-1 -2\0",
            b"# branch.head\0",
            b"# branch.head \0",
            b"# branch.oid invalid\0",
            b"1 M.\0",
            b"1 X. N... 100644 100644 100644 aaaa bbbb a.txt\0",
            b"1 M.  100644 100644 100644 123 456 file\0",
            b"1 M. N... 100644 100644 100644 aaaa bbbb \0",
            b"2 R. N... 100644 100644 100644 aaaa aaaa R100 new.txt\0",
            b"2 R. N... 100644 100644 100644 aaaa aaaa R100 new.txt\0\0",
            b"u UU broken\0",
            b"u UU N... 10064x 100644 100644 100644 aaaa bbbb cccc file.txt\0",
            b"u UU N... 100644 100644 100644 1006440 aaaa bbbb cccc file.txt\0",
            b"u UU N... 100644 100644 100644 100644 aaaa zzzz cccc file.txt\0",
            b"u UU N... 100644 100644 100644 100644 aaaa BBBB cccc file.txt\0",
            b"x unknown\0",
        ];

        for raw in malformed_inputs {
            assert!(parse_status(raw).is_err(), "expected error for {:?}", raw);
            assert!(
                parse_status_records(raw).is_err(),
                "expected records error for {:?}",
                raw
            );
        }

        // 非法 UTF-8 字节必须按 U+FFFD 宽容解码，与 Swift `String(decoding:as:UTF8.self)` 对齐。
        let lossy_input = b"? bad\xffname.txt\0";
        let status = parse_status(lossy_input).expect("lossy UTF-8 path should parse");
        assert_eq!(status.entries[0].path, "bad\u{FFFD}name.txt");
    }

    #[test]
    fn staged_index_baseline_tracks_content_mode_rename_copy_submodule_and_ignores_noise() {
        let head = "0123456789abcdef0123456789abcdef01234567";
        let blob_v1 = "1111111111111111111111111111111111111111";
        let blob_v2 = "2222222222222222222222222222222222222222";
        let blob_h = "3333333333333333333333333333333333333333";

        let base_normal = join_nul(&[
            &format!("# branch.oid {head}"),
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +0 -0",
            &format!("1 M. N... 100644 100644 100644 {blob_h} {blob_v1} file.txt"),
            "? untracked.tmp",
            "! ignored.log",
        ]);

        // 仅远端领先 / 落后计数变化、新增未跟踪文件、修改未暂存工作区内容或省略未跟踪项，指纹必须完全一致。
        let base_no_untracked_with_noise = join_nul(&[
            &format!("# branch.oid {head}"),
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +2 -5",
            "# stash 3",
            &format!("1 MM N... 100644 100644 100644 {blob_h} {blob_v1} file.txt"),
            &format!("1 .M N... 100644 100644 100644 {blob_h} {blob_h} unstaged.txt"),
            &format!("1 .M SC.. 160000 160000 160000 {blob_h} {blob_h} dirty-submod"),
        ]);

        let (head_a, fp_a) =
            compute_staged_index_baseline(&base_normal).expect("base normal should parse");
        let (head_b, fp_b) = compute_staged_index_baseline(&base_no_untracked_with_noise)
            .expect("noisy baseline should parse");

        assert_eq!(head_a.as_deref(), Some(head));
        assert_eq!(head_b.as_deref(), Some(head));
        assert_eq!(fp_a.len(), 64);
        assert_eq!(fp_a, fp_b);

        // 同路径对象哈希从 v1 变为 v2 时，指纹必须变化。
        let changed_oid = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("1 M. N... 100644 100644 100644 {blob_h} {blob_v2} file.txt"),
        ]);
        let (_, fp_v2) =
            compute_staged_index_baseline(&changed_oid).expect("changed oid should parse");
        assert_ne!(fp_a, fp_v2);

        // 同路径同内容但文件模式由 100644 变为 100755 时，指纹必须变化。
        let changed_mode = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("1 M. N... 100644 100755 100755 {blob_h} {blob_v1} file.txt"),
        ]);
        let (_, fp_exec) =
            compute_staged_index_baseline(&changed_mode).expect("changed mode should parse");
        assert_ne!(fp_a, fp_exec);

        // 子模块 gitlink（160000）暂存指针变化必须反映到指纹中。
        let submod_a = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("1 M. S... 160000 160000 160000 {blob_h} {blob_v1} submod"),
        ]);
        let submod_b = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("1 M. S... 160000 160000 160000 {blob_h} {blob_v2} submod"),
        ]);
        let (_, fp_sub_a) = compute_staged_index_baseline(&submod_a).expect("submod a");
        let (_, fp_sub_b) = compute_staged_index_baseline(&submod_b).expect("submod b");
        assert_ne!(fp_sub_a, fp_sub_b);
    }

    #[test]
    fn staged_index_baseline_handles_rename_overlap_copy_initial_and_missing_header() {
        let head = "0123456789abcdef0123456789abcdef01234567";
        let blob_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let blob_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let zero = "0000000000000000000000000000000000000000";

        // 重命名 `a -> b` 同时在原路径 `a` 新增文件，无论输出顺序如何，`Present` 都必须覆盖 `Deleted`。
        let rename_then_add = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("2 R. N... 100644 100644 100644 {blob_a} {blob_a} R100 b.txt"),
            "a.txt",
            &format!("1 A. N... 000000 100644 100644 {zero} {blob_b} a.txt"),
        ]);

        let add_then_rename = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("1 A. N... 000000 100644 100644 {zero} {blob_b} a.txt"),
            &format!("2 R. N... 100644 100644 100644 {blob_a} {blob_a} R100 b.txt"),
            "a.txt",
        ]);

        let pure_rename = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("2 R. N... 100644 100644 100644 {blob_a} {blob_a} R100 b.txt"),
            "a.txt",
        ]);

        let (_, fp_r_then_a) = compute_staged_index_baseline(&rename_then_add).expect("r then a");
        let (_, fp_a_then_r) = compute_staged_index_baseline(&add_then_rename).expect("a then r");
        let (_, fp_pure_r) = compute_staged_index_baseline(&pure_rename).expect("pure rename");

        assert_eq!(fp_r_then_a, fp_a_then_r);
        assert_ne!(fp_r_then_a, fp_pure_r);

        // 复制 `2 C.` 不删除原路径，应与同路径新增结果等价，而不同于重命名 `2 R.`。
        let copy_entry = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("2 C. N... 100644 100644 100644 {blob_a} {blob_a} C100 b.txt"),
            "a.txt",
        ]);
        let add_copy_target = join_nul(&[
            &format!("# branch.oid {head}"),
            &format!("1 A. N... 000000 100644 100644 {zero} {blob_a} b.txt"),
        ]);
        let (_, fp_copy) = compute_staged_index_baseline(&copy_entry).expect("copy");
        let (_, fp_add_target) =
            compute_staged_index_baseline(&add_copy_target).expect("add target");

        assert_eq!(fp_copy, fp_add_target);
        assert_ne!(fp_copy, fp_pure_r);

        // 初始无提交分支 `(initial)` 必须正常产出 `branch_oid == None` 与非空基准。
        let initial = join_nul(&[
            "# branch.oid (initial)",
            "# branch.head main",
            &format!("1 A. N... 000000 100644 100644 {zero} {blob_a} init.txt"),
        ]);
        let (initial_oid, fp_initial) =
            compute_staged_index_baseline(&initial).expect("initial should parse");
        assert_eq!(initial_oid, None);
        assert_eq!(fp_initial.len(), 64);

        // 空字节、无终止 NUL 与缺少 `# branch.oid` 头的残缺输出必须报错。
        assert!(compute_staged_index_baseline(&[]).is_err());
        assert!(compute_staged_index_baseline(b"# branch.oid (initial)").is_err());
        assert!(
            compute_staged_index_baseline(&join_nul(&[
                "# branch.head main",
                &format!("1 M. N... 100644 100644 100644 {blob_a} {blob_b} a.txt"),
            ]))
            .is_err()
        );
    }
}
