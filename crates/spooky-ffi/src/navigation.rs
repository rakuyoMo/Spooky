//! 视图引用、窗口导航历史与 `spooky://` / GitHub Desktop 外部链接的 UniFFI 导出层。

use std::fmt;

use spooky_core::navigation::{
    LocationKind, NavFileContentMode, NavRepositoryDestination, NavRepositoryLocation,
    NavigationCursor, SpookyUrl, SpookyUrlError, ViewReference, ViewReferenceError,
};

/// 仓库位置显式种类的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiLocationKind {
    /// 本机路径。
    Local,

    /// 经 SSH 主机别名访问的远端路径。
    Remote,
}

impl From<LocationKind> for FfiLocationKind {
    fn from(kind: LocationKind) -> Self {
        match kind {
            LocationKind::Local => Self::Local,
            LocationKind::Remote => Self::Remote,
        }
    }
}

impl From<FfiLocationKind> for LocationKind {
    fn from(kind: FfiLocationKind) -> Self {
        match kind {
            FfiLocationKind::Local => Self::Local,
            FfiLocationKind::Remote => Self::Remote,
        }
    }
}

/// 导航与外部链接使用的仓库位置 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiNavRepositoryLocation {
    /// 本机仓库位置。
    Local {
        /// 本机绝对路径。
        path: String,
    },

    /// 远端仓库位置。
    Remote {
        /// SSH 主机别名。
        host: String,

        /// 远端绝对路径。
        path: String,
    },
}

impl From<NavRepositoryLocation> for FfiNavRepositoryLocation {
    fn from(location: NavRepositoryLocation) -> Self {
        match location {
            NavRepositoryLocation::Local { path } => Self::Local { path },
            NavRepositoryLocation::Remote { host, path } => Self::Remote { host, path },
        }
    }
}

impl From<FfiNavRepositoryLocation> for NavRepositoryLocation {
    fn from(location: FfiNavRepositoryLocation) -> Self {
        match location {
            FfiNavRepositoryLocation::Local { path } => Self::Local { path },
            FfiNavRepositoryLocation::Remote { host, path } => Self::Remote { host, path },
        }
    }
}

/// 文件内容展示模式的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiNavFileContentMode {
    /// 文件原文视图。
    Raw,

    /// 逐行追溯视图。
    Blame,
}

impl From<NavFileContentMode> for FfiNavFileContentMode {
    fn from(mode: NavFileContentMode) -> Self {
        match mode {
            NavFileContentMode::Raw => Self::Raw,
            NavFileContentMode::Blame => Self::Blame,
        }
    }
}

impl From<FfiNavFileContentMode> for NavFileContentMode {
    fn from(mode: FfiNavFileContentMode) -> Self {
        match mode {
            FfiNavFileContentMode::Raw => Self::Raw,
            FfiNavFileContentMode::Blame => Self::Blame,
        }
    }
}

/// 仓库主视图目标的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiNavRepositoryDestination {
    /// 工作区。
    WorkingCopy,

    /// 提交历史。
    History {
        /// 侧边栏选中的完整引用名列表。
        references: Vec<String>,
    },

    /// 单个提交整页详情。
    Commit {
        /// 提交完整哈希。
        commit: String,
    },

    /// 储藏列表。
    Stashes,

    /// 引用日志。
    Reflog,

    /// Pull Request / Merge Request 列表。
    PullRequests,

    /// 分支整理。
    BranchesReview,

    /// 仓库设置。
    Settings,

    /// 单个远端的设置与远端分支。
    Remote {
        /// 远端名称。
        name: String,
    },

    /// 单个子模块详情。
    Submodule {
        /// 子模块相对路径。
        path: String,
    },

    /// 单个工作树详情。
    Worktree {
        /// 工作树绝对路径。
        path: String,
    },

    /// 单个嵌套仓库只读详情。
    NestedRepository {
        /// 嵌套仓库相对路径。
        path: String,
    },

    /// 单个文件的提交历史。
    FileHistory {
        /// 文件相对路径。
        path: String,
    },

    /// 某个版本的文件原文或逐行追溯。
    File {
        /// 文件相对路径。
        path: String,

        /// 提交或引用版本，为 `None` 时跟随 `HEAD`。
        revision: Option<String>,

        /// 内容展示模式。
        mode: FfiNavFileContentMode,
    },
}

