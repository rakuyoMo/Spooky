//! Windows 桌面交互端口实现（Explorer 定位、默认程序、剪贴板与系统 Toast 通知）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use spooky_core::files::strip_windows_verbatim_prefix;
use spooky_core::platform::{HostInteractionPort, PlatformError};
use spooky_core::ssh::config::is_connectable_host_alias;
use url::Url;

use crate::environment::normalize_windows_dedup_key;

/// Spooky 默认使用的 Windows AppUserModelID。
pub const DEFAULT_APP_USER_MODEL_ID: &str = "com.rakuyo.spooky";

/// `open_url` 严格允许交给系统外壳打开的安全协议白名单。
const ALLOWED_URL_SCHEMES: [&str; 6] = [
    "http",
    "https",
    "mailto",
    "vscode",
    "vscode-insiders",
    "cursor",
];

/// 未指定应用程序时禁止经系统外壳默认关联直接打开的危险可执行文件、脚本与快捷方式扩展名列表。
const DANGEROUS_SHELL_OPEN_EXTENSIONS: [&str; 30] = [
    ".exe",
    ".com",
    ".bat",
    ".cmd",
    ".ps1",
    ".psm1",
    ".psd1",
    ".vbs",
    ".vbe",
    ".js",
    ".jse",
    ".wsf",
    ".wsh",
    ".hta",
    ".scr",
    ".pif",
    ".msi",
    ".msp",
    ".mst",
    ".reg",
    ".cpl",
    ".lnk",
    ".url",
    ".scf",
    ".inf",
    ".jar",
    ".msc",
    ".application",
    ".appref-ms",
    ".xbap",
];

/// 支持通过 SSH Remote 扩展直连远端文件的编辑器规范表。
struct RemoteEditorSpec {
    /// 跨平台编辑器规范标识符。
    identifier: &'static str,

    /// 编辑器注册的自定义协议 scheme。
    scheme: &'static str,

    /// 相对用户主目录的扩展安装子目录。
    extensions_relative_dir: &'static str,

    /// 具备解析 `ssh-remote` 地址能力的扩展标识前缀（命中其一即可）。
    extensions: &'static [&'static str],
}

/// 内置支持的 Remote SSH 编辑器清单，与 `RemoteEditor.swift` 保持完全一致。
const REMOTE_EDITOR_SPECS: [RemoteEditorSpec; 3] = [
    RemoteEditorSpec {
        identifier: "com.microsoft.VSCode",
        scheme: "vscode",
        extensions_relative_dir: ".vscode/extensions",
        extensions: &["ms-vscode-remote.remote-ssh"],
    },
    RemoteEditorSpec {
        identifier: "com.microsoft.VSCodeInsiders",
        scheme: "vscode-insiders",
        extensions_relative_dir: ".vscode-insiders/extensions",
        extensions: &["ms-vscode-remote.remote-ssh"],
    },
    RemoteEditorSpec {
        identifier: "com.todesktop.230313mzl4w4u92",
        scheme: "cursor",
        extensions_relative_dir: ".cursor/extensions",
        extensions: &[
            "anysphere.remote-ssh",
            "ms-vscode-remote.remote-ssh",
            "jeanp413.open-remote-ssh",
        ],
    },
];

/// 按父目录分组后的 Explorer 定位请求，便于同目录多文件一次性高亮选中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevealGroup {
    /// 规范化后的父目录路径。
    pub parent: PathBuf,

    /// 属于该父目录且去重后的待高亮子项路径列表（根目录本身定位时为空）。
    pub items: Vec<PathBuf>,
}

/// Windows 宿主机桌面交互端口实现。
#[derive(Debug, Clone)]
pub struct WindowsHostInteraction {
    /// 发送系统 Toast 通知使用的 AppUserModelID。
    app_user_model_id: String,
}

impl WindowsHostInteraction {
    /// 使用默认 AppUserModelID（`"com.rakuyo.spooky"`）创建桌面交互适配器。
    pub fn new() -> Self {
        Self {
            app_user_model_id: DEFAULT_APP_USER_MODEL_ID.to_owned(),
        }
    }

    /// 使用指定的 AppUserModelID 创建桌面交互适配器。
    pub fn with_app_user_model_id(app_user_model_id: impl Into<String>) -> Self {
        let candidate = app_user_model_id.into();

        Self {
            app_user_model_id: if candidate.is_empty() {
                DEFAULT_APP_USER_MODEL_ID.to_owned()
            } else {
                candidate
            },
        }
    }

    /// 返回当前配置的 AppUserModelID。
    pub fn app_user_model_id(&self) -> &str {
        &self.app_user_model_id
    }
}

impl Default for WindowsHostInteraction {
    fn default() -> Self {
        Self::new()
    }
}

impl HostInteractionPort for WindowsHostInteraction {
    fn beep(&self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
            use windows_sys::Win32::UI::WindowsAndMessaging::MB_OK;

            // SAFETY: Win32 `MessageBeep` 无指针参数且线程安全。
            unsafe {
                MessageBeep(MB_OK);
            }
        }
    }

    fn copy_text(&self, text: &str) -> Result<(), PlatformError> {
        #[cfg(windows)]
        {
            write_clipboard_text(text)
        }

        #[cfg(not(windows))]
        {
            let _ = text;
            Err(PlatformError::Unsupported {
                detail: "Windows clipboard is unavailable on this host".to_owned(),
            })
        }
    }

    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        let validated = validate_open_url(url)?;

        #[cfg(windows)]
        {
            shell_execute_open(validated.as_str())
        }

        #[cfg(not(windows))]
        {
            let _ = validated;
            Err(PlatformError::Unsupported {
                detail: "Windows ShellExecuteExW is unavailable on this host".to_owned(),
            })
        }
    }

    fn open_files(
        &self,
        paths: &[PathBuf],
        application: Option<&Path>,
    ) -> Result<(), PlatformError> {
        if paths.is_empty() {
            return Ok(());
        }

        if let Some(app_path) = application {
            if !app_path.is_file() {
                return Err(PlatformError::NotFound {
                    path: app_path.to_string_lossy().into_owned(),
                });
            }

            let mut resolved_paths = Vec::with_capacity(paths.len());

            for path in paths {
                if !path.exists() {
                    return Err(PlatformError::NotFound {
                        path: path.to_string_lossy().into_owned(),
                    });
                }

                resolved_paths.push(resolve_shell_path(path));
            }

            let resolved_app = resolve_shell_path(app_path);
            return launch_files_with_application(&resolved_app, &resolved_paths);
        }

        // 未指定应用程序时先对整批路径执行危险可执行文件与 NTFS 备用数据流预检，任一命中即整批拒绝。
        if let Some(dangerous) = paths.iter().find(|path| is_dangerous_shell_open_path(path)) {
            return Err(PlatformError::Unsupported {
                detail: format!(
                    "refusing to open executable, script, shortcut, or alternate data stream via default shell association: {}",
                    dangerous.display()
                ),
            });
        }

        let mut resolved_paths = Vec::with_capacity(paths.len());

        for path in paths {
            if !path.exists() {
                return Err(PlatformError::NotFound {
                    path: path.to_string_lossy().into_owned(),
                });
            }

            let resolved = resolve_shell_path(path);

            if is_dangerous_shell_open_path(&resolved) {
                return Err(PlatformError::Unsupported {
                    detail: format!(
                        "refusing to open executable, script, shortcut, or alternate data stream via default shell association: {}",
                        resolved.display()
                    ),
                });
            }

            resolved_paths.push(resolved);
        }

        #[cfg(windows)]
        {
            for path in &resolved_paths {
                shell_execute_with_verb(&path.to_string_lossy(), None)?;
            }

            Ok(())
        }

        #[cfg(not(windows))]
        {
            let _ = resolved_paths;
            Err(PlatformError::Unsupported {
                detail: "Windows default file association open is unavailable on this host"
                    .to_owned(),
            })
        }
    }

    fn reveal_in_file_manager(&self, paths: &[PathBuf]) -> Result<(), PlatformError> {
        if paths.is_empty() {
            return Ok(());
        }

        let mut resolved_paths = Vec::with_capacity(paths.len());

        for path in paths {
            if !path.exists() {
                return Err(PlatformError::NotFound {
                    path: path.to_string_lossy().into_owned(),
                });
            }

            resolved_paths.push(resolve_shell_path(path));
        }

        let groups = group_paths_by_parent(&resolved_paths);

        #[cfg(windows)]
        {
            reveal_groups_in_explorer(&groups)
        }

        #[cfg(not(windows))]
        {
            let _ = groups;
            Err(PlatformError::Unsupported {
                detail: "Windows Explorer reveal is unavailable on this host".to_owned(),
            })
        }
    }

    fn default_application_for_file_name(&self, file_name: &str) -> Option<PathBuf> {
        let extension = extract_file_extension(file_name)?;

        #[cfg(windows)]
        {
            query_default_application_for_extension(&extension)
        }

        #[cfg(not(windows))]
        {
            let _ = extension;
            None
        }
    }

    fn application_identifier(&self, application: &Path) -> Option<String> {
        resolve_application_identifier(application)
    }

    fn post_notification(
        &self,
        title: &str,
        subtitle: &str,
        body: Option<&str>,
    ) -> Result<(), PlatformError> {
        let xml = build_toast_xml(title, subtitle, body);

        #[cfg(windows)]
        {
            post_windows_toast(&self.app_user_model_id, &xml)
        }

        #[cfg(not(windows))]
        {
            let _ = xml;
            Ok(())
        }
    }
}

/// 判断目标路径是否指向危险可执行文件、脚本、快捷方式或 NTFS 备用数据流。
///
/// 剥离末尾空格、点号以及逐字前缀，若 Windows 盘符之后仍存在 `:`（备用数据流）
/// 或规范化后的扩展名命中危险可执行后缀列表，均返回 `true` 拦截默认外壳打开。
pub fn is_dangerous_shell_open_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');

    if trimmed.is_empty() {
        return false;
    }

    if trimmed.contains('\0') {
        return true;
    }

    let stripped = strip_windows_verbatim_prefix(Path::new(trimmed));
    let unified = stripped.to_string_lossy().replace('/', r"\");

    // 剥离合法开头盘符（`X:`）后，路径其余任意位置含 `:` 均视为 NTFS 备用数据流直接拦截。
    let after_drive = strip_leading_windows_drive(&unified);

    if after_drive.contains(':') {
        return true;
    }

    let leaf = after_drive.rsplit('\\').next().unwrap_or("");
    let clean_leaf = leaf.trim_end_matches([' ', '.']);

    if clean_leaf.is_empty() {
        return false;
    }

    let Some(dot_index) = clean_leaf.rfind('.') else {
        return false;
    };

    let extension = &clean_leaf[dot_index..];

    DANGEROUS_SHELL_OPEN_EXTENSIONS
        .iter()
        .any(|blocked| extension.eq_ignore_ascii_case(blocked))
}

