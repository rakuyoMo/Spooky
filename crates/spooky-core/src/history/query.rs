//! 历史列表查询条件、排序方式、Git `grep` 配置解析与 Perl 正则预编译探测。

use crate::configuration::{
    ConfigurationError, parse_config_boolean, parse_config_records_matching,
};
use crate::git::{GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;

use super::HistoryError;
use super::regex_validator::accepts_posix_regex;

/// 提交的排列方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HistoryOrder {
    /// Git 默认的提交人日期倒序，不保证子提交先于父提交。
    Default,

    /// 子提交总在父提交之前，同一分支上的提交尽量相邻。
    #[default]
    Topological,

    /// 子提交总在父提交之前，其余按提交人日期倒序。
    Date,
}

impl HistoryOrder {
    /// 交给 `git log` / `git rev-list` 的排序参数。
    pub fn arguments(&self) -> &'static [&'static str] {
        match self {
            Self::Default => &[],
            Self::Topological => &["--topo-order"],
            Self::Date => &["--date-order"],
        }
    }
}

/// 说明、作者与提交人条件的匹配写法，对应 Git 配置 `grep.patternType`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HistoryPatternType {
    /// 基本正则。
    #[default]
    Basic,

    /// 扩展正则。
    Extended,

    /// 按字面匹配。
    Fixed,

    /// Perl 正则，要求 Git 编译时启用了 PCRE。
    Perl,
}

impl HistoryPatternType {
    /// 从 Git 配置值解析模式类型，无效值或 `"default"` 返回 `None`。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "basic" => Some(Self::Basic),
            "extended" => Some(Self::Extended),
            "fixed" => Some(Self::Fixed),
            "perl" => Some(Self::Perl),
            _ => None,
        }
    }

    /// 返回小写配置标识字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Basic => "basic",
            Self::Extended => "extended",
            Self::Fixed => "fixed",
            Self::Perl => "perl",
        }
    }

    /// 显式交给 `git log` 与 `git rev-list` 的正则写法参数。
    pub fn argument(&self) -> &'static str {
        match self {
            Self::Basic => "--basic-regexp",
            Self::Extended => "--extended-regexp",
            Self::Fixed => "--fixed-strings",
            Self::Perl => "--perl-regexp",
        }
    }
}

/// 历史列表查询条件：排序、第一父限制、文本与哈希过滤、Unix 秒时间边界以及生效的正则写法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuerySpec {
    /// 提交排列方式。
    pub order: HistoryOrder,

    /// 合并提交是否只沿第一父提交向前。
    pub first_parent_only: bool,

    /// 提交信息筛选模式列表（同类条件之间为 “或”）。
    pub messages: Vec<String>,

    /// 作者姓名或邮箱筛选模式列表（同类条件之间为 “或”）。
    pub authors: Vec<String>,

    /// 提交人姓名或邮箱筛选模式列表（同类条件之间为 “或”）。
    pub committers: Vec<String>,

    /// 提交人时间下限（Unix 秒，包含）。
    pub since: Option<i64>,

    /// 提交人时间上限（Unix 秒，包含）。
    pub until: Option<i64>,

    /// 按字面匹配的文件或目录路径列表。
    pub paths: Vec<String>,

    /// 提交哈希前缀列表。
    pub hash_prefixes: Vec<String>,

    /// 说明、作者与提交人条件的匹配写法。
    pub pattern_type: HistoryPatternType,
}

impl Default for HistoryQuerySpec {
    fn default() -> Self {
        Self {
            order: HistoryOrder::Topological,
            first_parent_only: false,
            messages: Vec::new(),
            authors: Vec::new(),
            committers: Vec::new(),
            since: None,
            until: None,
            paths: Vec::new(),
            hash_prefixes: Vec::new(),
            pattern_type: HistoryPatternType::Basic,
        }
    }
}

impl HistoryQuerySpec {
    /// 是否包含任何生效的搜索条件。
    pub fn is_searching(&self) -> bool {
        self.has_pattern_conditions()
            || self.since.is_some()
            || self.until.is_some()
            || !self.effective_paths().is_empty()
            || !self.effective_hash_prefixes().is_empty()
    }

    /// 是否存在生效的说明、作者或提交人正则条件。
    pub fn has_pattern_conditions(&self) -> bool {
        self.pattern_texts().next().is_some()
    }

    /// `git log` 与 `git rev-list` 共用的筛选参数：第一父、信息、作者、提交人与日期，不含路径。
    pub fn filter_arguments(&self) -> Vec<String> {
        let mut arguments = if self.first_parent_only {
            vec!["--first-parent".to_owned()]
        } else {
            Vec::new()
        };

        let mut patterns = Vec::new();

        for text in trimmed_non_empty(&self.messages) {
            patterns.push(format!("--grep={text}"));
        }

        for text in trimmed_non_empty(&self.authors) {
            patterns.push(format!("--author={text}"));
        }

        for text in trimmed_non_empty(&self.committers) {
            patterns.push(format!("--committer={text}"));
        }

        // 写法显式交给 Git：`log` 会读 `grep.patternType` 而 `rev-list` 不读，不写明时两者结果不一致。
        if !patterns.is_empty() {
            arguments.push("-i".to_owned());
            arguments.push(self.pattern_type.argument().to_owned());
            arguments.extend(patterns);
        }

        if let Some(since) = self.since {
            arguments.push(format!("--since=@{since}"));
        }

        if let Some(until) = self.until {
            arguments.push(format!("--until=@{until}"));
        }

        arguments
    }

    /// 去空白并过滤空项后的文件条件路径，放在 `--` 之后按字面匹配。
    pub fn effective_paths(&self) -> Vec<String> {
        trimmed_non_empty(&self.paths).map(str::to_owned).collect()
    }

