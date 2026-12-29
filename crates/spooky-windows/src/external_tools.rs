//! Windows 外部 Diff 与三方 Merge 工具注册表发现与命令行组装器。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use spooky_core::platform::{
    ExternalToolInvocation, ExternalToolKind, ExternalToolRequest, PlatformError,
};
use spooky_core::process::{
    DEFAULT_CANCELLATION_GRACE_MS, DEFAULT_STDOUT_LIMIT, LocalProcessRequest, OutputMode,
    ProcessEnvironment, ProcessFailureKind, ProcessStdin, execute_local_process,
};
use spooky_core::runtime::CancelToken;

use crate::environment::{
    WindowsEnvironmentSnapshot, join_windows_path, normalize_windows_dedup_key,
    resolve_in_path_list, strip_wrapping_quotes,
};

/// 外部工具异步执行时标准错误流允许缓冲的最大字节数（16 MiB），避免 Electron 等 GUI 工具冗长日志触发截断报错。
const EXTERNAL_TOOL_STDERR_LIMIT: usize = 16 * 1024 * 1024;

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
    let arguments = match request {
        ExternalToolRequest::Diff { left, right } => build_diff_arguments(kind, left, right),

        ExternalToolRequest::Merge {
            local,
            remote,
            base,
            merged,
            has_base,
        } => build_merge_arguments(kind, local, remote, base, merged, *has_base),
    };

    ExternalToolInvocation {
        executable: executable.to_path_buf(),
        arguments,
    }
}

/// 在后台异步启动外部工具并等待其退出，排空输出管道并支持协作取消与 Job Object 进程树回收。
///
/// 外部 Diff 工具常以退出码 `1` 表示存在差异，因此仅当可执行文件缺失或进程无法启动时返回错误。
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

    let request = LocalProcessRequest {
        executable: invocation.executable.to_string_lossy().into_owned(),
        arguments: invocation.arguments.clone(),
        working_directory: None,
        environment: ProcessEnvironment::default(),
        stdin: ProcessStdin::None,
        output_mode: OutputMode::Streamed,
        stdout_limit: DEFAULT_STDOUT_LIMIT,
        stderr_limit: EXTERNAL_TOOL_STDERR_LIMIT,
        cancellation_grace_ms: DEFAULT_CANCELLATION_GRACE_MS,
    };

    let result = execute_local_process(request, cancel, None).await;

    if result.is_cancelled {
        return Ok(());
    }

    match result.failure_kind {
        ProcessFailureKind::None | ProcessFailureKind::OutputLimitExceeded => Ok(()),

        ProcessFailureKind::LaunchFailed | ProcessFailureKind::IoFailed => {
            Err(PlatformError::LaunchFailed {
                diagnostic: result
                    .diagnostic
                    .unwrap_or_else(|| "failed to launch external tool".to_owned()),
            })
        }
    }
}