impl From<NavRepositoryDestination> for FfiNavRepositoryDestination {
    fn from(destination: NavRepositoryDestination) -> Self {
        match destination {
            NavRepositoryDestination::WorkingCopy => Self::WorkingCopy,

            NavRepositoryDestination::History { references } => Self::History { references },

            NavRepositoryDestination::Commit(commit) => Self::Commit { commit },

            NavRepositoryDestination::Stashes => Self::Stashes,

            NavRepositoryDestination::Reflog => Self::Reflog,

            NavRepositoryDestination::PullRequests => Self::PullRequests,

            NavRepositoryDestination::BranchesReview => Self::BranchesReview,

            NavRepositoryDestination::Settings => Self::Settings,

            NavRepositoryDestination::Remote(name) => Self::Remote { name },

            NavRepositoryDestination::Submodule { path } => Self::Submodule { path },

            NavRepositoryDestination::Worktree { path } => Self::Worktree { path },

            NavRepositoryDestination::NestedRepository { path } => Self::NestedRepository { path },

            NavRepositoryDestination::FileHistory { path } => Self::FileHistory { path },

            NavRepositoryDestination::File {
                path,
                revision,
                mode,
            } => Self::File {
                path,
                revision,
                mode: mode.into(),
            },
        }
    }
}

impl From<FfiNavRepositoryDestination> for NavRepositoryDestination {
    fn from(destination: FfiNavRepositoryDestination) -> Self {
        match destination {
            FfiNavRepositoryDestination::WorkingCopy => Self::WorkingCopy,

            FfiNavRepositoryDestination::History { references } => Self::History { references },

            FfiNavRepositoryDestination::Commit { commit } => Self::Commit(commit),

            FfiNavRepositoryDestination::Stashes => Self::Stashes,

            FfiNavRepositoryDestination::Reflog => Self::Reflog,

            FfiNavRepositoryDestination::PullRequests => Self::PullRequests,

            FfiNavRepositoryDestination::BranchesReview => Self::BranchesReview,

            FfiNavRepositoryDestination::Settings => Self::Settings,

            FfiNavRepositoryDestination::Remote { name } => Self::Remote(name),

            FfiNavRepositoryDestination::Submodule { path } => Self::Submodule { path },

            FfiNavRepositoryDestination::Worktree { path } => Self::Worktree { path },

            FfiNavRepositoryDestination::NestedRepository { path } => {
                Self::NestedRepository { path }
            }

            FfiNavRepositoryDestination::FileHistory { path } => Self::FileHistory { path },

            FfiNavRepositoryDestination::File {
                path,
                revision,
                mode,
            } => Self::File {
                path,
                revision,
                mode: mode.into(),
            },
        }
    }
}

/// 窗口视图引用的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiViewReference {
    /// 仓库管理首页。
    Repositories,

    /// 仓库内的主视图。
    Repository {
        /// 仓库位置。
        location: FfiNavRepositoryLocation,

        /// 目标主视图。
        destination: FfiNavRepositoryDestination,
    },
}

impl From<ViewReference> for FfiViewReference {
    fn from(reference: ViewReference) -> Self {
        match reference {
            ViewReference::Repositories => Self::Repositories,

            ViewReference::Repository {
                location,
                destination,
            } => Self::Repository {
                location: location.into(),
                destination: destination.into(),
            },
        }
    }
}

impl From<FfiViewReference> for ViewReference {
    fn from(reference: FfiViewReference) -> Self {
        match reference {
            FfiViewReference::Repositories => Self::Repositories,

            FfiViewReference::Repository {
                location,
                destination,
            } => Self::Repository {
                location: location.into(),
                destination: destination.into(),
            },
        }
    }
}

/// 解析视图引用失败时的 FFI 错误类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiViewReferenceError {
    /// 输入包含非法空白、控制字符或损坏的百分号编码。
    MalformedReference,

    /// 引用前缀既不是 `repositories` 也不是 `repository`。
    UnknownKind,

    /// 仓库位置缺失或格式非法。
    InvalidLocation,

    /// 视图名称未知或缺少必需参数。
    InvalidDestination,
}

impl fmt::Display for FfiViewReferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        ViewReferenceError::from(*self).fmt(formatter)
    }
}

impl std::error::Error for FfiViewReferenceError {}

