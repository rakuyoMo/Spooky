//! 跨平台进程路径、空设备、环境变量与行尾规范化纯规则模块。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use super::ProcessEnvironment;

/// 默认的 Windows 可执行文件扩展名查找顺序。
const DEFAULT_PATHEXT: &[&str] = &[".COM", ".EXE", ".BAT", ".CMD"];

/// 进程执行器适配的目标平台分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    /// 类 Unix 平台（macOS、Linux 等）。
    Unix,

    /// Windows 平台。
    Windows,
}

/// 返回当前编译目标对应的平台分类。
pub fn current_platform() -> TargetPlatform {
    #[cfg(windows)]
    {
        TargetPlatform::Windows
    }

    #[cfg(not(windows))]
    {
        TargetPlatform::Unix
    }
}

/// 返回当前平台的空设备路径。
pub fn null_device_path() -> &'static str {
    null_device_path_for(current_platform())
}

/// 返回指定平台的空设备路径。
pub fn null_device_path_for(platform: TargetPlatform) -> &'static str {
    match platform {
        TargetPlatform::Unix => "/dev/null",
        TargetPlatform::Windows => "NUL",
    }
}

/// 返回当前平台的 `PATH` 列表分隔符。
pub fn path_list_separator() -> char {
    path_list_separator_for(current_platform())
}

/// 返回指定平台的 `PATH` 列表分隔符。
pub fn path_list_separator_for(platform: TargetPlatform) -> char {
    match platform {
        TargetPlatform::Unix => ':',
        TargetPlatform::Windows => ';',
    }
}

/// 在当前平台的 `PATH` 字符串前去重前置目录。
pub fn prepend_to_path(current_path: Option<&str>, directory: &str) -> String {
    prepend_to_path_for(current_path, directory, current_platform())
}

/// 在指定平台的 `PATH` 字符串前去重前置目录。
pub fn prepend_to_path_for(
    current_path: Option<&str>,
    directory: &str,
    platform: TargetPlatform,
) -> String {
    if directory.is_empty() {
        return current_path.unwrap_or_default().to_owned();
    }

    let Some(existing) = current_path.filter(|path| !path.is_empty()) else {
        return directory.to_owned();
    };

    let separator = path_list_separator_for(platform);

    let already_present = match platform {
        TargetPlatform::Unix => existing.split(':').any(|entry| entry == directory),

        TargetPlatform::Windows => {
            let normalized_target = normalize_windows_path_entry(directory);

            existing.split(';').any(|entry| {
                !entry.is_empty()
                    && normalize_windows_path_entry(entry).eq_ignore_ascii_case(normalized_target)
            })
        }
    };

    if already_present {
        return existing.to_owned();
    }

    format!("{directory}{separator}{existing}")
}

/// 校验环境变量名是否合法（非空且不含 `'='` 与 `'\0'`）。
pub fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('=') && !name.contains('\0')
}

/// 计算指定环境变量在给定继承策略、覆盖列表与目标平台语义下的有效值。
pub fn effective_env_value(
    env: &ProcessEnvironment,
    name: &str,
    platform: TargetPlatform,
) -> Option<String> {
    if !is_valid_env_name(name) {
        return None;
    }

    let mut resolved = if env.inherit_current {
        lookup_current_env(name, platform)
    } else {
        None
    };

    for entry in &env.overrides {
        if !is_valid_env_name(&entry.key) {
            continue;
        }

        if env_names_match(&entry.key, name, platform) {
            resolved = entry.value.clone();
        }
    }

    resolved
}

/// 在当前平台按给定的 `PATH` 与 `PATHEXT` 查找可执行文件路径。
pub fn resolve_executable(
    program: &str,
    search_path: Option<&str>,
    pathext: Option<&str>,
) -> Option<PathBuf> {
    let platform = current_platform();

    resolve_executable_for(program, search_path, pathext, platform, |path| {
        is_executable_file_with_pathext(path, pathext, platform)
    })
}

/// 在当前平台按给定的目录列表与 `PATHEXT` 查找可执行文件路径。
///
/// 目录条目按元素逐一拼接而不经 `PATH` 分隔符二次切分，避免 Unix 目录名含 `:` 时被误拆；
/// 当 `search_dirs` 为空切片时仅解析含路径分隔符或盘符的显式路径，裸命令名严格返回 `None`。
pub fn resolve_executable_in_dirs(
    program: &str,
    search_dirs: &[String],
    pathext: Option<&str>,
) -> Option<PathBuf> {
    let platform = current_platform();

    resolve_executable_in_dirs_for(program, search_dirs, pathext, platform, |path| {
        is_executable_file_with_pathext(path, pathext, platform)
    })
}

