//! 自定义工具栏脚本执行端口、`SPOOKY_*` 环境变量构造与 `spooky` 回调指令协议。

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::engine::wire::EngineRepositoryLocation;
use crate::process::platform::{TargetPlatform, current_platform};
use crate::runtime::CancelToken;

use super::PlatformFuture;

/// `spooky` 回调命令参数非法时输出到标准错误的统一用法说明（与 macOS `bin/spooky` 完全一致）。
pub const SCRIPT_COMMAND_USAGE: &str = "\
usage: spooky notify <title> [<body>]
       spooky dialog <title> [<message>] [<content>]
       spooky diff-view <unified|side-by-side|toggle>
       spooky sidebar <fixed|floating|toggle|show|hide|toggle-visibility>";

/// `spooky diff-view` 子命令支持的视图切换动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScriptDiffViewAction {
    /// 切换到单栏统一 Diff。
    #[serde(rename = "unified")]
    Unified,

    /// 切换到双栏并排 Diff。
    #[serde(rename = "side-by-side")]
    SideBySide,

    /// 在单栏与双栏之间切换。
    #[serde(rename = "toggle")]
    Toggle,
}

impl ScriptDiffViewAction {
    /// 解析命令行参数文本。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "unified" => Some(Self::Unified),
            "side-by-side" => Some(Self::SideBySide),
            "toggle" => Some(Self::Toggle),
            _ => None,
        }
    }

    /// 返回对应的命令行与环境变量文本值。
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Unified => "unified",
            Self::SideBySide => "side-by-side",
            Self::Toggle => "toggle",
        }
    }
}

/// `spooky sidebar` 子命令支持的侧边栏模式与显隐动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScriptSidebarAction {
    /// 切换到固定分栏模式。
    #[serde(rename = "fixed")]
    Fixed,

    /// 切换到悬浮模式。
    #[serde(rename = "floating")]
    Floating,

    /// 在固定与悬浮模式之间切换。
    #[serde(rename = "toggle")]
    Toggle,

    /// 在当前仓库窗口显示侧边栏。
    #[serde(rename = "show")]
    Show,

    /// 在当前仓库窗口隐藏侧边栏。
    #[serde(rename = "hide")]
    Hide,

    /// 在当前仓库窗口切换侧边栏显隐状态。
    #[serde(rename = "toggle-visibility")]
    ToggleVisibility,
}

impl ScriptSidebarAction {
    /// 解析命令行参数文本。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "fixed" => Some(Self::Fixed),
            "floating" => Some(Self::Floating),
            "toggle" => Some(Self::Toggle),
            "show" => Some(Self::Show),
            "hide" => Some(Self::Hide),
            "toggle-visibility" => Some(Self::ToggleVisibility),
            _ => None,
        }
    }

    /// 返回对应的命令行文本值。
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Floating => "floating",
            Self::Toggle => "toggle",
            Self::Show => "show",
            Self::Hide => "hide",
            Self::ToggleVisibility => "toggle-visibility",
        }
    }
}

/// 自定义工具栏脚本运行期间经 `spooky` 命令发回宿主的回调指令（覆盖全部 4 类子命令）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub enum ScriptCallbackCommand {
    /// `spooky notify <标题> [<正文>]`：请求宿主发送系统通知。
    Notify {
        /// 通知标题（非空）。
        title: String,

        /// 可选通知正文（未传时为空字符串）。
        body: String,
    },

    /// `spooky dialog <标题> [<说明>] [<内容>]`：请求宿主在发起窗口弹出对话框。
    Dialog {
        /// 对话框标题（非空）。
        title: String,

        /// 对话框说明文字（未传时为空字符串）。
        message: String,

        /// 对话框附加详情内容（未传时为空字符串）。
        content: String,
    },

    /// `spooky diff-view <unified|side-by-side|toggle>`：切换全局 Diff 视图。
    DiffView {
        /// 目标切换动作。
        action: ScriptDiffViewAction,
    },

    /// `spooky sidebar <fixed|floating|toggle|show|hide|toggle-visibility>`：切换侧边栏模式或显隐。
    Sidebar {
        /// 目标侧边栏动作。
        action: ScriptSidebarAction,
    },
}