/// 严格校验待打开 URL 的协议白名单与结构合法性，防止文件路径、UNC、危险协议或空白 / 引号参数注入。
pub fn validate_open_url(raw: &str) -> Result<Url, PlatformError> {
    if raw.is_empty() || raw.chars().any(is_disallowed_url_char) {
        return Err(PlatformError::Unsupported {
            detail: "URL is empty or contains disallowed control, whitespace, or shell characters"
                .to_owned(),
        });
    }

    // 显式拦截 Windows 盘符路径（如 `C:\foo` 会被 URL 解析器误识别为 scheme `"c"`）与 UNC 路径。
    let bytes = raw.as_bytes();

    if raw.starts_with(r"\\")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Err(PlatformError::Unsupported {
            detail: "local or UNC paths are not allowed in open_url".to_owned(),
        });
    }

    let parsed = Url::parse(raw).map_err(|_| PlatformError::Unsupported {
        detail: "malformed URL".to_owned(),
    })?;

    // 出口二次复核序列化后的 URL 字符串，确保无任何控制字符、空白字符或引号 / 尖括号 / 反引号透传给外壳。
    if parsed.as_str().chars().any(is_disallowed_url_char) {
        return Err(PlatformError::Unsupported {
            detail: "normalized URL contains disallowed characters".to_owned(),
        });
    }

    let scheme = parsed.scheme();

    if !ALLOWED_URL_SCHEMES.contains(&scheme) {
        return Err(PlatformError::Unsupported {
            detail: format!("disallowed URL scheme: {scheme}"),
        });
    }

    match scheme {
        "http" | "https" => {
            if !parsed.has_host() {
                return Err(PlatformError::Unsupported {
                    detail: format!("URL scheme {scheme} requires a host"),
                });
            }
        }

        "mailto" => {
            if parsed.path().trim().is_empty() {
                return Err(PlatformError::Unsupported {
                    detail: "mailto URL requires a recipient".to_owned(),
                });
            }
        }

        // 编辑器协议仅允许 `vscode-remote` 主机下的 `/ssh-remote+` 路径，拦截其余扩展深链。
        "vscode" | "vscode-insiders" | "cursor" => {
            if parsed.host_str() != Some("vscode-remote")
                || !parsed.path().starts_with("/ssh-remote+")
            {
                return Err(PlatformError::Unsupported {
                    detail: format!(
                        "editor URL scheme {scheme} is restricted to vscode-remote ssh-remote targets"
                    ),
                });
            }
        }

        _ => unreachable!("checked against ALLOWED_URL_SCHEMES"),
    }

    Ok(parsed)
}

/// 按规范化后的父目录对路径分组并去重，使 Explorer 能在同一窗口中同时高亮选中同目录多个文件。
///
/// 无父目录的根目录本身（`items` 为空）与该根目录下的直接子项分开建组，保证结果不依赖输入顺序且互不吞没。
pub fn group_paths_by_parent(paths: &[PathBuf]) -> Vec<RevealGroup> {
    let mut groups: Vec<RevealGroup> = Vec::new();
    let mut child_parent_indices: HashMap<String, usize> = HashMap::new();
    let mut seen_items: Vec<HashSet<String>> = Vec::new();
    let mut seen_roots: HashSet<String> = HashSet::new();

    for path in paths {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim();

        if trimmed.is_empty() {
            continue;
        }

        let normalized = normalize_windows_display_path(trimmed);

        match split_windows_parent_and_item(&normalized) {
            Some((parent, item)) => {
                let parent_key = normalize_windows_dedup_key(&parent);
                let item_key = normalize_windows_dedup_key(&item);

                let group_index = if let Some(&existing) = child_parent_indices.get(&parent_key) {
                    existing
                } else {
                    let index = groups.len();
                    child_parent_indices.insert(parent_key, index);
                    groups.push(RevealGroup {
                        parent: PathBuf::from(&parent),
                        items: Vec::new(),
                    });
                    seen_items.push(HashSet::new());
                    index
                };

                if seen_items[group_index].insert(item_key) {
                    groups[group_index].items.push(PathBuf::from(item));
                }
            }

            None => {
                let root_key = normalize_windows_dedup_key(&normalized);

                if seen_roots.insert(root_key) {
                    groups.push(RevealGroup {
                        parent: PathBuf::from(normalized),
                        items: Vec::new(),
                    });
                    seen_items.push(HashSet::new());
                }
            }
        }
    }

    groups
}

/// 从文件名或路径中提取带前导点号的扩展名（如 `"main.rs"` → `Some(".rs")`、`".gitignore"` → `Some(".gitignore")`）。
///
/// 仅拒绝空串、`"."`、`".."`、无扩展名、以 `'.'` 结尾或含 NUL 的名称。
pub fn extract_file_extension(file_name: &str) -> Option<String> {
    let leaf = file_name
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())?;

    if leaf == "." || leaf == ".." || leaf.ends_with('.') || leaf.contains('\0') {
        return None;
    }

    let dot_index = leaf.rfind('.')?;

    if dot_index == 0 {
        return (leaf.len() > 1).then(|| leaf.to_owned());
    }

    Some(leaf[dot_index..].to_owned())
}

/// 将 Windows 可执行文件路径映射为跨平台规范应用标识符。
///
/// 已知支持 Remote SSH 的编辑器按统一标识符映射，其余程序返回规范小写的无扩展名文件 stem。
pub fn resolve_application_identifier(application: &Path) -> Option<String> {
    let raw = application.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');

    if trimmed.is_empty() || trimmed.ends_with(['/', '\\']) {
        return None;
    }

    let leaf = trimmed
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())?;

    let lowered = leaf.to_ascii_lowercase();

    match lowered.as_str() {
        "code.exe" | "code.cmd" | "code" => Some("com.microsoft.VSCode".to_owned()),
        "code - insiders.exe" | "code-insiders.cmd" | "code-insiders" => {
            Some("com.microsoft.VSCodeInsiders".to_owned())
        }
        "cursor.exe" | "cursor.cmd" | "cursor" => Some("com.todesktop.230313mzl4w4u92".to_owned()),
        _ => {
            let stem = match lowered.rfind('.') {
                Some(dot_index) if dot_index > 0 => &lowered[..dot_index],
                _ => lowered.as_str(),
            };

            (!stem.is_empty()).then(|| stem.to_owned())
        }
    }
}

/// 检查本机用户主目录中的编辑器扩展，并在满足条件时构造 Remote SSH 文件直连 URL。
pub fn remote_editor_url(
    host: &str,
    remote_path: &str,
    app_id: Option<&str>,
    user_home: &Path,
) -> Option<String> {
    remote_editor_url_with_lister(host, remote_path, app_id, user_home, |directory| {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return Vec::new();
        };

        entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect()
    })
}

/// 纯函数版本 Remote SSH 文件直连 URL 构造器，由调用方或测试注入扩展目录枚举回调。
pub fn remote_editor_url_with_lister<F>(
    host: &str,
    remote_path: &str,
    app_id: Option<&str>,
    user_home: &Path,
    list_directory: F,
) -> Option<String>
where
    F: FnOnce(&Path) -> Vec<String>,
{
    let identifier = app_id?;
    let spec = REMOTE_EDITOR_SPECS
        .iter()
        .find(|candidate| candidate.identifier == identifier)?;

    if !is_connectable_host_alias(host)
        || !remote_path.starts_with('/')
        || remote_path.as_bytes().contains(&0)
        || remote_path.split('/').any(|segment| segment == "..")
    {
        return None;
    }

    let mut extensions_dir = user_home.to_path_buf();

    for segment in spec.extensions_relative_dir.split('/') {
        extensions_dir.push(segment);
    }

    let installed = list_directory(&extensions_dir);

    let has_extension = installed.iter().any(|entry| {
        let lowered = entry.to_ascii_lowercase();

        spec.extensions
            .iter()
            .any(|prefix| lowered.starts_with(&format!("{prefix}-")))
    });

    if !has_extension {
        return None;
    }

    // 按 RFC 3986 对主机别名与远端路径逐字节百分号编码，保留 `/` 与末尾 `:1` 行号，确保控制字符与反斜杠不丢失且通过外壳安全门禁。
    let encoded_host = percent_encode_rfc3986(host, false);
    let encoded_path = percent_encode_rfc3986(remote_path, true);
    let candidate = format!(
        "{}://vscode-remote/ssh-remote+{encoded_host}{encoded_path}:1",
        spec.scheme
    );

    validate_open_url(&candidate).ok()?;
    Some(candidate)
}

/// 对文本执行严格 XML 实体转义并剔除 XML 1.0 非法控制字符与非字符码位，防止 Toast XML 注入或解析失败。
pub fn xml_escape(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());

    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\n' | '\r' => escaped.push(ch),
            '\u{FFFE}' | '\u{FFFF}' => {}
            other if (other as u32) < 0x20 => {}
            other => escaped.push(other),
        }
    }

    escaped
}

/// 构造 Windows ToastGeneric XML 载荷，所有用户输入字段均经严格 XML 实体转义且默认静音。
pub fn build_toast_xml(title: &str, subtitle: &str, body: Option<&str>) -> String {
    let mut text_nodes = String::new();

    text_nodes.push_str("<text>");
    text_nodes.push_str(&xml_escape(title));
    text_nodes.push_str("</text>");

    if !subtitle.is_empty() {
        text_nodes.push_str("<text>");
        text_nodes.push_str(&xml_escape(subtitle));
        text_nodes.push_str("</text>");
    }

    if let Some(body_text) = body
        && !body_text.is_empty()
    {
        text_nodes.push_str("<text>");
        text_nodes.push_str(&xml_escape(body_text));
        text_nodes.push_str("</text>");
    }

    format!(
        r#"<toast><visual><binding template="ToastGeneric">{text_nodes}</binding></visual><audio silent="true" /></toast>"#
    )
}

/// 剥离 URL 形态远端地址中的 `<user>[:<password>]@` 凭据段，SCP 形态与本机路径原样返回。
pub fn displayed_remote_url(url: &str) -> String {
    let Some(scheme_pos) = url.find("://") else {
        return url.to_owned();
    };

    let authority_start = scheme_pos + "://".len();
    let rest = &url[authority_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];

    // 口令本身可能包含 `@`，因此以主机名前最后一个 `@` 为界剥离凭据段。
    let Some(at_pos) = authority.rfind('@') else {
        return url.to_owned();
    };

    format!(
        "{}{}",
        &url[..authority_start],
        &url[authority_start + at_pos + 1..]
    )
}

