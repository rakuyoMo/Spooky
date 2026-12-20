//! 改写历史计划的纯规则推导、指令序列构建、Autosquash 目标匹配与引用输出解析。

use std::collections::HashSet;

use crate::history::HistoryCommit;

use super::{
    ContainingReference, MovePosition, RebaseInstruction, RebaseInstructionCommand, RewriteAction,
    RewriteError,
};

/// 供 Autosquash 匹配读取提交哈希与标题的轻量视图，支持 `HistoryCommit` 与 `(id, subject)` 元组。
pub trait AutosquashCommit {
    /// 返回提交哈希。
    fn commit_id(&self) -> &str;

    /// 返回提交标题行。
    fn commit_subject(&self) -> &str;
}

impl AutosquashCommit for HistoryCommit {
    fn commit_id(&self) -> &str {
        &self.id
    }

    fn commit_subject(&self) -> &str {
        self.subject()
    }
}

impl AutosquashCommit for (String, String) {
    fn commit_id(&self) -> &str {
        &self.0
    }

    fn commit_subject(&self) -> &str {
        &self.1
    }
}

impl AutosquashCommit for (&str, &str) {
    fn commit_id(&self) -> &str {
        self.0
    }

    fn commit_subject(&self) -> &str {
        self.1
    }
}

/// 去掉标题开头连续的 `fixup! `、`squash! `、`amend! ` 标记；没有标记或剩余为空时返回 `None`。
pub fn autosquash_reference(subject: &str) -> Option<&str> {
    let mut reference = subject;
    let markers = ["fixup! ", "squash! ", "amend! "];

    while let Some(rest) = markers
        .iter()
        .find_map(|marker| reference.strip_prefix(marker))
    {
        reference = rest;
    }

    if reference == subject || reference.is_empty() {
        None
    } else {
        Some(reference)
    }
}

/// 在从新到旧排列的提交里，查找每个带标记提交所对应的目标下标列表。
///
/// 目标是标记提交之前第一个标题相同、标题以引用开头或哈希以引用开头的提交。
pub fn autosquash_targets<T: AutosquashCommit>(history: &[T]) -> Vec<usize> {
    history
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let reference = autosquash_reference(item.commit_subject())?;

            history[(index + 1)..]
                .iter()
                .position(|candidate| {
                    let candidate_subject = candidate.commit_subject();

                    candidate_subject == reference
                        || candidate_subject.starts_with(reference)
                        || candidate.commit_id().starts_with(reference)
                })
                .map(|offset| index + 1 + offset)
        })
        .collect()
}

/// 统计从新到旧排列的提交中能找到目标的 `fixup!`、`squash!`、`amend!` 提交数量。
pub fn autosquash_commit_count<T: AutosquashCommit>(history: &[T]) -> usize {
    autosquash_targets(history).len()
}

/// 返回带标记提交各自目标里最旧的一个在 `history` 中的下标；无匹配时返回 `None`。
pub fn oldest_autosquash_target<T: AutosquashCommit>(history: &[T]) -> Option<usize> {
    autosquash_targets(history).into_iter().max()
}

/// 构造指定动作的交互式变基 todo 指令；除 Autosquash 外，范围里每个提交都对应一行。
pub fn build_instructions(
    action: &RewriteAction,
    range: &[HistoryCommit],
) -> Result<Vec<RebaseInstruction>, RewriteError> {
    let make_line = |commit: &HistoryCommit, command: RebaseInstructionCommand| RebaseInstruction {
        command,
        commit: commit.id.clone(),
        subject: commit.subject().to_owned(),
    };

    match action {
        RewriteAction::Drop(selected) => {
            let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();

            Ok(range
                .iter()
                .map(|commit| {
                    let cmd = if selected_set.contains(commit.id.as_str()) {
                        RebaseInstructionCommand::Drop
                    } else {
                        RebaseInstructionCommand::Pick
                    };

                    make_line(commit, cmd)
                })
                .collect())
        }

        RewriteAction::Edit(target) | RewriteAction::Amend(target) => Ok(range
            .iter()
            .map(|commit| {
                let cmd = if commit.id == *target {
                    RebaseInstructionCommand::Edit
                } else {
                    RebaseInstructionCommand::Pick
                };

                make_line(commit, cmd)
            })
            .collect()),

        RewriteAction::Reword { commit: target, .. } => Ok(range
            .iter()
            .map(|commit| {
                let cmd = if commit.id == *target {
                    RebaseInstructionCommand::Reword
                } else {
                    RebaseInstructionCommand::Pick
                };

                make_line(commit, cmd)
            })
            .collect()),

        RewriteAction::Autosquash => Ok(Vec::new()),

        RewriteAction::Rebase { selected, .. } => {
            let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();

            Ok(range
                .iter()
                .map(|commit| {
                    let cmd = if selected_set.contains(commit.id.as_str()) {
                        RebaseInstructionCommand::Pick
                    } else {
                        RebaseInstructionCommand::Drop
                    };

                    make_line(commit, cmd)
                })
                .collect())
        }

        RewriteAction::Squash { selected, into } => combined(
            selected,
            into.as_deref(),
            RebaseInstructionCommand::Squash,
            range,
        ),

        RewriteAction::Fixup { selected, into } => combined(
            selected,
            into.as_deref(),
            RebaseInstructionCommand::Fixup,
            range,
        ),

        RewriteAction::Move {
            selected,
            target,
            position,
        } => moved(selected, target, *position, range),
    }
}

