//! SSH 配置文件（`~/.ssh/config`）的逐行解析、主机别名增删改、原子读写与状态管理。

use std::collections::HashMap;
use std::fmt;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use unicode_general_category::{GeneralCategory, get_general_category};

use crate::files::strip_windows_verbatim_prefix;
use crate::foundation::random_bytes;

use super::is_connectable_host_alias;

/// 新建选项行时使用的默认四空格缩进。
const DEFAULT_INDENTATION: &str = "    ";

/// 解析 `write_to_path` 目标符号链接时允许的最大跳转层数。
const MAX_SYMLINK_HOPS: usize = 40;

/// 生成原子写入临时文件时的最大重试次数。
const MAX_TEMP_FILE_ATTEMPTS: usize = 16;

/// SSH 配置文件所在目录的跨实例写锁文件名。
const SSH_CONFIG_LOCK_FILE_NAME: &str = ".spooky-ssh-config.lock";

/// 带原文基准校验的 SSH 配置文件原子写出结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshConfigWriteOutcome {
    /// 目标文件在锁内校验与预期原文一致，并已原子写出新内容。
    Written,

    /// 目标文件在锁内已被外部修改，返回最新读回的配置文件内容。
    Changed(SshConfigFile),
}

/// SSH 配置文件中一条配置行的单个参数：去掉引号与转义后的值，以及它在原行中的 UTF-8 字节范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigArgument {
    /// 去掉引号与转义之后的实际参数值。
    pub value: String,

    /// 参数在原始配置行中的 UTF-8 字节范围，包含外部引号与内部转义字符。
    pub byte_range: Range<usize>,
}

/// SSH 配置文件中的一条有效配置：小写关键字与按顺序解析出的参数列表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigLine {
    /// 小写化后的配置关键字。
    pub keyword: String,

    /// 依次解析得到的各个参数。
    pub arguments: Vec<SshConfigArgument>,
}

impl SshConfigLine {
    /// 按 OpenSSH 配置语法解析单行内容；空行、纯注释或带双引号但未闭合的关键字返回 `None`。
    pub fn parse(line: &str) -> Option<Self> {
        // 去掉行尾空白与换页符，避免被归入最后一个参数
        let mut end = line.len();

        while let Some(ch) = line[..end].chars().next_back() {
            if is_trailing_char(ch) {
                end -= ch.len_utf8();
            } else {
                break;
            }
        }

        let mut index = skip_chars(line, 0, end, is_keyword_whitespace);

        if index >= end || line[index..].starts_with('#') {
            return None;
        }

        let raw_keyword = parse_keyword(line, &mut index, end)?;
        let keyword = raw_keyword.to_lowercase();

        // 关键字之后可出现空白，中间允许夹带一个等号
        index = skip_chars(line, index, end, is_keyword_whitespace);

        if index < end && line[index..].starts_with('=') {
            index = skip_chars(line, index + 1, end, is_keyword_whitespace);
        }

        let mut arguments = Vec::new();

        while let Some(argument) = parse_argument(line, &mut index, end) {
            arguments.push(argument);
        }

        Some(Self { keyword, arguments })
    }
}

/// SSH 主机别名的可校验字段标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SshHostField {
    /// `Host` 行中的别名名称。
    Alias,

    /// `HostName` 配置项。
    HostName,

    /// `User` 配置项。
    User,

    /// `Port` 配置项。
    Port,

    /// `IdentityFile` 配置项。
    IdentityFile,
}

/// SSH 配置中的单个主机别名条目：`Host` 名称与对应的地址、用户名、端口及私钥路径。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshHostAlias {
    /// `Host` 行中的别名名称。
    pub alias: String,

    /// `HostName` 的值；为空表示段内未配置该项。
    pub host_name: String,

    /// `User` 的值；为空表示段内未配置该项。
    pub user: String,

    /// `Port` 的值；为空表示段内未配置该项。
    pub port: String,

    /// `IdentityFile` 的值；为空表示段内未配置该项。
    pub identity_file: String,
}