/// 按指定平台规则与自定义可执行性判定回调查找 `PATH` 字符串中的可执行文件路径。
pub fn resolve_executable_for<F>(
    program: &str,
    search_path: Option<&str>,
    pathext: Option<&str>,
    platform: TargetPlatform,
    mut is_executable: F,
) -> Option<PathBuf>
where
    F: FnMut(&Path) -> bool,
{
    if program.is_empty() {
        return None;
    }

    match platform {
        TargetPlatform::Unix => resolve_unix_executable_in_iter(
            program,
            search_path.into_iter().flat_map(|value| value.split(':')),
            &mut is_executable,
        ),

        TargetPlatform::Windows => resolve_windows_executable_in_iter(
            program,
            search_path.into_iter().flat_map(|value| value.split(';')),
            pathext,
            &mut is_executable,
        ),
    }
}

/// 按指定平台规则与自定义可执行性判定回调在给定目录切片中查找可执行文件路径。
pub fn resolve_executable_in_dirs_for<F>(
    program: &str,
    search_dirs: &[String],
    pathext: Option<&str>,
    platform: TargetPlatform,
    mut is_executable: F,
) -> Option<PathBuf>
where
    F: FnMut(&Path) -> bool,
{
    if program.is_empty() {
        return None;
    }

    match platform {
        TargetPlatform::Unix => resolve_unix_executable_in_iter(
            program,
            search_dirs.iter().map(String::as_str),
            &mut is_executable,
        ),

        TargetPlatform::Windows => resolve_windows_executable_in_iter(
            program,
            search_dirs.iter().map(String::as_str),
            pathext,
            &mut is_executable,
        ),
    }
}

/// 将文本中的 `\r\n` 规范化为 `\n`，同时保留单独的 `\r`。
pub fn normalize_crlf(input: &str) -> Cow<'_, str> {
    if !input.contains("\r\n") {
        return Cow::Borrowed(input);
    }

    Cow::Owned(input.replace("\r\n", "\n"))
}

/// 将字节切片中的 `\r\n` 规范化为 `\n`，同时保留单独的 `\r`。
pub fn normalize_crlf_bytes(input: &[u8]) -> Cow<'_, [u8]> {
    if !input.windows(2).any(|pair| pair == b"\r\n") {
        return Cow::Borrowed(input);
    }

    let mut normalized = Vec::with_capacity(input.len());
    let mut index = 0;

    while index < input.len() {
        if input[index] == b'\r' && index + 1 < input.len() && input[index + 1] == b'\n' {
            normalized.push(b'\n');
            index += 2;
            continue;
        }

        normalized.push(input[index]);
        index += 1;
    }

    Cow::Owned(normalized)
}

/// 剥离文本末尾连续的 `\r` 与 `\n` 字符。
pub fn trim_trailing_line_endings(input: &str) -> &str {
    input.trim_end_matches(['\r', '\n'])
}

/// 在类 Unix 平台上按目录序列解析裸程序名或含斜杠的路径。
fn resolve_unix_executable_in_iter<'a, I, F>(
    program: &str,
    directories: I,
    is_executable: &mut F,
) -> Option<PathBuf>
where
    I: IntoIterator<Item = &'a str>,
    F: FnMut(&Path) -> bool,
{
    if program.contains('/') {
        let candidate = PathBuf::from(program);

        if is_executable(&candidate) {
            return Some(candidate);
        }

        return None;
    }

    for directory in directories {
        if directory.is_empty() {
            continue;
        }

        let candidate = Path::new(directory).join(program);

        if is_executable(&candidate) {
            return Some(candidate);
        }
    }

    None
}