/// 解析 `for-each-ref` 的四个 NUL 分隔字段：引用名、上游、符号引用目标与是否为当前分支。
pub fn parse_containing_references(
    output: &[u8],
) -> Result<Vec<ContainingReference>, RewriteError> {
    let text = String::from_utf8_lossy(output);
    let mut references = Vec::new();

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if line.is_empty() {
            continue;
        }

        let fields: Vec<&str> = line.split('\0').collect();

        if fields.len() != 4 || !fields[0].starts_with("refs/") {
            return Err(RewriteError::MalformedOutput("for-each-ref".to_owned()));
        }

        references.push(ContainingReference {
            name: fields[0].to_owned(),
            upstream: fields[1].to_owned(),
            is_symbolic: !fields[2].is_empty(),
            is_head: fields[3] == "*",
        });
    }

    Ok(references)
}

/// 提取动作涉及的全部提交标识：所选提交在前，目标提交排在末尾。
pub fn selection_of(action: &RewriteAction) -> Vec<String> {
    match action {
        RewriteAction::Squash { selected, into } | RewriteAction::Fixup { selected, into } => {
            let mut result = selected.clone();

            if let Some(target) = into {
                result.push(target.clone());
            }

            result
        }

        RewriteAction::Drop(selected) | RewriteAction::Rebase { selected, .. } => selected.clone(),

        RewriteAction::Move {
            selected, target, ..
        } => {
            let mut result = selected.clone();
            result.push(target.clone());
            result
        }

        RewriteAction::Edit(target)
        | RewriteAction::Reword { commit: target, .. }
        | RewriteAction::Amend(target) => vec![target.clone()],

        RewriteAction::Autosquash => Vec::new(),
    }
}

/// 用读回的完整对象哈希替换动作中的提交标识；`ids` 顺序必须与 `selection_of` 一致。
pub fn normalize_action(action: &RewriteAction, ids: &[String]) -> RewriteAction {
    let last = ids.last().cloned().unwrap_or_default();

    let prefix = if ids.is_empty() {
        Vec::new()
    } else {
        ids[..(ids.len() - 1)].to_vec()
    };

    match action {
        RewriteAction::Squash { into, .. } => {
            if into.is_none() {
                RewriteAction::Squash {
                    selected: ids.to_vec(),
                    into: None,
                }
            } else {
                RewriteAction::Squash {
                    selected: prefix,
                    into: Some(last),
                }
            }
        }

        RewriteAction::Fixup { into, .. } => {
            if into.is_none() {
                RewriteAction::Fixup {
                    selected: ids.to_vec(),
                    into: None,
                }
            } else {
                RewriteAction::Fixup {
                    selected: prefix,
                    into: Some(last),
                }
            }
        }

        RewriteAction::Drop(_) => RewriteAction::Drop(ids.to_vec()),

        RewriteAction::Rebase { onto, .. } => RewriteAction::Rebase {
            selected: ids.to_vec(),
            onto: onto.clone(),
        },

        RewriteAction::Move { position, .. } => RewriteAction::Move {
            selected: prefix,
            target: last,
            position: *position,
        },

        RewriteAction::Edit(_) => RewriteAction::Edit(last),

        RewriteAction::Reword { message, .. } => RewriteAction::Reword {
            commit: last,
            message: message.clone(),
        },

        RewriteAction::Amend(_) => RewriteAction::Amend(last),

        RewriteAction::Autosquash => RewriteAction::Autosquash,
    }
}

/// 校验动作自身的前提条件：根提交不能撤回到工作区编辑。
pub fn check_preconditions(
    action: &RewriteAction,
    range: &[HistoryCommit],
) -> Result<(), RewriteError> {
    let RewriteAction::Edit(target) = action else {
        return Ok(());
    };

    let is_root = range
        .iter()
        .find(|commit| commit.id == *target)
        .is_none_or(|commit| commit.parents.is_empty());

    if is_root {
        return Err(RewriteError::RootCommit);
    }

    Ok(())
}

