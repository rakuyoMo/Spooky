//! 跨平台视图引用、窗口导航历史栈与 `spooky://` / GitHub Desktop 外部链接解析编码。

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use unicode_normalization::UnicodeNormalization;

use crate::engine::wire::{
    LocalPathEquivalence, is_windows_repository_path, windows_path_equivalence_key,
};
use crate::ssh::is_connectable_host_alias;

/// 扁平解析后的查询参数键值借用对，避免无百分号转义时的堆分配。
type QueryPair<'a> = (Cow<'a, str>, Cow<'a, str>);

/// 外部链接使用的 App 自定义协议名。
pub const SPOOKY_URL_SCHEME: &str = "spooky";

/// github.com “Open with Desktop” 链接使用的协议列表。
pub const GITHUB_DESKTOP_SCHEMES: [&str; 2] = ["x-github-client", "github-mac"];

/// RFC 3986 查询参数值中无需百分号转义的保留字符（即 `urlQueryAllowed` 剔除 `&=+#` 后的集合）。
const QUERY_UNESCAPED_BYTES: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~!$'()*,;:@/?";

/// 供 `percent_encode_query_value` 使用的 ASCII O(1) 查表。
const QUERY_UNESCAPED_LUT: [bool; 128] = {
    let mut table = [false; 128];
    let mut index = 0;

    while index < QUERY_UNESCAPED_BYTES.len() {
        table[QUERY_UNESCAPED_BYTES[index] as usize] = true;
        index += 1;
    }

    table
};

/// 持久化与外部链接中显式标注的仓库位置种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocationKind {
    /// 当前客户端本机直接访问的仓库。
    Local,

    /// 经 SSH 主机别名访问的远端仓库。
    Remote,
}

/// 导航与外部链接使用的仓库位置：本机路径或 `<主机别名>:<远端路径>`。
#[derive(Debug, Clone)]
pub enum NavRepositoryLocation {
    /// 本机仓库位置。
    Local {
        /// 本机绝对路径。
        path: String,
    },

    /// 远端仓库位置。
    Remote {
        /// SSH 配置中的主机别名。
        host: String,

        /// 远端机器上的绝对路径。
        path: String,
    },
}

impl NavRepositoryLocation {
    /// 判断路径是否以 Windows 盘符与斜杠或反斜杠开头（如 `C:/` 或 `C:\`）。
    pub fn has_drive_root(path: &str) -> bool {
        let bytes = path.as_bytes();

        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'/' || bytes[2] == b'\\')
    }

    /// 判断路径是否以 Windows 盘符与反斜杠开头（如 `C:\`）。
    pub fn has_backslash_drive_root(path: &str) -> bool {
        let bytes = path.as_bytes();

        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
    }

    /// 判断路径是否为 Windows UNC 共享路径（以 `\\` 开头）。
    pub fn is_unc_path(path: &str) -> bool {
        path.starts_with(r"\\")
    }

    /// 返回与界面展示及旧版持久化一致的显示路径。
    pub fn display_path(&self) -> String {
        match self {
            Self::Local { path } => path.clone(),

            Self::Remote { host, path } => format!("{host}:{path}"),
        }
    }

    /// 判断路径是否为跨平台绝对本机路径（POSIX `/`、Windows 盘符或 UNC 共享路径）。
    fn is_absolute_local_path(path: &str) -> bool {
        path.starts_with('/')
            || Self::has_drive_root(path)
            || Self::has_backslash_drive_root(path)
            || Self::is_unc_path(path)
    }

    /// 解析显示路径；在 `legacy_posix` 模式下将单字母盘符加正斜杠（如 `b:/srv/app`）优先视作远端位置。
    pub fn parse_display_path(
        display_path: &str,
        kind: Option<LocationKind>,
        legacy_posix: bool,
    ) -> Option<Self> {
        if display_path.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
            return None;
        }

        let looks_local = kind == Some(LocationKind::Local)
            || display_path.starts_with('/')
            || (kind.is_none()
                && ((!legacy_posix && Self::has_drive_root(display_path))
                    || Self::has_backslash_drive_root(display_path)
                    || Self::is_unc_path(display_path)));

        if looks_local {
            if kind == Some(LocationKind::Remote) || !Self::is_absolute_local_path(display_path) {
                return None;
            }

            return Some(Self::Local {
                path: display_path.to_owned(),
            });
        }

        let (host, path) = display_path.split_once(':')?;

        if !path.starts_with('/') || !is_connectable_host_alias(host) {
            return None;
        }

        Some(Self::Remote {
            host: host.to_owned(),
            path: path.to_owned(),
        })
    }

    /// 按调用方指定的本机路径规则比较两个位置是否指向同一仓库；远端始终按精确 UTF-8 字节比较。
    pub fn matches_with(&self, other: &Self, local_paths: LocalPathEquivalence) -> bool {
        match (self, other) {
            (Self::Local { path: left }, Self::Local { path: right }) => {
                local_paths.paths_equal(left, right)
            }

            (
                Self::Remote {
                    host: left_host,
                    path: left_path,
                },
                Self::Remote {
                    host: right_host,
                    path: right_path,
                },
            ) => left_host == right_host && left_path == right_path,

            _ => false,
        }
    }

    /// 按路径形态语义比较两个位置是否指向同一仓库：
    /// Windows 盘符、UNC、逐字前缀或非 POSIX 反斜杠本机路径跨平台统一按大小写不敏感与斜杠归一比较；
    /// 其余 POSIX 本机路径跨平台统一按 NFC 规范等价比较；远端始终按精确 UTF-8 字节比较。
    pub fn matches_canonical(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local { path: left }, Self::Local { path: right })
                if is_windows_repository_path(left) || is_windows_repository_path(right) =>
            {
                is_windows_repository_path(left)
                    && is_windows_repository_path(right)
                    && windows_path_equivalence_key(left) == windows_path_equivalence_key(right)
            }

            _ => self.matches_with(other, LocalPathEquivalence::CanonicalUnicode),
        }
    }
}

