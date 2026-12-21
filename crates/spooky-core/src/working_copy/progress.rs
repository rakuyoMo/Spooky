//! 进行中的仓库操作识别、状态文件批量读取、序列进度解析与提交上下文组装。

use std::collections::{HashMap, HashSet};

use memchr::memchr;

use crate::files::{RepositoryFileError, RepositoryFiles};
use crate::git::GitRunner;
use crate::runtime::CancelToken;

use super::types::split_spaces_max;
use super::{WorkingCopyServiceError, is_valid_object_id};

/// 判断与横幅字段所需的全部 Git 状态文件，路径相对仓库的 Git 目录。
pub const OPERATION_STATE_FILES: [&str; 25] = [
    "MERGE_HEAD",
    "SQUASH_MSG",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "MERGE_MSG",
    "REBASE_HEAD",
    "rebase-merge/head-name",
    "rebase-merge/onto",
    "rebase-merge/orig-head",
    "rebase-merge/msgnum",
    "rebase-merge/end",
    "rebase-merge/done",
    "rebase-merge/amend",
    "rebase-merge/stopped-sha",
    "rebase-merge/message",
    "rebase-merge/message-squash",
    "rebase-merge/message-fixup",
    "rebase-apply/head-name",
    "rebase-apply/onto",
    "rebase-apply/orig-head",
    "rebase-apply/next",
    "rebase-apply/last",
    "rebase-apply/final-commit",
    "sequencer/todo",
    "sequencer/head",
];

/// 仓库里进行到一半、等待提交或继续的 Git 操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RepositoryOperationState {
    /// 普通合并等待提交。
    Merge,

    /// 压缩合并等待提交。
    Squash,

    /// 变基等待处理。
    Rebase,

    /// 摘取等待处理。
    CherryPick,

    /// 反转等待处理。
    Revert,
}

/// 序列中当前一步的动作，决定进度说明用 “应用” “编辑” 还是 “反转”。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationStepKind {
    /// 重放一个提交：变基的 pick 或摘取。
    Applying,

    /// 变基停在 edit 指令上。
    Editing,

    /// 反转一个提交。
    Reverting,
}

/// 进行中操作的两侧、序列进度与已解决的冲突，全部取自 Git 的状态文件与索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationProgress {
    /// 进行中的操作。
    pub state: RepositoryOperationState,

    /// 我方提交：合并、摘取与反转是当前 HEAD，变基是被变基到的 onto。
    pub ours: Option<String>,

    /// 对方提交：合并是 `MERGE_HEAD`，摘取与反转是正在处理的提交，变基是原分支的 `orig-head`；压缩合并没有对方。
    pub theirs: Option<String>,

    /// 正在变基的分支完整引用名；在分离 HEAD 上变基时为 `None`。
    pub branch: Option<String>,

    /// 当前一步的序号（从 1 开始）；单个提交的操作为 `None`。
    pub step: Option<usize>,

    /// 总步数；单个提交的操作为 `None`。
    pub step_count: Option<usize>,

    /// 当前一步处理的提交标题。
    pub step_subject: Option<String>,

    /// 当前一步的动作。
    pub step_kind: Option<OperationStepKind>,

    /// 交互式变基按 edit 指令停下时正在修改的提交；冲突、squash 与 fixup 停顿为 `None`。
    pub edited_commit: Option<String>,

    /// 停下时正在修改的提交的第一个父提交；不是 edit 停顿或停在根提交上时为 `None`。
    pub edited_parent: Option<String>,

    /// 变基这一步正在应用的提交，取自 `REBASE_HEAD`；冲突停下时两种后端都有。
    pub rebase_head: Option<String>,

    /// 操作是否为序列，收尾时继续处理后面的步骤。
    pub is_sequence: bool,

    /// 交互式变基是否尚未开始：merge 后端的变基既没有停在 edit 上，也没有停在某个提交上。
    pub is_pending_interactive: bool,

    /// 这次操作中已经标记解决的冲突文件，来自索引的 `resolve-undo` 记录（按出现顺序去重）。
    pub resolved_paths: Vec<String>,

    /// 变基是否使用 `rebase-apply` 后端；仅变基场景可能为 `true`。
    pub is_apply_backend: bool,
}