/// 构造 Squash 或 Fixup 指令：目标保持原位，其余所选提交按历史顺序紧跟其后。
fn combined(
    selected: &[String],
    into: Option<&str>,
    command: RebaseInstructionCommand,
    range: &[HistoryCommit],
) -> Result<Vec<RebaseInstruction>, RewriteError> {
    let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();

    let target = into
        .or_else(|| {
            range
                .iter()
                .find(|commit| selected_set.contains(commit.id.as_str()))
                .map(|commit| commit.id.as_str())
        })
        .ok_or(RewriteError::InvalidSelection)?;

    if !range.iter().any(|commit| commit.id == target) {
        return Err(RewriteError::InvalidSelection);
    }

    let members: Vec<&HistoryCommit> = range
        .iter()
        .filter(|commit| selected_set.contains(commit.id.as_str()) && commit.id != target)
        .collect();

    if members.is_empty() {
        return Err(RewriteError::InvalidSelection);
    }

    let member_ids: HashSet<&str> = members.iter().map(|commit| commit.id.as_str()).collect();
    let mut result = Vec::with_capacity(range.len());

    for commit in range {
        if member_ids.contains(commit.id.as_str()) {
            continue;
        }

        result.push(RebaseInstruction {
            command: RebaseInstructionCommand::Pick,
            commit: commit.id.clone(),
            subject: commit.subject().to_owned(),
        });

        if commit.id == target {
            for member in &members {
                result.push(RebaseInstruction {
                    command,
                    commit: member.id.clone(),
                    subject: member.subject().to_owned(),
                });
            }
        }
    }

    Ok(result)
}