impl PartialEq for NavRepositoryLocation {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local { path: left }, Self::Local { path: right }) => {
                nav_local_paths_equal(left, right)
            }

            (
                Self::Remote {
                    host: left_host,
                    path: left_path,
                },
                Self::Remote {
                    host: right_host,
                    path: right_path,
                },
            ) => left_host == right_host && left_path == right_path,

            _ => false,
        }
    }
}

impl Eq for NavRepositoryLocation {}

impl Hash for NavRepositoryLocation {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Local { path } => {
                0u8.hash(state);
                hash_nav_local_path(path, state);
            }

            Self::Remote { host, path } => {
                1u8.hash(state);
                host.hash(state);
                path.hash(state);
            }
        }
    }
}

/// 文件视图的展示模式：原文或逐行追溯。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavFileContentMode {
    /// 文件原文视图。
    Raw,

    /// 逐行追溯视图。
    Blame,
}

/// 仓库窗口中的主视图及其重新打开所需的选择参数，与 Swift `RepositoryDestination` 完全对应。
#[derive(Debug, Clone)]
pub enum NavRepositoryDestination {
    /// 工作区。
    WorkingCopy,

    /// 提交历史，附带按规范 Unicode 排序的完整引用名列表（空表示全部历史）。
    History {
        /// 选中的完整引用名列表。
        references: Vec<String>,
    },

    /// 单个提交的整页详情。
    Commit(String),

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
    Remote(String),

    /// 单个子模块的状态与配置。
    Submodule {
        /// 子模块相对仓库根目录的路径。
        path: String,
    },

    /// 单个工作树的详情。
    Worktree {
        /// 工作树在宿主机器上的绝对路径。
        path: String,
    },

    /// 单个嵌套 Git 仓库的只读详情。
    NestedRepository {
        /// 嵌套仓库相对于当前仓库工作区根目录的 POSIX 路径。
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

        /// 提交或引用版本；为 `None` 时跟随 `HEAD`。
        revision: Option<String>,

        /// 文件内容展示模式。
        mode: NavFileContentMode,
    },
}