impl SshHostAlias {
    /// 以指定别名创建其余选项为空的条目。
    pub fn new(alias: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
            ..Self::default()
        }
    }

    /// 判断 `Host` 名称是否包含通配符 `*`、`?` 或排除前缀 `!`。
    pub fn is_pattern(name: &str) -> bool {
        name.starts_with('!') || name.contains('*') || name.contains('?')
    }

    /// 判断字符串中是否包含换行、制表符等 Unicode 控制字符。
    pub fn has_control_character(value: &str) -> bool {
        value
            .chars()
            .any(|ch| get_general_category(ch) == GeneralCategory::Control)
    }

    /// 返回第一个不满足写回配置要求的字段；全部合法时返回 `None`。
    pub fn invalid_field(&self) -> Option<SshHostField> {
        if !is_connectable_host_alias(&self.alias)
            || Self::is_pattern(&self.alias)
            || Self::has_control_character(&self.alias)
        {
            return Some(SshHostField::Alias);
        }

        if self.host_name.chars().any(char::is_whitespace)
            || Self::has_control_character(&self.host_name)
        {
            return Some(SshHostField::HostName);
        }

        if self.user.chars().any(char::is_whitespace) || Self::has_control_character(&self.user) {
            return Some(SshHostField::User);
        }

        if !self.port.is_empty() && !is_valid_port(&self.port) {
            return Some(SshHostField::Port);
        }

        if Self::has_control_character(&self.identity_file) {
            return Some(SshHostField::IdentityFile);
        }

        None
    }
}

/// 读写 SSH 配置文件时返回的脱敏 I/O 错误，绝不包含路径、主机名或配置原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshConfigIoError {
    /// 文件内容不是有效的 UTF-8 文本。
    InvalidUtf8,

    /// 文件系统读写或权限操作失败，仅保留脱敏后的系统错误描述。
    Io(String),
}

impl fmt::Display for SshConfigIoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => formatter.write_str("file is not valid UTF-8"),

            Self::Io(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SshConfigIoError {}

/// SSH 配置文件的全文容器，支持按最小变更原则列出、查重、添加、修改与删除单主机段。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshConfigFile {
    /// 配置文件完整 UTF-8 原文。
    text: String,
}