impl ScriptCallbackCommand {
    /// 按 `spooky` CLI 严格校验并解析命令行参数切片（不含程序名 `spooky` 本身）。
    ///
    /// 校验规则与 macOS `bin/spooky` 完全一致：`notify` 接受 2–3 项且标题非空，`dialog` 接受 2–4 项且标题非空，
    /// `diff-view` 与 `sidebar` 严格接受 2 项且枚举取值匹配。
    pub fn parse_cli_arguments(arguments: &[String]) -> Option<Self> {
        let subcommand = arguments.first()?.as_str();

        match subcommand {
            "notify" if (2..=3).contains(&arguments.len()) && !arguments[1].is_empty() => {
                Some(Self::Notify {
                    title: arguments[1].clone(),
                    body: arguments.get(2).cloned().unwrap_or_default(),
                })
            }

            "dialog" if (2..=4).contains(&arguments.len()) && !arguments[1].is_empty() => {
                Some(Self::Dialog {
                    title: arguments[1].clone(),
                    message: arguments.get(2).cloned().unwrap_or_default(),
                    content: arguments.get(3).cloned().unwrap_or_default(),
                })
            }

            "diff-view" if arguments.len() == 2 => {
                let action = ScriptDiffViewAction::parse(&arguments[1])?;
                Some(Self::DiffView { action })
            }

            "sidebar" if arguments.len() == 2 => {
                let action = ScriptSidebarAction::parse(&arguments[1])?;
                Some(Self::Sidebar { action })
            }

            _ => None,
        }
    }
}

/// 传递给自定义工具栏脚本的 11 项标准 `SPOOKY_*` 环境变量枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomToolbarScriptVariable {
    /// 工作区根目录路径（本机为本机路径，远端为远端路径）。
    RepositoryPath,

    /// 工作区根目录末段名称。
    RepositoryName,

    /// 服务器仓库的 SSH 主机别名（本机仓库不设置）。
    SshHost,

    /// 当前分支短名（分离 `HEAD` 时不设置）。
    Branch,

    /// `HEAD` 指向的完整提交哈希（空仓库未提交时不设置）。
    Head,

    /// 当前分支上游引用（如 `origin/main`）。
    Upstream,

    /// 上游所在远端名称；无上游时回退查找名为 `origin` 的远端。
    Remote,

    /// 所匹配远端的获取地址。
    RemoteUrl,

    /// 当前全局 Diff 视图模式（`unified` 或 `side-by-side`）。
    DiffView,

    /// 当前常规版式侧边栏模式（`fixed` 或 `floating`）。
    SidebarMode,

    /// 当前窗口侧边栏是否可见（`1` 或 `0`）。
    SidebarVisible,
}

impl CustomToolbarScriptVariable {
    /// 全部 11 项标准 `SPOOKY_*` 环境变量列表，用于在合并继承环境时精确清理陈旧同名变量。
    pub const ALL: [Self; 11] = [
        Self::RepositoryPath,
        Self::RepositoryName,
        Self::SshHost,
        Self::Branch,
        Self::Head,
        Self::Upstream,
        Self::Remote,
        Self::RemoteUrl,
        Self::DiffView,
        Self::SidebarMode,
        Self::SidebarVisible,
    ];

    /// 返回环境变量键名。
    pub const fn env_key(&self) -> &'static str {
        match self {
            Self::RepositoryPath => "SPOOKY_REPOSITORY_PATH",
            Self::RepositoryName => "SPOOKY_REPOSITORY_NAME",
            Self::SshHost => "SPOOKY_SSH_HOST",
            Self::Branch => "SPOOKY_BRANCH",
            Self::Head => "SPOOKY_HEAD",
            Self::Upstream => "SPOOKY_UPSTREAM",
            Self::Remote => "SPOOKY_REMOTE",
            Self::RemoteUrl => "SPOOKY_REMOTE_URL",
            Self::DiffView => "SPOOKY_DIFF_VIEW",
            Self::SidebarMode => "SPOOKY_SIDEBAR_MODE",
            Self::SidebarVisible => "SPOOKY_SIDEBAR_VISIBLE",
        }
    }
}

/// 供脚本环境变量推导的轻量远端名称与获取地址对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrlEntry {
    /// 远端名称（可能包含 `/`）。
    pub name: String,

    /// 远端获取地址。
    pub url: String,
}