impl NavRepositoryDestination {
    /// 导出写入视图引用或链接查询串的键值对列表，`view` 参数始终位于首位。
    pub fn parameters(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::WorkingCopy => vec![("view", "workingCopy".to_owned())],

            Self::History { references } => {
                let mut items = Vec::with_capacity(1 + references.len());
                items.push(("view", "history".to_owned()));

                for reference in references {
                    items.push(("ref", reference.clone()));
                }

                items
            }

            Self::Commit(commit) => vec![("view", "commit".to_owned()), ("commit", commit.clone())],

            Self::Stashes => vec![("view", "stashes".to_owned())],

            Self::Reflog => vec![("view", "reflog".to_owned())],

            Self::PullRequests => vec![("view", "pullRequests".to_owned())],

            Self::BranchesReview => vec![("view", "branchesReview".to_owned())],

            Self::Settings => vec![("view", "settings".to_owned())],

            Self::Remote(name) => vec![("view", "remote".to_owned()), ("remote", name.clone())],

            Self::Submodule { path } => {
                vec![("view", "submodule".to_owned()), ("path", path.clone())]
            }

            Self::Worktree { path } => {
                vec![("view", "worktree".to_owned()), ("path", path.clone())]
            }

            Self::NestedRepository { path } => {
                vec![
                    ("view", "nestedRepository".to_owned()),
                    ("path", path.clone()),
                ]
            }

            Self::FileHistory { path } => {
                vec![("view", "fileHistory".to_owned()), ("path", path.clone())]
            }

            Self::File {
                path,
                revision,
                mode,
            } => {
                let mut items = vec![("view", "file".to_owned()), ("path", path.clone())];

                if let Some(rev) = revision {
                    items.push(("revision", rev.clone()));
                }

                let mode_str = match mode {
                    NavFileContentMode::Raw => "raw",
                    NavFileContentMode::Blame => "blame",
                };

                items.push(("mode", mode_str.to_owned()));
                items
            }
        }
    }

    /// 从扁平查询对还原视图，避免构造 `Vec<(String, Vec<String>)>` 的堆分配。
    fn from_query_pairs(pairs: &[QueryPair<'_>]) -> Option<Self> {
        let view_name = pair_first_non_empty(pairs, "view")?;

        match view_name {
            "workingCopy" => Some(Self::WorkingCopy),

            "history" => {
                let mut references: Vec<String> = pairs
                    .iter()
                    .filter(|(key, value)| key.as_ref() == "ref" && !value.is_empty())
                    .map(|(_, value)| value.as_ref().to_owned())
                    .collect();

                references.sort_by(|left, right| canonical_unicode_cmp(left, right));

                Some(Self::History { references })
            }

            "commit" => Some(Self::Commit(
                pair_first_non_empty(pairs, "commit")?.to_owned(),
            )),

            "stashes" => Some(Self::Stashes),

            "reflog" => Some(Self::Reflog),

            "pullRequests" => Some(Self::PullRequests),

            "branchesReview" => Some(Self::BranchesReview),

            "settings" => Some(Self::Settings),

            "remote" => Some(Self::Remote(
                pair_first_non_empty(pairs, "remote")?.to_owned(),
            )),

            "submodule" => Some(Self::Submodule {
                path: pair_first_non_empty(pairs, "path")?.to_owned(),
            }),

            "worktree" => Some(Self::Worktree {
                path: pair_first_non_empty(pairs, "path")?.to_owned(),
            }),

            "nestedRepository" => Some(Self::NestedRepository {
                path: pair_first_non_empty(pairs, "path")?.to_owned(),
            }),

            "fileHistory" => Some(Self::FileHistory {
                path: pair_first_non_empty(pairs, "path")?.to_owned(),
            }),

            "file" => {
                let path = pair_first_non_empty(pairs, "path")?.to_owned();
                let revision = pair_first_non_empty(pairs, "revision").map(str::to_owned);

                let mode = match pair_first_non_empty(pairs, "mode") {
                    Some("blame") => NavFileContentMode::Blame,
                    _ => NavFileContentMode::Raw,
                };

                Some(Self::File {
                    path,
                    revision,
                    mode,
                })
            }

            _ => None,
        }
    }

    /// 直接把查询参数写入目标字符串缓冲区，避免中间 `Vec` 与 `String` 分配。
    fn write_query_parameters(&self, out: &mut String) {
        match self {
            Self::WorkingCopy => out.push_str("&view=workingCopy"),

            Self::History { references } => {
                out.push_str("&view=history");

                for reference in references {
                    push_query_param(out, "ref", reference);
                }
            }

            Self::Commit(commit) => {
                out.push_str("&view=commit");
                push_query_param(out, "commit", commit);
            }

            Self::Stashes => out.push_str("&view=stashes"),

            Self::Reflog => out.push_str("&view=reflog"),

            Self::PullRequests => out.push_str("&view=pullRequests"),

            Self::BranchesReview => out.push_str("&view=branchesReview"),

            Self::Settings => out.push_str("&view=settings"),

            Self::Remote(name) => {
                out.push_str("&view=remote");
                push_query_param(out, "remote", name);
            }

            Self::Submodule { path } => {
                out.push_str("&view=submodule");
                push_query_param(out, "path", path);
            }

            Self::Worktree { path } => {
                out.push_str("&view=worktree");
                push_query_param(out, "path", path);
            }

            Self::NestedRepository { path } => {
                out.push_str("&view=nestedRepository");
                push_query_param(out, "path", path);
            }

            Self::FileHistory { path } => {
                out.push_str("&view=fileHistory");
                push_query_param(out, "path", path);
            }

            Self::File {
                path,
                revision,
                mode,
            } => {
                out.push_str("&view=file");
                push_query_param(out, "path", path);

                if let Some(rev) = revision {
                    push_query_param(out, "revision", rev);
                }

                match mode {
                    NavFileContentMode::Raw => out.push_str("&mode=raw"),
                    NavFileContentMode::Blame => out.push_str("&mode=blame"),
                }
            }
        }
    }

    /// 从解析后的查询参数还原视图；视图名称未知或缺失必需参数时返回 `None`。
    pub fn from_parameters(parameters: &[(String, Vec<String>)]) -> Option<Self> {
        let view_name = first_non_empty(parameters, "view")?;

        match view_name {
            "workingCopy" => Some(Self::WorkingCopy),

            "history" => {
                let mut references: Vec<String> = all_values(parameters, "ref")
                    .into_iter()
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .collect();

                references.sort_by(|left, right| canonical_unicode_cmp(left, right));

                Some(Self::History { references })
            }

            "commit" => Some(Self::Commit(
                first_non_empty(parameters, "commit")?.to_owned(),
            )),

            "stashes" => Some(Self::Stashes),

            "reflog" => Some(Self::Reflog),

            "pullRequests" => Some(Self::PullRequests),

            "branchesReview" => Some(Self::BranchesReview),

            "settings" => Some(Self::Settings),

            "remote" => Some(Self::Remote(
                first_non_empty(parameters, "remote")?.to_owned(),
            )),

            "submodule" => Some(Self::Submodule {
                path: first_non_empty(parameters, "path")?.to_owned(),
            }),

            "worktree" => Some(Self::Worktree {
                path: first_non_empty(parameters, "path")?.to_owned(),
            }),

            "nestedRepository" => Some(Self::NestedRepository {
                path: first_non_empty(parameters, "path")?.to_owned(),
            }),

            "fileHistory" => Some(Self::FileHistory {
                path: first_non_empty(parameters, "path")?.to_owned(),
            }),

            "file" => {
                let path = first_non_empty(parameters, "path")?.to_owned();
                let revision = first_non_empty(parameters, "revision").map(str::to_owned);

                let mode = match first_non_empty(parameters, "mode") {
                    Some("blame") => NavFileContentMode::Blame,
                    _ => NavFileContentMode::Raw,
                };

                Some(Self::File {
                    path,
                    revision,
                    mode,
                })
            }

            _ => None,
        }
    }

    /// 按 NFC 规范等价规则比较两个视图目标是否相同，与 Swift `String ==` 语义对齐。
    pub fn matches_canonical(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::WorkingCopy, Self::WorkingCopy)
            | (Self::Stashes, Self::Stashes)
            | (Self::Reflog, Self::Reflog)
            | (Self::PullRequests, Self::PullRequests)
            | (Self::BranchesReview, Self::BranchesReview)
            | (Self::Settings, Self::Settings) => true,

            (Self::History { references: left }, Self::History { references: right }) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right.iter())
                        .all(|(lhs, rhs)| canonical_unicode_eq(lhs, rhs))
            }

            (Self::Commit(left), Self::Commit(right))
            | (Self::Remote(left), Self::Remote(right)) => canonical_unicode_eq(left, right),

            (Self::Submodule { path: left }, Self::Submodule { path: right })
            | (Self::NestedRepository { path: left }, Self::NestedRepository { path: right })
            | (Self::FileHistory { path: left }, Self::FileHistory { path: right }) => {
                canonical_unicode_eq(left, right)
            }

            (Self::Worktree { path: left }, Self::Worktree { path: right }) => {
                if is_windows_repository_path(left) || is_windows_repository_path(right) {
                    is_windows_repository_path(left)
                        && is_windows_repository_path(right)
                        && windows_path_equivalence_key(left) == windows_path_equivalence_key(right)
                } else {
                    canonical_unicode_eq(left, right)
                }
            }

            (
                Self::File {
                    path: left_path,
                    revision: left_rev,
                    mode: left_mode,
                },
                Self::File {
                    path: right_path,
                    revision: right_rev,
                    mode: right_mode,
                },
            ) => {
                left_mode == right_mode
                    && canonical_unicode_eq(left_path, right_path)
                    && match (left_rev, right_rev) {
                        (Some(lhs), Some(rhs)) => canonical_unicode_eq(lhs, rhs),
                        (None, None) => true,
                        _ => false,
                    }
            }

            _ => false,
        }
    }
}