impl SshConfigFile {
    /// 以指定全文构造配置实例。
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }

    /// 返回当前配置文件的完整原文。
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 列出可由设置界面管理的主机别名：仅包含单名称、非模式的 `Host` 段，并保留文件顺序。
    pub fn aliases(&self) -> Vec<SshHostAlias> {
        let mut result = Vec::new();
        let mut current: Option<(SshHostAlias, [bool; 4])> = None;

        for line in self.text.split('\n') {
            let Some(parsed) = SshConfigLine::parse(line) else {
                continue;
            };

            if parsed.keyword == "host" {
                if let Some((alias, _)) = current.take() {
                    result.push(alias);
                }

                if parsed.arguments.len() == 1
                    && !SshHostAlias::is_pattern(&parsed.arguments[0].value)
                {
                    let name = parsed.arguments[0].value.clone();
                    current = Some((SshHostAlias::new(name), [false; 4]));
                }

                continue;
            }

            if parsed.keyword == "match" {
                if let Some((alias, _)) = current.take() {
                    result.push(alias);
                }

                continue;
            }

            if let Some((alias, seen)) = current.as_mut()
                && !parsed.arguments.is_empty()
            {
                let slot = match parsed.keyword.as_str() {
                    "hostname" => Some((0, &mut alias.host_name)),
                    "user" => Some((1, &mut alias.user)),
                    "port" => Some((2, &mut alias.port)),
                    "identityfile" => Some((3, &mut alias.identity_file)),
                    _ => None,
                };

                // 同名配置行只采纳第一次出现，哪怕首行值被引号包成空串也不被后续行覆盖
                if let Some((idx, field)) = slot
                    && !seen[idx]
                {
                    seen[idx] = true;
                    *field = parsed.arguments[0].value.clone();
                }
            }
        }

        if let Some((alias, _)) = current {
            result.push(alias);
        }

        result
    }

    /// 判断是否存在使用了指定名称的 `Host` 行（含多主机共用行），可跳过正在编辑的段索引。
    pub fn contains_host(&self, name: &str, except: Option<usize>) -> bool {
        let mut manageable_ordinal: usize = 0;

        for line in self.text.split('\n') {
            let Some(parsed) = SshConfigLine::parse(line) else {
                continue;
            };

            if parsed.keyword != "host" {
                continue;
            }

            let is_manageable = parsed.arguments.len() == 1
                && !SshHostAlias::is_pattern(&parsed.arguments[0].value);

            let skipped = is_manageable && except == Some(manageable_ordinal);

            if is_manageable {
                manageable_ordinal += 1;
            }

            if !skipped && parsed.arguments.iter().any(|arg| arg.value == name) {
                return true;
            }
        }

        false
    }

    /// 添加新的单主机段，插入在首个通用段（含紧贴注释）之前或文件末尾，返回新条目在 `aliases` 中的索引。
    pub fn add(&mut self, alias: &SshHostAlias) -> usize {
        let mut lines = split_lines(&self.text);

        // 末项为空表示原文以换行结尾，追加时从末项位置插入以保持唯一末尾换行
        let end = if lines.last().is_some_and(String::is_empty) {
            lines.len() - 1
        } else {
            lines.len()
        };

        let mut position = end;

        if let Some(general_index) = lines.iter().position(|line| is_general_block_start(line)) {
            position = general_index;

            while position > 0 && is_comment_line(&lines[position - 1]) {
                position -= 1;
            }
        }

        let mut block = Vec::with_capacity(6);
        block.push(format!("Host {}", format_argument(&alias.alias)));

        for option in ConfigOption::ALL {
            let value = option.field(alias);

            if !value.is_empty() {
                block.push(format!(
                    "{DEFAULT_INDENTATION}{} {}",
                    option.name(),
                    format_argument(value)
                ));
            }
        }

        let host_line_index = if position > 0 && !is_blank_line(&lines[position - 1]) {
            block.insert(0, String::new());
            position + 1
        } else {
            position
        };

        // 后方仍有内容，或当前追加到无结尾换行的末尾时，补齐一个空行 / 结尾换行
        if position < end || position == lines.len() {
            block.push(String::new());
        }

        lines.splice(position..position, block);
        self.text = lines.join("\n");

        collect_blocks(&lines)
            .iter()
            .position(|block| block.host == host_line_index)
            .unwrap_or(0)
    }

    /// 就地替换指定索引的别名及其选项，仅修改值发生变化的字段并保持其余缩进、注释与未知选项不变。
    pub fn replace(&mut self, index: usize, alias: &SshHostAlias) {
        let mut lines = split_lines(&self.text);
        let blocks = collect_blocks(&lines);

        let Some(block) = blocks.get(index) else {
            return;
        };

        let host = block.host;
        lines[host] = replace_first_argument(&lines[host], &alias.alias);

        for option in ConfigOption::ALL {
            let value = option.field(alias);
            set_option_value(option, value, host, &mut lines);
        }

        self.text = lines.join("\n");
    }

    /// 删除指定索引的主机段（从 `Host` 行到最后一条配置，含段内注释）并折叠连续空行。
    pub fn remove(&mut self, index: usize) {
        let mut lines = split_lines(&self.text);
        let blocks = collect_blocks(&lines);

        let Some(block) = blocks.get(index) else {
            return;
        };

        let host = block.host;

        let last = block
            .body
            .clone()
            .rfind(|&idx| SshConfigLine::parse(&lines[idx]).is_some())
            .unwrap_or(host);

        lines.drain(host..=last);

        // 删除后若前后皆为空行，或空行位于文件开头，则收拢多余空行
        while host < lines.len()
            && is_blank_line(&lines[host])
            && (host == 0 || is_blank_line(&lines[host - 1]))
        {
            lines.remove(host);
        }

        self.text = lines.join("\n");
    }

    /// 从指定路径读取配置文件；文件不存在时返回空配置，非 UTF-8 文本返回 `InvalidUtf8`。
    pub fn read_from_path(path: &Path) -> Result<Self, SshConfigIoError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,

            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),

            Err(err) => return Err(sanitize_io_error(err)),
        };

        let text = String::from_utf8(bytes).map_err(|_| SshConfigIoError::InvalidUtf8)?;
        Ok(Self::new(text))
    }

    /// 原子写出配置到指定路径：解析符号链接至最终目标，按需创建 `0o700` 父目录并写入同卷临时文件后替换。
    pub fn write_to_path(&self, path: &Path) -> Result<(), SshConfigIoError> {
        let target = resolve_target_path(path)?;
        self.write_resolved_target(&target)
    }

    /// 在目标父目录排他锁保护下复核当前磁盘全文与 `expected_text` 一致后再原子替换，消除检查与写盘之间的并发覆盖窗口。
    pub fn write_to_path_if_unchanged(
        &self,
        path: &Path,
        expected_text: &str,
    ) -> Result<SshConfigWriteOutcome, SshConfigIoError> {
        let target = resolve_target_path(path)?;

        let parent = target
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        with_ssh_config_dir_lock(parent, || {
            let current = Self::read_from_path(&target)?;

            if current.text() != expected_text {
                return Ok(SshConfigWriteOutcome::Changed(current));
            }

            self.write_resolved_target(&target)?;
            Ok(SshConfigWriteOutcome::Written)
        })?
    }

    /// 将配置原子写出到已解析符号链接的最终目标路径。
    fn write_resolved_target(&self, target: &Path) -> Result<(), SshConfigIoError> {
        let existing_mode = read_existing_mode(target)?;

        if let Some(parent) = target.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            create_missing_parent_dirs(parent)?;
        }

        let parent = target
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        let (mut temp_file, mut guard) = create_temp_file_in(parent)?;

        temp_file
            .write_all(self.text.as_bytes())
            .map_err(sanitize_io_error)?;

        temp_file.flush().map_err(sanitize_io_error)?;

        // Windows 下必须在重命名前关闭文件句柄，避免触发独占占用错误
        drop(temp_file);

        apply_target_permissions(guard.path(), existing_mode)?;
        fs::rename(guard.path(), target).map_err(sanitize_io_error)?;

        guard.disarm();
        Ok(())
    }
}