/// 构造 `SPOOKY_*` 环境变量所需的仓库与窗口快照输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomToolbarScriptVariables {
    /// 当前窗口打开的仓库位置。
    pub location: EngineRepositoryLocation,

    /// 当前检出的本地分支名；分离 `HEAD` 时为 `None`。
    pub head_branch: Option<String>,

    /// 当前 `HEAD` 提交哈希；未诞生提交时为 `None`。
    pub head_oid: Option<String>,

    /// 当前分支配置的上游跟踪分支（如 `origin/main`）。
    pub upstream: Option<String>,

    /// 仓库当前的远端配置列表。
    pub remotes: Vec<RemoteUrlEntry>,

    /// 当前全局 Diff 视图（`"unified"` 或 `"side-by-side"`）。
    pub diff_view: Option<String>,

    /// 当前侧边栏模式（`"fixed"` 或 `"floating"`）。
    pub sidebar_mode: Option<String>,

    /// 当前窗口侧边栏是否可见。
    pub sidebar_visible: Option<bool>,
}

impl CustomToolbarScriptVariables {
    /// 计算本次脚本运行应注入的 `SPOOKY_*` 键值映射（无值的项不包含在返回表中）。
    pub fn to_map(&self) -> HashMap<CustomToolbarScriptVariable, String> {
        let mut values = HashMap::new();
        values.insert(
            CustomToolbarScriptVariable::RepositoryPath,
            self.location.path().to_owned(),
        );
        values.insert(
            CustomToolbarScriptVariable::RepositoryName,
            self.location.leaf_name().to_owned(),
        );

        if let Some(host) = self.location.host() {
            values.insert(CustomToolbarScriptVariable::SshHost, host.to_owned());
        }

        if let Some(branch) = &self.head_branch {
            values.insert(CustomToolbarScriptVariable::Branch, branch.clone());
        }

        if let Some(oid) = &self.head_oid {
            values.insert(CustomToolbarScriptVariable::Head, oid.clone());
        }

        if let Some(upstream) = &self.upstream {
            values.insert(CustomToolbarScriptVariable::Upstream, upstream.clone());
        }

        // 上游写作 “远端/分支” 且远端名自身可能带 `/`，优先取最长前缀匹配，无上游时回退名为 `origin` 的远端。
        let upstream_text = self.upstream.as_deref().unwrap_or("");
        let matched_remote = self
            .remotes
            .iter()
            .filter(|remote| {
                upstream_text
                    .strip_prefix(remote.name.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            })
            .max_by_key(|remote| remote.name.len())
            .or_else(|| self.remotes.iter().find(|remote| remote.name == "origin"));

        if let Some(remote) = matched_remote {
            values.insert(CustomToolbarScriptVariable::Remote, remote.name.clone());
            values.insert(CustomToolbarScriptVariable::RemoteUrl, remote.url.clone());
        }

        if let Some(diff_view) = &self.diff_view {
            values.insert(CustomToolbarScriptVariable::DiffView, diff_view.clone());
        }

        if let Some(sidebar_mode) = &self.sidebar_mode {
            values.insert(
                CustomToolbarScriptVariable::SidebarMode,
                sidebar_mode.clone(),
            );
        }

        if let Some(visible) = self.sidebar_visible {
            values.insert(
                CustomToolbarScriptVariable::SidebarVisible,
                if visible { "1" } else { "0" }.to_owned(),
            );
        }

        values
    }
}

/// 合并宿主继承环境、本机 Git 执行环境变量与当前仓库的 `SPOOKY_*` 变量，并剔除继承环境中残留的旧 `SPOOKY_*` 键。
pub fn build_script_environment(
    inherited: &HashMap<String, String>,
    local_git_variables: &HashMap<String, String>,
    script_variables: &HashMap<CustomToolbarScriptVariable, String>,
) -> HashMap<String, String> {
    build_script_environment_for(
        inherited,
        local_git_variables,
        script_variables,
        current_platform(),
    )
}

/// 按指定目标平台键名语义合并宿主继承环境、本机 Git 变量与当前仓库的 `SPOOKY_*` 变量。
///
/// 在 `TargetPlatform::Windows` 下按 Unicode 大小写不敏感规则消除 `Path` / `PATH`、`Temp` / `TEMP`、
/// `Tmp` / `TMP` 及任意大小写残留 `spooky_*` 键的重复冲突；在 `TargetPlatform::Unix` 下保持大小写敏感。
pub fn build_script_environment_for(
    inherited: &HashMap<String, String>,
    local_git_variables: &HashMap<String, String>,
    script_variables: &HashMap<CustomToolbarScriptVariable, String>,
    platform: TargetPlatform,
) -> HashMap<String, String> {
    match platform {
        TargetPlatform::Unix => {
            let mut env = inherited.clone();

            for (key, value) in local_git_variables {
                env.insert(key.clone(), value.clone());
            }

            for variable in CustomToolbarScriptVariable::ALL {
                match script_variables.get(&variable) {
                    Some(value) => {
                        env.insert(variable.env_key().to_owned(), value.clone());
                    }

                    None => {
                        env.remove(variable.env_key());
                    }
                }
            }

            env
        }

        TargetPlatform::Windows => {
            let mut env = HashMap::with_capacity(
                inherited.len() + local_git_variables.len() + script_variables.len(),
            );

            for (key, value) in sorted_windows_env_entries(inherited) {
                insert_windows_env_ci(&mut env, key, value);
            }

            for (key, value) in sorted_windows_env_entries(local_git_variables) {
                insert_windows_env_ci(&mut env, key, value);
            }

            for variable in CustomToolbarScriptVariable::ALL {
                remove_windows_env_ci(&mut env, variable.env_key());

                if let Some(value) = script_variables.get(&variable) {
                    env.insert(variable.env_key().to_owned(), value.clone());
                }
            }

            env
        }
    }
}

/// 一次自定义工具栏脚本执行的纯值请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptExecutionRequest {
    /// 用户编写的脚本文本。
    pub script: String,

