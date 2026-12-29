//! Windows 外部 Diff 与三方 Merge 工具注册表发现与命令行组装器。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use spooky_core::platform::{
    ExternalToolInvocation, ExternalToolKind, ExternalToolRequest, PlatformError,
};
use spooky_core::runtime::CancelToken;

use crate::environment::{
    WindowsEnvironmentSnapshot, is_absolute_host_path, join_windows_path,
    normalize_windows_dedup_key, resolve_in_path_list, strip_wrapping_quotes,
};

/// Windows 上全部受支持的外部比较与三方合并工具清单。
pub const SUPPORTED_EXTERNAL_TOOLS: [ExternalToolKind; 6] = [
    ExternalToolKind::VisualStudioCode,
    ExternalToolKind::BeyondCompare,
    ExternalToolKind::WinMerge,
    ExternalToolKind::KDiff3,
    ExternalToolKind::P4Merge,
    ExternalToolKind::AraxisMerge,
];

/// 本机已安装且可直接原生启动的单个 Windows 外部工具。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredExternalTool {
    /// 外部工具种类。
    pub kind: ExternalToolKind,

    /// 优先解析出的无 shell 原生可执行文件绝对路径。
    pub executable: PathBuf,
}

/// 供纯函数单元测试注入的外部工具发现上下文快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalToolDiscoveryContext {
    /// 宿主机环境目录与 `PATH` 快照。
    pub environment: WindowsEnvironmentSnapshot,
}

impl ExternalToolDiscoveryContext {
    /// 从当前宿主机采集环境目录与 `PATH` 快照。
    pub fn from_current_host() -> Self {
        Self {
            environment: WindowsEnvironmentSnapshot::from_current_host(),
        }
    }
}

/// 在当前 Windows 宿主机上按注册表 `App Paths` → 常见安装路径 → `PATH` 的顺序发现指定外部工具。
pub fn discover_tool(kind: ExternalToolKind) -> Option<DiscoveredExternalTool> {
    let context = ExternalToolDiscoveryContext::from_current_host();

    #[cfg(windows)]
    let app_path_lookup = crate::environment::read_app_path_registry;

    #[cfg(not(windows))]
    let app_path_lookup = |_: &str| -> Option<String> { None };

    discover_tool_with_probes(kind, &context, app_path_lookup, |candidate| {
        Path::new(candidate).is_file()
    })
}

/// 扫描全部 6 款 Windows 主流外部比较 / 合并工具，返回当前已安装的清单。
pub fn discover_installed_tools() -> Vec<DiscoveredExternalTool> {
    SUPPORTED_EXTERNAL_TOOLS
        .iter()
        .copied()
        .filter_map(discover_tool)
        .collect()
}

/// 纯函数发现指定 Windows 外部工具，便于跨平台单元测试注入注册表与文件系统探针。
pub fn discover_tool_with_probes<R, E>(
    kind: ExternalToolKind,
    context: &ExternalToolDiscoveryContext,
    mut read_app_path: R,
    mut file_exists: E,
) -> Option<DiscoveredExternalTool>
where
    R: FnMut(&str) -> Option<String>,
    E: FnMut(&str) -> bool,
{
    let candidates = collect_tool_candidates(kind, context, &mut read_app_path, &mut file_exists);

    for candidate in candidates {
        let preferred = upgrade_preferred_executable(kind, &candidate, &mut file_exists);

        if file_exists(&preferred) {
            return Some(DiscoveredExternalTool {
                kind,
                executable: PathBuf::from(preferred),
            });
        }

        if preferred != candidate && file_exists(&candidate) {
            return Some(DiscoveredExternalTool {
                kind,
                executable: PathBuf::from(candidate),
            });
        }
    }

    None
}

/// 组装不经 shell 展开的外部工具原生进程启动参数（覆盖全部 6 款工具的 Diff 与三方 Merge）。
pub fn build_invocation(
    kind: ExternalToolKind,
    executable: &Path,
    request: &ExternalToolRequest,
) -> ExternalToolInvocation {
    let mut arguments = match request {
        ExternalToolRequest::Diff { left, right } => build_diff_arguments(kind, left, right),

        ExternalToolRequest::Merge {
            local,
            remote,
            base,
            merged,
            has_base,
        } => build_merge_arguments(kind, local, remote, base, merged, *has_base),
    };

    // Beyond Compare 最终仍指向 GUI 入口 `BCompare.exe` 时前置 `"/solo"`，防止单实例移交导致进程提前退出。
    if kind == ExternalToolKind::BeyondCompare && is_beyond_compare_gui_executable(executable) {
        arguments.insert(0, "/solo".to_owned());
    }

    ExternalToolInvocation {
        executable: executable.to_path_buf(),
        arguments,
    }
}

/// 在后台异步启动外部工具并等待该直接子进程退出，采用空 stdio 分离与仅限直接子进程的取消清理。
///
/// 外部 GUI 工具首次启动时可能派生常驻多窗口主进程，保持独立 stdio 与不挂载连坐进程树销毁策略，
/// 确保退出判定准确且取消时仅终止直接等待子进程；外部 Diff 工具常以退出码 `1` 表示存在差异，因此非零退出码视为正常完成。
pub async fn launch_external_tool(
    invocation: &ExternalToolInvocation,
    cancel: CancelToken,
) -> Result<(), PlatformError> {
    if !invocation.executable.is_file() {
        return Err(PlatformError::NotFound {
            path: invocation.executable.to_string_lossy().into_owned(),
        });
    }

    if cancel.is_cancelled() {
        return Ok(());
    }

    let mut command = tokio::process::Command::new(&invocation.executable);

    command
        .args(&invocation.arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(false);

    let mut child = command
        .spawn()
        .map_err(|error| PlatformError::LaunchFailed {
            diagnostic: error.to_string(),
        })?;

    tokio::select! {
        wait_result = child.wait() => {
            wait_result.map_err(|error| PlatformError::LaunchFailed {
                diagnostic: error.to_string(),
            })?;

            Ok(())
        }

        () = cancel.cancelled() => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Ok(())
        }
    }
}