/// 按工具种类自动发现、组装参数并异步启动外部比较 / 合并工具；未安装时返回 `ToolNotInstalled`。
pub async fn launch_tool_for_kind(
    kind: ExternalToolKind,
    request: &ExternalToolRequest,
    cancel: CancelToken,
) -> Result<(), PlatformError> {
    let discovered = discover_tool(kind).ok_or_else(|| PlatformError::ToolNotInstalled {
        tool_name: kind.display_name().to_owned(),
    })?;

    let invocation = build_invocation(kind, &discovered.executable, request);
    launch_external_tool(&invocation, cancel).await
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

        ExternalToolKind::WinMerge => {
            vec!["/ub".to_owned(), "/wl".to_owned(), left_str, right_str]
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

        // Windows 下 `BComp.exe` 原生阻塞等待会话关闭，参数顺序与 macOS `bcomp` 一致。
        ExternalToolKind::BeyondCompare => vec![local_str, remote_str, base_str, merged_str],

        // WinMerge 有共同祖先时启用 3-way 合并，无共同祖先时自动回退两路合并。
        ExternalToolKind::WinMerge => {
            if has_base {
                vec![
                    "/ub".to_owned(),
                    "/wl".to_owned(),
                    "/wm".to_owned(),
                    local_str,
                    base_str,
                    remote_str,
                    "/o".to_owned(),
                    merged_str,
                ]
            } else {
                vec![
                    "/ub".to_owned(),
                    "/wl".to_owned(),
                    local_str,
                    remote_str,
                    "/o".to_owned(),
                    merged_str,
                ]
            }
        }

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

    // 1. 注册表 `App Paths` 登记项。
    for reg_exe in app_paths_registry_names(kind) {
        if let Some(raw_path) = read_app_path(reg_exe) {
            let trimmed = strip_wrapping_quotes(raw_path.trim());

            if !trimmed.is_empty() {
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
        ExternalToolKind::BeyondCompare => &["BComp.exe", "BCompare.exe"],
        ExternalToolKind::WinMerge => &["WinMergeU.exe"],
        ExternalToolKind::KDiff3 => &["kdiff3.exe"],
        ExternalToolKind::P4Merge => &["p4merge.exe"],
        ExternalToolKind::AraxisMerge => &["Compare.exe"],
    }
}

/// 返回指定外部工具在系统 `PATH` 中的优先查找文件名。
fn path_lookup_names(kind: ExternalToolKind) -> &'static [&'static str] {
    match kind {
        ExternalToolKind::VisualStudioCode => &["Code.exe", "code.cmd"],
        ExternalToolKind::BeyondCompare => &["BComp.exe"],
        ExternalToolKind::WinMerge => &["WinMergeU.exe"],
        ExternalToolKind::KDiff3 => &["kdiff3.exe"],
        ExternalToolKind::P4Merge => &["p4merge.exe"],
        ExternalToolKind::AraxisMerge => &["Compare.exe"],
    }
}

/// 根据宿主机目录环境变量组装指定外部工具的常见安装候选路径。
fn standard_install_paths(kind: ExternalToolKind, env: &WindowsEnvironmentSnapshot) -> Vec<String> {
    let mut paths = Vec::new();
    let local_app_data = env.local_app_data.as_deref().filter(|s| !s.is_empty());
    let program_files = env.program_files.as_deref().filter(|s| !s.is_empty());
    let program_files_x86 = env.program_files_x86.as_deref().filter(|s| !s.is_empty());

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
                paths.push(join_windows_path(base, r"Beyond Compare 4\BComp.exe"));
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
                paths.push(join_windows_path(base, r"Araxis\Araxis Merge\Compare.exe"));
            }
        }
    }

    paths
}

/// 将不理想的包装入口升级为更安全或原生阻塞的同目录可执行程序。
///
/// - VS Code：`...\bin\code.cmd` 自动尝试升级为上级目录原生 `Code.exe`，避免经由 `cmd.exe` 执行批处理。
/// - Beyond Compare：`...\BCompare.exe` 自动尝试升级为同目录原生阻塞的 `BComp.exe`。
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
            if let Some(prefix) = lowered.strip_suffix(r"\bin\code.cmd") {
                let native = format!(r"{}\Code.exe", &normalized[..prefix.len()]);

                if file_exists(&native) {
                    return native;
                }
            }
        }

        ExternalToolKind::BeyondCompare => {
            if let Some(prefix) = lowered.strip_suffix(r"\bcompare.exe") {
                let blocking = format!(r"{}\BComp.exe", &normalized[..prefix.len()]);

                if file_exists(&blocking) {
                    return blocking;
                }
            }
        }

        _ => {}
    }

    candidate.to_owned()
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

        // 3. WinMerge（有 base 走三路，无 base 回退两路）
        let winmerge = Path::new(r"C:\Program Files\WinMerge\WinMergeU.exe");
        assert_eq!(
            build_invocation(ExternalToolKind::WinMerge, winmerge, &diff_req).arguments,
            vec![
                "/ub",
                "/wl",
                r"C:\Temp\left file.rs",
                r"C:\Temp\right & file.rs"
            ]
        );
        assert_eq!(
            build_invocation(ExternalToolKind::WinMerge, winmerge, &merge_with_base).arguments,
            vec![
                "/ub",
                "/wl",
                "/wm",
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
                "/ub",
                "/wl",
                r"C:\Temp\local.rs",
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
}