impl OperationProgress {
    /// 交互式变基是否按 edit 指令停在这一步，等待修改后继续。
    pub fn stops_for_edit(&self) -> bool {
        self.edited_commit.is_some()
    }

    /// 冲突里对方版本（stage 3）所在的提交；压缩合并没有对方提交。
    pub fn theirs_commit(&self) -> Option<&str> {
        if self.state == RepositoryOperationState::Rebase {
            self.rebase_head.as_deref()
        } else {
            self.theirs.as_deref()
        }
    }

    /// 由状态文件快照判断进行中的操作；判断顺序是变基、摘取或反转的序列、单个反转与摘取、合并、压缩合并。
    pub fn from_files(
        files: &HashMap<String, Option<Vec<u8>>>,
        head: Option<&str>,
    ) -> Option<Self> {
        if let Some(progress) = Self::parse_rebase(files) {
            return Some(progress);
        }

        if let Some(progress) = Self::parse_sequence(files, head) {
            return Some(progress);
        }

        let merge_head = trimmed_state_value(files, "MERGE_HEAD");
        let squash_msg = trimmed_state_value(files, "SQUASH_MSG");

        if merge_head.is_none() && squash_msg.is_none() {
            return None;
        }

        // 章鱼合并的 `MERGE_HEAD` 有多行，横幅只显示第一个被合并的提交。
        let merged = merge_head.and_then(|content| first_non_empty_line(&content));

        let state = if merged.is_none() {
            RepositoryOperationState::Squash
        } else {
            RepositoryOperationState::Merge
        };

        Some(Self {
            state,
            ours: head.map(str::to_owned),
            theirs: merged,
            branch: None,
            step: None,
            step_count: None,
            step_subject: None,
            step_kind: None,
            edited_commit: None,
            edited_parent: None,
            rebase_head: None,
            is_sequence: false,
            is_pending_interactive: false,
            resolved_paths: Vec::new(),
            is_apply_backend: false,
        })
    }

    /// 读取进行中操作的完整进度，补齐索引 `resolve-undo` 已解决路径与 edit 停顿的父提交哈希。
    pub async fn read(
        files: &HashMap<String, Option<Vec<u8>>>,
        head: Option<&str>,
        runner: &GitRunner,
        cancel: CancelToken,
    ) -> Result<Option<Self>, WorkingCopyServiceError> {
        let Some(mut progress) = Self::from_files(files, head) else {
            return Ok(None);
        };

        let ls_args = vec![
            "ls-files".to_owned(),
            "--resolve-undo".to_owned(),
            "-z".to_owned(),
        ];

        let resolve_output = runner.run(&ls_args, None, cancel.clone()).await?;
        progress.resolved_paths = parse_resolve_undo(&resolve_output)?;

        // 父提交关系受 `.git/shallow` 浅克隆边界影响，直接执行读取；根提交没有父提交，输出为空。
        if let Some(edited) = progress.edited_commit.as_deref()
            && is_valid_object_id(edited)
        {
            let rev_args = vec!["rev-parse".to_owned(), format!("{edited}^@")];
            let parents = runner.run(&rev_args, None, cancel).await?;
            let text = String::from_utf8_lossy(&parents);
            progress.edited_parent = first_non_empty_line(&text);
        }

        Ok(Some(progress))
    }