/// 按工具种类校验能力、自动发现可执行程序、组装参数并异步启动外部比较 / 合并工具；未安装时返回 `ToolNotInstalled`。
pub async fn launch_tool_for_kind(
    kind: ExternalToolKind,
    request: &ExternalToolRequest,
    cancel: CancelToken,
) -> Result<(), PlatformError> {
    validate_external_tool_request(kind, request)?;

    let discovered = discover_tool(kind).ok_or_else(|| PlatformError::ToolNotInstalled {
        tool_name: kind.display_name().to_owned(),
    })?;

    let invocation = build_invocation(kind, &discovered.executable, request);
    launch_external_tool(&invocation, cancel).await
}

/// 校验外部工具是否支持当前请求形态（如拒绝不支持目录对比的工具对比目录路径）。
fn validate_external_tool_request(
    kind: ExternalToolKind,
    request: &ExternalToolRequest,
) -> Result<(), PlatformError> {
    if let ExternalToolRequest::Diff { left, right } = request
        && !kind.supports_directory_diff()
        && (left.is_dir() || right.is_dir())
    {
        return Err(PlatformError::Unsupported {
            detail: format!("{} does not support directory diff", kind.display_name()),
        });
    }

    Ok(())
}

/// 组装指定外部工具的 Diff 参数数组。
fn build_diff_arguments(kind: ExternalToolKind, left: &Path, right: &Path) -> Vec<String> {
    let left_str = left.to_string_lossy().into_owned();
    let right_str = right.to_string_lossy().into_owned();

    match kind {
        ExternalToolKind::VisualStudioCode => {
            vec![
                "--wait".to_owned(),
                "--diff".to_owned(),
                left_str,
                right_str,
            ]
        }

        ExternalToolKind::BeyondCompare | ExternalToolKind::KDiff3 | ExternalToolKind::P4Merge => {
            vec![left_str, right_str]
        }

        // `/e` 允许 Esc 关闭，`/ub` 不写最近文件历史，`/s-` 禁用单实例移交，`/r` 递归目录对比，`/wl` 锁定左栏只读。
        ExternalToolKind::WinMerge => {
            vec![
                "/e".to_owned(),
                "/ub".to_owned(),
                "/s-".to_owned(),
                "/r".to_owned(),
                "/wl".to_owned(),
                left_str,
                right_str,
            ]
        }

        ExternalToolKind::AraxisMerge => {
            vec!["/wait".to_owned(), "/2".to_owned(), left_str, right_str]
        }
    }
}

/// 组装指定外部工具的三方（或无共同祖先回退两方）Merge 参数数组。
fn build_merge_arguments(
    kind: ExternalToolKind,
    local: &Path,
    remote: &Path,
    base: &Path,
    merged: &Path,
    has_base: bool,
) -> Vec<String> {
    let local_str = local.to_string_lossy().into_owned();
    let remote_str = remote.to_string_lossy().into_owned();
    let base_str = base.to_string_lossy().into_owned();
    let merged_str = merged.to_string_lossy().into_owned();

    match kind {
        ExternalToolKind::VisualStudioCode => vec![
            "--wait".to_owned(),
            "--merge".to_owned(),
            local_str,
            remote_str,
            base_str,
            merged_str,
        ],

        // Windows 下 `BComp.exe` / `BComp.com` 原生阻塞等待会话关闭，参数顺序与 macOS `bcomp` 一致。
        ExternalToolKind::BeyondCompare => vec![local_str, remote_str, base_str, merged_str],

        // WinMerge 左栏 `local` 与右栏 `remote` 只读，中栏 `base` 作为唯一可编辑合并目标并经 `/am` 自动合并与 `/o` 输出至 `merged`。
        ExternalToolKind::WinMerge => vec![
            "/e".to_owned(),
            "/ub".to_owned(),
            "/s-".to_owned(),
            "/wl".to_owned(),
            "/wr".to_owned(),
            "/am".to_owned(),
            local_str,
            base_str,
            remote_str,
            "/o".to_owned(),
            merged_str,
        ],

        // KDiff3 仅在存在共同祖先时传入 `base` 文件，否则按两路合并调用。
        ExternalToolKind::KDiff3 => {
            if has_base {
                vec![base_str, local_str, remote_str, "-o".to_owned(), merged_str]
            } else {
                vec![local_str, remote_str, "-o".to_owned(), merged_str]
            }
        }

        ExternalToolKind::P4Merge => vec![base_str, local_str, remote_str, merged_str],

        ExternalToolKind::AraxisMerge => vec![
            "/wait".to_owned(),
            "/a2".to_owned(),
            "/3".to_owned(),
            local_str,
            base_str,
            remote_str,
            merged_str,
        ],
    }
}

