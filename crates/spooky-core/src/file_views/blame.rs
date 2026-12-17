//! Git `blame --porcelain` 输出的领域模型与状态机解析器。

use std::collections::HashMap;

use crate::git::is_valid_object_id;

use super::FileViewsError;

/// Blame 结果中引入某些行的提交，只包含 `--porcelain` 给出的元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameCommit {
    /// 完整对象标识，不限定 SHA-1 的长度。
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

impl BlameCommit {
    /// 短哈希只用于显示，动作始终使用完整对象标识。
    pub fn short_id(&self) -> &str {
        let end = self.id.len().min(8);
        &self.id[..end]
    }
}

/// 连续来自同一提交的一段行；Git 按原文件中连续的行分段，相邻两段可以属于同一提交。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameGroup {
    /// 引入这些行的提交。
    pub commit_id: String,

    /// 本段第一行在当前版本中的行号，从 1 开始。
    pub first_line: u32,

    /// 本段的行数。
    pub line_count: u32,

    /// 本段第一行在引入它的提交中的行号。
    pub original_line: u32,
}

/// 一个版本的逐行追溯结果：按段排列的提交归属与各行原文。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileBlame {
    /// 结果中出现的提交，按完整哈希索引。
    pub commits: HashMap<String, BlameCommit>,

    /// 覆盖全部行、按行号排列的段。
    pub groups: Vec<BlameGroup>,

    /// 各行原文，不含行尾换行。
    pub lines: Vec<String>,
}

/// 解析 `blame --porcelain`：每行先有 “哈希 原行号 终行号 [段行数]” 的头，
/// 提交第一次出现时随后给出元信息，最后是以制表符开头的原文。
pub fn parse_file_blame(data: &[u8]) -> Result<FileBlame, FileViewsError> {
    if data.is_empty() {
        return Ok(FileBlame::default());
    }

    // 每条记录以换行结尾，最后一行原文后同样有换行。
    if data.last() != Some(&b'\n') {
        return Err(FileViewsError::MalformedOutput("blame".to_owned()));
    }

    let mut parser = BlameParser::default();
    let body = &data[..data.len() - 1];

    for record in body.split(|&byte| byte == b'\n') {
        parser.consume(record)?;
    }

    parser.finish()
}

/// 逐条消费 porcelain 记录的状态机，任何错位都视为格式错误。
#[derive(Default)]
struct BlameParser {
    /// 已完成元信息的提交。
    commits: HashMap<String, BlameCommit>,

    /// 已开始的段。
    groups: Vec<BlameGroup>,

    /// 已读到的各行原文。
    lines: Vec<String>,

    /// 当前行的提交；读到头之后、原文之前不为 `None`。
    pending_commit: Option<String>,

    /// 第一次出现的提交正在收集的元信息。
    fields: HashMap<String, String>,

    /// 当前段还剩多少行。
    remaining_in_group: u32,
}

impl BlameParser {
    /// 处理一条记录：头、元信息或原文。
    fn consume(&mut self, record: &[u8]) -> Result<(), FileViewsError> {
        // 原文以制表符开头；原文本身可以含有 `\r` 或非 UTF-8 字节等任意字符。
        if record.first() == Some(&b'\t') {
            let content = String::from_utf8_lossy(&record[1..]).into_owned();
            return self.finish_line(content);
        }

        let text = String::from_utf8_lossy(record);

        if self.pending_commit.is_none() {
            return self.start_line(&text);
        }

        // 元信息形如 “键 值”，`boundary` 等标记没有值。
        let (key, value) = match text.split_once(' ') {
            Some((key, value)) => (key, value),
            None => (text.as_ref(), ""),
        };

        self.fields.insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    /// 读到行头：段的第一行带段行数，其余行必须延续当前段的提交与行号。
    fn start_line(&mut self, header: &str) -> Result<(), FileViewsError> {
        let values: Vec<&str> = header.split(' ').filter(|part| !part.is_empty()).collect();

        if !matches!(values.len(), 3 | 4) {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        }

        let commit_id = values[0];

        if !is_valid_object_id(commit_id) {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        }

        let Ok(original_line) = values[1].parse::<u32>() else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let Ok(final_line) = values[2].parse::<u32>() else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let expected_final = u32::try_from(self.lines.len() + 1)
            .map_err(|_| FileViewsError::MalformedOutput("blame".to_owned()))?;

        if original_line == 0 || final_line != expected_final {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        }

        if values.len() == 4 {
            let Ok(line_count) = values[3].parse::<u32>() else {
                return Err(FileViewsError::MalformedOutput("blame".to_owned()));
            };

            if self.remaining_in_group != 0 || line_count == 0 {
                return Err(FileViewsError::MalformedOutput("blame".to_owned()));
            }

            self.groups.push(BlameGroup {
                commit_id: commit_id.to_owned(),
                first_line: final_line,
                line_count,
                original_line,
            });
            self.remaining_in_group = line_count;
        } else {
            let same_group_commit = self
                .groups
                .last()
                .is_some_and(|group| group.commit_id == commit_id);

            if self.remaining_in_group == 0 || !same_group_commit {
                return Err(FileViewsError::MalformedOutput("blame".to_owned()));
            }
        }

        self.pending_commit = Some(commit_id.to_owned());
        self.fields.clear();
        Ok(())
    }

    /// 读到原文：提交第一次出现时用收集到的元信息建立记录。
    fn finish_line(&mut self, content: String) -> Result<(), FileViewsError> {
        let Some(commit_id) = self.pending_commit.take() else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        if !self.commits.contains_key(&commit_id) {
            let commit = self.make_commit(&commit_id)?;
            self.commits.insert(commit_id, commit);
        }

        self.lines.push(content);
        self.remaining_in_group -= 1;
        Ok(())
    }

    /// 结果必须以完整的段结束。
    fn finish(self) -> Result<FileBlame, FileViewsError> {
        if self.pending_commit.is_some() || self.remaining_in_group != 0 {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        }

        Ok(FileBlame {
            commits: self.commits,
            groups: self.groups,
            lines: self.lines,
        })
    }

    /// 提交第一次出现时必须带齐作者、提交人与标题。
    fn make_commit(&self, id: &str) -> Result<BlameCommit, FileViewsError> {
        let Some(author) = self.fields.get("author") else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let Some(author_email) = self.fields.get("author-mail") else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let Some(author_timestamp) = self
            .fields
            .get("author-time")
            .and_then(|value| value.parse::<i64>().ok())
        else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let Some(committer) = self.fields.get("committer") else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let Some(committer_email) = self.fields.get("committer-mail") else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let Some(commit_timestamp) = self
            .fields
            .get("committer-time")
            .and_then(|value| value.parse::<i64>().ok())
        else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        let Some(summary) = self.fields.get("summary") else {
            return Err(FileViewsError::MalformedOutput("blame".to_owned()));
        };

        Ok(BlameCommit {
            id: id.to_owned(),
            author: author.clone(),
            author_email: unwrapped_email(author_email),
            author_timestamp,
            committer: committer.clone(),
            committer_email: unwrapped_email(committer_email),
            commit_timestamp,
            summary: summary.clone(),
        })
    }
}

/// 去掉邮箱两侧的尖括号。
fn unwrapped_email(email: &str) -> String {
    email
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(email)
        .to_owned()
}