/// 判断 WinRT Toast 通知返回的 `HRESULT` 是否属于无包环境、服务禁用或系统通知策略关闭等可静默降级错误。
pub fn is_unpackaged_toast_error(hresult: i32) -> bool {
    const E_ELEMENT_NOT_FOUND: u32 = 0x8007_0490;
    const APPMODEL_ERROR_NO_PACKAGE: u32 = 0x8007_3D54;
    const E_CLASS_NOT_REGISTERED: u32 = 0x8004_0154;
    const E_CLASS_NOT_AVAILABLE: u32 = 0x8004_0111;
    const E_ACCESS_DENIED: u32 = 0x8007_0005;
    const ERROR_SERVICE_DISABLED: u32 = 0x8007_0422;
    const WPN_DISABLED_START: u32 = 0x803E_0105;
    const WPN_DISABLED_END: u32 = 0x803E_0115;

    let code = hresult as u32;

    matches!(
        code,
        E_ELEMENT_NOT_FOUND
            | APPMODEL_ERROR_NO_PACKAGE
            | E_CLASS_NOT_REGISTERED
            | E_CLASS_NOT_AVAILABLE
            | E_ACCESS_DENIED
            | ERROR_SERVICE_DISABLED
            | WPN_DISABLED_START..=WPN_DISABLED_END
    )
}

/// 将 UTF-8 文本编码为以单个 NUL 结尾的 UTF-16LE 缓冲区，供 Win32 `CF_UNICODETEXT` 剪贴板写入使用。
///
/// 剔除文本中的内嵌 `'\0'`，确保写入的宽串仅在末尾携带单个 NUL 终止符而不截断后续有效内容。
pub fn encode_clipboard_utf16(text: &str) -> Vec<u16> {
    let mut encoded: Vec<u16> = text.encode_utf16().filter(|&unit| unit != 0).collect();
    encoded.push(0);
    encoded
}

/// 在有界 UTF-16 切片中截断至首个 NUL 码元并解码为字符串；若整个切片无 NUL 也不越界。
pub fn decode_bounded_clipboard_utf16(units: &[u16]) -> String {
    let len = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());

    String::from_utf16_lossy(&units[..len])
}

/// 剥离 Windows 扩展长路径前缀（`\\?\UNC\` → `\\`、`\\?\X:\` → `X:\`）并消解 `.` / `..` 分量。
pub fn normalize_windows_shell_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();

    if trimmed.is_empty() {
        return PathBuf::new();
    }

    PathBuf::from(normalize_windows_display_path(trimmed))
}

/// 从 Windows 系统剪贴板读取当前 `CF_UNICODETEXT` 文本（严格以 `GlobalSize` 为读取上界，防止非 NUL 结尾内存越界读）。
#[cfg(windows)]
pub fn read_clipboard_text() -> Result<Option<String>, PlatformError> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::DataExchange::GetClipboardData;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    let _clipboard = ClipboardGuard::open_with_retry()?;

    let handle = unsafe { GetClipboardData(u32::from(CF_UNICODETEXT)) };

    if handle.is_null() {
        return Ok(None);
    }

    let locked = unsafe { GlobalLock(handle) };

    if locked.is_null() {
        let code = unsafe { GetLastError() } as i32;
        return Err(PlatformError::System {
            code: Some(code),
            message: "failed to lock clipboard global memory".to_owned(),
        });
    }

    let _lock_guard = GlobalLockGuard { handle };
    let byte_size = unsafe { GlobalSize(handle) };
    let max_units = byte_size / std::mem::size_of::<u16>();

    if max_units == 0 {
        return Ok(Some(String::new()));
    }

    // SAFETY: `locked` 已被 `GlobalLock` 锁定且由 `GlobalSize` 给出有效字节上限；
    // 通过逐码元非对齐读取并在首个 NUL 立即停止，不访问分配块尾部可能未初始化的对齐填充字节。
    let decoded = unsafe { decode_clipboard_utf16_ptr(locked.cast::<u8>(), max_units) };
    Ok(Some(decoded))
}

/// 判断字符是否禁止出现在交给系统外壳打开的 URL 中。
fn is_disallowed_url_char(ch: char) -> bool {
    ch.is_control() || ch.is_whitespace() || matches!(ch, '"' | '<' | '>' | '`' | '\\')
}

/// 将输入路径转为适合交给 Windows Shell API（`SHParseDisplayName` / `ShellExecuteExW`）的标准绝对路径。
fn resolve_shell_path(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());

    #[cfg(windows)]
    {
        normalize_windows_shell_path(&abs)
    }

    #[cfg(not(windows))]
    {
        abs
    }
}

/// 将路径统一转换为 Windows 反斜杠格式，委托核心层剥离 `\\?\` 逐字前缀并在根边界内消解 `.` 与 `..` 分量。
///
/// 保留盘符根、UNC 共享根与无盘符挂载卷 GUID 路径 `\\?\Volume{...}\`。
fn normalize_windows_display_path(path: &str) -> String {
    let stripped = strip_windows_verbatim_prefix(Path::new(path))
        .to_string_lossy()
        .replace('/', r"\");

    // 保留无盘符卷 GUID 命名空间根并在其内部消解 `.` 与 `..`。
    if let Some((volume_root, tail)) = split_volume_guid_root(&stripped) {
        let mut stack: Vec<&str> = Vec::new();

        for segment in tail.split('\\') {
            if segment.is_empty() || segment == "." {
                continue;
            }

            if segment == ".." {
                stack.pop();
                continue;
            }

            stack.push(segment);
        }

        if stack.is_empty() {
            return format!(r"{volume_root}\");
        }

        return format!(r"{volume_root}\{}", stack.join(r"\"));
    }

    let is_unc = stripped.starts_with(r"\\");
    let body = if is_unc { &stripped[2..] } else { &stripped };
    let has_leading_sep = !is_unc && stripped.starts_with('\\');

    let mut segments: Vec<&str> = Vec::new();
    let mut has_drive_prefix = false;

    for segment in body.split('\\') {
        if segment.is_empty() || segment == "." {
            continue;
        }

        if segments.is_empty() && !is_unc && !has_leading_sep {
            let bytes = segment.as_bytes();

            if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                has_drive_prefix = true;
                segments.push(segment);
                continue;
            }
        }

        if segment == ".." {
            // 绝不弹出 UNC 的 `\\server\share` 前两段、盘符段 `C:`，或在无父段时丢弃相对 `..`。
            let min_len = if is_unc {
                2
            } else if has_drive_prefix {
                1
            } else {
                0
            };

            if segments.len() > min_len {
                if !is_unc
                    && !has_drive_prefix
                    && !has_leading_sep
                    && segments.last() == Some(&"..")
                {
                    segments.push("..");
                } else {
                    segments.pop();
                }
            } else if !is_unc && !has_drive_prefix && !has_leading_sep {
                segments.push("..");
            }

            continue;
        }

        segments.push(segment);
    }

    if is_unc {
        return format!(r"\\{}", segments.join(r"\"));
    }

    // 仅剩盘符（如 `C:`）时补齐盘符根 `C:\`。
    if has_drive_prefix && segments.len() == 1 {
        return format!(r"{}\", segments[0]);
    }

    let joined = segments.join(r"\");

    if has_leading_sep {
        format!(r"\{joined}")
    } else {
        joined
    }
}

/// 将已规范化的 Windows 路径拆分为 `(父目录, 完整子项路径)`；盘符根、卷 GUID 根或 UNC 共享根无父目录时返回 `None`。
fn split_windows_parent_and_item(normalized: &str) -> Option<(String, String)> {
    if normalized.is_empty() {
        return None;
    }

    // 无盘符卷 GUID 路径（`\\?\Volume{...}\`）自身为根，其直接子项的父目录保留末尾反斜杠。
    if let Some((volume_root, tail)) = split_volume_guid_root(normalized) {
        let trimmed_tail = tail.trim_start_matches('\\');

        if trimmed_tail.is_empty() {
            return None;
        }

        if let Some(sep_pos) = trimmed_tail.rfind('\\') {
            let parent = format!(r"{volume_root}\{}", &trimmed_tail[..sep_pos]);
            return Some((parent, normalized.to_owned()));
        }

        return Some((format!(r"{volume_root}\"), normalized.to_owned()));
    }

    // 盘符根目录（如 `C:\`）没有父目录。
    let bytes = normalized.as_bytes();

    if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        return None;
    }

    // UNC 路径（如 `\\server\share`）至少需要第三段才存在可拆分的父目录。
    if let Some(unc_rest) = normalized.strip_prefix(r"\\") {
        let parts: Vec<&str> = unc_rest.split('\\').filter(|s| !s.is_empty()).collect();

        if parts.len() <= 2 {
            return None;
        }

        let parent = format!(r"\\{}", parts[..parts.len() - 1].join(r"\"));
        return Some((parent, normalized.to_owned()));
    }

    let sep_pos = normalized.rfind('\\')?;

    // 位于盘符根下的直接子项（如 `C:\file.txt`）的父目录必须保留末尾反斜杠 `C:\`。
    if sep_pos == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some((normalized[..=sep_pos].to_owned(), normalized.to_owned()));
    }

    if sep_pos == 0 {
        return Some((r"\".to_owned(), normalized.to_owned()));
    }

    Some((normalized[..sep_pos].to_owned(), normalized.to_owned()))
}

/// 使用指定本机应用程序以原生进程参数启动并传入文件路径列表（不经过 `cmd.exe`，亦不强制隐藏控制台窗口以兼容 `nvim` / `vim` 等终端编辑器）。
fn launch_files_with_application(
    application: &Path,
    paths: &[PathBuf],
) -> Result<(), PlatformError> {
    let mut command = std::process::Command::new(application);
    command.args(paths);

    command
        .spawn()
        .map_err(|error| PlatformError::LaunchFailed {
            diagnostic: error.to_string(),
        })?;

    Ok(())
}

/// RAII 守卫：持有已打开的 Win32 剪贴板，离开作用域时无条件调用 `CloseClipboard`。
#[cfg(windows)]
struct ClipboardGuard;

#[cfg(windows)]
impl ClipboardGuard {
    /// 打开系统剪贴板，对被其他进程短暂占用的情况执行最多 5 次短退避重试。
    fn open_with_retry() -> Result<Self, PlatformError> {
        use std::time::Duration;

        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::System::DataExchange::OpenClipboard;
        use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};

        const MAX_ATTEMPTS: usize = 5;

        let mut last_error = 0u32;

        for attempt in 1..=MAX_ATTEMPTS {
            let opened = unsafe { OpenClipboard(std::ptr::null_mut()) };

            if opened != 0 {
                return Ok(Self);
            }

            last_error = unsafe { GetLastError() };

            if attempt < MAX_ATTEMPTS {
                // 非移除式探视一次线程消息队列，允许系统派发同线程挂起的剪贴板延迟渲染消息。
                let mut msg = unsafe { std::mem::zeroed::<MSG>() };

                unsafe {
                    PeekMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                }

                std::thread::sleep(Duration::from_millis((attempt as u64) * 10));
            }
        }

        Err(PlatformError::System {
            code: Some(last_error as i32),
            message: "failed to open Windows clipboard after retries".to_owned(),
        })
    }
}

#[cfg(windows)]
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::DataExchange::CloseClipboard();
        }
    }
}

/// RAII 守卫：持有尚未移交给系统的 `HGLOBAL`，仅在未调用 `disarm()` 时释放内存。
#[cfg(windows)]
struct GlobalMemGuard {
    /// 已分配的可移动全局内存句柄。
    handle: windows_sys::Win32::Foundation::HGLOBAL,

    /// 移交所有权给剪贴板后置为 `false`，禁止二次释放。
    owned: bool,
}

#[cfg(windows)]
impl GlobalMemGuard {
    /// 移交内存所有权给系统（`SetClipboardData` 成功后调用）。
    fn disarm(&mut self) {
        self.owned = false;
    }
}

#[cfg(windows)]
impl Drop for GlobalMemGuard {
    fn drop(&mut self) {
        if self.owned && !self.handle.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::GlobalFree(self.handle);
            }
        }
    }
}

/// RAII 守卫：确保已锁定的 `HGLOBAL` 在离开作用域时必定解锁。
#[cfg(windows)]
struct GlobalLockGuard {
    /// 已锁定的全局内存句柄。
    handle: windows_sys::Win32::Foundation::HGLOBAL,
}

#[cfg(windows)]
impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Memory::GlobalUnlock(self.handle);
        }
    }
}

/// 将纯文本写入 Win32 剪贴板（`CF_UNICODETEXT`），严格保证内存所有权与剪贴板关闭不泄漏。
#[cfg(windows)]
fn write_clipboard_text(text: &str) -> Result<(), PlatformError> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    let utf16 = encode_clipboard_utf16(text);
    let byte_len = utf16
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .ok_or_else(|| PlatformError::System {
            code: None,
            message: "clipboard payload size overflow".to_owned(),
        })?;

    let _clipboard = ClipboardGuard::open_with_retry()?;

    if unsafe { EmptyClipboard() } == 0 {
        let code = unsafe { GetLastError() } as i32;
        return Err(PlatformError::System {
            code: Some(code),
            message: "failed to empty Windows clipboard".to_owned(),
        });
    }

    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, byte_len) };

    if handle.is_null() {
        let code = unsafe { GetLastError() } as i32;
        return Err(PlatformError::System {
            code: Some(code),
            message: "failed to allocate clipboard global memory".to_owned(),
        });
    }

    let mut mem_guard = GlobalMemGuard {
        handle,
        owned: true,
    };

    {
        let locked = unsafe { GlobalLock(mem_guard.handle) };

        if locked.is_null() {
            let code = unsafe { GetLastError() } as i32;
            return Err(PlatformError::System {
                code: Some(code),
                message: "failed to lock allocated clipboard memory".to_owned(),
            });
        }

        let _lock_guard = GlobalLockGuard {
            handle: mem_guard.handle,
        };

        // SAFETY: `mem_guard.handle` 已按精确字节数分配清零并锁定，`utf16` 有效且包含单个结尾 NUL。
        unsafe {
            std::ptr::copy_nonoverlapping(
                utf16.as_ptr().cast::<u8>(),
                locked.cast::<u8>(),
                byte_len,
            );
        }
    }

    let assigned = unsafe { SetClipboardData(u32::from(CF_UNICODETEXT), mem_guard.handle) };

    if assigned.is_null() {
        let code = unsafe { GetLastError() } as i32;
        return Err(PlatformError::System {
            code: Some(code),
            message: "failed to set Windows clipboard data".to_owned(),
        });
    }

    // `SetClipboardData` 成功后内存所有权已移交操作系统，严禁再调用 `GlobalFree`。
    mem_guard.disarm();
    Ok(())
}