/// 在 Windows 平台上结合 `PATHEXT` 与目录序列解析可执行文件。
fn resolve_windows_executable_in_iter<'a, I, F>(
    program: &str,
    directories: I,
    pathext: Option<&str>,
    is_executable: &mut F,
) -> Option<PathBuf>
where
    I: IntoIterator<Item = &'a str>,
    F: FnMut(&Path) -> bool,
{
    let extensions = parse_pathext(pathext);
    let has_extension = windows_extension(program).is_some();
    let has_pathext_extension = has_windows_pathext_extension(program, &extensions);

    if is_windows_explicit_path(program) {
        return probe_windows_candidate(
            program,
            has_extension,
            has_pathext_extension,
            &extensions,
            is_executable,
        );
    }

    for raw_directory in directories {
        let directory = strip_wrapping_quotes(raw_directory.trim());

        if directory.is_empty() {
            continue;
        }

        let base = join_windows_path(directory, program);

        if let Some(found) = probe_windows_candidate(
            &base,
            has_extension,
            has_pathext_extension,
            &extensions,
            is_executable,
        ) {
            return Some(found);
        }
    }

    None
}

/// 按 Windows `PATHEXT` 规则探测单个基础路径候选。
///
/// 仅当文件名已带后缀且该后缀属于当前 `PATHEXT` 时跳过二次追加；
/// 带点版本号程序名（后缀不在 `PATHEXT` 中，如 `python3.12`）先探原路径再按 `PATHEXT` 补全；
/// 无扩展名程序名严格按 `PATHEXT` 顺序查找，绝不回退匹配无后缀普通文件。
fn probe_windows_candidate<F>(
    base: &str,
    has_extension: bool,
    has_pathext_extension: bool,
    extensions: &[String],
    is_executable: &mut F,
) -> Option<PathBuf>
where
    F: FnMut(&Path) -> bool,
{
    if has_extension {
        let direct = PathBuf::from(base);

        if is_executable(&direct) {
            return Some(direct);
        }

        if has_pathext_extension {
            return None;
        }
    }

    for extension in extensions {
        let candidate = PathBuf::from(format!("{base}{extension}"));

        if is_executable(&candidate) {
            return Some(candidate);
        }
    }

    None
}

/// 解析 Windows `PATHEXT` 列表；剥离首尾空白与双引号并按单段扩展名不变量过滤无效项，
/// 为空时回退默认值，补全前导点号并按大小写不敏感保序去重。
fn parse_pathext(pathext: Option<&str>) -> Vec<String> {
    let mut parsed = Vec::new();

    if let Some(raw) = pathext {
        for item in raw.split(';') {
            let cleaned = item.trim_matches(|ch: char| ch.is_whitespace() || ch == '"');
            let body = cleaned.strip_prefix('.').unwrap_or(cleaned);

            // 与 `windows_extension` 的 `rfind('.')` 单段扩展名不变量一致，拒绝空体、多点、尾点、路径分隔符与内嵌引号。
            if body.is_empty() || body.contains(['.', '/', '\\', '"']) {
                continue;
            }

            let normalized = format!(".{body}");

            if !parsed
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&normalized))
            {
                parsed.push(normalized);
            }
        }
    }

    if parsed.is_empty() {
        return DEFAULT_PATHEXT
            .iter()
            .map(|ext| (*ext).to_owned())
            .collect();
    }

    parsed
}

/// 判断 Windows 路径的文件名末尾是否已带有属于 `extensions` 的可执行扩展名（不区分大小写）。
fn has_windows_pathext_extension(path: &str, extensions: &[String]) -> bool {
    windows_extension(path).is_some_and(|ext| {
        extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(ext))
    })
}

/// 判断 Windows 路径条目是否经过引号与尾部斜杠标准化后的表现。
fn normalize_windows_path_entry(entry: &str) -> &str {
    strip_wrapping_quotes(entry.trim()).trim_end_matches(['\\', '/'])
}

/// 剥离条目首尾的成对或边缘双引号。
fn strip_wrapping_quotes(value: &str) -> &str {
    value.trim_matches('"')
}

/// 判断程序名是否包含 Windows 路径分隔符或盘符前缀（如 `C:`）。
fn is_windows_explicit_path(program: &str) -> bool {
    program.contains('/') || program.contains('\\') || has_windows_drive_prefix(program)
}

/// 判断字符串是否以 ASCII 盘符前缀（如 `C:`）开头。
fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();

    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// 提取 Windows 路径最后一段文件名的带点扩展名（如 `".exe"`、`".12"`）；无扩展名时返回 `None`。