impl PartialEq for NavRepositoryDestination {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::WorkingCopy, Self::WorkingCopy)
            | (Self::Stashes, Self::Stashes)
            | (Self::Reflog, Self::Reflog)
            | (Self::PullRequests, Self::PullRequests)
            | (Self::BranchesReview, Self::BranchesReview)
            | (Self::Settings, Self::Settings) => true,

            (Self::History { references: left }, Self::History { references: right }) => {
                left == right
            }

            (Self::Commit(left), Self::Commit(right))
            | (Self::Remote(left), Self::Remote(right)) => left == right,

            (Self::Submodule { path: left }, Self::Submodule { path: right })
            | (Self::NestedRepository { path: left }, Self::NestedRepository { path: right })
            | (Self::FileHistory { path: left }, Self::FileHistory { path: right }) => {
                left == right
            }

            (Self::Worktree { path: left }, Self::Worktree { path: right }) => {
                nav_local_paths_equal(left, right)
            }

            (
                Self::File {
                    path: left_path,
                    revision: left_rev,
                    mode: left_mode,
                },
                Self::File {
                    path: right_path,
                    revision: right_rev,
                    mode: right_mode,
                },
            ) => left_path == right_path && left_rev == right_rev && left_mode == right_mode,

            _ => false,
        }
    }
}

impl Eq for NavRepositoryDestination {}

impl Hash for NavRepositoryDestination {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::WorkingCopy => 0u8.hash(state),

            Self::History { references } => {
                1u8.hash(state);
                references.hash(state);
            }

            Self::Commit(commit) => {
                2u8.hash(state);
                commit.hash(state);
            }

            Self::Stashes => 3u8.hash(state),

            Self::Reflog => 4u8.hash(state),

            Self::PullRequests => 5u8.hash(state),

            Self::BranchesReview => 6u8.hash(state),

            Self::Settings => 7u8.hash(state),

            Self::Remote(name) => {
                8u8.hash(state);
                name.hash(state);
            }

            Self::Submodule { path } => {
                9u8.hash(state);
                path.hash(state);
            }

            Self::Worktree { path } => {
                10u8.hash(state);
                hash_nav_local_path(path, state);
            }

            Self::FileHistory { path } => {
                11u8.hash(state);
                path.hash(state);
            }

            Self::File {
                path,
                revision,
                mode,
            } => {
                12u8.hash(state);
                path.hash(state);
                revision.hash(state);
                mode.hash(state);
            }

            Self::NestedRepository { path } => {
                13u8.hash(state);
                path.hash(state);
            }
        }
    }
}

/// 解析 `ViewReference` 字符串时返回的结构化错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewReferenceError {
    /// 输入包含非法空白、控制字符或格式错误的百分号编码。
    MalformedReference,

    /// 视图引用前缀既不是 `repositories` 也不是 `repository`。
    UnknownKind,

    /// 缺少仓库位置、或位置不符合绝对路径 / 可连接主机别名规则。
    InvalidLocation,

    /// 视图名称无法识别或缺少该视图必需的查询参数。
    InvalidDestination,
}

impl fmt::Display for ViewReferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::MalformedReference => "malformed view reference",
            Self::UnknownKind => "unknown view reference kind",
            Self::InvalidLocation => "invalid repository location",
            Self::InvalidDestination => "invalid repository destination",
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for ViewReferenceError {}

/// 窗口中可后退、前进与持久化的视图位置引用。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewReference {
    /// 仓库管理首页。
    Repositories,

    /// 具体仓库内的某个主视图。
    Repository {
        /// 仓库所在位置。
        location: NavRepositoryLocation,

        /// 仓库内的目标主视图。
        destination: NavRepositoryDestination,
    },
}

impl ViewReference {
    /// 编码为可写入窗口恢复状态并可无损往返解析的文本形式。
    pub fn encode(&self) -> String {
        match self {
            Self::Repositories => "repositories".to_owned(),

            Self::Repository {
                location,
                destination,
            } => {
                let mut out = String::with_capacity(96);
                out.push_str("repository?location=");

                match location {
                    NavRepositoryLocation::Local { path } => {
                        percent_encode_query_value_into(&mut out, path);

                        if !path.starts_with('/') {
                            out.push_str("&locationKind=local");
                        }
                    }

                    NavRepositoryLocation::Remote { host, path } => {
                        percent_encode_query_value_into(&mut out, host);
                        out.push(':');
                        percent_encode_query_value_into(&mut out, path);
                    }
                }

                destination.write_query_parameters(&mut out);
                out
            }
        }
    }

    /// 严格按 RFC 3986 查询规则解析视图引用，逐字节保留 NFD 等规范等价前的原始 UTF-8。
    pub fn parse(input: &str) -> Result<Self, ViewReferenceError> {
        if input.is_empty() || has_unencoded_whitespace_or_control(input) {
            return Err(ViewReferenceError::MalformedReference);
        }

        let without_fragment = input.split_once('#').map_or(input, |(head, _)| head);

        let (kind, query_opt) = match without_fragment.split_once('?') {
            Some((kind, query)) => (kind, Some(query)),
            None => (without_fragment, None),
        };

        if kind == "repositories" {
            if let Some(query) = query_opt {
                validate_query_parameters(query)
                    .map_err(|()| ViewReferenceError::MalformedReference)?;
            }

            return Ok(Self::Repositories);
        }

        if kind != "repository" {
            return Err(ViewReferenceError::UnknownKind);
        }

        let Some(query) = query_opt else {
            return Err(ViewReferenceError::InvalidLocation);
        };

        let pairs =
            parse_query_pairs(query).map_err(|()| ViewReferenceError::MalformedReference)?;

        let raw_location =
            pair_first_raw(&pairs, "location").ok_or(ViewReferenceError::InvalidLocation)?;

        let location_kind = match pair_first_raw(&pairs, "locationKind") {
            Some("local") => Some(LocationKind::Local),
            Some("remote") => Some(LocationKind::Remote),
            _ => None,
        };

        let location = NavRepositoryLocation::parse_display_path(raw_location, location_kind, true)
            .ok_or(ViewReferenceError::InvalidLocation)?;

        let destination = NavRepositoryDestination::from_query_pairs(&pairs)
            .ok_or(ViewReferenceError::InvalidDestination)?;

        Ok(Self::Repository {
            location,
            destination,
        })
    }