/// RAII 守卫：持有由当前线程递增的 STA COM 初始化状态，离开作用域时无条件调用 `CoUninitialize`。
#[cfg(windows)]
struct StaComGuard {
    /// 阻止跨线程移动，确保 `CoUninitialize` 与 `CoInitializeEx` 位于同一线程。
    _not_send: std::marker::PhantomData<*mut ()>,
}

#[cfg(windows)]
impl Drop for StaComGuard {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::System::Com::CoUninitialize();
        }
    }
}

/// 确保依赖单线程套间（STA）的 Shell API 始终在独立的新建 STA 线程上执行。
///
/// 始终隔离在专用短生命周期线程内完成 `CoInitializeEx(STA)` 与 `CoUninitialize`，
/// 避免在 Tokio / 测试池或宿主 UI 共享工作线程上反复切换与卸载 COM 套间状态。
#[cfg(windows)]
fn run_in_sta<T, F>(task: F) -> Result<T, PlatformError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, PlatformError> + Send + 'static,
{
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
    };

    crate::environment::ensure_process_mta_pinned();

    let flags = COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE;

    let handle = std::thread::Builder::new()
        .name("spooky-win-shell-sta".to_owned())
        .spawn(move || {
            let worker_hr = unsafe { CoInitializeEx(None, flags) };

            if !worker_hr.is_ok() {
                return Err(PlatformError::System {
                    code: Some(worker_hr.0),
                    message: "failed to initialize STA COM on dedicated worker thread".to_owned(),
                });
            }

            let _guard = StaComGuard {
                _not_send: std::marker::PhantomData,
            };

            task()
        })
        .map_err(|error| PlatformError::System {
            code: None,
            message: format!("failed to spawn STA worker thread: {error}"),
        })?;

    handle.join().map_err(|_| PlatformError::System {
        code: None,
        message: "STA worker thread panicked".to_owned(),
    })?
}

/// 调用 `ShellExecuteExW` 以 `"open"` 动词在专用 STA 线程上打开已校验的 URL。
#[cfg(windows)]
fn shell_execute_open(target: &str) -> Result<(), PlatformError> {
    shell_execute_with_verb(target, Some("open"))
}

/// 在专用 STA 线程上调用 `ShellExecuteExW`；`verb` 为 `None` 时使用文件类型注册的默认动词。
#[cfg(windows)]
fn shell_execute_with_verb(target: &str, verb: Option<&str>) -> Result<(), PlatformError> {
    let owned_target = target.to_owned();
    let owned_verb = verb.map(str::to_owned);

    run_in_sta(move || shell_execute_on_current_sta(&owned_target, owned_verb.as_deref()))
}

/// 在当前已初始化的 STA 线程上执行 `ShellExecuteExW`。
#[cfg(windows)]
fn shell_execute_on_current_sta(target: &str, verb: Option<&str>) -> Result<(), PlatformError> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use crate::environment::to_wide_null;

    let wide_verb = match verb {
        Some(value) => Some(
            to_wide_null(value).ok_or_else(|| PlatformError::Unsupported {
                detail: "verb contains interior NUL byte".to_owned(),
            })?,
        ),
        None => None,
    };

    let wide_target = to_wide_null(target).ok_or_else(|| PlatformError::Unsupported {
        detail: "target contains interior NUL byte".to_owned(),
    })?;

    let mut info = unsafe { std::mem::zeroed::<SHELLEXECUTEINFOW>() };
    info.cbSize = u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0);
    info.fMask = SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
    info.lpVerb = wide_verb
        .as_ref()
        .map_or(std::ptr::null(), |buf| buf.as_ptr());
    info.lpFile = wide_target.as_ptr();
    info.nShow = SW_SHOWNORMAL;

    let launched = unsafe { ShellExecuteExW(&raw mut info) };

    if launched == 0 {
        let code = unsafe { GetLastError() } as i32;
        return Err(PlatformError::LaunchFailed {
            diagnostic: format!("ShellExecuteExW failed with error code {code}"),
        });
    }

    Ok(())
}

/// RAII 封装 Shell `ITEMIDLIST` 指针，离开作用域时无条件调用 `CoTaskMemFree`。
#[cfg(windows)]
struct PidlGuard {
    /// 由 `SHParseDisplayName` 分配的绝对 PIDL 指针。
    raw: *mut windows_sys::Win32::UI::Shell::Common::ITEMIDLIST,
}

#[cfg(windows)]
impl PidlGuard {
    /// 通过 `SHParseDisplayName` 将本机、超长或已挂载卷 GUID 路径转换为 Shell PIDL 对象。
    fn from_path(path: &Path) -> Result<Self, PlatformError> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::SHParseDisplayName;

        use crate::environment::to_wide_null;

        let resolved = resolve_explorer_path(path)?;
        let path_text = resolved.to_string_lossy();
        let wide = to_wide_null(&path_text).ok_or_else(|| PlatformError::Unsupported {
            detail: "path contains interior NUL byte".to_owned(),
        })?;

        let mut raw: *mut windows_sys::Win32::UI::Shell::Common::ITEMIDLIST = std::ptr::null_mut();

        let hr = unsafe {
            SHParseDisplayName(
                wide.as_ptr(),
                std::ptr::null_mut(),
                &raw mut raw,
                0,
                std::ptr::null_mut(),
            )
        };

        if hr < 0 || raw.is_null() {
            if !raw.is_null() {
                unsafe {
                    CoTaskMemFree(raw.cast());
                }
            }

            return Err(map_pidl_parse_error(hr, &path_text));
        }

        Ok(Self { raw })
    }

    /// 返回指向完整绝对 PIDL 的只读指针。
    fn as_const_ptr(&self) -> *const windows_sys::Win32::UI::Shell::Common::ITEMIDLIST {
        self.raw.cast_const()
    }

    /// 返回指向末级相对子项 PIDL 的只读指针（生命周期依附于当前守卫）。
    fn child_id_ptr(&self) -> *const windows_sys::Win32::UI::Shell::Common::ITEMIDLIST {
        // SAFETY: `self.raw` 为 `SHParseDisplayName` 返回的合法 PIDL，返回指针位于同一块内存内无需单独释放。
        unsafe { windows_sys::Win32::UI::Shell::ILFindLastID(self.raw.cast_const()) }.cast_const()
    }
}

#[cfg(windows)]
impl Drop for PidlGuard {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                windows_sys::Win32::System::Com::CoTaskMemFree(self.raw.cast());
            }
        }
    }
}

