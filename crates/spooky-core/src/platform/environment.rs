//! 宿主机 Git 程序、SSH Agent 与签名密钥查找环境探测端口。

use std::collections::HashMap;

use crate::repository::GitVersion;
use crate::runtime::CancelToken;

use super::PlatformFuture;

/// 本机探测到的单个 Git 可执行程序及其版本信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredGitProgram {
    /// Git 可执行文件的本机绝对路径（作为稳定标识）。
    pub path: String,

    /// `git --version` 去掉 `git version ` 前缀后的原始版本文本；探测失败时为 `None`。
    pub version_text: Option<String>,

    /// 解析后的三段语义版本号；无法解析时为 `None`。
    pub version: Option<GitVersion>,

    /// 是否为当前平台的默认系统 Git 入口。
    pub is_default_system: bool,
}

impl DiscoveredGitProgram {
    /// 判断该 Git 程序版本是否满足 Spooky 的最低版本要求（`>= 2.41.0`）。
    pub fn is_supported(&self) -> bool {
        self.version
            .is_some_and(|version| version >= GitVersion::MINIMUM)
    }
}

/// 宿主机本机命令行工具与代理环境发现端口。
pub trait HostEnvironmentPort: Send + Sync + 'static {
    /// 探测本机已安装且满足最低版本要求的 Git 可执行文件列表（保持候选优先级并去重）。
    fn discover_git_programs<'a>(
        &'a self,
        additional_paths: &'a [String],
        cancel: CancelToken,
    ) -> PlatformFuture<'a, Vec<DiscoveredGitProgram>>;

    /// 解析当前应使用的本机 SSH Agent 端点（Unix 为 `SSH_AUTH_SOCK` 路径，Windows 支持命名管道或环境变量）。
    fn resolve_ssh_agent_endpoint(
        &self,
        custom_variables: &HashMap<String, String>,
        inherited_environment: &HashMap<String, String>,
    ) -> Option<String>;

    /// 检查指定的本机 SSH Agent 端点当前是否正在运行并可响应 `ssh-add -l`（退出码 `0` 或 `1` 均视为在线）。
    fn is_ssh_agent_running<'a>(
        &'a self,
        endpoint: Option<&'a str>,
        cancel: CancelToken,
    ) -> PlatformFuture<'a, bool>;

    /// 返回查找本机 `gpg` 可执行文件的候选目录列表（进程 `PATH` 在前，平台常见安装位置在后）。
    fn gpg_search_paths(&self, inherited_path: Option<&str>) -> Vec<String>;

    /// 返回本机 `ssh-add` 可执行文件的路径或程序名，供 `list_local_signing_keys` 调用。
    fn ssh_add_executable(&self) -> String;
}