    /// 按规范 Unicode 规则判断两个视图引用是否在导航语义上指向同一视图。
    pub fn matches_canonical(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Repositories, Self::Repositories) => true,

            (
                Self::Repository {
                    location: left_loc,
                    destination: left_dest,
                },
                Self::Repository {
                    location: right_loc,
                    destination: right_dest,
                },
            ) => left_loc.matches_canonical(right_loc) && left_dest.matches_canonical(right_dest),

            _ => false,
        }
    }
}

/// 导航历史游标状态机：维护历史长度与当前下标，统一处理规范去重截断与前进 / 后退边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavigationCursor {
    /// 历史条目总数。
    len: usize,

    /// 当前条目下标；为空时为 `-1`。
    index: isize,
}

impl Default for NavigationCursor {
    fn default() -> Self {
        Self::new()
    }
}

impl NavigationCursor {
    /// 创建空的导航游标。
    pub fn new() -> Self {
        Self { len: 0, index: -1 }
    }

    /// 从外部长度与下标恢复游标，自动夹紧越界位置以保证状态合法。
    pub fn from_parts(len: usize, index: isize) -> Self {
        let clamped = if len == 0 || index < 0 {
            -1
        } else {
            let max_index = isize::try_from(len - 1).unwrap_or(isize::MAX);
            index.min(max_index)
        };

        Self {
            len,
            index: clamped,
        }
    }

    /// 返回当前记录的历史条目总数。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 返回历史条目总数是否为零。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 返回当前位置下标；空记录时为 `-1`。
    pub fn index(&self) -> isize {
        self.index
    }

    /// 当前位置之前是否还有可后退的条目。
    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    /// 当前位置之后是否还有可前进的条目。
    pub fn can_go_forward(&self) -> bool {
        usize::try_from(self.index + 1).is_ok_and(|next| next < self.len)
    }

    /// 记录新到达的条目：与当前条目等价时返回 `None`；否则截断后方分支并返回应保留的长度。
    pub fn record(&mut self, matches_current: bool) -> Option<usize> {
        if self.index >= 0 && matches_current {
            return None;
        }

        let truncate_to = ((self.index + 1).max(0) as usize).min(self.len);
        self.len = truncate_to.saturating_add(1);
        self.index = isize::try_from(self.len - 1).unwrap_or(isize::MAX);

        Some(truncate_to)
    }

    /// 后退一步并返回目标下标；已在最前端时返回 `None`。
    pub fn go_back(&mut self) -> Option<usize> {
        if !self.can_go_back() {
            return None;
        }

        self.index -= 1;
        Some(self.index as usize)
    }

    /// 前进一步并返回目标下标；已在最末端时返回 `None`。
    pub fn go_forward(&mut self) -> Option<usize> {
        if !self.can_go_forward() {
            return None;
        }

        self.index += 1;
        Some(self.index as usize)
    }
}

/// 单个窗口的后退 / 前进导航历史记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationHistory {
    /// 按到达先后排列的历史条目，最早的在前。
    entries: Vec<ViewReference>,

    /// 维护长度与当前位置的导航游标。
    cursor: NavigationCursor,
}

impl Default for NavigationHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl NavigationHistory {
    /// 创建空的导航历史记录。
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            cursor: NavigationCursor::new(),
        }
    }

    /// 从外部持久化或 FFI 状态恢复导航历史，自动夹紧越界游标以保证状态合法。
    pub fn from_parts(entries: Vec<ViewReference>, index: isize) -> Self {
        let cursor = NavigationCursor::from_parts(entries.len(), index);

        Self { entries, cursor }
    }

    /// 返回全部历史条目切片。
    pub fn entries(&self) -> &[ViewReference] {
        &self.entries
    }

    /// 返回当前位置下标；空记录时为 `-1`。
    pub fn index(&self) -> isize {
        self.cursor.index()
    }

    /// 返回当前所在视图。
    pub fn current(&self) -> Option<&ViewReference> {
        let index = self.cursor.index();

        if index < 0 {
            return None;
        }

        self.entries.get(index as usize)
    }

    /// 当前位置之前是否还有可后退的视图。
    pub fn can_go_back(&self) -> bool {
        self.cursor.can_go_back()
    }

    /// 当前位置之后是否还有可前进的视图。
    pub fn can_go_forward(&self) -> bool {
        self.cursor.can_go_forward()
    }

    /// 预览后退一步会到达的视图，不改变当前游标。
    pub fn previous(&self) -> Option<&ViewReference> {
        if !self.can_go_back() {
            return None;
        }

        self.entries.get((self.cursor.index() - 1) as usize)
    }

    /// 预览前进一步会到达的视图，不改变当前游标。
    pub fn next(&self) -> Option<&ViewReference> {
        if !self.can_go_forward() {
            return None;
        }

        self.entries.get((self.cursor.index() + 1) as usize)
    }

    /// 记录新到达的视图：与当前视图规范等价时忽略；处于中间历史时截断后方分支。
    pub fn record(&mut self, reference: ViewReference) {
        let matches_current = self
            .current()
            .is_some_and(|current| current.matches_canonical(&reference));

        let Some(truncate_to) = self.cursor.record(matches_current) else {
            return;
        };

        self.entries.truncate(truncate_to);
        self.entries.push(reference);
    }

    /// 后退一步并返回目标视图；已在最前端时返回 `None`。
    pub fn go_back(&mut self) -> Option<&ViewReference> {
        let next_index = self.cursor.go_back()?;
        self.entries.get(next_index)
    }

    /// 前进一步并返回目标视图；已在最末端时返回 `None`。
    pub fn go_forward(&mut self) -> Option<&ViewReference> {
        let next_index = self.cursor.go_forward()?;
        self.entries.get(next_index)
    }
}