    /// 去空白并转小写后的哈希前缀列表；非十六进制保留原样以匹配不到任何提交。
    pub fn effective_hash_prefixes(&self) -> Vec<String> {
        trimmed_non_empty(&self.hash_prefixes)
            .map(str::to_lowercase)
            .collect()
    }

    /// 在 `Basic` / `Extended` 模式下校验说明、作者与提交人条件能否编译；`Fixed` / `Perl` 始终返回 `false`。
    pub fn has_invalid_pattern(&self) -> bool {
        let extended = match self.pattern_type {
            HistoryPatternType::Basic => false,
            HistoryPatternType::Extended => true,
            HistoryPatternType::Fixed | HistoryPatternType::Perl => return false,
        };

        self.pattern_texts()
            .any(|text| !accepts_posix_regex(text, extended))
    }

    /// 两个查询交给 Git 的参数是否一致。
    pub fn has_same_results(&self, other: &Self) -> bool {
        self.order.arguments() == other.order.arguments()
            && self.filter_arguments() == other.filter_arguments()
            && self.effective_paths() == other.effective_paths()
            && self.effective_hash_prefixes() == other.effective_hash_prefixes()
    }

    /// 遍历全部生效的说明、作者与提交人模式文本。
    fn pattern_texts(&self) -> impl Iterator<Item = &str> {
        trimmed_non_empty(&self.messages)
            .chain(trimmed_non_empty(&self.authors))
            .chain(trimmed_non_empty(&self.committers))
    }
}

/// 读取仓库生效配置下 `git log` 匹配说明、作者与提交人的正则写法。
///
/// 与 Git 规则一致：`grep.patternType` 为 `basic`/`extended`/`fixed`/`perl` 时直接采用；
/// 为 `default`、缺失或无效时，`grep.extendedRegexp` 为真取 `Extended`，否则取 `Basic`。
pub async fn resolve_pattern_type(
    runner: &GitRunner,
    cancel: CancelToken,
) -> Result<HistoryPatternType, HistoryError> {
    let pattern = r"^grep\.(patterntype|extendedregexp)$";

    let args = vec![
        "config".to_owned(),
        "-z".to_owned(),
        "--type=bool-or-str".to_owned(),
        "--get-regexp".to_owned(),
        pattern.to_owned(),
    ];

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 1],
        ..GitExecutionOptions::default()
    };

    let result = runner.execute(&args, None, &options, None, cancel).await?;

    let values = parse_config_records_matching(
        &result.stdout,
        |key| key == "grep.patterntype" || key == "grep.extendedregexp",
        "grep config",
    )
    .map_err(map_configuration_error)?;

    if let Some(Some(configured)) = values.get("grep.patterntype")
        && let Some(pattern_type) = HistoryPatternType::parse(configured)
    {
        return Ok(pattern_type);
    }

    let extended = values
        .get("grep.extendedregexp")
        .is_some_and(|value| parse_config_boolean(value.as_deref()));

    Ok(if extended {
        HistoryPatternType::Extended
    } else {
        HistoryPatternType::Basic
    })
}

/// 将 Perl 正则交给仓库所在机器上的 Git 编译校验；若 Git 本身不支持 PCRE，则原样抛出 Git 错误。
pub async fn perl_patterns_compile(
    runner: &GitRunner,
    query: &HistoryQuerySpec,
    cancel: CancelToken,
) -> Result<bool, HistoryError> {
    let mut check_args = vec!["rev-list".to_owned(), "--stdin".to_owned()];
    check_args.extend(query.filter_arguments());

    let options = GitExecutionOptions {
        accepted_exit_codes: vec![0, 128],
        ..GitExecutionOptions::default()
    };

    // 空的根集合只编译条件、不遍历提交。
    let check = runner
        .execute(&check_args, None, &options, None, cancel.clone())
        .await?;

    if check.exit_code() == Some(0) {
        return Ok(true);
    }

    // 一个必定合法的条件也编译不了，说明失败源于 Git 缺少 PCRE 支持而非条件写法，抛出 Git 错误原文。
    let probe_args = vec![
        "rev-list".to_owned(),
        "--stdin".to_owned(),
        "-i".to_owned(),
        "--perl-regexp".to_owned(),
        "--grep=.".to_owned(),
    ];

    runner.run(&probe_args, None, cancel).await?;
    Ok(false)
}

/// 按仓库生效的配置定下搜索条件写法；没有正则条件时不读配置，条件编译不了时返回 `Ok(None)`。
pub async fn resolve_query(
    runner: &GitRunner,
    query: &HistoryQuerySpec,
    cancel: CancelToken,
) -> Result<Option<HistoryQuerySpec>, HistoryError> {
    if !query.has_pattern_conditions() {
        return Ok(Some(query.clone()));
    }

    let mut resolved = query.clone();
    resolved.pattern_type = resolve_pattern_type(runner, cancel.clone()).await?;

    if resolved.pattern_type != HistoryPatternType::Perl {
        return Ok((!resolved.has_invalid_pattern()).then_some(resolved));
    }

    if perl_patterns_compile(runner, &resolved, cancel).await? {
        Ok(Some(resolved))
    } else {
        Ok(None)
    }
}

/// 过滤并裁剪字符串切片中的首尾空白。
fn trimmed_non_empty(items: &[String]) -> impl Iterator<Item = &str> {
    items
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
}

/// 将配置模块解析错误映射为历史模块错误。
fn map_configuration_error(error: ConfigurationError) -> HistoryError {
    match error {
        ConfigurationError::MalformedOutput { context } => HistoryError::MalformedOutput(context),
        ConfigurationError::Execution(exec_error) => HistoryError::from(exec_error),
        ConfigurationError::File(_) => HistoryError::MalformedOutput("grep config".to_owned()),
    }
}