impl From<ViewReferenceError> for FfiViewReferenceError {
    fn from(error: ViewReferenceError) -> Self {
        match error {
            ViewReferenceError::MalformedReference => Self::MalformedReference,
            ViewReferenceError::UnknownKind => Self::UnknownKind,
            ViewReferenceError::InvalidLocation => Self::InvalidLocation,
            ViewReferenceError::InvalidDestination => Self::InvalidDestination,
        }
    }
}

impl From<FfiViewReferenceError> for ViewReferenceError {
    fn from(error: FfiViewReferenceError) -> Self {
        match error {
            FfiViewReferenceError::MalformedReference => Self::MalformedReference,
            FfiViewReferenceError::UnknownKind => Self::UnknownKind,
            FfiViewReferenceError::InvalidLocation => Self::InvalidLocation,
            FfiViewReferenceError::InvalidDestination => Self::InvalidDestination,
        }
    }
}

/// App 外部链接请求的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSpookyUrl {
    /// 打开指定仓库并可选切换到目标视图。
    Open {
        /// 目标仓库位置。
        location: FfiNavRepositoryLocation,

        /// 可选目标视图。
        destination: Option<FfiNavRepositoryDestination>,
    },

    /// 打开克隆对话框并预填远端地址。
    Clone {
        /// 远端克隆地址。
        url: String,
    },
}

impl From<SpookyUrl> for FfiSpookyUrl {
    fn from(url: SpookyUrl) -> Self {
        match url {
            SpookyUrl::Open {
                location,
                destination,
            } => Self::Open {
                location: location.into(),
                destination: destination.map(Into::into),
            },

            SpookyUrl::Clone { url } => Self::Clone { url },
        }
    }
}

impl From<FfiSpookyUrl> for SpookyUrl {
    fn from(url: FfiSpookyUrl) -> Self {
        match url {
            FfiSpookyUrl::Open {
                location,
                destination,
            } => Self::Open {
                location: location.into(),
                destination: destination.map(Into::into),
            },

            FfiSpookyUrl::Clone { url } => Self::Clone { url },
        }
    }
}

/// 解析外部链接失败时的 FFI 错误类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Error)]
pub enum FfiSpookyUrlError {
    /// 链接语法或百分号编码损坏。
    MalformedUrl,

    /// 协议不受支持。
    UnsupportedScheme,

    /// `spooky://` 动作不受支持。
    UnsupportedAction,

    /// 仓库位置或种类无效。
    InvalidRepositoryLocation,

    /// 视图、分支或提交参数无效。
    InvalidDestination,

    /// 克隆地址无效。
    InvalidCloneUrl,

    /// GitHub Desktop 链接指向不受信任或格式非法的仓库地址。
    InvalidGitHubRepository,
}

impl fmt::Display for FfiSpookyUrlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        SpookyUrlError::from(*self).fmt(formatter)
    }
}

impl std::error::Error for FfiSpookyUrlError {}

impl From<SpookyUrlError> for FfiSpookyUrlError {
    fn from(error: SpookyUrlError) -> Self {
        match error {
            SpookyUrlError::MalformedUrl => Self::MalformedUrl,
            SpookyUrlError::UnsupportedScheme => Self::UnsupportedScheme,
            SpookyUrlError::UnsupportedAction => Self::UnsupportedAction,
            SpookyUrlError::InvalidRepositoryLocation => Self::InvalidRepositoryLocation,
            SpookyUrlError::InvalidDestination => Self::InvalidDestination,
            SpookyUrlError::InvalidCloneUrl => Self::InvalidCloneUrl,
            SpookyUrlError::InvalidGitHubRepository => Self::InvalidGitHubRepository,
        }
    }
}

impl From<FfiSpookyUrlError> for SpookyUrlError {
    fn from(error: FfiSpookyUrlError) -> Self {
        match error {
            FfiSpookyUrlError::MalformedUrl => Self::MalformedUrl,
            FfiSpookyUrlError::UnsupportedScheme => Self::UnsupportedScheme,
            FfiSpookyUrlError::UnsupportedAction => Self::UnsupportedAction,
            FfiSpookyUrlError::InvalidRepositoryLocation => Self::InvalidRepositoryLocation,
            FfiSpookyUrlError::InvalidDestination => Self::InvalidDestination,
            FfiSpookyUrlError::InvalidCloneUrl => Self::InvalidCloneUrl,
            FfiSpookyUrlError::InvalidGitHubRepository => Self::InvalidGitHubRepository,
        }
    }
}