/// 解析 `spooky://` 或 GitHub Desktop 外部链接时返回的结构化错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpookyUrlError {
    /// 链接语法不合法、包含未编码空白或控制字符、或百分号编码损坏。
    MalformedUrl,

    /// 链接协议不是 `spooky`、`x-github-client` 或 `github-mac`。
    UnsupportedScheme,

    /// `spooky://` 链接中的操作名不是受支持的 `open` 或 `clone`。
    UnsupportedAction,

    /// `open` 操作缺少合法仓库位置或 `repositoryKind` 无效。
    InvalidRepositoryLocation,

    /// `open` 操作的视图名称、分支或提交参数无效。
    InvalidDestination,

    /// `clone` 操作缺少远端地址或地址未通过 Git 选项注入防护校验。
    InvalidCloneUrl,

    /// GitHub Desktop 链接指向非 `github.com`、非 `https` 或非两段式仓库路径。
    InvalidGitHubRepository,
}

impl fmt::Display for SpookyUrlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::MalformedUrl => "malformed URL",
            Self::UnsupportedScheme => "unsupported URL scheme",
            Self::UnsupportedAction => "unsupported URL action",
            Self::InvalidRepositoryLocation => "invalid repository location",
            Self::InvalidDestination => "invalid destination",
            Self::InvalidCloneUrl => "invalid clone URL",
            Self::InvalidGitHubRepository => "invalid GitHub repository URL",
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for SpookyUrlError {}

/// App 接收的外部链接请求：打开仓库（可选目标视图）或预填克隆地址。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SpookyUrl {
    /// 打开指定仓库并可选切换到指定视图。
    Open {
        /// 目标仓库位置。
        location: NavRepositoryLocation,

        /// 可选目标视图；为 `None` 时恢复仓库上次保存的视图状态。
        destination: Option<NavRepositoryDestination>,
    },

    /// 打开克隆对话框并预填远端克隆地址。
    Clone {
        /// 经过安全校验的远端仓库地址。
        url: String,
    },
}

impl SpookyUrl {
    /// 校验远端引用或克隆地址：非空、无首尾空白、不以 `-` 开头且不含 ASCII 控制字符。
    pub fn is_valid_reference_url(url: &str) -> bool {
        let trimmed = url.trim_matches(char::is_whitespace);

        !trimmed.is_empty()
            && trimmed == url
            && !url.starts_with('-')
            && !url.chars().any(|ch| (ch as u32) < 32 || (ch as u32) == 127)
    }

    /// 编码为规范 `spooky://` 链接字符串。
    pub fn encode(&self) -> String {
        match self {
            Self::Open {
                location,
                destination,
            } => {
                let mut out = String::with_capacity(96);
                out.push_str("spooky://open?repository=");

                match location {
                    NavRepositoryLocation::Local { path } => {
                        percent_encode_query_value_into(&mut out, path);

                        if !path.starts_with('/') {
                            out.push_str("&repositoryKind=local");
                        }
                    }

                    NavRepositoryLocation::Remote { host, path } => {
                        percent_encode_query_value_into(&mut out, host);
                        out.push(':');
                        percent_encode_query_value_into(&mut out, path);

                        // 单字母主机别名与 Windows 盘符路径（`X:/...`）在语法上同形，显式标注远端类型以保证无损往返。
                        if is_single_ascii_letter(host) {
                            out.push_str("&repositoryKind=remote");
                        }
                    }
                }

                if let Some(dest) = destination {
                    dest.write_query_parameters(&mut out);
                }

                out
            }

            Self::Clone { url } => {
                let mut out = String::with_capacity(18 + url.len());
                out.push_str("spooky://clone?url=");
                percent_encode_query_value_into(&mut out, url);
                out
            }
        }
    }

    /// 解析 `spooky://` 与 GitHub Desktop “Open with Desktop” 链接；无效或不可信链接返回结构化错误。
    pub fn parse(input: &str) -> Result<Self, SpookyUrlError> {
        if input.is_empty() || has_unencoded_whitespace_or_control(input) {
            return Err(SpookyUrlError::MalformedUrl);
        }

        let (scheme, after_colon) = input.split_once(':').ok_or(SpookyUrlError::MalformedUrl)?;

        if !is_valid_scheme(scheme) {
            return Err(SpookyUrlError::MalformedUrl);
        }

        if GITHUB_DESKTOP_SCHEMES
            .iter()
            .any(|candidate| scheme.eq_ignore_ascii_case(candidate))
        {
            return parse_github_desktop_url(after_colon);
        }

        if !scheme.eq_ignore_ascii_case(SPOOKY_URL_SCHEME) {
            return Err(SpookyUrlError::UnsupportedScheme);
        }

        let after_slashes = after_colon
            .strip_prefix("//")
            .ok_or(SpookyUrlError::MalformedUrl)?;

        let without_fragment = after_slashes
            .split_once('#')
            .map_or(after_slashes, |(head, _)| head);

        let (authority_and_path, query_opt) = match without_fragment.split_once('?') {
            Some((head, query)) => (head, Some(query)),
            None => (without_fragment, None),
        };

        let (action, path_opt) = match authority_and_path.split_once('/') {
            Some((host, path)) => (host, Some(path)),
            None => (authority_and_path, None),
        };

        if let Some(path) = path_opt
            && !path.is_empty()
        {
            return Err(SpookyUrlError::UnsupportedAction);
        }

        let pairs = match query_opt {
            Some(query) => parse_query_pairs(query).map_err(|()| SpookyUrlError::MalformedUrl)?,

            None => Vec::new(),
        };

        match action {
            "open" => parse_spooky_open(&pairs),

            "clone" => {
                let raw_url =
                    pair_first_raw(&pairs, "url").ok_or(SpookyUrlError::InvalidCloneUrl)?;

                if !Self::is_valid_reference_url(raw_url) {
                    return Err(SpookyUrlError::InvalidCloneUrl);
                }

                Ok(Self::Clone {
                    url: raw_url.to_owned(),
                })
            }

            _ => Err(SpookyUrlError::UnsupportedAction),
        }
    }
}