/// SSH Hosts 管理状态机的读写失败原因，与 Swift `SSHHostsModel.Failure` 语义一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshHostsFailure {
    /// 读取配置文件失败，附带脱敏后的错误描述。
    Read(String),

    /// 写出配置文件失败，附带脱敏后的错误描述。
    Write(String),

    /// 写入前检测到磁盘文件已被外部修改，本次变更已放弃。
    Changed,
}

/// 管理 SSH 配置文件内存快照、选中索引、并发修改校验与读写失败状态的跨平台状态机。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostsState {
    /// 目标配置文件路径。
    path: PathBuf,

    /// 最近一次成功读取或写出的配置快照。
    file: SshConfigFile,

    /// 当前列表选中的别名索引。
    selection: Option<usize>,

    /// 最近一次操作记录的失败原因；成功读写后清空。
    failure: Option<SshHostsFailure>,
}

impl SshHostsState {
    /// 基于指定配置文件路径构造空状态，不立即读取磁盘。
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            file: SshConfigFile::default(),
            selection: None,
            failure: None,
        }
    }

    /// 返回当前关联的配置文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 返回最近一次成功读取或写出的配置快照。
    pub fn file(&self) -> &SshConfigFile {
        &self.file
    }

    /// 返回当前选中的别名索引。
    pub fn selection(&self) -> Option<usize> {
        self.selection
    }

    /// 更新当前选中的别名索引。
    pub fn set_selection(&mut self, selection: Option<usize>) {
        self.selection = selection;
    }

    /// 返回最近一次操作的失败原因（若有）。
    pub fn failure(&self) -> Option<&SshHostsFailure> {
        self.failure.as_ref()
    }

    /// 从磁盘重新加载配置；内容变化时作废当前选中索引，读取失败时保留旧快照并记录原因。
    pub fn reload(&mut self) {
        match SshConfigFile::read_from_path(&self.path) {
            Ok(read) => {
                if read != self.file {
                    self.selection = None;
                }

                self.file = read;
                self.failure = None;
            }

            Err(err) => {
                self.failure = Some(SshHostsFailure::Read(err.to_string()));
            }
        }
    }

    /// 在写入前重新加载磁盘内容并核对是否仍等于修改所依据的 `listed_text`。
    pub fn prepare_save(&mut self, listed_text: &str) -> bool {
        self.reload();

        if self.failure.is_some() {
            return false;
        }

        if self.file.text() != listed_text {
            self.failure = Some(SshHostsFailure::Changed);
            return false;
        }

        true
    }

    /// 在目标父目录排他锁内复核原文基准后将编辑后的配置原子写入磁盘；
    /// 磁盘已被并发修改时同步最新快照、取消选中并记录 `Changed`，写入失败时保留原快照。
    pub fn commit_write(&mut self, edited: SshConfigFile) -> bool {
        match edited.write_to_path_if_unchanged(&self.path, self.file.text()) {
            Ok(SshConfigWriteOutcome::Written) => {
                self.file = edited;
                self.failure = None;
                true
            }

            Ok(SshConfigWriteOutcome::Changed(current)) => {
                self.file = current;
                self.selection = None;
                self.failure = Some(SshHostsFailure::Changed);
                false
            }

            Err(err) => {
                self.failure = Some(SshHostsFailure::Write(err.to_string()));
                false
            }
        }
    }

    /// 以 `listed_text` 校验外部并发修改后应用 `change` 并提交写入。
    pub fn save_with(
        &mut self,
        listed_text: &str,
        change: impl FnOnce(&mut SshConfigFile),
    ) -> bool {
        if !self.prepare_save(listed_text) {
            return false;
        }

        let mut edited = self.file.clone();
        change(&mut edited);
        self.commit_write(edited)
    }
}

/// 界面管理的四个固定配置选项，按插入与展示顺序排列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigOption {
    /// `HostName` 选项。
    HostName,

    /// `User` 选项。
    User,

    /// `Port` 选项。
    Port,

    /// `IdentityFile` 选项。
    IdentityFile,
}

impl ConfigOption {
    /// 全部受管选项的固定顺序。
    const ALL: [Self; 4] = [Self::HostName, Self::User, Self::Port, Self::IdentityFile];