/// 按注册表 `App Paths` → 常见安装路径 → `PATH` 的优先序汇总候选路径并去重。
fn collect_tool_candidates<R, E>(
    kind: ExternalToolKind,
    context: &ExternalToolDiscoveryContext,
    read_app_path: &mut R,
    file_exists: &mut E,
) -> Vec<String>
where
    R: FnMut(&str) -> Option<String>,
    E: FnMut(&str) -> bool,
{
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();

    // 1. 注册表 `App Paths` 登记项（仅接受绝对路径）。
    for reg_exe in app_paths_registry_names(kind) {
        if let Some(raw_path) = read_app_path(reg_exe) {
            let trimmed = strip_wrapping_quotes(raw_path.trim());

            if is_absolute_host_path(trimmed) {
                push_unique(&mut candidates, &mut seen, trimmed.to_owned());
            }
        }
    }

    // 2. 常见默认安装路径。
    for path in standard_install_paths(kind, &context.environment) {
        push_unique(&mut candidates, &mut seen, path);
    }

    // 3. 系统 `PATH` 中的可执行文件。
    for exe_name in path_lookup_names(kind) {
        let hits = resolve_in_path_list(
            exe_name,
            context.environment.path_env.as_deref(),
            &mut *file_exists,
        );

        for hit in hits {
            push_unique(&mut candidates, &mut seen, hit);
        }
    }

    candidates
}

/// 返回指定外部工具在 Windows 注册表 `App Paths` 中的优先查询文件名。
fn app_paths_registry_names(kind: ExternalToolKind) -> &'static [&'static str] {
    match kind {
        ExternalToolKind::VisualStudioCode => &["Code.exe"],
        ExternalToolKind::BeyondCompare => &["BComp.exe", "BComp.com", "BCompare.exe"],
        ExternalToolKind::WinMerge => &["WinMergeU.exe"],
        ExternalToolKind::KDiff3 => &["kdiff3.exe"],
        ExternalToolKind::P4Merge => &["p4merge.exe"],
        ExternalToolKind::AraxisMerge => &["ConsoleCompare.exe", "Compare.exe"],
    }
}

/// 返回指定外部工具在系统 `PATH` 中的优先查找文件名。
fn path_lookup_names(kind: ExternalToolKind) -> &'static [&'static str] {
    match kind {
        ExternalToolKind::VisualStudioCode => &["Code.exe", "code.cmd"],
        ExternalToolKind::BeyondCompare => &["BComp.exe", "BComp.com", "BCompare.exe"],
        ExternalToolKind::WinMerge => &["WinMergeU.exe"],
        ExternalToolKind::KDiff3 => &["kdiff3.exe"],
        ExternalToolKind::P4Merge => &["p4merge.exe"],
        ExternalToolKind::AraxisMerge => &["ConsoleCompare.exe", "Compare.exe"],
    }
}

/// 根据宿主机目录环境变量组装指定外部工具的常见安装候选路径。
fn standard_install_paths(kind: ExternalToolKind, env: &WindowsEnvironmentSnapshot) -> Vec<String> {
    let mut paths = Vec::new();
    let local_app_data = env
        .local_app_data
        .as_deref()
        .map(|s| strip_wrapping_quotes(s.trim()))
        .filter(|s| is_absolute_host_path(s));
    let program_files = env
        .program_files
        .as_deref()
        .map(|s| strip_wrapping_quotes(s.trim()))
        .filter(|s| is_absolute_host_path(s));
    let program_files_x86 = env
        .program_files_x86
        .as_deref()
        .map(|s| strip_wrapping_quotes(s.trim()))
        .filter(|s| is_absolute_host_path(s));

    match kind {
        ExternalToolKind::VisualStudioCode => {
            // 优先使用原生 `Code.exe` 而非 `bin\code.cmd`，彻底规避 `cmd.exe` 批处理参数注入风险。
            if let Some(dir) = local_app_data {
                paths.push(join_windows_path(
                    dir,
                    r"Programs\Microsoft VS Code\Code.exe",
                ));
            }

            if let Some(dir) = program_files {
                paths.push(join_windows_path(dir, r"Microsoft VS Code\Code.exe"));
            }

            if let Some(dir) = program_files_x86 {
                paths.push(join_windows_path(dir, r"Microsoft VS Code\Code.exe"));
            }

            if let Some(dir) = local_app_data {
                paths.push(join_windows_path(
                    dir,
                    r"Programs\Microsoft VS Code\bin\code.cmd",
                ));
            }

            if let Some(dir) = program_files {
                paths.push(join_windows_path(dir, r"Microsoft VS Code\bin\code.cmd"));
            }
        }

        ExternalToolKind::BeyondCompare => {
            for base in [program_files, program_files_x86, local_app_data]
                .into_iter()
                .flatten()
            {
                paths.push(join_windows_path(base, r"Beyond Compare 5\BComp.exe"));
                paths.push(join_windows_path(base, r"Beyond Compare 5\BComp.com"));
                paths.push(join_windows_path(base, r"Beyond Compare 5\BCompare.exe"));
                paths.push(join_windows_path(base, r"Beyond Compare 4\BComp.exe"));
                paths.push(join_windows_path(base, r"Beyond Compare 4\BComp.com"));
                paths.push(join_windows_path(base, r"Beyond Compare 4\BCompare.exe"));
            }
        }

        ExternalToolKind::WinMerge => {
            for base in [program_files, program_files_x86, local_app_data]
                .into_iter()
                .flatten()
            {
                paths.push(join_windows_path(base, r"WinMerge\WinMergeU.exe"));
            }
        }

        ExternalToolKind::KDiff3 => {
            for base in [program_files, program_files_x86, local_app_data]
                .into_iter()
                .flatten()
            {
                paths.push(join_windows_path(base, r"KDiff3\bin\kdiff3.exe"));
                paths.push(join_windows_path(base, r"KDiff3\kdiff3.exe"));
            }
        }

        ExternalToolKind::P4Merge => {
            for base in [program_files, program_files_x86].into_iter().flatten() {
                paths.push(join_windows_path(base, r"Perforce\p4merge.exe"));
            }
        }

        ExternalToolKind::AraxisMerge => {
            for base in [program_files, program_files_x86].into_iter().flatten() {
                paths.push(join_windows_path(
                    base,
                    r"Araxis\Araxis Merge\ConsoleCompare.exe",
                ));
                paths.push(join_windows_path(base, r"Araxis\Araxis Merge\Compare.exe"));
            }
        }
    }

    paths
}