    /// 脚本关联的目标仓库位置（决定本机仓库根或用户主目录作为工作目录）。
    pub repository: EngineRepositoryLocation,

    /// 已合并完成的子进程环境变量表。
    pub environment: HashMap<String, String>,
}

/// 自定义工具栏脚本正常或非零退出后的纯值执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptExecutionResult {
    /// 进程退出码（`0` 表示成功）；若在 Unix 上因信号终止则为 `None`。
    pub exit_code: Option<i32>,

    /// Unix 上未捕获终止信号编号；正常退出或 Windows 平台为 `None`。
    pub termination_signal: Option<i32>,

    /// 合并后的标准输出与标准错误尾部摘要（上限 64 KiB）。
    pub output: String,
}

/// 自定义工具栏脚本运行器失败分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptRunnerError {
    /// 脚本临时目录、`spooky` 命令入口或回调通道准备失败。
    PreparationFailed {
        /// 诊断描述。
        diagnostic: String,
    },

    /// 解释器不存在或子进程无法启动。
    LaunchFailed {
        /// 包含可选 `#!` 行与系统错误说明的诊断文本。
        diagnostic: String,
    },

    /// 脚本执行被取消。
    Cancelled,
}

impl fmt::Display for ScriptRunnerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreparationFailed { diagnostic } => {
                write!(formatter, "failed to prepare toolbar script: {diagnostic}")
            }

            Self::LaunchFailed { diagnostic } => {
                write!(formatter, "failed to launch toolbar script: {diagnostic}")
            }

            Self::Cancelled => formatter.write_str("toolbar script execution cancelled"),
        }
    }
}

impl std::error::Error for ScriptRunnerError {}

/// 实时接收脚本运行期间发回宿主的回调指令闭包类型。
pub type ScriptCommandSink = Arc<dyn Fn(ScriptCallbackCommand) + Send + Sync>;

/// 自定义工具栏脚本运行端口，由宿主平台执行脚本并按序回传 `spooky` 命令回调。
pub trait ScriptRunnerPort: Send + Sync + 'static {
    /// 执行自定义脚本并在运行期间实时交付回调指令；退出前须保证排空所有在途回调。
    fn run<'a>(
        &'a self,
        request: ScriptExecutionRequest,
        on_command: ScriptCommandSink,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Result<ScriptExecutionResult, ScriptRunnerError>>;
}

/// 按确定性次序排列表内环境变量条目（先小写后大写），避免 `HashMap` 随机迭代顺序影响 Windows 去重结果。
fn sorted_windows_env_entries(env: &HashMap<String, String>) -> Vec<(&str, &str)> {
    let mut entries: Vec<(&str, &str)> = env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();

    entries.sort_by(|left, right| {
        left.0
            .to_lowercase()
            .cmp(&right.0.to_lowercase())
            .then_with(|| right.0.cmp(left.0))
    });

    entries
}