    /// 返回写入配置文件时使用的标准大小写关键字。
    const fn name(self) -> &'static str {
        match self {
            Self::HostName => "HostName",
            Self::User => "User",
            Self::Port => "Port",
            Self::IdentityFile => "IdentityFile",
        }
    }

    /// 返回解析配置行时用于对比的小写关键字。
    const fn lowercase_name(self) -> &'static str {
        match self {
            Self::HostName => "hostname",
            Self::User => "user",
            Self::Port => "port",
            Self::IdentityFile => "identityfile",
        }
    }

    /// 读取条目中对应字段的字符串切片。
    fn field(self, alias: &SshHostAlias) -> &str {
        match self {
            Self::HostName => &alias.host_name,
            Self::User => &alias.user,
            Self::Port => &alias.port,
            Self::IdentityFile => &alias.identity_file,
        }
    }
}

/// 单个可管理的 `Host` 段在行切片中的定位信息。
struct HostBlock {
    /// `Host` 行所在行号。
    host: usize,

    /// 属于该段的后续行范围，到下一个 `Host` 或 `Match` 行为止。
    body: Range<usize>,
}

/// 临时文件析构清理守卫：在写入或替换中途失败时尽量删掉残留临时文件。
struct TempFileGuard {
    /// 临时文件路径。
    path: PathBuf,

    /// 是否仍需在析构时删除临时文件。
    active: bool,
}

impl TempFileGuard {
    /// 返回受守卫管理的临时文件路径。
    fn path(&self) -> &Path {
        &self.path
    }

    /// 在成功重命名替换目标后解除删除守卫。
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 判断字符是否属于关键字前后可跳过的空白字符。
fn is_keyword_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

/// 判断字符是否属于行尾应忽略的空白或换页符。
fn is_trailing_char(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n' | '\u{0C}')
}

/// 判断字符是否属于参数间的空格或制表符分隔。
fn is_argument_separator(ch: char) -> bool {
    matches!(ch, ' ' | '\t')
}

/// 从 `start` 起跳过满足 `predicate` 的字符，返回在 `end` 以内第一个不满足条件的字节位置。
fn skip_chars(line: &str, start: usize, end: usize, predicate: fn(char) -> bool) -> usize {
    let mut index = start;

    while index < end {
        let Some(ch) = line[index..end].chars().next() else {
            break;
        };

        if !predicate(ch) {
            break;
        }

        index += ch.len_utf8();
    }

    index
}

/// 从 `index` 处读取配置关键字并推进游标；带双引号关键字未闭合时返回 `None`。
fn parse_keyword<'a>(line: &'a str, index: &mut usize, end: usize) -> Option<&'a str> {
    if line[*index..end].starts_with('"') {
        let start = *index + 1;
        let close_rel = line[start..end].find('"')?;
        let close = start + close_rel;
        *index = close + 1;
        return Some(&line[start..close]);
    }

    let start = *index;

    while *index < end {
        let Some(ch) = line[*index..end].chars().next() else {
            break;
        };

        if is_keyword_whitespace(ch) || ch == '=' {
            break;
        }

        *index += ch.len_utf8();
    }

    Some(&line[start..*index])
}

/// 从 `index` 处读取下一个配置参数并推进游标；抵达行尾或遇到未引用的 `#` 注释时返回 `None`。
fn parse_argument(line: &str, index: &mut usize, end: usize) -> Option<SshConfigArgument> {
    *index = skip_chars(line, *index, end, is_argument_separator);

    if *index >= end || line[*index..].starts_with('#') {
        return None;
    }

    let start = *index;
    let mut value = String::new();
    let mut quote: Option<char> = None;

    while *index < end {
        let ch = line[*index..end].chars().next()?;
        let next = *index + ch.len_utf8();

        // 转义序列中的目标字符直接写入值，反斜杠本身不保留
        if ch == '\\'
            && next < end
            && let Some(escaped) = line[next..end].chars().next()
            && is_escapable(escaped, quote.is_some())
        {
            value.push(escaped);
            *index = next + escaped.len_utf8();
            continue;
        }

        if quote.is_none() && is_argument_separator(ch) {
            break;
        }

        if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() && (ch == '"' || ch == '\'') {
            quote = Some(ch);
        } else {
            value.push(ch);
        }

        *index = next;
    }

    Some(SshConfigArgument {
        value,
        byte_range: start..*index,
    })
}

/// 判断反斜杠后的字符是否按 OpenSSH 语法构成转义。
fn is_escapable(ch: char, quoted: bool) -> bool {
    matches!(ch, '"' | '\'' | '\\') || (!quoted && ch == ' ')
}

/// 判断端口字符串是否为 `1–65535` 的纯 ASCII 十进制整数。
fn is_valid_port(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_digit())
        && value
            .parse::<u32>()
            .is_ok_and(|port| (1..=65_535).contains(&port))
}