/// 解析 `spooky://open?...` 的位置与目标视图参数。
fn parse_spooky_open(pairs: &[QueryPair<'_>]) -> Result<SpookyUrl, SpookyUrlError> {
    let raw_repo =
        pair_first_raw(pairs, "repository").ok_or(SpookyUrlError::InvalidRepositoryLocation)?;

    let kind = match pair_first_raw(pairs, "repositoryKind") {
        None | Some("") => None,
        Some("local") => Some(LocationKind::Local),
        Some("remote") => Some(LocationKind::Remote),
        Some(_) => return Err(SpookyUrlError::InvalidRepositoryLocation),
    };

    let location = NavRepositoryLocation::parse_display_path(raw_repo, kind, false)
        .ok_or(SpookyUrlError::InvalidRepositoryLocation)?;

    let view_param = pair_first_raw(pairs, "view");

    if let Some(view) = view_param
        && !is_known_view_name(view)
    {
        return Err(SpookyUrlError::InvalidDestination);
    }

    if let Some(branch) = pair_first_raw(pairs, "branch")
        && (view_param.is_none() || view_param == Some("history"))
    {
        if branch.is_empty() {
            return Err(SpookyUrlError::InvalidDestination);
        }

        return Ok(SpookyUrl::Open {
            location,
            destination: Some(NavRepositoryDestination::History {
                references: vec![format!("refs/heads/{branch}")],
            }),
        });
    }

    if let Some(commit) = pair_first_raw(pairs, "commit")
        && (view_param.is_none() || view_param == Some("commit"))
    {
        if commit.is_empty() {
            return Err(SpookyUrlError::InvalidDestination);
        }

        return Ok(SpookyUrl::Open {
            location,
            destination: Some(NavRepositoryDestination::Commit(commit.to_owned())),
        });
    }

    let destination = match view_param {
        None => None,

        Some(_) => Some(
            NavRepositoryDestination::from_query_pairs(pairs)
                .ok_or(SpookyUrlError::InvalidDestination)?,
        ),
    };

    Ok(SpookyUrl::Open {
        location,
        destination,
    })
}

/// 严格解析 `x-github-client://openRepo/...` 与 `github-mac://openRepo/...` 链接，不折叠 `..` 或转换反斜杠。
fn parse_github_desktop_url(after_colon: &str) -> Result<SpookyUrl, SpookyUrlError> {
    let prefix_len = "//openRepo/".len();

    if after_colon.len() < prefix_len
        || !after_colon[..prefix_len].eq_ignore_ascii_case("//openRepo/")
    {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    }

    let repo_url = &after_colon[prefix_len..];

    if repo_url.len() < "https://".len() || !repo_url[..8].eq_ignore_ascii_case("https://") {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    }

    let after_scheme = &repo_url[8..];

    // 先按字面 `?` 或 `#` 剥离查询串和片段，不修改路径中的 `..` 与 `\`
    let end = after_scheme.find(['?', '#']).unwrap_or(after_scheme.len());

    let authority_and_path = &after_scheme[..end];

    let (authority, raw_path) = authority_and_path
        .split_once('/')
        .ok_or(SpookyUrlError::InvalidGitHubRepository)?;

    if authority.contains('@')
        || authority.contains(':')
        || !authority.eq_ignore_ascii_case("github.com")
    {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    }

    let mut seg_iter = raw_path.split('/').filter(|segment| !segment.is_empty());

    let Some(raw_owner) = seg_iter.next() else {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    };

    let Some(raw_repo_seg) = seg_iter.next() else {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    };

    if seg_iter.next().is_some() {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    }

    let owner = decode_github_segment(raw_owner)?;
    let repo_raw = decode_github_segment(raw_repo_seg)?;
    let name = repo_raw.strip_suffix(".git").unwrap_or(&repo_raw);

    if name.is_empty() {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    }

    Ok(SpookyUrl::Clone {
        url: format!("https://github.com/{owner}/{name}.git"),
    })
}

/// 校验并解码 GitHub Desktop 仓库路径的单段（拒绝前导 `.` / `-`、`\` 与 NUL）。
fn decode_github_segment(raw_seg: &str) -> Result<Cow<'_, str>, SpookyUrlError> {
    if raw_seg.starts_with('.') || raw_seg.starts_with('-') || raw_seg.contains('\\') {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    }

    let decoded =
        percent_decode_strict_cow(raw_seg).map_err(|()| SpookyUrlError::InvalidGitHubRepository)?;

    if decoded.is_empty()
        || decoded.starts_with('.')
        || decoded.starts_with('-')
        || decoded.contains('/')
        || decoded.contains('\\')
        || decoded.as_bytes().contains(&0)
    {
        return Err(SpookyUrlError::InvalidGitHubRepository);
    }

    Ok(decoded)
}

/// 将单个 `&key=value` 查询参数直接追加到目标字符串缓冲区。
fn push_query_param(out: &mut String, key: &str, value: &str) {
    out.push('&');
    out.push_str(key);
    out.push('=');
    percent_encode_query_value_into(out, value);
}

/// 按 RFC 3986 查询参数规则百分号编码值并写入 `out`，对无需转义的连续区间整段拷贝。
fn percent_encode_query_value_into(out: &mut String, value: &str) {
    let bytes = value.as_bytes();
    let mut run_start = 0;

    for (index, &byte) in bytes.iter().enumerate() {
        if byte < 128 && QUERY_UNESCAPED_LUT[byte as usize] {
            continue;
        }

        if run_start < index {
            out.push_str(&value[run_start..index]);
        }

        out.push('%');
        out.push(hex_upper(byte >> 4));
        out.push(hex_upper(byte & 0x0F));
        run_start = index + 1;
    }

    if run_start < bytes.len() {
        out.push_str(&value[run_start..]);
    }
}

/// 严格按 RFC 3986 解码百分号序列为 `Cow<str>`：无 `%` 时零拷贝借用，保留原始 UTF-8 字节。
fn percent_decode_strict_cow(input: &str) -> Result<Cow<'_, str>, ()> {
    let bytes = input.as_bytes();

    if !bytes.contains(&b'%') {
        return Ok(Cow::Borrowed(input));
    }

    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;

    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err(());
            }

            let high = hex_value(bytes[idx + 1]).ok_or(())?;
            let low = hex_value(bytes[idx + 2]).ok_or(())?;
            out.push((high << 4) | low);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }

    String::from_utf8(out).map(Cow::Owned).map_err(|_| ())
}

