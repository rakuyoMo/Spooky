//! SSH 配置文件解析、主机别名增删改、原子读写与状态机的 UniFFI 导出层。

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use spooky_core::ssh::{
    SshConfigFile, SshConfigIoError, SshHostAlias, SshHostField, SshHostsFailure, SshHostsState,
    is_connectable_host_alias,
};

/// SSH 主机别名可校验字段的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSshHostField {
    /// `Host` 行别名名称。
    Alias,

    /// `HostName` 字段。
    HostName,

    /// `User` 字段。
    User,

    /// `Port` 字段。
    Port,

    /// `IdentityFile` 字段。
    IdentityFile,
}

impl From<SshHostField> for FfiSshHostField {
    fn from(field: SshHostField) -> Self {
        match field {
            SshHostField::Alias => Self::Alias,
            SshHostField::HostName => Self::HostName,
            SshHostField::User => Self::User,
            SshHostField::Port => Self::Port,
            SshHostField::IdentityFile => Self::IdentityFile,
        }
    }
}

/// SSH 配置中单个主机别名条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSshHostAlias {
    /// `Host` 行的名称。
    pub alias: String,

    /// 服务器地址（`HostName`）。
    pub host_name: String,

    /// 登录用户名（`User`）。
    pub user: String,

    /// SSH 端口（`Port`）。
    pub port: String,

    /// 私钥路径（`IdentityFile`）。
    pub identity_file: String,
}

impl From<SshHostAlias> for FfiSshHostAlias {
    fn from(alias: SshHostAlias) -> Self {
        Self {
            alias: alias.alias,
            host_name: alias.host_name,
            user: alias.user,
            port: alias.port,
            identity_file: alias.identity_file,
        }
    }
}

impl From<FfiSshHostAlias> for SshHostAlias {
    fn from(alias: FfiSshHostAlias) -> Self {
        Self {
            alias: alias.alias,
            host_name: alias.host_name,
            user: alias.user,
            port: alias.port,
            identity_file: alias.identity_file,
        }
    }
}

/// SSH 配置文件读写错误的 FFI 表示，绝不含文件路径、主机名或原文内容。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiSshConfigIoError {
    /// 文件不是有效的 UTF-8 文本。
    InvalidUtf8,

    /// 文件系统或权限操作失败，附带脱敏后的错误描述。
    Io {
        /// 脱敏后的错误说明。
        message: String,
    },
}

impl fmt::Display for FfiSshConfigIoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => formatter.write_str("file is not valid UTF-8"),

            Self::Io { message } => formatter.write_str(message),
        }
    }
}

impl std::error::Error for FfiSshConfigIoError {}

impl From<SshConfigIoError> for FfiSshConfigIoError {
    fn from(error: SshConfigIoError) -> Self {
        match error {
            SshConfigIoError::InvalidUtf8 => Self::InvalidUtf8,
            SshConfigIoError::Io(message) => Self::Io { message },
        }
    }
}

/// SSH Hosts 状态机失败原因的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSshHostsFailure {
    /// 读取配置文件失败。
    Read {
        /// 脱敏后的错误描述。
        message: String,
    },

    /// 写出配置文件失败。
    Write {
        /// 脱敏后的错误描述。
        message: String,
    },

    /// 磁盘文件已被外部修改，本次修改已放弃。
    Changed,
}

impl From<&SshHostsFailure> for FfiSshHostsFailure {
    fn from(failure: &SshHostsFailure) -> Self {
        match failure {
            SshHostsFailure::Read(message) => Self::Read {
                message: message.clone(),
            },

            SshHostsFailure::Write(message) => Self::Write {
                message: message.clone(),
            },

            SshHostsFailure::Changed => Self::Changed,
        }
    }
}

/// SSH Hosts 状态机当前快照的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSshHostsSnapshot {
    /// 当前配置文件全文。
    pub text: String,

    /// 当前选中的别名索引。
    pub selection: Option<u64>,

    /// 最近一次操作失败原因（若有）。
    pub failure: Option<FfiSshHostsFailure>,
}

/// 向配置文本添加主机别名后的返回结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSshConfigAddResult {
    /// 更新后的配置文件全文。
    pub text: String,

    /// 新别名在 `aliases` 中的索引。
    pub index: u64,
}

/// 保存前并发核对的结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSshPrepareSaveResult {
    /// 核对通过并允许继续提交写入时为 `true`。
    pub allowed: bool,

    /// 核对后的最新状态快照。
    pub snapshot: FfiSshHostsSnapshot,
}

/// 提交原子写入后的结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSshCommitWriteResult {
    /// 原子写入成功时为 `true`。
    pub written: bool,

    /// 写入后的最新状态快照。
    pub snapshot: FfiSshHostsSnapshot,
}

/// 跨 FFI 共享的 SSH Hosts 有状态模型对象，内部经互斥锁保护状态一致性。
#[derive(uniffi::Object)]
pub struct FfiSshHostsModel {
    /// 线程安全的 Rust 核心状态机。
    inner: Mutex<SshHostsState>,
}