/// 按 `\n` 切分全文各行并保留每行内可能存在的 `\r`，拼回后与原文逐字节一致。
fn split_lines(text: &str) -> Vec<String> {
    text.split('\n').map(str::to_owned).collect()
}

/// 提取所有可由设置界面管理的单主机非模式 `Host` 段。
fn collect_blocks(lines: &[String]) -> Vec<HostBlock> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let parsed = SshConfigLine::parse(line)?;

            if parsed.keyword != "host" || parsed.arguments.len() != 1 {
                return None;
            }

            let name = &parsed.arguments[0].value;

            if SshHostAlias::is_pattern(name) {
                return None;
            }

            Some(HostBlock {
                host: index,
                body: block_body_range(index, lines),
            })
        })
        .collect()
}

/// 计算 `Host` 行之后属于同一段的连续行范围。
fn block_body_range(host: usize, lines: &[String]) -> Range<usize> {
    let end = lines[(host + 1)..]
        .iter()
        .position(|line| {
            SshConfigLine::parse(line)
                .is_some_and(|parsed| parsed.keyword == "host" || parsed.keyword == "match")
        })
        .map_or(lines.len(), |offset| host + 1 + offset);

    (host + 1)..end
}

/// 判断该行是否开启了一个适用于多主机的通用段（`Match` 或带模式的 `Host`）。
fn is_general_block_start(line: &str) -> bool {
    let Some(parsed) = SshConfigLine::parse(line) else {
        return false;
    };

    parsed.keyword == "match"
        || (parsed.keyword == "host"
            && parsed
                .arguments
                .iter()
                .any(|arg| SshHostAlias::is_pattern(&arg.value)))
}

/// 在段体范围内查找第一条带参数的指定选项行号。
fn find_option_line(option: ConfigOption, body: Range<usize>, lines: &[String]) -> Option<usize> {
    body.into_iter().find(|&index| {
        SshConfigLine::parse(&lines[index]).is_some_and(|parsed| {
            parsed.keyword == option.lowercase_name() && !parsed.arguments.is_empty()
        })
    })
}

/// 更新或插入指定主机段内的选项行；当新值为空时删除既有行。
fn set_option_value(option: ConfigOption, value: &str, host: usize, lines: &mut Vec<String>) {
    let body = block_body_range(host, lines);
    let existing = find_option_line(option, body.clone(), lines);

    if value.is_empty() {
        if let Some(existing_index) = existing {
            lines.remove(existing_index);
        }

        return;
    }

    if let Some(existing_index) = existing {
        lines[existing_index] = replace_first_argument(&lines[existing_index], value);
        return;
    }

    // 紧随排在前面的已有选项插入；段内尚无受管选项时紧随 Host 行
    let anchor = ConfigOption::ALL
        .iter()
        .take_while(|&&candidate| candidate != option)
        .filter_map(|&candidate| find_option_line(candidate, body.clone(), lines))
        .max()
        .unwrap_or(host);

    let indentation = body
        .into_iter()
        .find(|&index| SshConfigLine::parse(&lines[index]).is_some())
        .map(|index| {
            lines[index]
                .chars()
                .take_while(|&ch| ch == ' ' || ch == '\t')
                .collect::<String>()
        })
        .unwrap_or_else(|| DEFAULT_INDENTATION.to_owned());

    lines.insert(
        anchor + 1,
        format!("{indentation}{} {}", option.name(), format_argument(value)),
    );
}

/// 将配置行的第一个参数就地替换为新值，保持行内其余格式、等号与注释不变。
fn replace_first_argument(line: &str, value: &str) -> String {
    let Some(parsed) = SshConfigLine::parse(line) else {
        return line.to_owned();
    };

    let Some(argument) = parsed.arguments.first() else {
        return line.to_owned();
    };

    if argument.value == value {
        return line.to_owned();
    }

    let formatted = format_argument(value);
    let mut updated =
        String::with_capacity(line.len() - argument.byte_range.len() + formatted.len());
    updated.push_str(&line[..argument.byte_range.start]);
    updated.push_str(&formatted);
    updated.push_str(&line[argument.byte_range.end..]);
    updated
}