    /// 解析变基进度：优先看 `rebase-merge`，其次看 `rebase-apply`。
    fn parse_rebase(files: &HashMap<String, Option<Vec<u8>>>) -> Option<Self> {
        let (backend, apply) = if trimmed_state_value(files, "rebase-merge/head-name").is_some() {
            ("rebase-merge/", false)
        } else if trimmed_state_value(files, "rebase-apply/head-name").is_some() {
            ("rebase-apply/", true)
        } else {
            return None;
        };

        let head = trimmed_state_value(files, &format!("{backend}head-name"));

        // merge 后端从 `done` 的最后一条取当前一步；apply 后端只有提交信息文件。
        let current = trimmed_state_value(files, "rebase-merge/done")
            .and_then(|done| parse_instructions(&done).into_iter().last());

        let subject = if apply {
            trimmed_state_value(files, "rebase-apply/final-commit")
                .and_then(|text| first_non_empty_line(&text))
        } else {
            current.as_ref().and_then(|inst| inst.subject.clone())
        };

        // squash / fixup 停下时 Git 同样写 `amend`，只有最后一条是 edit 指令时才是停下来修改提交。
        let stops_for_edit = !apply
            && current
                .as_ref()
                .is_some_and(|inst| matches!(inst.command.as_str(), "edit" | "e"));

        let edited = if stops_for_edit {
            trimmed_state_value(files, "rebase-merge/amend")
        } else {
            None
        };

        let step_key = if apply { "next" } else { "msgnum" };
        let count_key = if apply { "last" } else { "end" };

        let step = trimmed_state_value(files, &format!("{backend}{step_key}"))
            .and_then(|raw| raw.parse::<usize>().ok());

        let step_count = trimmed_state_value(files, &format!("{backend}{count_key}"))
            .and_then(|raw| raw.parse::<usize>().ok());

        let step_kind = Some(if edited.is_none() {
            OperationStepKind::Applying
        } else {
            OperationStepKind::Editing
        });

        let branch = head.filter(|name| name.starts_with("refs/"));
        let rebase_head = trimmed_state_value(files, "REBASE_HEAD");

        // Git 每次停在某个提交上都会写 `stopped-sha`；还没有它就是还没开始处理任何提交。
        let is_pending_interactive = !apply
            && edited.is_none()
            && trimmed_state_value(files, "rebase-merge/stopped-sha").is_none();

        Some(Self {
            state: RepositoryOperationState::Rebase,
            ours: trimmed_state_value(files, &format!("{backend}onto")),
            theirs: trimmed_state_value(files, &format!("{backend}orig-head")),
            branch,
            step,
            step_count,
            step_subject: subject,
            step_kind,
            edited_commit: edited,
            edited_parent: None,
            rebase_head,
            is_sequence: true,
            is_pending_interactive,
            resolved_paths: Vec::new(),
            is_apply_backend: apply,
        })
    }

    /// 解析摘取与反转进度：序列看 `sequencer/todo` 的第一条指令，单个提交看 `CHERRY_PICK_HEAD` 与 `REVERT_HEAD`。
    fn parse_sequence(
        files: &HashMap<String, Option<Vec<u8>>>,
        head: Option<&str>,
    ) -> Option<Self> {
        let todo = trimmed_state_value(files, "sequencer/todo")
            .map(|text| parse_instructions(&text))
            .unwrap_or_default();

        let first = todo.first();

        let reverting = first.is_some_and(|inst| inst.command == "revert")
            || (first.is_none() && trimmed_state_value(files, "REVERT_HEAD").is_some());

        let picking = first.is_some_and(|inst| matches!(inst.command.as_str(), "pick" | "p"))
            || (first.is_none() && trimmed_state_value(files, "CHERRY_PICK_HEAD").is_some());

        if !reverting && !picking {
            return None;
        }

        let head_file = if reverting {
            "REVERT_HEAD"
        } else {
            "CHERRY_PICK_HEAD"
        };

        let current = trimmed_state_value(files, head_file)
            .or_else(|| first.and_then(|inst| inst.commit.clone()));

        let is_sequence = trimmed_state_value(files, "sequencer/todo").is_some()
            || trimmed_state_value(files, "sequencer/head").is_some();

        let (step, step_count) = if todo.is_empty() {
            (None, None)
        } else {
            (Some(1), Some(todo.len()))
        };

        let step_kind = Some(if reverting {
            OperationStepKind::Reverting
        } else {
            OperationStepKind::Applying
        });

        Some(Self {
            state: if reverting {
                RepositoryOperationState::Revert
            } else {
                RepositoryOperationState::CherryPick
            },
            ours: head.map(str::to_owned),
            theirs: current,
            branch: None,
            step,
            step_count,
            step_subject: first.and_then(|inst| inst.subject.clone()),
            step_kind,
            edited_commit: None,
            edited_parent: None,
            rebase_head: None,
            is_sequence,
            is_pending_interactive: false,
            resolved_paths: Vec::new(),
            is_apply_backend: false,
        })
    }
}