/// 将批处理包装器或非阻塞 GUI 入口升级为同布局下更安全或原生阻塞的可执行程序。
///
/// - VS Code / Insiders / Cursor：将 `bin\*.cmd` 与 Scoop `shims\*.cmd` 升级为对应原生 `.exe`。
/// - Beyond Compare：将 `BCompare.exe` 依次尝试升级为同目录原生阻塞的 `BComp.exe` / `BComp.com`。
/// - Araxis Merge：将 GUI `Compare.exe` 升级为同目录阻塞式命令行入口 `ConsoleCompare.exe`。
fn upgrade_preferred_executable<E>(
    kind: ExternalToolKind,
    candidate: &str,
    file_exists: &mut E,
) -> String
where
    E: FnMut(&str) -> bool,
{
    let normalized = candidate.replace('/', r"\");
    let lowered = normalized.to_ascii_lowercase();

    match kind {
        ExternalToolKind::VisualStudioCode => {
            const EDITOR_CMD_UPGRADES: [(&str, &str); 6] = [
                (r"\bin\code.cmd", r"\Code.exe"),
                (r"\bin\code-insiders.cmd", r"\Code - Insiders.exe"),
                (r"\bin\cursor.cmd", r"\Cursor.exe"),
                (r"\shims\code.cmd", r"\apps\vscode\current\Code.exe"),
                (
                    r"\shims\code-insiders.cmd",
                    r"\apps\vscode-insiders\current\Code - Insiders.exe",
                ),
                (r"\shims\cursor.cmd", r"\apps\cursor\current\Cursor.exe"),
            ];

            for (cmd_suffix, native_suffix) in EDITOR_CMD_UPGRADES {
                if let Some(prefix) = lowered.strip_suffix(cmd_suffix) {
                    let native = format!("{}{native_suffix}", &normalized[..prefix.len()]);

                    if file_exists(&native) {
                        return native;
                    }
                }
            }
        }

        ExternalToolKind::BeyondCompare => {
            if let Some(prefix) = lowered.strip_suffix(r"\bcompare.exe") {
                for blocking_name in ["BComp.exe", "BComp.com"] {
                    let blocking = format!(r"{}\{blocking_name}", &normalized[..prefix.len()]);

                    if file_exists(&blocking) {
                        return blocking;
                    }
                }
            }
        }

        ExternalToolKind::AraxisMerge => {
            if let Some(prefix) = lowered.strip_suffix(r"\compare.exe") {
                let console_compare =
                    format!(r"{}\ConsoleCompare.exe", &normalized[..prefix.len()]);

                if file_exists(&console_compare) {
                    return console_compare;
                }
            }
        }

        _ => {}
    }

    candidate.to_owned()
}

/// 判断可执行文件路径的末段文件名是否为 Beyond Compare 非阻塞 GUI 入口 `BCompare.exe`。
fn is_beyond_compare_gui_executable(executable: &Path) -> bool {
    let raw = executable.to_string_lossy();
    let leaf = raw
        .trim()
        .trim_matches('"')
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty());

    leaf.is_some_and(|name| name.eq_ignore_ascii_case("bcompare.exe"))
}