/// 按父目录分组在 STA 线程上调用 `SHOpenFolderAndSelectItems`，在 Explorer 中同时高亮同目录多个文件。
///
/// 对无子项的 UNC 共享根（`\\server\share`）直接通过 `ShellExecuteExW` 打开该共享目录，
/// 避免枚举不支持匿名列举的 `\\server` 父节点导致定位失败。
#[cfg(windows)]
fn reveal_groups_in_explorer(groups: &[RevealGroup]) -> Result<(), PlatformError> {
    use windows_sys::Win32::UI::Shell::SHOpenFolderAndSelectItems;

    let owned_groups = groups.to_vec();

    run_in_sta(move || {
        for group in &owned_groups {
            if group.items.is_empty() && is_unc_share_root(&group.parent) {
                shell_execute_on_current_sta(&group.parent.to_string_lossy(), None)?;
                continue;
            }

            let parent_pidl = PidlGuard::from_path(&group.parent)?;
            let mut item_pidls = Vec::with_capacity(group.items.len());

            for item in &group.items {
                item_pidls.push(PidlGuard::from_path(item)?);
            }

            // `SHOpenFolderAndSelectItems` 要求 `apidl` 为相对 `pidlFolder` 的子项 PIDL 数组。
            let child_ptrs: Vec<*const windows_sys::Win32::UI::Shell::Common::ITEMIDLIST> =
                item_pidls.iter().map(PidlGuard::child_id_ptr).collect();

            let count = u32::try_from(child_ptrs.len()).unwrap_or(u32::MAX);
            let array_ptr = if child_ptrs.is_empty() {
                std::ptr::null()
            } else {
                child_ptrs.as_ptr()
            };

            let hr = unsafe {
                SHOpenFolderAndSelectItems(parent_pidl.as_const_ptr(), count, array_ptr, 0)
            };

            if hr < 0 {
                return Err(PlatformError::System {
                    code: Some(hr),
                    message: "SHOpenFolderAndSelectItems failed".to_owned(),
                });
            }
        }

        Ok(())
    })
}

/// 通过 `AssocQueryStringW` 在专用 STA 线程上查询扩展名关联的默认可执行文件绝对路径。
#[cfg(windows)]
fn query_default_application_for_extension(extension: &str) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
    use windows_sys::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW};

    use crate::environment::to_wide_null;

    let wide_ext = to_wide_null(extension)?;

    run_in_sta(move || {
        let mut length: u32 = 0;

        let size_hr = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_EXECUTABLE,
                wide_ext.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                &raw mut length,
            )
        };

        if (size_hr != S_FALSE && size_hr != S_OK) || length <= 1 {
            return Ok(None);
        }

        let mut buffer = vec![0u16; length as usize];

        let read_hr = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_EXECUTABLE,
                wide_ext.as_ptr(),
                std::ptr::null(),
                buffer.as_mut_ptr(),
                &raw mut length,
            )
        };

        if read_hr != S_OK {
            return Ok(None);
        }

        let nul_pos = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());

        if nul_pos == 0 {
            return Ok(None);
        }

        let os_string = OsString::from_wide(&buffer[..nul_pos]);
        Ok(Some(PathBuf::from(os_string)))
    })
    .ok()
    .flatten()
}

/// 经 WinRT `ToastNotificationManager` 在专用 MTA 线程发送系统通知；无包测试环境未注册 AUMID 时静默降级返回 `Ok(())`。
#[cfg(windows)]
fn post_windows_toast(app_user_model_id: &str, xml: &str) -> Result<(), PlatformError> {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::System::Com::COINIT_MULTITHREADED;
    use windows_core::HSTRING;

    crate::environment::ensure_process_mta_pinned();

    let owned_aumid = app_user_model_id.to_owned();
    let owned_xml = xml.to_owned();

    let handle = std::thread::Builder::new()
        .name("spooky-win-toast-mta".to_owned())
        .spawn(move || {
            let _com =
                crate::environment::ComGuard::initialize(COINIT_MULTITHREADED).map_err(|hr| {
                    PlatformError::System {
                        code: Some(hr.0),
                        message: "failed to initialize MTA COM for Toast notification".to_owned(),
                    }
                })?;

            let document =
                XmlDocument::new().map_err(|error| map_toast_error("XmlDocument::new", error))?;

            document
                .LoadXml(&HSTRING::from(owned_xml.as_str()))
                .map_err(|error| map_toast_error("XmlDocument::LoadXml", error))?;

            let notification =
                ToastNotification::CreateToastNotification(&document).map_err(|error| {
                    map_toast_error("ToastNotification::CreateToastNotification", error)
                })?;

            let notifier = match ToastNotificationManager::CreateToastNotifierWithId(
                &HSTRING::from(owned_aumid.as_str()),
            ) {
                Ok(instance) => instance,

                Err(error) if is_unpackaged_toast_error(error.code().0) => {
                    tracing::debug!(
                        target: "spooky.windows.interaction",
                        hresult = error.code().0,
                        "当前进程未注册 Toast AUMID，静默跳过系统通知"
                    );

                    return Ok(());
                }

                Err(error) => {
                    return Err(map_toast_error(
                        "ToastNotificationManager::CreateToastNotifierWithId",
                        error,
                    ));
                }
            };

            match notifier.Show(&notification) {
                Ok(()) => Ok(()),

                Err(error) if is_unpackaged_toast_error(error.code().0) => {
                    tracing::debug!(
                        target: "spooky.windows.interaction",
                        hresult = error.code().0,
                        "当前环境无法展示 Toast 通知，静默降级跳过"
                    );

                    Ok(())
                }

                Err(error) => Err(map_toast_error("ToastNotifier::Show", error)),
            }
        })
        .map_err(|error| PlatformError::System {
            code: None,
            message: format!("failed to spawn Toast worker thread: {error}"),
        })?;

    handle.join().map_err(|_| PlatformError::System {
        code: None,
        message: "Toast worker thread panicked".to_owned(),
    })?
}

/// 将 WinRT 错误转换为不含敏感数据的 `PlatformError::System`。
#[cfg(windows)]
fn map_toast_error(stage: &str, error: windows_core::Error) -> PlatformError {
    PlatformError::System {
        code: Some(error.code().0),
        message: format!("Windows Toast notification failed at {stage}"),
    }
}

/// 从原始字节指针按非对齐 `u16` 码元逐个读取直至遇到首个 NUL 或达到 `max_units`。
///
/// 逐码元读取在首个 `0u16` 处即刻停止，避免对 `GlobalSize` 覆盖的未初始化尾部填充字节构造切片引用。
///
/// # Safety
/// 调用方必须保证从 `ptr` 起直至首个 `0u16`（含）或 `max_units * 2` 字节范围内的内存有效且已初始化。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
unsafe fn decode_clipboard_utf16_ptr(ptr: *const u8, max_units: usize) -> String {
    let mut units = Vec::new();

    for index in 0..max_units {
        // SAFETY: 每次仅读取当前索引处的 2 字节非对齐码元，遇到首个 NUL 即终止，不触及尾部填充字节。
        let unit_ptr = unsafe { ptr.add(index * std::mem::size_of::<u16>()).cast::<u16>() };
        let unit = unsafe { std::ptr::read_unaligned(unit_ptr) };

        if unit == 0 {
            break;
        }

        units.push(unit);
    }

    String::from_utf16_lossy(&units)
}