#[uniffi::export]
impl FfiSshHostsModel {
    /// 基于指定配置文件路径创建状态机实例，初始为空状态且不自动读盘。
    #[uniffi::constructor]
    pub fn new(path: String) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(SshHostsState::new(path)),
        })
    }

    /// 从磁盘重新加载配置并返回更新后的快照。
    pub fn reload(&self) -> FfiSshHostsSnapshot {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        guard.reload();
        snapshot_of(&guard)
    }

    /// 更新选中别名索引并返回快照。
    pub fn set_selection(&self, selection: Option<u64>) -> FfiSshHostsSnapshot {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mapped = selection.and_then(|idx| usize::try_from(idx).ok());
        guard.set_selection(mapped);
        snapshot_of(&guard)
    }

    /// 在写入前重新加载磁盘内容并核对是否仍与 `listed_text` 一致。
    pub fn prepare_save(&self, listed_text: String) -> FfiSshPrepareSaveResult {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let allowed = guard.prepare_save(&listed_text);

        FfiSshPrepareSaveResult {
            allowed,
            snapshot: snapshot_of(&guard),
        }
    }

    /// 将编辑后的完整配置原文原子写回磁盘并返回结果与最新快照。
    pub fn commit_write(&self, edited_text: String) -> FfiSshCommitWriteResult {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let written = guard.commit_write(SshConfigFile::new(edited_text));

        FfiSshCommitWriteResult {
            written,
            snapshot: snapshot_of(&guard),
        }
    }
}

/// 校验主机别名条目的各个字段，返回第一个不合法字段（若有）。
#[uniffi::export]
pub fn ssh_host_alias_invalid_field(alias: FfiSshHostAlias) -> Option<FfiSshHostField> {
    let core: SshHostAlias = alias.into();
    core.invalid_field().map(Into::into)
}

/// 判断主机别名是否包含通配符或 `!` 排除模式。
#[uniffi::export]
pub fn ssh_host_alias_is_pattern(name: String) -> bool {
    SshHostAlias::is_pattern(&name)
}

/// 判断主机名是否满足作为单主机别名交给系统 `ssh` 连接的语法约束。
#[uniffi::export]
pub fn ssh_host_alias_is_connectable(name: String) -> bool {
    is_connectable_host_alias(&name)
}

/// 列出 SSH 配置原文中可管理的单主机别名列表。
#[uniffi::export]
pub fn ssh_config_aliases(text: String) -> Vec<FfiSshHostAlias> {
    SshConfigFile::new(text)
        .aliases()
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 判断配置原文中是否存在使用了指定名称的 `Host` 行，可跳过正在编辑的索引。
#[uniffi::export]
pub fn ssh_config_contains_host(text: String, name: String, except: Option<u64>) -> bool {
    let mapped_except = except.and_then(|idx| usize::try_from(idx).ok());
    SshConfigFile::new(text).contains_host(&name, mapped_except)
}

/// 向配置原文中添加新的单主机段，返回更新后全文与新条目索引。
#[uniffi::export]
pub fn ssh_config_add(text: String, alias: FfiSshHostAlias) -> FfiSshConfigAddResult {
    let mut file = SshConfigFile::new(text);
    let core_alias: SshHostAlias = alias.into();
    let index = file.add(&core_alias);

    FfiSshConfigAddResult {
        text: file.text().to_owned(),
        index: index as u64,
    }
}

/// 就地替换配置原文中指定索引的主机段并返回更新后全文。
#[uniffi::export]
pub fn ssh_config_replace(text: String, index: u64, alias: FfiSshHostAlias) -> String {
    let mut file = SshConfigFile::new(text);

    if let Ok(idx) = usize::try_from(index) {
        let core_alias: SshHostAlias = alias.into();
        file.replace(idx, &core_alias);
    }

    file.text().to_owned()
}

/// 删除配置原文中指定索引的主机段并返回更新后全文。
#[uniffi::export]
pub fn ssh_config_remove(text: String, index: u64) -> String {
    let mut file = SshConfigFile::new(text);

    if let Ok(idx) = usize::try_from(index) {
        file.remove(idx);
    }

    file.text().to_owned()
}

/// 从磁盘路径读取 SSH 配置文件原文；文件不存在时返回空字符串。
#[uniffi::export]
pub fn ssh_config_read(path: String) -> Result<String, FfiSshConfigIoError> {
    let file = SshConfigFile::read_from_path(Path::new(&path))?;
    Ok(file.text().to_owned())
}

/// 将 SSH 配置文件原文原子写出到指定路径，自动解析符号链接并按需创建 `0o700` 父目录。
#[uniffi::export]
pub fn ssh_config_write(path: String, text: String) -> Result<(), FfiSshConfigIoError> {
    SshConfigFile::new(text)
        .write_to_path(Path::new(&path))
        .map_err(Into::into)
}

/// 将核心 `SshHostsState` 投影为可跨 FFI 传递的快照记录。
fn snapshot_of(state: &SshHostsState) -> FfiSshHostsSnapshot {
    FfiSshHostsSnapshot {
        text: state.file().text().to_owned(),
        selection: state.selection().map(|idx| idx as u64),
        failure: state.failure().map(Into::into),
    }
}
