//! 文件视图领域的只读数据模型、历史筛选器与 Git 输出解析器。

use std::collections::HashMap;

use crate::git::is_valid_object_id;

use super::FileViewsError;

/// 某个版本的树中的一个条目：普通文件、可执行文件、符号链接、子模块或目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// 六位八进制模式，如 `100644`、`120000`、`160000`、`040000`。
    pub mode: String,

    /// 对象类型：文件为 `blob`，子模块为 `commit`，目录为 `tree`。
    pub entry_type: String,

    /// 对象哈希，长度随仓库的哈希算法变化。
    pub object_id: String,

    /// 仓库内的相对路径，保留树中存储的 Unicode 形式。
    pub path: String,
}

impl TreeEntry {
    /// 子模块条目没有可读取的文件内容。
    pub fn is_submodule(&self) -> bool {
        self.entry_type == "commit"
    }

    /// 目录条目，只在逐层列出树时出现。
    pub fn is_directory(&self) -> bool {
        self.entry_type == "tree"
    }
}

/// 解析 `ls-tree -z` 的输出：每条记录形如 “模式 类型 哈希\t路径”，以 NUL 结尾。
pub fn parse_tree_entries(data: &[u8]) -> Result<Vec<TreeEntry>, FileViewsError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) {
        return Err(FileViewsError::MalformedOutput("ls-tree".to_owned()));
    }

    let body = &data[..data.len() - 1];
    let mut entries = Vec::new();

    for record in body.split(|&byte| byte == 0) {
        // 路径本身可以含有制表符，只在第一个制表符处切开头部与路径。
        let Some(tab_index) = record.iter().position(|&byte| byte == b'\t') else {
            return Err(FileViewsError::MalformedOutput("ls-tree".to_owned()));
        };

        let header_text = String::from_utf8_lossy(&record[..tab_index]);
        let header: Vec<&str> = header_text.split(' ').collect();
        let path = String::from_utf8_lossy(&record[tab_index + 1..]).into_owned();

        // 模式与类型必须对应：目录只能是 040000，子模块只能是 160000，其余合法六位八进制模式都是文件。
        if header.len() != 3 {
            return Err(FileViewsError::MalformedOutput("ls-tree".to_owned()));
        }

        let mode = header[0];
        let entry_type = header[1];
        let object_id = header[2];

        let valid_mode = mode.len() == 6 && mode.bytes().all(|byte| matches!(byte, b'0'..=b'7'));
        let valid_type = matches!(entry_type, "blob" | "commit" | "tree");
        let valid_tree_pair = (mode == "040000") == (entry_type == "tree");
        let valid_submodule_pair = (mode == "160000") == (entry_type == "commit");

        if !valid_mode
            || !valid_type
            || !valid_tree_pair
            || !valid_submodule_pair
            || !is_valid_object_id(object_id)
            || path.is_empty()
        {
            return Err(FileViewsError::MalformedOutput("ls-tree".to_owned()));
        }

        entries.push(TreeEntry {
            mode: mode.to_owned(),
            entry_type: entry_type.to_owned(),
            object_id: object_id.to_owned(),
            path,
        });
    }

    Ok(entries)
}

/// 文件历史搜索框的匹配范围。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FileHistoryFilterScope {
    /// 提交说明，忽略大小写的字面匹配。
    #[default]
    Message,

    /// 提交哈希或其它版本表达式，只显示该版本上最近一次修改此文件的提交。
    Hash,

    /// 作者的姓名或邮箱，忽略大小写的字面匹配。
    Author,

    /// 提交人的姓名或邮箱，忽略大小写的字面匹配。
    Committer,
}

/// 文件历史的筛选条件：搜索框按范围匹配作者、提交人或版本；空条件表示全部历史。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileHistoryFilter {
    /// 搜索框的匹配范围。
    pub scope: FileHistoryFilterScope,

    /// 搜索框的内容，首尾空白不参与匹配。
    pub text: String,
}

impl FileHistoryFilter {
    /// 创建文件历史筛选条件。
    pub fn new(scope: FileHistoryFilterScope, text: impl Into<String>) -> Self {
        Self {
            scope,
            text: text.into(),
        }
    }

    /// 去掉首尾空白与换行后的搜索内容。
    pub fn trimmed_text(&self) -> &str {
        self.text.trim()
    }

