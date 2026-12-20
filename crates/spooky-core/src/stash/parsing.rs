//! 储藏列表输出、提交标题、无本地改动提示及合并冲突标记的纯解析函数。

use crate::git::{GitCommandResult, is_valid_object_id};

use super::{StashEntry, StashError};

/// 解析 `git stash list -z --format=tformat:%gd%x00%H%x00%P%x00%ct%x00%s` 的输出。
///
/// 每条记录 5 个字段，字段与记录都以 NUL 结束；任何一条不符合格式都拒绝整份列表，避免序号与哈希错位。
pub fn parse_stash_list(data: &[u8]) -> Result<Vec<StashEntry>, StashError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) {
        return Err(StashError::MalformedOutput("stash list".to_owned()));
    }

    let body = &data[..data.len() - 1];
    let fields: Vec<&[u8]> = body.split(|&byte| byte == 0).collect();

    if !fields.len().is_multiple_of(5) {
        return Err(StashError::MalformedOutput("stash list".to_owned()));
    }

    let mut entries = Vec::with_capacity(fields.len() / 5);

    for chunk in fields.as_chunks::<5>().0 {
        let selector = String::from_utf8_lossy(chunk[0]);
        let id = String::from_utf8_lossy(chunk[1]).into_owned();
        let parents_raw = String::from_utf8_lossy(chunk[2]);
        let date_raw = String::from_utf8_lossy(chunk[3]);
        let subject = String::from_utf8_lossy(chunk[4]).into_owned();

        let parents: Vec<String> = parents_raw
            .split(' ')
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();

        // 储藏提交至少有基准提交与暂存区两个父提交，序号只接受 `stash@{N}` 的形式。
        let Some(index) = parse_stash_selector_index(&selector) else {
            return Err(StashError::MalformedOutput("stash list".to_owned()));
        };

        let Ok(date_unix) = date_raw.parse::<i64>() else {
            return Err(StashError::MalformedOutput("stash list".to_owned()));
        };

        if !is_valid_object_id(&id)
            || parents.len() < 2
            || !parents.iter().all(|parent| is_valid_object_id(parent))
        {
            return Err(StashError::MalformedOutput("stash list".to_owned()));
        }

        entries.push(StashEntry {
            index,
            id,
            parents,
            date_unix,
            subject,
        });
    }

    Ok(entries)
}

/// 拆开 Git 生成的 `WIP on <分支>: …` 与 `On <分支>: <说明>`；分支名不能含冒号，第一个 `: ` 就是分界。
pub fn split_stash_subject(subject: &str) -> Option<(&str, &str, bool)> {
    let (remainder, generated) = if let Some(rest) = subject.strip_prefix("WIP on ") {
        (rest, true)
    } else {
        let rest = subject.strip_prefix("On ")?;
        (rest, false)
    };

    let (branch, rest) = remainder.split_once(": ")?;
    Some((branch, rest, generated))
}

/// 判断 Git 是否以 0 退出但没有生成储藏；此时标准输出单独一行写着 `No local changes to save`。
pub fn has_no_local_changes(result: &GitCommandResult) -> bool {
    let stdout = String::from_utf8_lossy(&result.stdout);

    stdout
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .any(|line| line == "No local changes to save")
}

/// 判断应用或弹出储藏时是否产生冲突；Git 会为每个冲突文件输出一行以 `CONFLICT (` 开头的文本。
pub fn has_conflicts(result: &GitCommandResult) -> bool {
    [&result.stdout, &result.stderr].into_iter().any(|bytes| {
        String::from_utf8_lossy(bytes)
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .any(|line| line.starts_with("CONFLICT ("))
    })
}

/// 从 `stash@{N}` 中取出纯 ASCII 数字 N；日期形式或其它引用返回 `None`。
fn parse_stash_selector_index(selector: &str) -> Option<usize> {
    let inner = selector
        .strip_prefix("stash@{")
        .and_then(|rest| rest.strip_suffix('}'))?;

    if inner.is_empty() || !inner.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }

    inner.parse::<usize>().ok()
}