/// 提交区需要的最近提交与进行中状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopyContext {
    /// 最近一次提交信息，Amend 直接使用。
    pub last_message: String,

    /// 已识别的进行中操作。
    pub operation: Option<RepositoryOperationState>,

    /// 进行中操作的两侧、序列进度与已解决的冲突；没有进行中的操作时为 `None`。
    pub progress: Option<OperationProgress>,

    /// 提交区预填的信息，取自 Git 为进行中操作准备的信息文件，保留注释行；没有时为空字符串。
    pub prepared_message: String,
}

/// 批量读取 Git 目录中的状态文件：单次 `rev-parse` 定位路径（兼容链接工作树），再经 `RepositoryFiles::read` 批量读取。
pub async fn state_files(
    runner: &GitRunner,
    names: &[&str],
    cancel: CancelToken,
) -> Result<HashMap<String, Option<Vec<u8>>>, WorkingCopyServiceError> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }

    let mut args = vec!["rev-parse".to_owned(), "--path-format=absolute".to_owned()];

    for name in names {
        args.push("--git-path".to_owned());
        args.push((*name).to_owned());
    }

    let located = runner.run(&args, None, cancel.clone()).await?;
    let text = String::from_utf8_lossy(&located);

    let paths: Vec<String> = text
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect();

    if paths.len() != names.len() {
        return Err(RepositoryFileError::UnsupportedPath.into());
    }

    let entries = RepositoryFiles::new(runner.clone())
        .read(&paths, cancel)
        .await?;

    let by_path: HashMap<String, Vec<u8>> = entries.into_iter().collect();
    let mut result = HashMap::with_capacity(names.len());

    for (name, path) in names.iter().zip(paths.iter()) {
        result.insert((*name).to_owned(), by_path.get(path).cloned());
    }

    Ok(result)
}

/// 解析 `ls-files --resolve-undo -z`：每条记录为 `<mode> <object> <stage>\t<path>`，按路径保序去重。
pub fn parse_resolve_undo(output: &[u8]) -> Result<Vec<String>, WorkingCopyServiceError> {
    if output.is_empty() {
        return Ok(Vec::new());
    }

    if output.last() != Some(&0) {
        return Err(WorkingCopyServiceError::MalformedOutput(
            "ls-files".to_owned(),
        ));
    }

    let body = &output[..output.len() - 1];
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut paths = Vec::new();

    for record in body.split(|&byte| byte == 0) {
        let Some(tab) = memchr(b'\t', record) else {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        };

        let header = String::from_utf8_lossy(&record[..tab]);
        let fields: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();
        let path = String::from_utf8_lossy(&record[tab + 1..]).into_owned();

        if fields.len() != 3 || !matches!(fields[2], "1" | "2" | "3") || path.is_empty() {
            return Err(WorkingCopyServiceError::MalformedOutput(
                "ls-files".to_owned(),
            ));
        }

        if seen.insert(path.as_bytes().to_vec()) {
            paths.push(path);
        }
    }

    Ok(paths)
}

/// 提交区预填的信息：按 `SQUASH_MSG`、当前 fixup / squash 步的信息、`rebase-merge/message`、
/// `rebase-apply/final-commit`、`MERGE_MSG` 的顺序取第一个存在的文件，注释行原样保留。
pub fn prepared_message(files: &HashMap<String, Option<Vec<u8>>>) -> Option<String> {
    let current = trimmed_state_value(files, "rebase-merge/done")
        .and_then(|done| parse_instructions(&done).into_iter().last())
        .map(|inst| inst.command);

    // fixup 与 squash 各有自己的信息文件，按当前一步的指令选择。
    let step_file = match current.as_deref() {
        Some("fixup" | "f") => Some("rebase-merge/message-fixup"),
        Some("squash" | "s") => Some("rebase-merge/message-squash"),
        _ => None,
    };

    let candidates = [
        Some("SQUASH_MSG"),
        step_file,
        Some("rebase-merge/message"),
        Some("rebase-apply/final-commit"),
        Some("MERGE_MSG"),
    ];

    for name in candidates.into_iter().flatten() {
        if let Some(Some(bytes)) = files.get(name) {
            return Some(String::from_utf8_lossy(bytes).into_owned());
        }
    }

    None
}