/// 用于替代 FFI 字典多值映射的键与多值列表结构。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiKeyValues {
    /// 参数键名。
    pub key: String,

    /// 参数出现的所有值列表。
    pub values: Vec<String>,
}

/// 增量记录导航游标后返回的无分配标量变更摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FfiNavigationRecordDelta {
    /// 历史条目是否实际发生变化（与当前视图规范等价时为 `false`）。
    pub changed: bool,

    /// 记录新条目前宿主侧数组应截断至的长度。
    pub truncated_to: u64,

    /// 记录完成后的当前游标下标。
    pub index: i64,
}

/// 按显示路径、显式种类与 POSIX 兼容策略解析仓库位置。
#[uniffi::export]
pub fn navigation_parse_location(
    display_path: String,
    kind: Option<FfiLocationKind>,
    legacy_posix: bool,
) -> Option<FfiNavRepositoryLocation> {
    NavRepositoryLocation::parse_display_path(&display_path, kind.map(Into::into), legacy_posix)
        .map(Into::into)
}

/// 从多值查询参数列表中还原仓库主视图目标。
#[uniffi::export]
pub fn navigation_destination_from_parameters(
    parameters: Vec<FfiKeyValues>,
) -> Option<FfiNavRepositoryDestination> {
    let pairs: Vec<(String, Vec<String>)> = parameters
        .into_iter()
        .map(|entry| (entry.key, entry.values))
        .collect();

    NavRepositoryDestination::from_parameters(&pairs).map(Into::into)
}

/// 将视图引用编码为可持久化与往返解析的文本形式。
#[uniffi::export]
pub fn view_reference_encode(reference: FfiViewReference) -> String {
    let core: ViewReference = reference.into();
    core.encode()
}

/// 解析视图引用文本形式。
#[uniffi::export]
pub fn view_reference_parse(input: String) -> Result<FfiViewReference, FfiViewReferenceError> {
    ViewReference::parse(&input)
        .map(Into::into)
        .map_err(Into::into)
}

/// 基于标量长度与游标计算记录新视图时的去重、截断长度与新游标。
#[uniffi::export]
pub fn navigation_cursor_record(
    len: u64,
    index: i64,
    matches_current: bool,
) -> FfiNavigationRecordDelta {
    let mut cursor = NavigationCursor::from_parts(
        usize::try_from(len).unwrap_or(usize::MAX),
        isize::try_from(index).unwrap_or(-1),
    );

    match cursor.record(matches_current) {
        Some(truncated_to) => FfiNavigationRecordDelta {
            changed: true,
            truncated_to: truncated_to as u64,
            index: cursor.index() as i64,
        },

        None => FfiNavigationRecordDelta {
            changed: false,
            truncated_to: cursor.len() as u64,
            index: cursor.index() as i64,
        },
    }
}

/// 基于标量长度与游标计算后退一步的新下标；已在最前端时返回 `None`。
#[uniffi::export]
pub fn navigation_cursor_go_back(len: u64, index: i64) -> Option<i64> {
    let mut cursor = NavigationCursor::from_parts(
        usize::try_from(len).unwrap_or(usize::MAX),
        isize::try_from(index).unwrap_or(-1),
    );

    cursor.go_back().map(|next| next as i64)
}

/// 基于标量长度与游标计算前进一步的新下标；已在最末端时返回 `None`。
#[uniffi::export]
pub fn navigation_cursor_go_forward(len: u64, index: i64) -> Option<i64> {
    let mut cursor = NavigationCursor::from_parts(
        usize::try_from(len).unwrap_or(usize::MAX),
        isize::try_from(index).unwrap_or(-1),
    );

    cursor.go_forward().map(|next| next as i64)
}

/// 将外部链接请求编码为 `spooky://` URL 字符串。
#[uniffi::export]
pub fn spooky_url_encode(url: FfiSpookyUrl) -> String {
    let core: SpookyUrl = url.into();
    core.encode()
}

/// 解析 `spooky://` 或 GitHub Desktop 外部链接。
#[uniffi::export]
pub fn spooky_url_parse(input: String) -> Result<FfiSpookyUrl, FfiSpookyUrlError> {
    SpookyUrl::parse(&input).map(Into::into).map_err(Into::into)
}

/// 校验远端引用或克隆地址是否满足基础语法与防选项注入规则。
#[uniffi::export]
pub fn navigation_is_valid_reference_url(url: String) -> bool {
    SpookyUrl::is_valid_reference_url(&url)
}