/// 在 Windows 语义下按 Unicode 大小写不敏感移除全部同名旧键。
fn remove_windows_env_ci(env: &mut HashMap<String, String>, target_key: &str) {
    let lowered = target_key.to_lowercase();
    env.retain(|existing_key, _| existing_key.to_lowercase() != lowered);
}

/// 在 Windows 语义下先移除全部大小写同名旧键，再写入最新键值对。
fn insert_windows_env_ci(env: &mut HashMap<String, String>, key: &str, value: &str) {
    remove_windows_env_ci(env, key);
    env.insert(key.to_owned(), value.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_script_environment_for_windows_deduplicates_case_variants_and_scrubs_spooky_keys() {
        let mut inherited = HashMap::new();
        inherited.insert("Path".to_owned(), r"C:\Windows\System32".to_owned());
        inherited.insert("Temp".to_owned(), r"C:\OldTemp".to_owned());
        inherited.insert("Tmp".to_owned(), r"C:\OldTmp".to_owned());
        inherited.insert("spooky_ssh_host".to_owned(), "stale-lower".to_owned());
        inherited.insert("Spooky_Branch".to_owned(), "stale-branch".to_owned());
        inherited.insert("ä_custom".to_owned(), "old-unicode".to_owned());

        let mut overrides = HashMap::new();
        overrides.insert("PATH".to_owned(), r"C:\CustomTools".to_owned());
        overrides.insert("TEMP".to_owned(), r"C:\NewTemp".to_owned());
        overrides.insert("TMP".to_owned(), r"C:\NewTmp".to_owned());
        overrides.insert("Ä_CUSTOM".to_owned(), "new-unicode".to_owned());

        let mut script_vars = HashMap::new();
        script_vars.insert(
            CustomToolbarScriptVariable::RepositoryPath,
            r"C:\Work\Spooky".to_owned(),
        );
        script_vars.insert(CustomToolbarScriptVariable::Branch, "main".to_owned());

        let merged = build_script_environment_for(
            &inherited,
            &overrides,
            &script_vars,
            TargetPlatform::Windows,
        );

        // 所有大小写形式的旧 `spooky_ssh_host` 必须被彻底清除。
        assert!(
            !merged
                .keys()
                .any(|key| key.eq_ignore_ascii_case("SPOOKY_SSH_HOST"))
        );

        // `SPOOKY_BRANCH` 仅保留单一规范大写键。
        let branch_keys: Vec<_> = merged
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("SPOOKY_BRANCH"))
            .collect();
        assert_eq!(branch_keys.len(), 1);
        assert_eq!(branch_keys[0].0, "SPOOKY_BRANCH");
        assert_eq!(branch_keys[0].1, "main");

        // 显式覆盖的 `PATH`、`TEMP`、`TMP` 与 Unicode 键均清除旧大小写变体且不残留双键。
        for (expected_key, expected_val) in [
            ("PATH", r"C:\CustomTools"),
            ("TEMP", r"C:\NewTemp"),
            ("TMP", r"C:\NewTmp"),
            ("Ä_CUSTOM", "new-unicode"),
        ] {
            let matches: Vec<_> = merged
                .iter()
                .filter(|(key, _)| key.to_lowercase() == expected_key.to_lowercase())
                .collect();

            assert_eq!(
                matches.len(),
                1,
                "expected single entry for {expected_key}, got: {matches:?}"
            );
            assert_eq!(matches[0].0, expected_key);
            assert_eq!(matches[0].1, expected_val);
        }

        // Unix 语义保持大小写敏感，不误删不同大小写的非受控变量。
        let unix_merged = build_script_environment_for(
            &inherited,
            &overrides,
            &script_vars,
            TargetPlatform::Unix,
        );
        assert_eq!(
            unix_merged.get("spooky_ssh_host"),
            Some(&"stale-lower".to_owned())
        );
        assert_eq!(unix_merged.get("Temp"), Some(&r"C:\OldTemp".to_owned()));
        assert_eq!(unix_merged.get("TEMP"), Some(&r"C:\NewTemp".to_owned()));
    }
}