    /// 交给 `log` 与 `rev-list` 的限定参数；版本范围改变的是起点，不在这里表达。
    pub fn arguments(&self) -> Vec<String> {
        let trimmed = self.trimmed_text();

        if trimmed.is_empty() {
            return Vec::new();
        }

        // 说明与贡献者按字面子串匹配并忽略大小写，输入中的正则符号不会被解释。
        let option = match self.scope {
            FileHistoryFilterScope::Message => "--grep=",
            FileHistoryFilterScope::Author => "--author=",
            FileHistoryFilterScope::Committer => "--committer=",
            FileHistoryFilterScope::Hash => return Vec::new(),
        };

        vec![
            "-i".to_owned(),
            "-F".to_owned(),
            format!("{option}{trimmed}"),
        ]
    }
}

/// 某个文件、整个仓库或一段比较范围里的一位作者及其提交数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContributor {
    /// 作者姓名，经过仓库的 `.mailmap` 合并。
    pub name: String,

    /// 作者邮箱。
    pub email: String,

    /// 这位作者的提交数。
    pub commit_count: u64,
}

/// 解析 `shortlog -s -e` 的输出：每行形如 “提交数\t姓名 <邮箱>”。
pub fn parse_file_contributors(data: &[u8]) -> Result<Vec<FileContributor>, FileViewsError> {
    let text = String::from_utf8_lossy(data);
    let mut contributors = Vec::new();

    for line in text.split('\n') {
        if line.is_empty() {
            continue;
        }

        let Some((count_part, identity_part)) = line.split_once('\t') else {
            return Err(FileViewsError::MalformedOutput("shortlog".to_owned()));
        };

        let Ok(commit_count) = count_part.trim().parse::<u64>() else {
            return Err(FileViewsError::MalformedOutput("shortlog".to_owned()));
        };

        // 邮箱总在行尾的尖括号里，姓名本身可以含有尖括号以外的任意字符。
        let Some(without_close) = identity_part.strip_suffix('>') else {
            return Err(FileViewsError::MalformedOutput("shortlog".to_owned()));
        };

        let Some(open_index) = without_close.rfind(" <") else {
            return Err(FileViewsError::MalformedOutput("shortlog".to_owned()));
        };

        contributors.push(FileContributor {
            name: without_close[..open_index].to_owned(),
            email: without_close[open_index + 2..].to_owned(),
            commit_count,
        });
    }

    Ok(contributors)
}

/// 整个仓库的作者与提交人，各按在历史里第一次出现的顺序（从新到旧）排列，同名不同邮箱各算一人；供搜索框补全。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryContributors {
    /// 作者，经过仓库的 `.mailmap` 合并。
    pub authors: Vec<FileContributor>,

    /// 提交人，经过仓库的 `.mailmap` 合并。
    pub committers: Vec<FileContributor>,
}

/// 解析 `log -z --format=%aN%x00%aE%x00%cN%x00%cE` 的输出：每个提交四个以 NUL 结尾的字段。
pub fn parse_repository_contributors(
    data: &[u8],
) -> Result<RepositoryContributors, FileViewsError> {
    let mut fields: Vec<String> = data
        .split(|&byte| byte == 0)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect();

    // 最后一个提交以 NUL 结尾，切分后多出一个空字段。
    if fields.last().is_some_and(String::is_empty) {
        fields.pop();
    }

    if !fields.len().is_multiple_of(4) {
        return Err(FileViewsError::MalformedOutput("log".to_owned()));
    }

    let mut authors = ContributorTally::default();
    let mut committers = ContributorTally::default();

    for chunk in fields.as_chunks::<4>().0 {
        authors.add(&chunk[0], &chunk[1]);
        committers.add(&chunk[2], &chunk[3]);
    }

    Ok(RepositoryContributors {
        authors: authors.contributors,
        committers: committers.contributors,
    })
}

/// 按第一次出现的顺序累计每人的提交数。
#[derive(Default)]
struct ContributorTally {
    /// 第一次出现顺序排列的贡献者列表。
    contributors: Vec<FileContributor>,

    /// 按 “姓名 <邮箱>” 索引在列表中的位置，确保 O(1) 查找与严格按出现顺序合并。
    indices: HashMap<String, usize>,
}

impl ContributorTally {
    /// 记入一次提交。
    fn add(&mut self, name: &str, email: &str) {
        let key = format!("{name} <{email}>");

        if let Some(&index) = self.indices.get(&key) {
            self.contributors[index].commit_count += 1;
            return;
        }

        let index = self.contributors.len();
        self.indices.insert(key, index);
        self.contributors.push(FileContributor {
            name: name.to_owned(),
            email: email.to_owned(),
            commit_count: 1,
        });
    }
}