/// 构造 Move 指令：所选提交保持相对顺序，整体放到目标之前（下方）或之后（上方）。
fn moved(
    selected: &[String],
    target: &str,
    position: MovePosition,
    range: &[HistoryCommit],
) -> Result<Vec<RebaseInstruction>, RewriteError> {
    let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();

    let members: Vec<&HistoryCommit> = range
        .iter()
        .filter(|commit| selected_set.contains(commit.id.as_str()))
        .collect();

    if members.is_empty()
        || selected_set.contains(target)
        || !range.iter().any(|commit| commit.id == target)
    {
        return Err(RewriteError::InvalidSelection);
    }

    let group: Vec<RebaseInstruction> = members
        .iter()
        .map(|commit| RebaseInstruction {
            command: RebaseInstructionCommand::Pick,
            commit: commit.id.clone(),
            subject: commit.subject().to_owned(),
        })
        .collect();

    let mut result = Vec::with_capacity(range.len());

    for commit in range {
        if selected_set.contains(commit.id.as_str()) {
            continue;
        }

        if commit.id == target && position == MovePosition::Below {
            result.extend(group.iter().cloned());
        }

        result.push(RebaseInstruction {
            command: RebaseInstructionCommand::Pick,
            commit: commit.id.clone(),
            subject: commit.subject().to_owned(),
        });

        if commit.id == target && position == MovePosition::Above {
            result.extend(group.iter().cloned());
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(id: &str, parents: &[&str], message: &str) -> HistoryCommit {
        HistoryCommit {
            id: id.to_owned(),
            tree: "0000000000000000000000000000000000000000".to_owned(),
            parents: parents.iter().map(|parent| (*parent).to_owned()).collect(),
            author: "Ada".to_owned(),
            author_email: "ada@example.com".to_owned(),
            author_timestamp: 1_700_000_000,
            committer: "Ada".to_owned(),
            committer_email: "ada@example.com".to_owned(),
            commit_timestamp: 1_700_000_000,
            message: message.to_owned(),
        }
    }

    #[test]
    fn autosquash_reference_and_target_matching_cover_stacked_markers() {
        assert_eq!(autosquash_reference("plain commit"), None);
        assert_eq!(autosquash_reference("fixup! "), None);
        assert_eq!(
            autosquash_reference("fixup! squash! target"),
            Some("target")
        );
        assert_eq!(autosquash_reference("amend! 1111"), Some("1111"));

        // 历史按从新到旧排列：索引 0 为最新提交，索引 3 为最旧提交。
        let history = vec![
            commit("4444aaaa", &["3333aaaa"], "fixup! add feature"),
            commit("3333aaaa", &["2222aaaa"], "squash! 1111"),
            commit("2222aaaa", &["1111aaaa"], "add feature"),
            commit("1111aaaa", &[], "initial"),
            commit("0000aaaa", &[], "amend! orphan"),
        ];

        assert_eq!(autosquash_targets(&history), vec![2, 3]);
        assert_eq!(autosquash_commit_count(&history), 2);
        assert_eq!(oldest_autosquash_target(&history), Some(3));

        let pairs = vec![
            ("4444aaaa".to_owned(), "fixup! add".to_owned()),
            ("2222aaaa".to_owned(), "add feature".to_owned()),
        ];
        assert_eq!(autosquash_commit_count(&pairs), 1);
    }

    #[test]
    fn build_instructions_covers_squash_fixup_move_and_selection_errors() {
        let c1 = commit("11111111", &[], "First");
        let c2 = commit("22222222", &["11111111"], "Second");
        let c3 = commit("33333333", &["22222222"], "Third");
        let range = vec![c1.clone(), c2.clone(), c3.clone()];

        let squash_lines: Vec<String> = build_instructions(
            &RewriteAction::Squash {
                selected: vec!["33333333".to_owned(), "11111111".to_owned()],
                into: None,
            },
            &range,
        )
        .unwrap()
        .into_iter()
        .map(|inst| inst.line())
        .collect();

        assert_eq!(
            squash_lines,
            vec![
                "pick 11111111 # First",
                "squash 33333333 # Third",
                "pick 22222222 # Second",
            ]
        );

        let move_above: Vec<String> = build_instructions(
            &RewriteAction::Move {
                selected: vec!["11111111".to_owned()],
                target: "33333333".to_owned(),
                position: MovePosition::Above,
            },
            &range,
        )
        .unwrap()
        .into_iter()
        .map(|inst| inst.line())
        .collect();

        assert_eq!(
            move_above,
            vec![
                "pick 22222222 # Second",
                "pick 33333333 # Third",
                "pick 11111111 # First",
            ]
        );

        let move_below: Vec<String> = build_instructions(
            &RewriteAction::Move {
                selected: vec!["33333333".to_owned()],
                target: "11111111".to_owned(),
                position: MovePosition::Below,
            },
            &range,
        )
        .unwrap()
        .into_iter()
        .map(|inst| inst.line())
        .collect();

        assert_eq!(
            move_below,
            vec![
                "pick 33333333 # Third",
                "pick 11111111 # First",
                "pick 22222222 # Second",
            ]
        );

        assert_eq!(
            build_instructions(
                &RewriteAction::Move {
                    selected: vec!["11111111".to_owned()],
                    target: "11111111".to_owned(),
                    position: MovePosition::Above,
                },
                &range,
            ),
            Err(RewriteError::InvalidSelection)
        );
    }

    #[test]
    fn parse_containing_references_parses_records_and_rejects_malformed_lines() {
        let raw = b"refs/heads/main\0refs/remotes/origin/main\0\0*\n\
                    refs/remotes/origin/HEAD\0\0refs/remotes/origin/main\0\n";

        let parsed = parse_containing_references(raw).expect("valid refs");
        assert_eq!(
            parsed,
            vec![
                ContainingReference {
                    name: "refs/heads/main".to_owned(),
                    upstream: "refs/remotes/origin/main".to_owned(),
                    is_symbolic: false,
                    is_head: true,
                },
                ContainingReference {
                    name: "refs/remotes/origin/HEAD".to_owned(),
                    upstream: String::new(),
                    is_symbolic: true,
                    is_head: false,
                },
            ]
        );

        assert_eq!(
            parse_containing_references(b"heads/main\0\0\0\n"),
            Err(RewriteError::MalformedOutput("for-each-ref".to_owned()))
        );
    }

    #[test]
    fn selection_normalize_and_preconditions_match_action_shapes() {
        let action = RewriteAction::Move {
            selected: vec!["aa".to_owned(), "bb".to_owned()],
            target: "cc".to_owned(),
            position: MovePosition::Below,
        };
        assert_eq!(selection_of(&action), vec!["aa", "bb", "cc"]);
        assert_eq!(
            normalize_action(
                &action,
                &[
                    "aaaa1111".to_owned(),
                    "bbbb2222".to_owned(),
                    "cccc3333".to_owned()
                ],
            ),
            RewriteAction::Move {
                selected: vec!["aaaa1111".to_owned(), "bbbb2222".to_owned()],
                target: "cccc3333".to_owned(),
                position: MovePosition::Below,
            }
        );

        let root = commit("11111111", &[], "Root");
        let child = commit("22222222", &["11111111"], "Child");
        let range = vec![root, child];

        assert_eq!(
            check_preconditions(&RewriteAction::Edit("11111111".to_owned()), &range),
            Err(RewriteError::RootCommit)
        );
        assert_eq!(
            check_preconditions(&RewriteAction::Edit("22222222".to_owned()), &range),
            Ok(())
        );
        assert_eq!(
            check_preconditions(&RewriteAction::Amend("11111111".to_owned()), &range),
            Ok(())
        );
    }
}