/// 仅校验查询串中的百分号序列合法性并拒绝解码后的 NUL 及控制字符，不分配存储容器。
fn validate_query_parameters(query: &str) -> Result<(), ()> {
    for part in query.split('&') {
        let Some((raw_key, raw_value)) = part.split_once('=') else {
            continue;
        };

        let key = percent_decode_strict_cow(raw_key)?;
        let value = percent_decode_strict_cow(raw_value)?;

        if contains_control_character(&key) || contains_control_character(&value) {
            return Err(());
        }
    }

    Ok(())
}

/// 解析查询串中的全部 `key=value` 项为扁平 `Cow<str>` 对，拒绝解码后的 NUL 及 ASCII 控制字符。
fn parse_query_pairs(query: &str) -> Result<Vec<QueryPair<'_>>, ()> {
    let mut pairs = Vec::with_capacity(4);

    for part in query.split('&') {
        let Some((raw_key, raw_value)) = part.split_once('=') else {
            continue;
        };

        let key = percent_decode_strict_cow(raw_key)?;
        let value = percent_decode_strict_cow(raw_value)?;

        if contains_control_character(&key) || contains_control_character(&value) {
            return Err(());
        }

        pairs.push((key, value));
    }

    Ok(pairs)
}

/// 判断解码后的查询键值是否包含 NUL 或 ASCII 控制字符（`0x00–0x1F` 与 `0x7F`）。
fn contains_control_character(value: &str) -> bool {
    value.bytes().any(|byte| byte < 0x20 || byte == 0x7F)
}

/// 读取扁平查询对中指定键的第一个参数值切片（允许为空串）。
fn pair_first_raw<'a>(pairs: &'a [QueryPair<'_>], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(existing, _)| existing.as_ref() == key)
        .map(|(_, value)| value.as_ref())
}

/// 读取扁平查询对中指定键的第一个非空参数值切片。
fn pair_first_non_empty<'a>(pairs: &'a [QueryPair<'_>], key: &str) -> Option<&'a str> {
    pair_first_raw(pairs, key).filter(|value| !value.is_empty())
}

/// 判断协议头是否符合 RFC 3986 `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )` 语法。
fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();

    let Some(first) = bytes.next() else {
        return false;
    };

    first.is_ascii_alphabetic()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// 判断输入中是否含有未百分号编码的空白或 ASCII 控制字符。
fn has_unencoded_whitespace_or_control(input: &str) -> bool {
    if input.is_ascii() {
        return input.bytes().any(|byte| byte <= b' ' || byte == 0x7F);
    }

    input
        .chars()
        .any(|ch| ch.is_whitespace() || (ch as u32) < 32 || (ch as u32) == 127)
}

/// 判断 `view` 参数值是否属于已知的 14 个仓库主视图名称之一。
fn is_known_view_name(view: &str) -> bool {
    matches!(
        view,
        "workingCopy"
            | "history"
            | "commit"
            | "stashes"
            | "reflog"
            | "pullRequests"
            | "branchesReview"
            | "settings"
            | "remote"
            | "submodule"
            | "worktree"
            | "nestedRepository"
            | "fileHistory"
            | "file"
    )
}

/// 读取指定键的第一个参数值切片（允许为空串）。
fn first_raw<'a>(parameters: &'a [(String, Vec<String>)], key: &str) -> Option<&'a str> {
    parameters
        .iter()
        .find(|(existing, _)| existing == key)
        .and_then(|(_, values)| values.first())
        .map(String::as_str)
}

/// 读取指定键的第一个非空参数值切片。
fn first_non_empty<'a>(parameters: &'a [(String, Vec<String>)], key: &str) -> Option<&'a str> {
    first_raw(parameters, key).filter(|value| !value.is_empty())
}

/// 收集指定键的全部参数值切片。
fn all_values<'a>(parameters: &'a [(String, Vec<String>)], key: &str) -> Vec<&'a str> {
    parameters
        .iter()
        .filter(|(existing, _)| existing == key)
        .flat_map(|(_, values)| values.iter().map(String::as_str))
        .collect()
}

/// 按 NFC 规范形式比较两个字符串是否等价。
fn canonical_unicode_eq(left: &str, right: &str) -> bool {
    left.nfc().eq(right.nfc())
}

/// 按规范 Unicode 顺序比较两个字符串，NFC 等价时以原始字节序作为稳定决胜。
fn canonical_unicode_cmp(left: &str, right: &str) -> Ordering {
    left.nfc().cmp(right.nfc()).then_with(|| left.cmp(right))
}

/// 将 `0..=15` 半字节转为大写十六进制字符。
const fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

/// 解析单个 ASCII 十六进制字符为 `0..=15` 数值。
const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// 按路径形态比较两个导航本机或工作树路径：Windows 形态走规范等价键，POSIX 形态保持精确字节区分。
fn nav_local_paths_equal(left: &str, right: &str) -> bool {
    match (
        is_windows_repository_path(left),
        is_windows_repository_path(right),
    ) {
        (true, true) => windows_path_equivalence_key(left) == windows_path_equivalence_key(right),
        (false, false) => left == right,
        _ => false,
    }
}

/// 向哈希器写入与 `nav_local_paths_equal` 严格一致的散列输入。
fn hash_nav_local_path<H: Hasher>(path: &str, state: &mut H) {
    if is_windows_repository_path(path) {
        1u8.hash(state);
        windows_path_equivalence_key(path).hash(state);
    } else {
        0u8.hash(state);
        path.hash(state);
    }
}

/// 判断主机别名是否为单个 ASCII 字母（用于消除 `X:/...` 与 Windows 盘符之间的语法歧义）。
const fn is_single_ascii_letter(host: &str) -> bool {
    let bytes = host.as_bytes();
    bytes.len() == 1 && bytes[0].is_ascii_alphabetic()
}

#[cfg(test)]
mod tests;