/// 按需为含空白、引号、反斜杠、`#` 或 `=` 的参数添加双引号并转义内部反斜杠与双引号。
fn format_argument(value: &str) -> String {
    if !value
        .chars()
        .any(|ch| matches!(ch, ' ' | '\t' | '"' | '\'' | '\\' | '#' | '='))
    {
        return value.to_owned();
    }

    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// 判断该行跳过前导空白后是否为 `#` 注释行。
fn is_comment_line(line: &str) -> bool {
    line.trim_start_matches(char::is_whitespace)
        .starts_with('#')
}

/// 判断该行是否仅包含空白字符。
fn is_blank_line(line: &str) -> bool {
    line.chars().all(char::is_whitespace)
}

/// 将 `std::io::Error` 脱敏为绝不含路径、主机名与配置内容的错误描述。
fn sanitize_io_error(error: io::Error) -> SshConfigIoError {
    if let Some(code) = error.raw_os_error() {
        return SshConfigIoError::Io(io::Error::from_raw_os_error(code).to_string());
    }

    SshConfigIoError::Io(error.kind().to_string())
}

/// 跟踪最多 40 跳符号链接（含目标尚不存在的悬空链接与目录链接），返回待替换的最终目标路径。
fn resolve_target_path(path: &Path) -> Result<PathBuf, SshConfigIoError> {
    let original_had_verbatim = path.to_string_lossy().starts_with(r"\\?\");

    let mut current = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(sanitize_io_error)?
            .join(path)
    };

    for hops in 0..=MAX_SYMLINK_HOPS {
        let mut next_target: Option<PathBuf> = None;

        {
            let components: Vec<Component<'_>> = current.components().collect();

            for split_idx in (1..=components.len()).rev() {
                let prefix: PathBuf = components[..split_idx].iter().collect();

                let Ok(canonical_prefix) = fs::canonicalize(&prefix) else {
                    continue;
                };

                let base = maybe_strip_verbatim(&canonical_prefix, original_had_verbatim);

                if split_idx == components.len() {
                    return Ok(base);
                }

                if let Component::Normal(segment) = components[split_idx] {
                    let candidate = canonical_prefix.join(segment);

                    match fs::symlink_metadata(&candidate) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            if hops == MAX_SYMLINK_HOPS {
                                return Err(SshConfigIoError::Io(
                                    "too many levels of symbolic links".to_owned(),
                                ));
                            }

                            let link_target =
                                fs::read_link(&candidate).map_err(sanitize_io_error)?;

                            let mut next_path = if link_target.is_absolute() {
                                link_target
                            } else {
                                canonical_prefix.join(link_target)
                            };

                            for remaining in &components[(split_idx + 1)..] {
                                next_path.push(remaining.as_os_str());
                            }

                            next_target = Some(next_path);
                            break;
                        }

                        Ok(_) => {}

                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}

                        Err(err) => return Err(sanitize_io_error(err)),
                    }
                }

                return Ok(append_and_clean(base, &components[split_idx..]));
            }

            if next_target.is_none() {
                return Ok(append_and_clean(PathBuf::new(), &components));
            }
        }

        if let Some(next_path) = next_target {
            current = next_path;
        }
    }

    Err(SshConfigIoError::Io(
        "too many levels of symbolic links".to_owned(),
    ))
}

/// 在 Windows 上当调用方未传入逐字前缀时剥离 `canonicalize` 附加的 `\\?\` 前缀。
fn maybe_strip_verbatim(path: &Path, preserve_verbatim: bool) -> PathBuf {
    if preserve_verbatim {
        path.to_path_buf()
    } else {
        strip_windows_verbatim_prefix(path)
    }
}

/// 将剩余路径分量拼接到已规范化前缀之后，并按词法消解 `.` 与 `..`。
fn append_and_clean(mut base: PathBuf, remainder: &[Component<'_>]) -> PathBuf {
    for component in remainder {
        match component {
            Component::CurDir => {}

            Component::ParentDir => {
                base.pop();
            }

            Component::Normal(segment) => {
                base.push(segment);
            }

            Component::RootDir | Component::Prefix(_) => {
                base.push(component.as_os_str());
            }
        }
    }

    base
}

/// 读取已存在目标文件的权限位；目标尚不存在时返回 `None`。
#[cfg(unix)]
fn read_existing_mode(target: &Path) -> Result<Option<u32>, SshConfigIoError> {
    use std::os::unix::fs::PermissionsExt;

    match fs::symlink_metadata(target) {
        Ok(meta) => Ok(Some(meta.permissions().mode() & 0o7777)),

        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),

        Err(err) => Err(sanitize_io_error(err)),
    }
}

/// 非 Unix 平台不读取 POSIX 权限位。
#[cfg(not(unix))]
fn read_existing_mode(_target: &Path) -> Result<Option<u32>, SshConfigIoError> {
    Ok(None)
}