fn windows_extension(program: &str) -> Option<&str> {
    let tail = program.rsplit(['/', '\\']).next().unwrap_or(program);

    let file_name =
        if !program.contains('/') && !program.contains('\\') && has_windows_drive_prefix(tail) {
            &tail[2..]
        } else {
            tail
        };

    if file_name.is_empty() {
        return None;
    }

    let dot_index = file_name.rfind('.')?;

    if dot_index > 0 && dot_index + 1 < file_name.len() {
        Some(&file_name[dot_index..])
    } else {
        None
    }
}

/// 使用 Windows 分隔符拼接目录与程序名，避免重复插入斜杠。
fn join_windows_path(directory: &str, program: &str) -> String {
    if directory.ends_with('\\') || directory.ends_with('/') {
        format!("{directory}{program}")
    } else {
        format!("{directory}\\{program}")
    }
}

/// 判断两个环境变量名在指定平台上是否指代同一变量。
fn env_names_match(left: &str, right: &str, platform: TargetPlatform) -> bool {
    match platform {
        TargetPlatform::Unix => left == right,
        TargetPlatform::Windows => left.eq_ignore_ascii_case(right),
    }
}

/// 从当前进程继承环境中查找变量值。
fn lookup_current_env(name: &str, platform: TargetPlatform) -> Option<String> {
    match platform {
        TargetPlatform::Unix => std::env::var(name).ok(),

        TargetPlatform::Windows => std::env::vars()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value),
    }
}

/// 判断本机路径在当前平台下是否指向存在且可执行的文件。
pub fn is_executable_file(path: &Path) -> bool {
    let pathext = current_windows_pathext();

    is_executable_file_with_pathext(path, pathext.as_deref(), current_platform())
}

/// 按指定平台与 `PATHEXT` 规则判断本机路径是否指向存在且可执行的文件。
///
/// Windows 模式下复用 `parse_pathext` 校验扩展名，`PATHEXT` 缺失或为空字符串时统一回退 `DEFAULT_PATHEXT`。
pub fn is_executable_file_with_pathext(
    path: &Path,
    pathext: Option<&str>,
    platform: TargetPlatform,
) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };

    if !metadata.is_file() {
        return false;
    }

    match platform {
        TargetPlatform::Unix => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                (metadata.permissions().mode() & 0o111) != 0
            }

            #[cfg(not(unix))]
            {
                true
            }
        }

        TargetPlatform::Windows => {
            let extensions = parse_pathext(pathext);

            has_windows_pathext_extension(&path.to_string_lossy(), &extensions)
        }
    }
}

/// 仅在 Windows 目标下读取当前进程 `PATHEXT` 环境变量。
#[cfg(windows)]
fn current_windows_pathext() -> Option<String> {
    std::env::var("PATHEXT").ok()
}