/// 并发读取最近一次提交信息与进行中的状态文件快照，组装 `WorkingCopyContext`。
pub async fn context(
    runner: &GitRunner,
    head: Option<&str>,
    cancel: CancelToken,
) -> Result<WorkingCopyContext, WorkingCopyServiceError> {
    if let Some(oid) = head
        && !is_valid_object_id(oid)
    {
        return Err(WorkingCopyServiceError::InvalidQuery);
    }

    let (last_msg, files) = tokio::try_join!(
        last_message(runner, head, cancel.clone()),
        state_files(runner, &OPERATION_STATE_FILES, cancel.clone())
    )?;

    let progress = OperationProgress::read(&files, head, runner, cancel).await?;

    let prepared = prepared_message(&files)
        .map(|text| text.trim_matches(['\r', '\n']).to_owned())
        .unwrap_or_default();

    Ok(WorkingCopyContext {
        last_message: last_msg,
        operation: progress.as_ref().map(|item| item.state),
        progress,
        prepared_message: prepared,
    })
}

/// `todo` 或 `done` 中的单条指令。
struct Instruction {
    /// 指令的命令字，如 `pick`、`revert`、`edit`。
    command: String,

    /// 指令处理的提交哈希；`exec`、`label` 等无提交指令为 `None`。
    commit: Option<String>,

    /// 提交标题。
    subject: Option<String>,
}

/// 解析 `todo` 或 `done`：跳过空行与 `#` 注释行，并剥离标题前较新 Git 写入的 `# ` 分隔符。
fn parse_instructions(content: &str) -> Vec<Instruction> {
    content
        .split(['\r', '\n'])
        .filter_map(|line| {
            let trimmed = line.trim_matches([' ', '\t']);

            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }

            let parts = split_spaces_max(trimmed, 2);
            let command = parts[0].to_owned();

            let commit = parts
                .get(1)
                .copied()
                .filter(|candidate| is_valid_object_id(candidate))
                .map(str::to_owned);

            let subject = if commit.is_some() {
                parts
                    .get(2)
                    .map(|title| title.strip_prefix("# ").unwrap_or(title).to_owned())
            } else {
                None
            };

            Some(Instruction {
                command,
                commit,
                subject,
            })
        })
        .collect()
}

/// 从状态文件映射读取已存在的文件内容并去除首尾空白与换行。
fn trimmed_state_value(files: &HashMap<String, Option<Vec<u8>>>, name: &str) -> Option<String> {
    let bytes = files.get(name)?.as_ref()?;
    Some(String::from_utf8_lossy(bytes).trim().to_owned())
}

/// 提取多行文本中的第一个非空行。
fn first_non_empty_line(text: &str) -> Option<String> {
    text.split(['\r', '\n'])
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// 读取指定提交的完整提交信息；提交信息不可变，按哈希复用。
async fn last_message(
    runner: &GitRunner,
    head: Option<&str>,
    cancel: CancelToken,
) -> Result<String, WorkingCopyServiceError> {
    let Some(oid) = head else {
        return Ok(String::new());
    };

    let args = vec![
        "-c".to_owned(),
        "i18n.logOutputEncoding=UTF-8".to_owned(),
        "log".to_owned(),
        "-1".to_owned(),
        "--format=%B".to_owned(),
        oid.to_owned(),
        "--".to_owned(),
    ];

    let output = runner.immutable_run(&args, None, cancel).await?;

    Ok(String::from_utf8_lossy(&output)
        .trim_matches(['\r', '\n'])
        .to_owned())
}