/// 按 Windows 大小写不敏感键去重后追加候选路径。
fn push_unique(list: &mut Vec<String>, seen: &mut HashSet<String>, candidate: String) {
    let key = normalize_windows_dedup_key(&candidate);

    if seen.insert(key) {
        list.push(candidate);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_invocation_matches_all_six_tools_for_diff_and_merge() {
        let left = PathBuf::from(r"C:\Temp\left file.rs");
        let right = PathBuf::from(r"C:\Temp\right & file.rs");
        let local = PathBuf::from(r"C:\Temp\local.rs");
        let remote = PathBuf::from(r"C:\Temp\remote.rs");
        let base = PathBuf::from(r"C:\Temp\base.rs");
        let merged = PathBuf::from(r"C:\Temp\merged.rs");

        let diff_req = ExternalToolRequest::Diff {
            left: left.clone(),
            right: right.clone(),
        };
        let merge_with_base = ExternalToolRequest::Merge {
            local: local.clone(),
            remote: remote.clone(),
            base: base.clone(),
            merged: merged.clone(),
            has_base: true,
        };
        let merge_without_base = ExternalToolRequest::Merge {
            local: local.clone(),
            remote: remote.clone(),
            base: base.clone(),
            merged: merged.clone(),
            has_base: false,
        };

        // 1. Visual Studio Code
        let vscode = Path::new(r"C:\Programs\VS Code\Code.exe");
        assert_eq!(
            build_invocation(ExternalToolKind::VisualStudioCode, vscode, &diff_req).arguments,
            vec![
                "--wait",
                "--diff",
                r"C:\Temp\left file.rs",
                r"C:\Temp\right & file.rs"
            ]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::VisualStudioCode, vscode, &merge_with_base)
                .arguments,
            vec![
                "--wait",
                "--merge",
                r"C:\Temp\local.rs",
                r"C:\Temp\remote.rs",
                r"C:\Temp\base.rs",
                r"C:\Temp\merged.rs",
            ]
        );

        // 2. Beyond Compare (`BComp.exe`)
        let bcomp = Path::new(r"C:\Program Files\Beyond Compare 5\BComp.exe");
        assert_eq!(
            build_invocation(ExternalToolKind::BeyondCompare, bcomp, &diff_req).arguments,
            vec![r"C:\Temp\left file.rs", r"C:\Temp\right & file.rs"]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::BeyondCompare, bcomp, &merge_with_base).arguments,
            vec![
                r"C:\Temp\local.rs",
                r"C:\Temp\remote.rs",
                r"C:\Temp\base.rs",
                r"C:\Temp\merged.rs",
            ]
        );

        // 3. WinMerge（三栏模式：左右只读，中栏作为自动合并目标保存至 `/o`）
        let winmerge = Path::new(r"C:\Program Files\WinMerge\WinMergeU.exe");
        assert_eq!(
            build_invocation(ExternalToolKind::WinMerge, winmerge, &diff_req).arguments,
            vec![
                "/e",
                "/ub",
                "/s-",
                "/r",
                "/wl",
                r"C:\Temp\left file.rs",
                r"C:\Temp\right & file.rs"
            ]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::WinMerge, winmerge, &merge_with_base).arguments,
            vec![
                "/e",
                "/ub",
                "/s-",
                "/wl",
                "/wr",
                "/am",
                r"C:\Temp\local.rs",
                r"C:\Temp\base.rs",
                r"C:\Temp\remote.rs",
                "/o",
                r"C:\Temp\merged.rs",
            ]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::WinMerge, winmerge, &merge_without_base).arguments,
            vec![
                "/e",
                "/ub",
                "/s-",
                "/wl",
                "/wr",
                "/am",
                r"C:\Temp\local.rs",
                r"C:\Temp\base.rs",
                r"C:\Temp\remote.rs",
                "/o",
                r"C:\Temp\merged.rs",
            ]
        );

        // 4. KDiff3（有 base 与无 base 分支）
        let kdiff3 = Path::new(r"C:\Program Files\KDiff3\bin\kdiff3.exe");
        assert_eq!(
            build_invocation(ExternalToolKind::KDiff3, kdiff3, &diff_req).arguments,
            vec![r"C:\Temp\left file.rs", r"C:\Temp\right & file.rs"]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::KDiff3, kdiff3, &merge_with_base).arguments,
            vec![
                r"C:\Temp\base.rs",
                r"C:\Temp\local.rs",
                r"C:\Temp\remote.rs",
                "-o",
                r"C:\Temp\merged.rs",
            ]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::KDiff3, kdiff3, &merge_without_base).arguments,
            vec![
                r"C:\Temp\local.rs",
                r"C:\Temp\remote.rs",
                "-o",
                r"C:\Temp\merged.rs",
            ]
        );

        // 5. P4Merge
        let p4merge = Path::new(r"C:\Program Files\Perforce\p4merge.exe");
        assert_eq!(
            build_invocation(ExternalToolKind::P4Merge, p4merge, &diff_req).arguments,
            vec![r"C:\Temp\left file.rs", r"C:\Temp\right & file.rs"]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::P4Merge, p4merge, &merge_with_base).arguments,
            vec![
                r"C:\Temp\base.rs",
                r"C:\Temp\local.rs",
                r"C:\Temp\remote.rs",
                r"C:\Temp\merged.rs",
            ]
        );

        // 6. Araxis Merge (`Compare.exe`)
        let araxis = Path::new(r"C:\Program Files\Araxis\Araxis Merge\Compare.exe");
        assert_eq!(
            build_invocation(ExternalToolKind::AraxisMerge, araxis, &diff_req).arguments,
            vec![
                "/wait",
                "/2",
                r"C:\Temp\left file.rs",
                r"C:\Temp\right & file.rs"
            ]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::AraxisMerge, araxis, &merge_with_base).arguments,
            vec![
                "/wait",
                "/a2",
                "/3",
                r"C:\Temp\local.rs",
                r"C:\Temp\base.rs",
                r"C:\Temp\remote.rs",
                r"C:\Temp\merged.rs",
            ]
        );
    }

    #[test]
    fn discover_tool_upgrades_vscode_cmd_shim_and_bcompare_to_native_blocking_binaries() {
        let context = ExternalToolDiscoveryContext {
            environment: WindowsEnvironmentSnapshot {
                local_app_data: Some(r"C:\Users\Alice\AppData\Local".to_owned()),
                program_files: Some(r"C:\Program Files".to_owned()),
                path_env: Some(r"D:\PortableVSCode\bin".to_owned()),
                ..WindowsEnvironmentSnapshot::default()
            },
        };

        // PATH 中仅有 `code.cmd`，但上级目录存在 `Code.exe` 时自动升级为原生 `Code.exe`。
        let vscode_files = [
            r"D:\PortableVSCode\bin\code.cmd",
            r"D:\PortableVSCode\Code.exe",
        ];

        let discovered_vscode = discover_tool_with_probes(
            ExternalToolKind::VisualStudioCode,
            &context,
            |_| None,
            |path| {
                vscode_files
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(path))
            },
        )
        .expect("discover vscode");

        assert_eq!(
            discovered_vscode.executable,
            PathBuf::from(r"D:\PortableVSCode\Code.exe")
        );

        // 注册表 `App Paths` 登记了 `BCompare.exe` 时自动升级为同目录原生阻塞的 `BComp.exe`。
        let bc_files = [r"D:\Apps\BC5\BCompare.exe", r"D:\Apps\BC5\BComp.exe"];

        let discovered_bc = discover_tool_with_probes(
            ExternalToolKind::BeyondCompare,
            &context,
            |exe| {
                if exe == "BCompare.exe" {
                    Some(r#""D:\Apps\BC5\BCompare.exe""#.to_owned())
                } else {
                    None
                }
            },
            |path| bc_files.iter().any(|item| item.eq_ignore_ascii_case(path)),
        )
        .expect("discover beyond compare");

        assert_eq!(
            discovered_bc.executable,
            PathBuf::from(r"D:\Apps\BC5\BComp.exe")
        );
    }

    #[test]
    fn discover_tool_respects_registry_over_standard_over_path_priority() {
        let context = ExternalToolDiscoveryContext {
            environment: WindowsEnvironmentSnapshot {
                program_files: Some(r"C:\Program Files".to_owned()),
                path_env: Some(r"E:\PathWinMerge".to_owned()),
                ..WindowsEnvironmentSnapshot::default()
            },
        };

        let existing = [
            r"D:\RegWinMerge\WinMergeU.exe",
            r"C:\Program Files\WinMerge\WinMergeU.exe",
            r"E:\PathWinMerge\WinMergeU.exe",
        ];

        let found = discover_tool_with_probes(
            ExternalToolKind::WinMerge,
            &context,
            |exe| (exe == "WinMergeU.exe").then(|| r"D:\RegWinMerge\WinMergeU.exe".to_owned()),
            |path| existing.iter().any(|item| item.eq_ignore_ascii_case(path)),
        )
        .expect("winmerge from registry");

        assert_eq!(
            found.executable,
            PathBuf::from(r"D:\RegWinMerge\WinMergeU.exe")
        );

        // 注册表缺失时回退标准安装目录，高于 `PATH`。
        let found_standard = discover_tool_with_probes(
            ExternalToolKind::WinMerge,
            &context,
            |_| None,
            |path| existing.iter().any(|item| item.eq_ignore_ascii_case(path)),
        )
        .expect("winmerge from standard dir");

        assert_eq!(
            found_standard.executable,
            PathBuf::from(r"C:\Program Files\WinMerge\WinMergeU.exe")
        );
    }

    #[tokio::test]
    async fn launch_external_tool_allows_nonzero_exit_code_and_rejects_missing_executable() {
        let missing = ExternalToolInvocation {
            executable: PathBuf::from("/nonexistent-spooky-diff-tool-binary"),
            arguments: Vec::new(),
        };

        let error = launch_external_tool(&missing, CancelToken::new())
            .await
            .expect_err("missing tool should return NotFound");
        assert!(matches!(error, PlatformError::NotFound { .. }));

        // 模拟 Diff 工具返回非零退出码 `1`（有差异）：执行器必须视为正常完成而非错误。
        #[cfg(unix)]
        let nonzero_invocation = ExternalToolInvocation {
            executable: PathBuf::from("/usr/bin/false"),
            arguments: Vec::new(),
        };

        #[cfg(windows)]
        let nonzero_invocation = ExternalToolInvocation {
            executable: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            arguments: vec!["/D".to_owned(), "/C".to_owned(), "exit 1".to_owned()],
        };

        if nonzero_invocation.executable.is_file() {
            assert!(
                launch_external_tool(&nonzero_invocation, CancelToken::new())
                    .await
                    .is_ok()
            );
        }
    }

    #[test]
    fn winmerge_diff_and_merge_arguments_enforce_readonly_panes_automerge_and_single_instance_disable()
     {
        let left = PathBuf::from(r"C:\Temp\left.rs");
        let right = PathBuf::from(r"C:\Temp\right.rs");
        let local = PathBuf::from(r"C:\Temp\local.rs");
        let base = PathBuf::from(r"C:\Temp\base.rs");
        let remote = PathBuf::from(r"C:\Temp\remote.rs");
        let merged = PathBuf::from(r"C:\Temp\merged.rs");
        let winmerge = Path::new(r"C:\Program Files\WinMerge\WinMergeU.exe");

        let diff_req = ExternalToolRequest::Diff { left, right };

        assert_eq!(
            build_invocation(ExternalToolKind::WinMerge, winmerge, &diff_req).arguments,
            vec![
                "/e",
                "/ub",
                "/s-",
                "/r",
                "/wl",
                r"C:\Temp\left.rs",
                r"C:\Temp\right.rs",
            ]
        );

        for has_base in [true, false] {
            let merge_req = ExternalToolRequest::Merge {
                local: local.clone(),
                remote: remote.clone(),
                base: base.clone(),
                merged: merged.clone(),
                has_base,
            };

            assert_eq!(
                build_invocation(ExternalToolKind::WinMerge, winmerge, &merge_req).arguments,
                vec![
                    "/e",
                    "/ub",
                    "/s-",
                    "/wl",
                    "/wr",
                    "/am",
                    r"C:\Temp\local.rs",
                    r"C:\Temp\base.rs",
                    r"C:\Temp\remote.rs",
                    "/o",
                    r"C:\Temp\merged.rs",
                ]
            );
        }
    }

    #[test]
    fn araxis_beyond_compare_and_editor_cmd_shims_upgrade_and_preserve_blocking_flags() {
        let context = ExternalToolDiscoveryContext {
            environment: WindowsEnvironmentSnapshot {
                program_files: Some(r"C:\Program Files".to_owned()),
                path_env: Some(r"C:\Users\Alice\scoop\shims".to_owned()),
                ..WindowsEnvironmentSnapshot::default()
            },
        };

        // Araxis Merge 在注册表或安装目录同时存在 `Compare.exe` 与 `ConsoleCompare.exe` 时，必须选用阻塞式 `ConsoleCompare.exe`。
        let araxis_files = [
            r"C:\Program Files\Araxis\Araxis Merge\Compare.exe",
            r"C:\Program Files\Araxis\Araxis Merge\ConsoleCompare.exe",
        ];

        let discovered_araxis = discover_tool_with_probes(
            ExternalToolKind::AraxisMerge,
            &context,
            |exe| {
                (exe == "Compare.exe")
                    .then(|| r"C:\Program Files\Araxis\Araxis Merge\Compare.exe".to_owned())
            },
            |path| {
                araxis_files
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(path))
            },
        )
        .expect("discover araxis merge");

        assert_eq!(
            discovered_araxis.executable,
            PathBuf::from(r"C:\Program Files\Araxis\Araxis Merge\ConsoleCompare.exe")
        );

        // Beyond Compare 最终可执行文件仍为 GUI `BCompare.exe` 时，Diff 与 Merge 均须前置 `"/solo"`。
        let diff_req = ExternalToolRequest::Diff {
            left: PathBuf::from(r"C:\Temp\a.rs"),
            right: PathBuf::from(r"C:\Temp\b.rs"),
        };

        let merge_req = ExternalToolRequest::Merge {
            local: PathBuf::from(r"C:\Temp\local.rs"),
            remote: PathBuf::from(r"C:\Temp\remote.rs"),
            base: PathBuf::from(r"C:\Temp\base.rs"),
            merged: PathBuf::from(r"C:\Temp\merged.rs"),
            has_base: true,
        };

        let gui_bcompare = Path::new(r"C:\Program Files\Beyond Compare 5\BCompare.exe");

        assert_eq!(
            build_invocation(ExternalToolKind::BeyondCompare, gui_bcompare, &diff_req).arguments,
            vec!["/solo", r"C:\Temp\a.rs", r"C:\Temp\b.rs"]
        );

        assert_eq!(
            build_invocation(ExternalToolKind::BeyondCompare, gui_bcompare, &merge_req).arguments,
            vec![
                "/solo",
                r"C:\Temp\local.rs",
                r"C:\Temp\remote.rs",
                r"C:\Temp\base.rs",
                r"C:\Temp\merged.rs",
            ]
        );

        // Scoop shim `code.cmd` 升级为 Scoop 应用目录内的原生 `Code.exe`。
        let scoop_files = [
            r"C:\Users\Alice\scoop\shims\code.cmd",
            r"C:\Users\Alice\scoop\apps\vscode\current\Code.exe",
        ];

        let discovered_scoop = discover_tool_with_probes(
            ExternalToolKind::VisualStudioCode,
            &context,
            |_| None,
            |path| {
                scoop_files
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(path))
            },
        )
        .expect("discover scoop vscode");

        assert_eq!(
            discovered_scoop.executable,
            PathBuf::from(r"C:\Users\Alice\scoop\apps\vscode\current\Code.exe")
        );

        // `code-insiders.cmd` 与 `cursor.cmd` 均升级为对应原生可执行程序。
        let insiders_files = [
            r"D:\Insiders\bin\code-insiders.cmd",
            r"D:\Insiders\Code - Insiders.exe",
        ];

        let upgraded_insiders = upgrade_preferred_executable(
            ExternalToolKind::VisualStudioCode,
            r"D:\Insiders\bin\code-insiders.cmd",
            &mut |path| {
                insiders_files
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(path))
            },
        );

        assert_eq!(upgraded_insiders, r"D:\Insiders\Code - Insiders.exe");

        let cursor_files = [r"D:\Cursor\bin\cursor.cmd", r"D:\Cursor\Cursor.exe"];

        let upgraded_cursor = upgrade_preferred_executable(
            ExternalToolKind::VisualStudioCode,
            r"D:\Cursor\bin\cursor.cmd",
            &mut |path| {
                cursor_files
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(path))
            },
        );

        assert_eq!(upgraded_cursor, r"D:\Cursor\Cursor.exe");
    }

    #[tokio::test]
    async fn launch_tool_for_kind_rejects_directory_diff_for_unsupported_tools() {
        let base_dir =
            std::env::temp_dir().join(format!("spooky-ext-tool-dir-diff-{}", std::process::id()));
        let left_dir = base_dir.join("left");
        let right_dir = base_dir.join("right");

        std::fs::create_dir_all(&left_dir).expect("create left dir");
        std::fs::create_dir_all(&right_dir).expect("create right dir");

        let diff_req = ExternalToolRequest::Diff {
            left: left_dir,
            right: right_dir,
        };

        for unsupported in [
            ExternalToolKind::VisualStudioCode,
            ExternalToolKind::P4Merge,
        ] {
            assert!(!unsupported.supports_directory_diff());

            let err = launch_tool_for_kind(unsupported, &diff_req, CancelToken::new())
                .await
                .expect_err("directory diff should be rejected");

            assert!(
                matches!(err, PlatformError::Unsupported { .. }),
                "expected Unsupported for {unsupported:?}, got {err:?}"
            );
        }

        for supported in [
            ExternalToolKind::BeyondCompare,
            ExternalToolKind::WinMerge,
            ExternalToolKind::KDiff3,
            ExternalToolKind::AraxisMerge,
        ] {
            assert!(supported.supports_directory_diff());
            assert!(validate_external_tool_request(supported, &diff_req).is_ok());
        }

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_external_tool_returns_when_waiter_exits_even_if_background_gui_stays_alive() {
        use std::os::unix::fs::PermissionsExt;

        let base_dir = std::env::temp_dir().join(format!(
            "spooky-ext-tool-background-alive-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base_dir);
        std::fs::create_dir_all(&base_dir).expect("create temp dir");

        let grand_ready_fifo = base_dir.join("grand_ready.fifo");
        let release_fifo = base_dir.join("release.fifo");
        let grand_pid_file = base_dir.join("grand.pid");
        let script_path = base_dir.join("spawn-and-exit.sh");

        for fifo in [&grand_ready_fifo, &release_fifo] {
            let status = std::process::Command::new("mkfifo")
                .arg(fifo)
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo failed for {fifo:?}");
        }

        // 模拟 CLI 入口拉起后台常驻进程后立刻退出；因 stdio 指向空设备，无需等待孙进程退出。
        let script = format!(
            concat!(
                "#!/bin/sh\n",
                "sh -c 'printf \"%s\" \"$$\" > \"$1\"; printf \"ok\\n\" > \"$2\"; read -r _ < \"$3\"' ",
                "_ '{grand_pid}' '{grand_ready}' '{release}' &\n",
                "exit 0\n",
            ),
            grand_pid = grand_pid_file.display(),
            grand_ready = grand_ready_fifo.display(),
            release = release_fifo.display(),
        );

        std::fs::write(&script_path, script).expect("write script");
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod script");

        let invocation = ExternalToolInvocation {
            executable: script_path,
            arguments: Vec::new(),
        };

        let ready_path = grand_ready_fifo.clone();

        let ready_task = tokio::task::spawn_blocking(move || {
            std::fs::read_to_string(&ready_path).expect("wait grand ready")
        });

        let launch_result = launch_external_tool(&invocation, CancelToken::new()).await;
        let _ = ready_task.await.expect("join ready task");

        let grand_pid: i32 = std::fs::read_to_string(&grand_pid_file)
            .expect("read grand pid")
            .trim()
            .parse()
            .expect("parse grand pid");

        let grand_alive = std::process::Command::new("/bin/kill")
            .args(["-0", &grand_pid.to_string()])
            .status()
            .expect("probe grand pid")
            .success();

        if grand_alive {
            let _ = std::fs::write(&release_fifo, b"done\n");
        }

        let _ = std::fs::remove_dir_all(&base_dir);

        assert!(launch_result.is_ok());
        assert!(grand_alive);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_external_tool_detaches_stdio_and_cancel_preserves_background_descendant() {
        use std::os::unix::fs::PermissionsExt;

        let base_dir =
            std::env::temp_dir().join(format!("spooky-ext-tool-lifecycle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base_dir);
        std::fs::create_dir_all(&base_dir).expect("create temp dir");

        let grand_ready_fifo = base_dir.join("grand_ready.fifo");
        let child_ready_fifo = base_dir.join("child_ready.fifo");
        let release_fifo = base_dir.join("release.fifo");
        let child_block_fifo = base_dir.join("child_block.fifo");
        let stdio_report = base_dir.join("stdio.txt");
        let grand_pid_file = base_dir.join("grand.pid");
        let script_path = base_dir.join("fake-gui-tool.sh");

        for fifo in [
            &grand_ready_fifo,
            &child_ready_fifo,
            &release_fifo,
            &child_block_fifo,
        ] {
            let status = std::process::Command::new("mkfifo")
                .arg(fifo)
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo failed for {fifo:?}");
        }

        // 模拟桌面 GUI 外部工具的 CLI 等待入口：检查 stdio 非管道、拉起后台常驻进程后阻塞等待取消。
        let script = format!(
            concat!(
                "#!/bin/sh\n",
                "if [ -p /dev/stdout ] || [ -p /dev/stderr ]; then\n",
                "    printf 'PIPED' > '{stdio}'\n",
                "else\n",
                "    printf 'DETACHED' > '{stdio}'\n",
                "fi\n",
                "sh -c 'printf \"%s\" \"$$\" > \"$1\"; printf \"ok\\n\" > \"$2\"; read -r _ < \"$3\"' ",
                "_ '{grand_pid}' '{grand_ready}' '{release}' &\n",
                "printf 'ready\\n' > '{child_ready}'\n",
                "read -r _ < '{child_block}'\n",
            ),
            stdio = stdio_report.display(),
            grand_pid = grand_pid_file.display(),
            grand_ready = grand_ready_fifo.display(),
            release = release_fifo.display(),
            child_ready = child_ready_fifo.display(),
            child_block = child_block_fifo.display(),
        );

        std::fs::write(&script_path, script).expect("write script");
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod script");

        let cancel = CancelToken::new();
        let task_cancel = cancel.clone();
        let invocation = ExternalToolInvocation {
            executable: script_path.clone(),
            arguments: Vec::new(),
        };

        let handle =
            tokio::spawn(async move { launch_external_tool(&invocation, task_cancel).await });

        // 确定性等待后台常驻进程与直接子进程双双报到。
        let grand_ready_path = grand_ready_fifo.clone();
        let child_ready_path = child_ready_fifo.clone();

        tokio::task::spawn_blocking(move || {
            let _ = std::fs::read_to_string(&grand_ready_path).expect("wait grand ready");
            let _ = std::fs::read_to_string(&child_ready_path).expect("wait child ready");
        })
        .await
        .expect("join ready barrier");

        let grand_pid: i32 = std::fs::read_to_string(&grand_pid_file)
            .expect("read grand pid")
            .trim()
            .parse()
            .expect("parse grand pid");

        // 触发取消：仅终止直接等待子进程，必须保留已拉起的后台常驻进程。
        cancel.cancel();

        let launch_result = handle.await.expect("join launch task");
        assert!(launch_result.is_ok(), "cancelled launch should return Ok");

        let stdio_kind = std::fs::read_to_string(&stdio_report).expect("read stdio report");
        let grand_alive = std::process::Command::new("/bin/kill")
            .args(["-0", &grand_pid.to_string()])
            .status()
            .expect("probe grand pid")
            .success();

        // 无论断言是否通过，均先放行后台孙进程并清理临时目录，防止孤儿进程残留。
        if grand_alive {
            let _ = std::fs::write(&release_fifo, b"done\n");
        }

        let _ = std::fs::remove_dir_all(&base_dir);

        assert_eq!(stdio_kind, "DETACHED");
        assert!(
            grand_alive,
            "cancelling external tool waiter must not kill detached background GUI process"
        );
    }
}