/// 非 Windows 目标下返回 `None`，避免无意义的环境变量查询。
#[cfg(not(windows))]
fn current_windows_pathext() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::process::EnvOverride;

    use super::*;

    #[test]
    fn platform_constants_match_target_semantics() {
        assert_eq!(null_device_path_for(TargetPlatform::Unix), "/dev/null");
        assert_eq!(null_device_path_for(TargetPlatform::Windows), "NUL");

        assert_eq!(path_list_separator_for(TargetPlatform::Unix), ':');
        assert_eq!(path_list_separator_for(TargetPlatform::Windows), ';');
    }

    #[test]
    fn prepend_to_path_deduplicates_per_platform_rules() {
        assert_eq!(prepend_to_path_for(None, "", TargetPlatform::Unix), "");
        assert_eq!(
            prepend_to_path_for(Some("/usr/bin"), "", TargetPlatform::Unix),
            "/usr/bin"
        );
        assert_eq!(
            prepend_to_path_for(None, "/opt/git/bin", TargetPlatform::Unix),
            "/opt/git/bin"
        );
        assert_eq!(
            prepend_to_path_for(Some("/usr/bin:/bin"), "/opt/git/bin", TargetPlatform::Unix),
            "/opt/git/bin:/usr/bin:/bin"
        );
        assert_eq!(
            prepend_to_path_for(
                Some("/opt/git/bin:/usr/bin"),
                "/opt/git/bin",
                TargetPlatform::Unix
            ),
            "/opt/git/bin:/usr/bin"
        );
        assert_eq!(
            prepend_to_path_for(
                Some("/opt/git/bin/:/usr/bin"),
                "/opt/git/bin",
                TargetPlatform::Unix
            ),
            "/opt/git/bin:/opt/git/bin/:/usr/bin"
        );

        // Windows 应忽略大小写、首尾双引号与末尾斜杠差异，已存在时原样返回。
        let win_path = r#""C:\Program Files\Git\cmd\";C:\Windows\System32"#;

        assert_eq!(
            prepend_to_path_for(
                Some(win_path),
                r"c:\program files\git\cmd",
                TargetPlatform::Windows
            ),
            win_path
        );
        assert_eq!(
            prepend_to_path_for(
                Some(r"C:\Windows\System32"),
                r"C:\Program Files\Git\cmd",
                TargetPlatform::Windows
            ),
            r"C:\Program Files\Git\cmd;C:\Windows\System32"
        );
    }

    #[test]
    fn env_validation_and_effective_lookup_handle_overrides_and_case() {
        assert!(is_valid_env_name("PATH"));
        assert!(is_valid_env_name("GIT_TRACE2_EVENT"));
        assert!(!is_valid_env_name(""));
        assert!(!is_valid_env_name("BAD=NAME"));
        assert!(!is_valid_env_name("BAD\0NAME"));

        let env = ProcessEnvironment {
            inherit_current: false,
            overrides: vec![
                EnvOverride {
                    key: "Path".to_owned(),
                    value: Some(r"C:\Tools".to_owned()),
                },
                EnvOverride {
                    key: "INVALID=KEY".to_owned(),
                    value: Some("ignored".to_owned()),
                },
                EnvOverride {
                    key: "TEMP_VAR".to_owned(),
                    value: Some("first".to_owned()),
                },
                EnvOverride {
                    key: "TEMP_VAR".to_owned(),
                    value: None,
                },
            ],
        };

        assert_eq!(
            effective_env_value(&env, "PATH", TargetPlatform::Windows),
            Some(r"C:\Tools".to_owned())
        );
        assert_eq!(
            effective_env_value(&env, "PATH", TargetPlatform::Unix),
            None
        );
        assert_eq!(
            effective_env_value(&env, "TEMP_VAR", TargetPlatform::Unix),
            None
        );
        assert_eq!(
            effective_env_value(&env, "BAD=NAME", TargetPlatform::Unix),
            None
        );
    }

    #[test]
    fn resolve_executable_for_covers_unix_and_windows_pathext() {
        let unix_files: HashSet<PathBuf> = [
            PathBuf::from("/usr/local/bin/git"),
            PathBuf::from("./scripts/helper.sh"),
        ]
        .into_iter()
        .collect();

        assert_eq!(
            resolve_executable_for(
                "git",
                Some("/nonexistent:/usr/local/bin"),
                None,
                TargetPlatform::Unix,
                |path| unix_files.contains(path)
            ),
            Some(PathBuf::from("/usr/local/bin/git"))
        );
        assert_eq!(
            resolve_executable_for(
                "./scripts/helper.sh",
                Some("/usr/local/bin"),
                None,
                TargetPlatform::Unix,
                |path| unix_files.contains(path)
            ),
            Some(PathBuf::from("./scripts/helper.sh"))
        );
        assert_eq!(
            resolve_executable_for(
                "./scripts/missing.sh",
                Some("/usr/local/bin"),
                None,
                TargetPlatform::Unix,
                |path| unix_files.contains(path)
            ),
            None
        );

        let win_files = [
            r"C:\Git\cmd\git.exe",
            r"C:\Git\cmd\git",
            r"C:\Scripts\deploy.cmd",
            r"D:\Tools\custom.bat",
        ];

        let is_win_file = |path: &Path| {
            let candidate = path.to_string_lossy();
            win_files
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&candidate))
        };

        // 裸名无扩展名时应优先匹配 PATHEXT，不被无扩展名文件遮蔽。
        assert_eq!(
            resolve_executable_for(
                "git",
                Some(r#""C:\Git\cmd\";C:\Windows\System32"#),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"C:\Git\cmd\git.EXE"))
        );

        // 自定义 PATHEXT（小写且缺失前导点号）应按顺序补全点号查找。
        assert_eq!(
            resolve_executable_for(
                "deploy",
                Some(r"C:\Scripts"),
                Some(";exe;cmd"),
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"C:\Scripts\deploy.cmd"))
        );

        // 带盘符与路径分隔符且无扩展名时应追加 PATHEXT 查找。
        assert_eq!(
            resolve_executable_for(
                r"D:\Tools\custom",
                None,
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"D:\Tools\custom.BAT"))
        );

        // 带显式扩展名且不存在时不再额外拼接 PATHEXT。
        assert_eq!(
            resolve_executable_for(
                r"D:\Tools\custom.exe",
                None,
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            None
        );
    }

    #[test]
    fn resolve_windows_executable_skips_extensionless_files_and_continues_path_search() {
        let win_files = [
            r"C:\Git\usr\bin\code",
            r"C:\Git\cmd\code.cmd",
            r"C:\Git\usr\bin\posix-only",
            r"D:\Tools\custom",
            r"D:\Tools\custom.bat",
        ];

        let is_win_file = |path: &Path| {
            let candidate = path.to_string_lossy();
            win_files
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&candidate))
        };

        // 首个 `PATH` 目录中仅有无扩展名文件时必须跳过，继续在后续目录命中带 `PATHEXT` 扩展名的可执行文件。
        assert_eq!(
            resolve_executable_for(
                "code",
                Some(r"C:\Git\usr\bin;C:\Git\cmd"),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"C:\Git\cmd\code.CMD"))
        );

        // 全部 `PATH` 目录均不存在带 `PATHEXT` 扩展名的候选时，不得回退匹配无扩展名普通文件。
        assert_eq!(
            resolve_executable_for(
                "posix-only",
                Some(r"C:\Git\usr\bin"),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            None
        );

        // 无扩展名显式路径存在同名无扩展名文件与 `.bat` 文件时，必须按 `PATHEXT` 命中 `.bat`。
        assert_eq!(
            resolve_executable_for(
                r"D:\Tools\custom",
                None,
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"D:\Tools\custom.BAT"))
        );
    }

    #[test]
    fn resolve_windows_executable_supports_dotted_version_names_without_double_pathext() {
        let win_files = [
            r"C:\Python312\python3.12.exe",
            r"C:\Tools\node.v20.cmd",
            r"C:\Exact\tool.v1",
            r"C:\Apps\wt.exe.exe",
            r"C:\Apps\build.cmd.exe",
            r"C:\Git\usr\bin\posix-only",
        ];

        let is_win_file = |path: &Path| {
            let candidate = path.to_string_lossy();

            win_files
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&candidate))
        };

        // 带点版本号程序名（后缀不在 `PATHEXT` 中）原路径未命中时，应继续追加 `PATHEXT` 找到 `python3.12.exe`。
        assert_eq!(
            resolve_executable_for(
                "python3.12",
                Some(r"C:\Python312"),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"C:\Python312\python3.12.EXE"))
        );

        assert_eq!(
            resolve_executable_for(
                "node.v20",
                Some(r"C:\Tools"),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"C:\Tools\node.v20.CMD"))
        );

        // 显式路径带点版本号同样应在原路径未命中时追加 `PATHEXT`。
        assert_eq!(
            resolve_executable_for(
                r"C:\Python312\python3.12",
                None,
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"C:\Python312\python3.12.EXE"))
        );

        // 非 `PATHEXT` 后缀若原路径直接存在则优先命中原路径。
        assert_eq!(
            resolve_executable_for(
                "tool.v1",
                Some(r"C:\Exact"),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            Some(PathBuf::from(r"C:\Exact\tool.v1"))
        );

        // 已带 `PATHEXT` 扩展名（不区分大小写）时绝不追加二次后缀（避免 `wt.exe.exe` / `build.cmd.exe`）。
        assert_eq!(
            resolve_executable_for(
                "wt.exe",
                Some(r"C:\Apps"),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            None
        );

        assert_eq!(
            resolve_executable_for(
                r"C:\Apps\build.cmd",
                None,
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            None
        );

        // 无扩展名裸名仍绝不回退匹配无后缀普通文件。
        assert_eq!(
            resolve_executable_for(
                "posix-only",
                Some(r"C:\Git\usr\bin"),
                None,
                TargetPlatform::Windows,
                is_win_file
            ),
            None
        );
    }

    #[test]
    fn line_ending_helpers_preserve_standalone_carriage_returns() {
        let mixed = "Counting objects: 10%\rCounting objects: 100%\r\ndone\r\n";

        assert_eq!(
            normalize_crlf(mixed),
            "Counting objects: 10%\rCounting objects: 100%\ndone\n"
        );
        assert!(matches!(normalize_crlf("plain\nline\r"), Cow::Borrowed(_)));

        let bytes = b"progress\r50%\r\nfinished\r\n";
        assert_eq!(
            normalize_crlf_bytes(bytes).as_ref(),
            b"progress\r50%\nfinished\n"
        );
        assert!(matches!(
            normalize_crlf_bytes(b"progress\r50%\n"),
            Cow::Borrowed(_)
        ));

        assert_eq!(trim_trailing_line_endings("hello\r\n\n\r"), "hello");
    }

    #[test]
    fn resolve_executable_in_dirs_handles_colon_dirs_empty_pathext_and_no_cwd_fallback() {
        // 1. Unix 目录名含 `:` 时按元素拼接，不经 `:` 二次拆分。
        let colon_dir = "/tmp/spooky:dir/bin".to_owned();
        let unix_files: HashSet<PathBuf> = [
            PathBuf::from("/tmp/spooky:dir/bin/gpg2"),
            PathBuf::from("gpg"),
        ]
        .into_iter()
        .collect();

        assert_eq!(
            resolve_executable_in_dirs_for(
                "gpg2",
                std::slice::from_ref(&colon_dir),
                None,
                TargetPlatform::Unix,
                |path| unix_files.contains(path),
            ),
            Some(PathBuf::from("/tmp/spooky:dir/bin/gpg2"))
        );

        // 空搜索目录与非命中搜索目录均绝不回退探测当前工作目录的裸命令名。
        assert_eq!(
            resolve_executable_in_dirs_for("gpg", &[], None, TargetPlatform::Unix, |path| {
                unix_files.contains(path)
            }),
            None
        );

        assert_eq!(
            resolve_executable_in_dirs_for(
                "gpg",
                &["/opt/empty".to_owned()],
                None,
                TargetPlatform::Unix,
                |path| unix_files.contains(path),
            ),
            None
        );

        // 2. Windows `PATHEXT=""` 时回退 `DEFAULT_PATHEXT`，显式无后缀路径与搜索目录裸名均正常命中。
        let win_exe_files = ["C:/GnuPG/bin/gpg.exe", r"C:\Tools\gpg.cmd", "gpg.exe"];

        let is_win_exe = |path: &Path| {
            let candidate = path.to_string_lossy();

            win_exe_files
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&candidate))
        };

        assert_eq!(
            resolve_executable_in_dirs_for(
                "C:/GnuPG/bin/gpg",
                &[],
                Some(""),
                TargetPlatform::Windows,
                is_win_exe,
            ),
            Some(PathBuf::from("C:/GnuPG/bin/gpg.EXE"))
        );

        assert_eq!(
            resolve_executable_in_dirs_for(
                "gpg",
                &[r"C:\Tools".to_owned()],
                Some(""),
                TargetPlatform::Windows,
                is_win_exe,
            ),
            Some(PathBuf::from(r"C:\Tools\gpg.CMD"))
        );

        // 空搜索目录时 Windows 裸命令同样绝不命中 CWD 中的 `gpg.exe`。
        assert_eq!(
            resolve_executable_in_dirs_for(
                "gpg",
                &[],
                Some(""),
                TargetPlatform::Windows,
                is_win_exe,
            ),
            None
        );

        // `PATHEXT` 去重保序且空值与纯分隔符回退默认值。
        assert_eq!(
            parse_pathext(Some("")),
            vec![".COM", ".EXE", ".BAT", ".CMD"]
        );
        assert_eq!(
            parse_pathext(Some(" ; ; ")),
            vec![".COM", ".EXE", ".BAT", ".CMD"]
        );
        assert_eq!(
            parse_pathext(Some("CMD;.EXE;bat;.cmd;  ")),
            vec![".CMD", ".EXE", ".bat"]
        );
    }

    #[test]
    fn is_executable_file_with_pathext_enforces_windows_default_fallback() {
        let dir =
            std::env::temp_dir().join(format!("spooky-platform-pathext-{}", std::process::id()));

        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        let gpg_exe = dir.join("gpg.exe");
        let gpg_cmd = dir.join("gpg.cmd");
        let gpg_bat = dir.join("gpg.bat");
        let gpg_com = dir.join("gpg.com");
        let gpg_noext = dir.join("gpg");
        let gpg_txt = dir.join("gpg.txt");

        for file in [&gpg_exe, &gpg_cmd, &gpg_bat, &gpg_com, &gpg_noext, &gpg_txt] {
            std::fs::write(file, b"stub").expect("write temp stub file");
        }

        // `PATHEXT=""` 与未设置时均回退默认扩展名列表，准确接受 `.exe` / `.cmd` / `.bat` / `.com` 并拒绝无后缀与 `.txt`。
        for pathext in [None, Some(""), Some(" ; ")] {
            assert!(is_executable_file_with_pathext(
                &gpg_exe,
                pathext,
                TargetPlatform::Windows
            ));
            assert!(is_executable_file_with_pathext(
                &gpg_cmd,
                pathext,
                TargetPlatform::Windows
            ));
            assert!(is_executable_file_with_pathext(
                &gpg_bat,
                pathext,
                TargetPlatform::Windows
            ));
            assert!(is_executable_file_with_pathext(
                &gpg_com,
                pathext,
                TargetPlatform::Windows
            ));
            assert!(!is_executable_file_with_pathext(
                &gpg_noext,
                pathext,
                TargetPlatform::Windows
            ));
            assert!(!is_executable_file_with_pathext(
                &gpg_txt,
                pathext,
                TargetPlatform::Windows
            ));
            assert!(!is_executable_file_with_pathext(
                &dir,
                pathext,
                TargetPlatform::Windows
            ));
        }

        // 自定义 `PATHEXT` 仅接受列表中的扩展名。
        assert!(is_executable_file_with_pathext(
            &gpg_cmd,
            Some("cmd"),
            TargetPlatform::Windows
        ));
        assert!(!is_executable_file_with_pathext(
            &gpg_exe,
            Some("cmd"),
            TargetPlatform::Windows
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_pathext_strips_quotes_skips_bare_dot_and_falls_back_to_default() {
        // 含首尾双引号与夹空格多层引号的条目应统一剥离并保持顺序去重。
        assert_eq!(
            parse_pathext(Some("\".EXE\";\".CMD\"")),
            vec![".EXE", ".CMD"]
        );
        assert_eq!(
            parse_pathext(Some("\" .BAT \";\".exe\";\"EXE\"")),
            vec![".BAT", ".exe"]
        );
        assert_eq!(
            parse_pathext(Some("\" \".EXE\" \";\" \".\" \"")),
            vec![".EXE"]
        );

        // 空引号、纯点号、多点、尾点、双前导点与含路径分隔符 / 内嵌引号的非法条目均须跳过并回退 `DEFAULT_PATHEXT`。
        assert_eq!(
            parse_pathext(Some("\"\"")),
            vec![".COM", ".EXE", ".BAT", ".CMD"]
        );
        assert_eq!(
            parse_pathext(Some(".; ;\".\"")),
            vec![".COM", ".EXE", ".BAT", ".CMD"]
        );
        assert_eq!(
            parse_pathext(Some(
                "..;...;.EXE.;..EXE;\" \".\" \";.EXE/bad;.EXE\\bad;.EX\"E"
            )),
            vec![".COM", ".EXE", ".BAT", ".CMD"]
        );

        // 各类带引号与全非法条目 `PATHEXT` 在 Windows 规则下均能正确匹配 `gpg.exe`。
        let win_exe_files = [r"C:\GnuPG\bin\gpg.exe"];
        let is_win_exe = |path: &Path| {
            let candidate = path.to_string_lossy();

            win_exe_files
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&candidate))
        };

        for pathext in [
            Some("\".EXE\";\".CMD\""),
            Some("\" \".EXE\" \""),
            Some("\"\""),
            Some(".; ;\".\""),
            Some("..;...;.EXE.;..EXE;\" \".\" \""),
        ] {
            assert_eq!(
                resolve_executable_in_dirs_for(
                    "gpg",
                    &[r"C:\GnuPG\bin".to_owned()],
                    pathext,
                    TargetPlatform::Windows,
                    is_win_exe,
                ),
                Some(PathBuf::from(r"C:\GnuPG\bin\gpg.EXE")),
                "expected gpg.exe to match under PATHEXT={pathext:?}"
            );
        }
    }
}