/// 仅对新创建的缺失父目录设置 `0o700` 权限，绝不改动如 `/tmp` 等既有目录的权限。
#[cfg(unix)]
fn create_missing_parent_dirs(parent: &Path) -> Result<(), SshConfigIoError> {
    use std::os::unix::fs::PermissionsExt;

    let mut missing = Vec::new();
    let mut cursor = Some(parent);

    while let Some(dir) = cursor {
        if dir.as_os_str().is_empty() {
            break;
        }

        match fs::symlink_metadata(dir) {
            Ok(_) => break,

            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(dir.to_path_buf());
                cursor = dir.parent();
            }

            Err(err) => return Err(sanitize_io_error(err)),
        }
    }

    for dir in missing.into_iter().rev() {
        match fs::create_dir(&dir) {
            Ok(()) => {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                    .map_err(sanitize_io_error)?;
            }

            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,

            Err(err) => return Err(sanitize_io_error(err)),
        }
    }

    Ok(())
}

/// 非 Unix 平台递归创建缺失父目录并沿用系统默认 ACL。
#[cfg(not(unix))]
fn create_missing_parent_dirs(parent: &Path) -> Result<(), SshConfigIoError> {
    fs::create_dir_all(parent).map_err(sanitize_io_error)
}

/// 在目标同目录中以 `create_new(true)` 独占创建临时文件，并挂载失败清理守卫。
fn create_temp_file_in(parent: &Path) -> Result<(fs::File, TempFileGuard), SshConfigIoError> {
    for _ in 0..MAX_TEMP_FILE_ATTEMPTS {
        let suffix = random_hex_16()?;
        let candidate = parent.join(format!(".spooky-ssh-config-{suffix}"));

        let mut options = OpenOptions::new();
        options.write(true).create_new(true);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }

        match options.open(&candidate) {
            Ok(file) => {
                let guard = TempFileGuard {
                    path: candidate,
                    active: true,
                };

                return Ok((file, guard));
            }

            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,

            Err(err) => return Err(sanitize_io_error(err)),
        }
    }

    Err(SshConfigIoError::Io(
        "failed to allocate unique temporary file".to_owned(),
    ))
}

/// 生成 16 位小写十六进制随机后缀。
fn random_hex_16() -> Result<String, SshConfigIoError> {
    let bytes = random_bytes(8).map_err(|err| SshConfigIoError::Io(err.to_string()))?;
    let mut hex = String::with_capacity(bytes.len() * 2);

    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }

    Ok(hex)
}

/// Unix 下将临时文件权限设为原有权限位或 `0o600`，再原子替换目标。
#[cfg(unix)]
fn apply_target_permissions(
    temp_path: &Path,
    existing_mode: Option<u32>,
) -> Result<(), SshConfigIoError> {
    use std::os::unix::fs::PermissionsExt;

    let mode = existing_mode.unwrap_or(0o600);

    fs::set_permissions(temp_path, fs::Permissions::from_mode(mode)).map_err(sanitize_io_error)
}

/// 非 Unix 平台无需设置 POSIX 权限位。
#[cfg(not(unix))]
fn apply_target_permissions(
    _temp_path: &Path,
    _existing_mode: Option<u32>,
) -> Result<(), SshConfigIoError> {
    Ok(())
}

/// 进程内按规范目录路径索引的 SSH 配置目录互斥锁表。
fn ssh_config_dir_locks() -> &'static Mutex<HashMap<PathBuf, Weak<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 在目标父目录的进程内互斥锁与 OS 排他文件锁保护下执行 SSH 配置复核与原子替换。
fn with_ssh_config_dir_lock<T>(
    parent: &Path,
    action: impl FnOnce() -> T,
) -> Result<T, SshConfigIoError> {
    if !parent.as_os_str().is_empty() {
        create_missing_parent_dirs(parent)?;
    }

    let canonical = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());

    let dir_mutex = {
        let mut table = ssh_config_dir_locks()
            .lock()
            .expect("ssh config dir lock table poisoned");

        if let Some(existing) = table.get(&canonical).and_then(Weak::upgrade) {
            existing
        } else {
            table.retain(|_, weak| weak.strong_count() > 0);
            let created = Arc::new(Mutex::new(()));
            table.insert(canonical, Arc::downgrade(&created));
            created
        }
    };

    let _process_guard = dir_mutex
        .lock()
        .expect("ssh config dir process lock poisoned");

    let lock_path = parent.join(SSH_CONFIG_LOCK_FILE_NAME);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let lock_file = options.open(&lock_path).map_err(sanitize_io_error)?;
    lock_file.lock().map_err(sanitize_io_error)?;

    // 析构守卫确保先释放 OS 文件锁，再释放进程内互斥锁。
    struct FileUnlockGuard(File);

    impl Drop for FileUnlockGuard {
        fn drop(&mut self) {
            let _ = self.0.unlock();
        }
    }

    let _file_guard = FileUnlockGuard(lock_file);
    Ok(action())
}

#[cfg(test)]
#[path = "config_file_tests.rs"]
mod config_file_tests;