/// 判断给定路径是否为 UNC 共享根（`\\server\share` 或 `\\?\UNC\server\share`，不含更深层子路径）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn is_unc_share_root(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();

    if trimmed.is_empty() {
        return false;
    }

    let stripped = strip_windows_verbatim_prefix(Path::new(trimmed))
        .to_string_lossy()
        .replace('/', r"\");

    if !stripped.starts_with(r"\\")
        || stripped.starts_with(r"\\?\")
        || stripped.starts_with(r"\\.\")
    {
        return false;
    }

    let parts: Vec<&str> = stripped[2..]
        .split('\\')
        .filter(|segment| !segment.is_empty())
        .collect();

    parts.len() == 2
        && !matches!(parts[0], "." | ".." | "?")
        && !matches!(parts[1], "." | ".." | "?")
}

/// 若字符串以 ASCII 盘符前缀（如 `C:`）开头，剥离前两个字节并返回剩余切片。
fn strip_leading_windows_drive(path: &str) -> &str {
    let bytes = path.as_bytes();

    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &path[2..]
    } else {
        path
    }
}

/// 识别并拆分无盘符卷 GUID 路径 `\\?\Volume{<guid>}<tail>` 为 `(卷根无尾斜杠前缀, 尾部切片)`。
fn split_volume_guid_root(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(r"\\?\")?;

    if rest.len() < 9 || !rest[..7].eq_ignore_ascii_case("volume{") {
        return None;
    }

    let close = rest[7..].find('}')?;

    if close == 0 {
        return None;
    }

    let guid = &rest[7..7 + close];

    if guid
        .bytes()
        .any(|byte| matches!(byte, b'/' | b'\\' | b'{' | b'}' | 0))
    {
        return None;
    }

    let prefix_len = 4 + 7 + close + 1;
    let tail = &path[prefix_len..];

    if !tail.is_empty() && !tail.starts_with('\\') {
        return None;
    }

    Some((&path[..prefix_len], tail))
}

/// 将 `\\?\Volume{GUID}\...` 卷路径替换为本机已挂载的盘符或目录挂载点路径，供 `SHParseDisplayName` 解析。
#[cfg(windows)]
fn resolve_explorer_path(path: &Path) -> Result<PathBuf, PlatformError> {
    resolve_explorer_path_with(path, query_volume_path_names)
}

/// 调用 `GetVolumePathNamesForVolumeNameW` 查询卷 GUID 对应的全部已挂载盘符与目录挂载点路径。
#[cfg(windows)]
fn query_volume_path_names(volume_name: &str) -> Vec<String> {
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, GetLastError};
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNamesForVolumeNameW;

    use crate::environment::to_wide_null;

    const MAX_VOLUME_PATH_NAMES_CHARS: usize = 32_768;

    let Some(wide_volume) = to_wide_null(volume_name) else {
        return Vec::new();
    };

    let mut buffer = vec![0u16; 260];

    for _ in 0..3 {
        let mut return_len: u32 = 0;

        // SAFETY: `wide_volume` 以 NUL 结尾，`buffer` 与传入容量（按 UTF-16 码元计）严格匹配。
        let ok = unsafe {
            GetVolumePathNamesForVolumeNameW(
                wide_volume.as_ptr(),
                buffer.as_mut_ptr(),
                u32::try_from(buffer.len()).unwrap_or(u32::MAX),
                &raw mut return_len,
            )
        };

        if ok != 0 {
            let valid_len = (return_len as usize).min(buffer.len());
            return parse_volume_path_names_multi_sz(&buffer[..valid_len]);
        }

        let err = unsafe { GetLastError() };

        if err != ERROR_MORE_DATA {
            return Vec::new();
        }

        let needed = (return_len as usize).min(MAX_VOLUME_PATH_NAMES_CHARS);

        if needed <= buffer.len() {
            return Vec::new();
        }

        buffer.resize(needed, 0);
    }

    Vec::new()
}

/// 将 `\\?\Volume{GUID}\...` 卷路径替换为该卷已挂载的盘符或目录挂载点路径，供 `SHParseDisplayName` 解析。
///
/// 非卷 GUID 路径原样返回；若该无盘符卷未挂载到任何访问路径，返回明确的 `PlatformError::Unsupported`。
#[cfg(any(windows, test))]
fn resolve_explorer_path_with<F>(
    path: &Path,
    query_mount_points: F,
) -> Result<PathBuf, PlatformError>
where
    F: FnOnce(&str) -> Vec<String>,
{
    let text = path.to_string_lossy();
    let unified = text.replace('/', r"\");

    let Some((volume_root, tail)) = split_volume_guid_root(&unified) else {
        return Ok(path.to_path_buf());
    };

    let volume_name = format!(r"{volume_root}\");
    let mount_points = query_mount_points(&volume_name);

    let Some(mount_point) = select_preferred_volume_mount_point(&mount_points) else {
        return Err(PlatformError::Unsupported {
            detail: "volume GUID path has no mounted drive letter or mount point for Explorer"
                .to_owned(),
        });
    };

    let clean_tail = tail.trim_start_matches(['\\', '/']);

    if clean_tail.is_empty() {
        return Ok(PathBuf::from(normalize_windows_display_path(mount_point)));
    }

    let base = mount_point.trim_end_matches(['\\', '/']);
    let combined = format!(r"{base}\{clean_tail}");
    Ok(PathBuf::from(normalize_windows_display_path(&combined)))
}

/// 从 `GetVolumePathNamesForVolumeNameW` 返回的候选挂载点中选择最佳前缀（优先盘符根，其次首个目录挂载点）。
#[cfg(any(windows, test))]
fn select_preferred_volume_mount_point(mount_points: &[String]) -> Option<&str> {
    let mut first_valid: Option<&str> = None;

    for raw in mount_points {
        let trimmed = raw.trim();

        if trimmed.is_empty() {
            continue;
        }

        let bytes = trimmed.as_bytes();

        if bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/')
        {
            return Some(trimmed);
        }

        if first_valid.is_none() {
            first_valid = Some(trimmed);
        }
    }

    first_valid
}

/// 解析 `GetVolumePathNamesForVolumeNameW` 返回的 NUL 分隔多字符串（`REG_MULTI_SZ`）挂载点列表。
#[cfg(any(windows, test))]
fn parse_volume_path_names_multi_sz(units: &[u16]) -> Vec<String> {
    let mut results = Vec::new();
    let mut start = 0usize;

    while start < units.len() {
        let end = units[start..]
            .iter()
            .position(|&unit| unit == 0)
            .map_or(units.len(), |offset| start + offset);

        if end == start {
            break;
        }

        results.push(String::from_utf16_lossy(&units[start..end]));
        start = end + 1;
    }

    results
}

/// 将 `SHParseDisplayName` 返回的失败 `HRESULT` 映射为精确的 `PlatformError`。
///
/// 文件、路径、驱动器或网络路径不存在归类为 `PlatformError::NotFound`，其余解析失败（如 `E_INVALIDARG`）映射为 `PlatformError::System`。
#[cfg(any(windows, test))]
fn map_pidl_parse_error(hresult: i32, path: &str) -> PlatformError {
    const HRESULT_FILE_NOT_FOUND: u32 = 0x8007_0002;
    const HRESULT_PATH_NOT_FOUND: u32 = 0x8007_0003;
    const HRESULT_INVALID_DRIVE: u32 = 0x8007_000F;
    const HRESULT_BAD_NETPATH: u32 = 0x8007_0035;
    const HRESULT_BAD_NET_NAME: u32 = 0x8007_0043;
    const HRESULT_ELEMENT_NOT_FOUND: u32 = 0x8007_0490;

    match hresult as u32 {
        HRESULT_FILE_NOT_FOUND
        | HRESULT_PATH_NOT_FOUND
        | HRESULT_INVALID_DRIVE
        | HRESULT_BAD_NETPATH
        | HRESULT_BAD_NET_NAME
        | HRESULT_ELEMENT_NOT_FOUND => PlatformError::NotFound {
            path: path.to_owned(),
        },

        _ => PlatformError::System {
            code: Some(hresult),
            message: "SHParseDisplayName failed".to_owned(),
        },
    }
}

/// 按 RFC 3986 对字节序列执行精确大写百分号编码（保留 `unreserved` 与可选的 `/` 分隔符）。
fn percent_encode_rfc3986(input: &str, preserve_slash: bool) -> String {
    const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

    let mut encoded = String::with_capacity(input.len());

    for &byte in input.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');

        if is_unreserved || (preserve_slash && byte == b'/') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX_UPPER[(byte >> 4) as usize] as char);
            encoded.push(HEX_UPPER[(byte & 0x0F) as usize] as char);
        }
    }

    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_open_url_allows_safe_schemes_and_rejects_local_or_dangerous_targets() {
        assert!(validate_open_url("https://github.com/rakuyoMo/Spooky").is_ok());
        assert!(validate_open_url("http://127.0.0.1:8080/status").is_ok());
        assert!(validate_open_url("mailto:dev@example.com").is_ok());
        assert!(
            validate_open_url("vscode://vscode-remote/ssh-remote+prod/srv/repo/a.rs:1").is_ok()
        );
        assert!(
            validate_open_url("vscode-insiders://vscode-remote/ssh-remote+prod/srv/a.rs:1").is_ok()
        );
        assert!(validate_open_url("cursor://vscode-remote/ssh-remote+prod/srv/a.rs:1").is_ok());

        // 严禁将本机路径、UNC 路径、`file:`、无主机编辑器协议、空白 / 控制字符或引号放行给 `ShellExecuteExW`。
        for rejected in [
            "",
            " https://example.com ",
            "https://example.com/a b",
            "https://example.com/a`b",
            "https://example.com/<tag>",
            "https://example.com/a\"b",
            "https://example.com/\x7f",
            "file:///C:/Windows/System32/calc.exe",
            r"C:\Windows\System32\calc.exe",
            r"  C:\Windows\System32\calc.exe",
            r"\\server\share\payload.exe",
            "cmd:/c calc",
            "ms-msdt:/id PCWDiagnostic",
            "javascript:alert(1)",
            "https://example.com/a\nb",
            "https://example.com/a\0b",
            "https:",
            "mailto:",
            "mailto:   ",
            "mailto:a\" --flag",
            "mailto:user@example.com<evil>",
            "vscode://",
            "vscode:evil",
            "vscode-insiders:opaque/path",
            "cursor:calc.exe",
        ] {
            assert!(
                validate_open_url(rejected).is_err(),
                "expected rejection for: {rejected:?}"
            );
        }
    }

    #[test]
    fn group_paths_by_parent_groups_deduplicates_and_preserves_order() {
        let inputs = vec![
            PathBuf::from(r"\\?\C:\Repo\src\main.rs"),
            PathBuf::from(r"c:/repo/./src/lib.rs"),
            PathBuf::from(r"C:\Repo\src\MAIN.RS"),
            PathBuf::from(r"C:\Repo\src\..\README.md"),
            PathBuf::from(r"\\?\C:\root_file.txt"),
            PathBuf::from(r"\\?\C:\"),
            PathBuf::from(r"\\?\UNC\server\share\dir\sub\..\file.txt"),
            PathBuf::from(r"\\?\UNC\server\share"),
        ];

        let groups = group_paths_by_parent(&inputs);

        assert_eq!(
            groups,
            vec![
                RevealGroup {
                    parent: PathBuf::from(r"C:\Repo\src"),
                    items: vec![
                        PathBuf::from(r"C:\Repo\src\main.rs"),
                        PathBuf::from(r"c:\repo\src\lib.rs"),
                    ],
                },
                RevealGroup {
                    parent: PathBuf::from(r"C:\Repo"),
                    items: vec![PathBuf::from(r"C:\Repo\README.md")],
                },
                RevealGroup {
                    parent: PathBuf::from(r"C:\"),
                    items: vec![PathBuf::from(r"C:\root_file.txt")],
                },
                RevealGroup {
                    parent: PathBuf::from(r"C:\"),
                    items: Vec::new(),
                },
                RevealGroup {
                    parent: PathBuf::from(r"\\server\share\dir"),
                    items: vec![PathBuf::from(r"\\server\share\dir\file.txt")],
                },
                RevealGroup {
                    parent: PathBuf::from(r"\\server\share"),
                    items: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn extract_file_extension_matches_expected_edge_cases() {
        assert_eq!(extract_file_extension("main.rs"), Some(".rs".to_owned()));
        assert_eq!(
            extract_file_extension(r"C:\Dir\archive.tar.gz"),
            Some(".gz".to_owned())
        );
        assert_eq!(
            extract_file_extension(".gitignore"),
            Some(".gitignore".to_owned())
        );
        assert_eq!(extract_file_extension("Makefile"), None);
        assert_eq!(extract_file_extension("trailing."), None);
        assert_eq!(extract_file_extension(""), None);
    }

    #[test]
    fn resolve_application_identifier_maps_known_editors_and_generic_stems() {
        assert_eq!(
            resolve_application_identifier(Path::new(
                r"C:\Users\Alice\AppData\Local\Programs\Microsoft VS Code\Code.exe"
            )),
            Some("com.microsoft.VSCode".to_owned())
        );
        assert_eq!(
            resolve_application_identifier(Path::new(
                r"C:\Program Files\Microsoft VS Code Insiders\CODE - INSIDERS.EXE"
            )),
            Some("com.microsoft.VSCodeInsiders".to_owned())
        );
        assert_eq!(
            resolve_application_identifier(Path::new(r"C:\Programs\Cursor\cursor.exe")),
            Some("com.todesktop.230313mzl4w4u92".to_owned())
        );
        assert_eq!(
            resolve_application_identifier(Path::new(r"C:\Program Files\Notepad++\Notepad++.EXE")),
            Some("notepad++".to_owned())
        );
        assert_eq!(resolve_application_identifier(Path::new("")), None);
        assert_eq!(resolve_application_identifier(Path::new(r"C:\Dir\")), None);
    }

    #[test]
    fn remote_editor_url_verifies_extension_and_encodes_special_path_characters() {
        let home = Path::new(r"C:\Users\Alice");

        // VS Code 已安装 Remote SSH 扩展时生成标准 URL 并对空格、`#` 与字面 `%` 做百分号编码。
        let vscode_url = remote_editor_url_with_lister(
            "devbox",
            "/srv/my repo/100% file #1.rs",
            Some("com.microsoft.VSCode"),
            home,
            |dir| {
                assert!(dir.ends_with("extensions"));
                vec!["ms-vscode-remote.remote-ssh-0.115.1".to_owned()]
            },
        );
        assert_eq!(
            vscode_url.as_deref(),
            Some(
                "vscode://vscode-remote/ssh-remote+devbox/srv/my%20repo/100%25%20file%20%231.rs:1"
            )
        );

        // Cursor 接受 `anysphere.remote-ssh` 扩展。
        let cursor_url = remote_editor_url_with_lister(
            "prod",
            "/opt/app/main.ts",
            Some("com.todesktop.230313mzl4w4u92"),
            home,
            |_| vec!["Anysphere.Remote-SSH-1.0.0".to_owned()],
        );
        assert_eq!(
            cursor_url.as_deref(),
            Some("cursor://vscode-remote/ssh-remote+prod/opt/app/main.ts:1")
        );

        // 未安装扩展、相对路径、未知编辑器或非法主机别名时均返回 `None`。
        assert_eq!(
            remote_editor_url_with_lister(
                "devbox",
                "/srv/repo/a.rs",
                Some("com.microsoft.VSCode"),
                home,
                |_| vec!["rust-lang.rust-analyzer-0.4.0".to_owned()],
            ),
            None
        );
        assert_eq!(
            remote_editor_url_with_lister(
                "devbox",
                "relative/a.rs",
                Some("com.microsoft.VSCode"),
                home,
                |_| vec!["ms-vscode-remote.remote-ssh-0.115.1".to_owned()],
            ),
            None
        );
        assert_eq!(
            remote_editor_url_with_lister(
                "user@devbox",
                "/srv/repo/a.rs",
                Some("com.microsoft.VSCode"),
                home,
                |_| vec!["ms-vscode-remote.remote-ssh-0.115.1".to_owned()],
            ),
            None
        );
        assert_eq!(
            remote_editor_url_with_lister(
                "devbox",
                "/srv/repo/a.rs",
                Some("notepad++"),
                home,
                |_| vec!["ms-vscode-remote.remote-ssh-0.115.1".to_owned()],
            ),
            None
        );
    }

    #[test]
    fn toast_xml_escapes_all_entities_and_strips_illegal_control_chars() {
        let xml = build_toast_xml(
            "Fetch <origin> & \"main\"",
            "user's repo\0\x07",
            Some("1 < 2 && 3 > 1"),
        );

        assert_eq!(
            xml,
            r#"<toast><visual><binding template="ToastGeneric"><text>Fetch &lt;origin&gt; &amp; &quot;main&quot;</text><text>user&apos;s repo</text><text>1 &lt; 2 &amp;&amp; 3 &gt; 1</text></binding></visual><audio silent="true" /></toast>"#
        );

        // 空副标题与空正文不应生成多余 `<text>` 节点。
        let minimal = build_toast_xml("Done", "", None);
        assert_eq!(
            minimal,
            r#"<toast><visual><binding template="ToastGeneric"><text>Done</text></binding></visual><audio silent="true" /></toast>"#
        );
    }

    #[test]
    fn displayed_remote_url_strips_userinfo_including_at_in_password() {
        assert_eq!(
            displayed_remote_url("https://alice:p@ss@github.com/org/repo.git"),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            displayed_remote_url("https://token@gitlab.example.com/team/app.git"),
            "https://gitlab.example.com/team/app.git"
        );
        assert_eq!(
            displayed_remote_url("https://github.com/org/repo.git"),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            displayed_remote_url("git@github.com:org/repo.git"),
            "git@github.com:org/repo.git"
        );
        assert_eq!(displayed_remote_url(r"C:\Work\Spooky"), r"C:\Work\Spooky");
    }

    #[test]
    fn unpackaged_toast_error_classifier_and_utf16_encoder_work() {
        assert!(is_unpackaged_toast_error(0x8007_0490_u32 as i32));
        assert!(is_unpackaged_toast_error(0x8007_3D54_u32 as i32));
        assert!(!is_unpackaged_toast_error(0));
        assert!(!is_unpackaged_toast_error(0x8000_FFFF_u32 as i32));

        let encoded = encode_clipboard_utf16("Spooky 👻");
        assert_eq!(encoded.last().copied(), Some(0));
        assert_eq!(decode_bounded_clipboard_utf16(&encoded), "Spooky 👻");

        // 非 NUL 结尾与含尾部垃圾数据的切片均严格在边界内安全解码。
        assert_eq!(decode_bounded_clipboard_utf16(&[]), "");
        assert_eq!(
            decode_bounded_clipboard_utf16(&[b'o' as u16, b'k' as u16]),
            "ok"
        );
        assert_eq!(
            decode_bounded_clipboard_utf16(&[b'a' as u16, 0, b'z' as u16]),
            "a"
        );

        // `\\?\` 扩展路径与 `..` 消解规范化。
        assert_eq!(
            normalize_windows_shell_path(Path::new(r"\\?\C:\Repo\src\..\Cargo.toml")),
            PathBuf::from(r"C:\Repo\Cargo.toml")
        );
        assert_eq!(
            normalize_windows_shell_path(Path::new(r"\\?\UNC\fileserver\share\a\..\b.txt")),
            PathBuf::from(r"\\fileserver\share\b.txt")
        );
    }

    #[test]
    fn open_files_and_reveal_with_empty_slices_are_noops() {
        let interaction = WindowsHostInteraction::new();
        assert_eq!(interaction.app_user_model_id(), DEFAULT_APP_USER_MODEL_ID);
        assert!(interaction.open_files(&[], None).is_ok());
        assert!(interaction.reveal_in_file_manager(&[]).is_ok());
    }

    #[test]
    fn validate_open_url_blocks_backslash_and_non_ssh_remote_editor_uris() {
        for rejected in [
            r"https://example.com/a\b",
            r"mailto:user@example.com\",
            r"vscode://vscode-remote/ssh-remote+prod/srv/a\b:1",
            "vscode://vscode.git/clone?url=https://evil.example/repo.git",
            "vscode://file/C:/Windows/System32/cmd.exe",
            "vscode://vscode-remote/wsl+Ubuntu/etc/passwd",
            "vscode-insiders://ms-vscode.other/open",
            "cursor://anysphere.other/open",
        ] {
            assert!(
                validate_open_url(rejected).is_err(),
                "expected rejection for: {rejected:?}"
            );
        }
    }

    #[test]
    fn group_paths_by_parent_separates_root_open_from_root_children_regardless_of_order() {
        let child_then_root =
            group_paths_by_parent(&[PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\")]);

        assert_eq!(
            child_then_root,
            vec![
                RevealGroup {
                    parent: PathBuf::from(r"C:\"),
                    items: vec![PathBuf::from(r"C:\a.txt")],
                },
                RevealGroup {
                    parent: PathBuf::from(r"C:\"),
                    items: Vec::new(),
                },
            ]
        );

        let root_then_child =
            group_paths_by_parent(&[PathBuf::from(r"C:\"), PathBuf::from(r"C:\a.txt")]);

        assert_eq!(
            root_then_child,
            vec![
                RevealGroup {
                    parent: PathBuf::from(r"C:\"),
                    items: Vec::new(),
                },
                RevealGroup {
                    parent: PathBuf::from(r"C:\"),
                    items: vec![PathBuf::from(r"C:\a.txt")],
                },
            ]
        );

        let unc_root_then_child = group_paths_by_parent(&[
            PathBuf::from(r"\\server\share"),
            PathBuf::from(r"\\server\share\a.txt"),
        ]);

        assert_eq!(
            unc_root_then_child,
            vec![
                RevealGroup {
                    parent: PathBuf::from(r"\\server\share"),
                    items: Vec::new(),
                },
                RevealGroup {
                    parent: PathBuf::from(r"\\server\share"),
                    items: vec![PathBuf::from(r"\\server\share\a.txt")],
                },
            ]
        );

        // `normalize_windows_shell_path` 必须保留无盘符卷 GUID 路径并支持大小写不敏感 `//?/unc/`。
        assert_eq!(
            normalize_windows_shell_path(Path::new(
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo\sub\..\Cargo.toml"
            )),
            PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo\Cargo.toml")
        );
        assert_eq!(
            normalize_windows_shell_path(Path::new(r"//?/unc/Server/Share/a/b.txt")),
            PathBuf::from(r"\\Server\Share\a\b.txt")
        );
    }

    #[test]
    fn remote_editor_url_encodes_control_chars_and_backslash_and_rejects_parent_traversal() {
        let home = Path::new(r"C:\Users\Alice");
        let lister = |_: &Path| vec!["ms-vscode-remote.remote-ssh-0.115.1".to_owned()];

        // 包含 `..` 路径段时必须拒绝。
        for traversal in ["/srv/../etc/passwd", "/..", "/srv/repo/.."] {
            assert_eq!(
                remote_editor_url_with_lister(
                    "devbox",
                    traversal,
                    Some("com.microsoft.VSCode"),
                    home,
                    lister,
                ),
                None,
                "expected rejection for {traversal:?}"
            );
        }

        // 含控制字符、反斜杠与保留符号的合法 Linux 文件名必须精确百分号编码且通过 `validate_open_url`。
        let encoded = remote_editor_url_with_lister(
            "devbox",
            "/srv/a\tb\nc\rd\\e:f?g#h%i.txt",
            Some("com.microsoft.VSCode"),
            home,
            lister,
        )
        .expect("encoded remote editor url");

        assert_eq!(
            encoded,
            "vscode://vscode-remote/ssh-remote+devbox/srv/a%09b%0Ac%0Dd%5Ce%3Af%3Fg%23h%25i.txt:1"
        );
        assert!(validate_open_url(&encoded).is_ok());
    }

    #[test]
    fn extract_file_extension_supports_dot_config_files_and_rejects_dots_only() {
        assert_eq!(
            extract_file_extension(".gitignore"),
            Some(".gitignore".to_owned())
        );
        assert_eq!(
            extract_file_extension(".editorconfig"),
            Some(".editorconfig".to_owned())
        );
        assert_eq!(
            extract_file_extension(r"C:\Repo\.gitignore"),
            Some(".gitignore".to_owned())
        );
        assert_eq!(extract_file_extension("."), None);
        assert_eq!(extract_file_extension(".."), None);
        assert_eq!(extract_file_extension("..."), None);
        assert_eq!(extract_file_extension("foo."), None);
    }

    #[test]
    fn open_files_blocks_batch_with_dangerous_executable_before_existence_or_launch() {
        let interaction = WindowsHostInteraction::new();
        let batch = vec![
            PathBuf::from("/nonexistent-spooky-safe-doc.txt"),
            PathBuf::from(r"C:\Temp\payload.cmd"),
        ];

        let err = interaction
            .open_files(&batch, None)
            .expect_err("batch containing dangerous executable must be rejected");

        assert!(
            matches!(err, PlatformError::Unsupported { .. }),
            "expected Unsupported for dangerous batch, got {err:?}"
        );
    }

    #[test]
    fn clipboard_utf16_strips_interior_nul_and_toast_handles_nonchars_and_disabled_service() {
        let encoded = encode_clipboard_utf16("alpha\0beta\0gamma");

        assert_eq!(encoded.iter().filter(|&&unit| unit == 0).count(), 1);
        assert_eq!(encoded.last().copied(), Some(0));
        assert_eq!(decode_bounded_clipboard_utf16(&encoded), "alphabetagamma");

        assert_eq!(xml_escape("ok\u{FFFE}\u{FFFF}!"), "ok!");

        assert!(is_unpackaged_toast_error(0x8007_0422_u32 as i32));
        assert!(is_unpackaged_toast_error(0x803E_0105_u32 as i32));
        assert!(is_unpackaged_toast_error(0x803E_0110_u32 as i32));
        assert!(is_unpackaged_toast_error(0x803E_0115_u32 as i32));
        assert!(!is_unpackaged_toast_error(0x803E_0104_u32 as i32));
        assert!(!is_unpackaged_toast_error(0x803E_0116_u32 as i32));
    }

    #[test]
    fn is_dangerous_shell_open_path_blocks_all_executables_ads_and_trailing_dots() {
        for ext in DANGEROUS_SHELL_OPEN_EXTENSIONS {
            let direct = format!(r"C:\Temp\sample{ext}");
            let upper_trailing = format!(r"C:\Temp\sample{} . . ", ext.to_ascii_uppercase());
            let hidden = format!(r"C:\Temp\{ext}");

            assert!(
                is_dangerous_shell_open_path(Path::new(&direct)),
                "expected block for {direct:?}"
            );
            assert!(
                is_dangerous_shell_open_path(Path::new(&upper_trailing)),
                "expected block for {upper_trailing:?}"
            );
            assert!(
                is_dangerous_shell_open_path(Path::new(&hidden)),
                "expected block for {hidden:?}"
            );
        }

        for dangerous_ads in [
            r"C:\Temp\safe.txt:evil.vbs",
            r"\\?\C:\Temp\safe.txt:$DATA",
            r"\\server\share\notes.md:payload.exe",
            r"safe.txt:evil.bat",
            r"C:evil.exe",
        ] {
            assert!(
                is_dangerous_shell_open_path(Path::new(dangerous_ads)),
                "expected block for {dangerous_ads:?}"
            );
        }

        for safe in [
            r"C:\Temp\notes.txt",
            r"C:\Temp\Cargo.toml",
            r"C:\Temp\.gitignore",
            r"C:\Temp\Makefile",
            r"C:\Temp\evil.exe\readme.md",
            r"\\?\C:\Temp\report.pdf",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo\main.rs",
        ] {
            assert!(
                !is_dangerous_shell_open_path(Path::new(safe)),
                "expected safe path for {safe:?}"
            );
        }
    }

    #[test]
    fn decode_clipboard_utf16_ptr_stops_at_nul_without_reading_uninit_tail_or_requiring_alignment()
    {
        use std::mem::MaybeUninit;

        // 在 1 字节偏移（非对齐）位置写入 `"Hi\0"`，后接显式未初始化字节，验证无越界读取与对齐安全。
        let mut storage: [MaybeUninit<u8>; 16] = [const { MaybeUninit::uninit() }; 16];
        let payload = [b'H' as u16, b'i' as u16, 0u16];

        for (index, unit) in payload.iter().enumerate() {
            let bytes = unit.to_ne_bytes();
            let offset = 1 + index * 2;
            storage[offset].write(bytes[0]);
            storage[offset + 1].write(bytes[1]);
        }

        // SAFETY: 从偏移 1 起的前 6 字节（3 个 UTF-16 码元含终止 NUL）已全部初始化，函数遇到 NUL 即停。
        let decoded = unsafe {
            let ptr = storage.as_ptr().cast::<u8>().add(1);
            decode_clipboard_utf16_ptr(ptr, 7)
        };

        assert_eq!(decoded, "Hi");
    }

    #[test]
    fn is_unc_share_root_and_volume_guid_parent_split_behave_accurately() {
        assert!(is_unc_share_root(Path::new(r"\\server\share")));
        assert!(is_unc_share_root(Path::new(r"\\server\share\")));
        assert!(is_unc_share_root(Path::new(r"\\?\UNC\server\share")));
        assert!(is_unc_share_root(Path::new(r"//?/unc/server/share")));

        assert!(!is_unc_share_root(Path::new(r"\\server\share\folder")));
        assert!(!is_unc_share_root(Path::new(r"\\server")));
        assert!(!is_unc_share_root(Path::new(r"C:\")));
        assert!(!is_unc_share_root(Path::new(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"
        )));

        let vol_groups = group_paths_by_parent(&[
            PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\file.txt"),
            PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"),
        ]);

        assert_eq!(
            vol_groups,
            vec![
                RevealGroup {
                    parent: PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"),
                    items: vec![PathBuf::from(
                        r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\file.txt"
                    )],
                },
                RevealGroup {
                    parent: PathBuf::from(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"),
                    items: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn explorer_volume_guid_resolution_and_pidl_hresult_mapping_behave_accurately() {
        let vol_file =
            Path::new(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo\src\main.rs");
        let vol_lower_root = Path::new(r"\\?\volume{12345678-1234-1234-1234-123456789abc}\");

        // 1. 解析多字符串（`REG_MULTI_SZ`）挂载点缓冲区。
        let mut multi_sz: Vec<u16> = r"C:\mnt\data\".encode_utf16().collect();
        multi_sz.push(0);
        multi_sz.extend(r"E:\".encode_utf16());
        multi_sz.push(0);
        multi_sz.push(0);

        assert_eq!(
            parse_volume_path_names_multi_sz(&multi_sz),
            vec![r"C:\mnt\data\".to_owned(), r"E:\".to_owned()]
        );
        assert!(parse_volume_path_names_multi_sz(&[0]).is_empty());
        assert!(parse_volume_path_names_multi_sz(&[]).is_empty());

        // 2. 同时存在目录挂载点与盘符根时优先替换为盘符根前缀；仅存在目录挂载点时替换为目录挂载点。
        let mut queried_volume = String::new();
        let resolved_drive = resolve_explorer_path_with(vol_file, |volume_name| {
            queried_volume = volume_name.to_owned();
            vec![r"C:\mnt\data\".to_owned(), r"E:\".to_owned()]
        })
        .expect("volume GUID with drive mount point should resolve");

        assert_eq!(
            queried_volume,
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"
        );
        assert_eq!(resolved_drive, PathBuf::from(r"E:\Repo\src\main.rs"));

        let resolved_dir_mount =
            resolve_explorer_path_with(vol_file, |_| vec![r"C:\mnt\data\".to_owned()])
                .expect("volume GUID with directory mount point should resolve");
        assert_eq!(
            resolved_dir_mount,
            PathBuf::from(r"C:\mnt\data\Repo\src\main.rs")
        );

        let resolved_root_dir =
            resolve_explorer_path_with(vol_lower_root, |_| vec![r"C:\mnt\data\".to_owned()])
                .expect("lowercase volume GUID root should resolve to mount dir");
        assert_eq!(resolved_root_dir, PathBuf::from(r"C:\mnt\data"));

        let resolved_root_drive =
            resolve_explorer_path_with(vol_lower_root, |_| vec![r"E:\".to_owned()])
                .expect("lowercase volume GUID root should resolve to drive root");
        assert_eq!(resolved_root_drive, PathBuf::from(r"E:\"));

        let resolved_forward_slash = resolve_explorer_path_with(
            Path::new("//?/Volume{12345678-1234-1234-1234-123456789abc}/Repo/a.rs"),
            |_| vec![r"E:\".to_owned()],
        )
        .expect("forward-slash volume GUID should resolve");
        assert_eq!(resolved_forward_slash, PathBuf::from(r"E:\Repo\a.rs"));

        // 3. 未挂载到任何访问路径的无盘符卷必须返回明确的 `PlatformError::Unsupported`。
        let unmounted = resolve_explorer_path_with(vol_file, |_| Vec::new())
            .expect_err("unmounted volume GUID must return Unsupported");
        assert!(matches!(unmounted, PlatformError::Unsupported { .. }));

        // 4. 非卷 GUID 路径原样透传且不触发卷挂载点查询。
        let normal = Path::new(r"C:\Work\Repo\main.rs");
        let resolved_normal = resolve_explorer_path_with(normal, |_| {
            panic!("non-volume path must not query volume mount points");
        })
        .expect("normal path passes through");
        assert_eq!(resolved_normal, normal);

        // 5. `PidlGuard` 错误映射：不存在类 `HRESULT` 归 `NotFound`，其它 Shell 解析错误归 `System`。
        assert_eq!(
            map_pidl_parse_error(0x8007_0002_u32 as i32, r"C:\missing.txt"),
            PlatformError::NotFound {
                path: r"C:\missing.txt".to_owned(),
            }
        );
        assert_eq!(
            map_pidl_parse_error(0x8007_0003_u32 as i32, r"C:\no-dir\a.txt"),
            PlatformError::NotFound {
                path: r"C:\no-dir\a.txt".to_owned(),
            }
        );

        let invalid_arg_hr = 0x8007_0057_u32 as i32;
        assert!(matches!(
            map_pidl_parse_error(invalid_arg_hr, r"\\?\Volume{bad}\"),
            PlatformError::System {
                code: Some(code),
                ..
            } if code == invalid_arg_hr
        ));

        let access_denied_hr = 0x8007_0005_u32 as i32;
        assert!(matches!(
            map_pidl_parse_error(access_denied_hr, r"C:\Protected"),
            PlatformError::System {
                code: Some(code),
                ..
            } if code == access_denied_hr
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_clipboard_roundtrip_and_default_association_integration() {
        let interaction = WindowsHostInteraction::new();

        // 剪贴板写入与回读往返（含中文、换行与代理对字符）。
        let payload = "Spooky Windows Clipboard — 测试\nLine 2 👻";
        interaction.copy_text(payload).expect("write clipboard");
        let read_back = read_clipboard_text().expect("read clipboard");
        assert_eq!(read_back.as_deref(), Some(payload));

        // `.txt` 在标准 Windows 环境上应能查出默认关联程序（通常为 Notepad）。
        let txt_app = interaction.default_application_for_file_name("notes.txt");
        assert!(txt_app.is_some());

        // 无包测试环境发送 Toast 应安全降级返回 `Ok(())`。
        assert!(
            interaction
                .post_notification("Spooky", "Integration Test", Some("ok"))
                .is_ok()
        );

        // 在 MTA 线程上调用 `run_in_sta` 时应自动派发到独立 STA 线程成功执行。
        let mta_handle = std::thread::spawn(|| {
            use windows::Win32::System::Com::COINIT_MULTITHREADED;

            let _mta_guard =
                crate::environment::ComGuard::initialize(COINIT_MULTITHREADED).expect("init MTA");
            run_in_sta(|| Ok(42usize))
        });
        assert_eq!(mta_handle.join().expect("join").expect("sta result"), 42);
    }
}
