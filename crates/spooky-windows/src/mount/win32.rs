//! Windows 原生 Win32 WNet、逻辑盘符、卷挂载点与注册表查询封装（仅在 `#[cfg(windows)]` 编译）。

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use spooky_core::files::strip_windows_verbatim_prefix;
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_ASSIGNED, ERROR_DEVICE_ALREADY_REMEMBERED, ERROR_EXTENDED_ERROR,
    ERROR_FILENAME_EXCED_RANGE, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS,
    GetLastError, HANDLE, NO_ERROR,
};
use windows_sys::Win32::NetworkManagement::WNet::{
    CONNECT_INTERACTIVE, NETRESOURCEW, RESOURCE_CONNECTED, RESOURCE_GLOBALNET, RESOURCETYPE_ANY,
    RESOURCETYPE_DISK, RESOURCEUSAGE_CONTAINER, UNIVERSAL_NAME_INFO_LEVEL, UNIVERSAL_NAME_INFOW,
    WNetCancelConnection2W, WNetCloseEnum, WNetEnumResourceW, WNetGetConnectionW,
    WNetGetLastErrorW, WNetGetUniversalNameW, WNetOpenEnumW, WNetUseConnectionW,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW, GetFileAttributesW,
    GetLogicalDrives, GetVolumePathNameW, INVALID_FILE_ATTRIBUTES,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};

use super::smb::{is_ipc_share, parse_unc_server_and_share};
use super::{MountedNetworkVolume, is_windows_volume_root_syntax, paths_match_windows_volume_root};

/// Win32 `GetDriveTypeW` 表示远端网络映射驱动器的常量值（`DRIVE_REMOTE`）。
const DRIVE_REMOTE: u32 = 4;

/// 动态扩展 WNet 查询缓冲区的最大字节上限（4 MiB），防止异常驱动触发无界分配。
const MAX_WNET_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// 动态扩展 WNet 路径字符串缓冲区的最大 UTF-16 码元上限（32,768）。
const MAX_WNET_PATH_CHARS: usize = 32_768;

/// RAII 封装 `WNetOpenEnumW` 枚举句柄，确保任意返回路径均调用 `WNetCloseEnum`。
struct WNetEnumGuard {
    /// 底层 WNet 枚举句柄。
    handle: HANDLE,
}

impl Drop for WNetEnumGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` 由 `WNetOpenEnumW` 成功返回且仅在此关闭一次。
            unsafe {
                WNetCloseEnum(self.handle);
            }
        }
    }
}

/// RAII 封装注册表键句柄，离开作用域自动调用 `RegCloseKey`。
struct RegKeyGuard {
    /// 打开的注册表句柄。
    key: HKEY,
}

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.key.is_null() {
            // SAFETY: `self.key` 由 `RegOpenKeyExW` 成功返回且仅在此关闭一次。
            unsafe {
                RegCloseKey(self.key);
            }
        }
    }
}

/// 枚举当前会话全部已映射的网络驱动器（`DRIVE_REMOTE`）与已连接无盘符 SMB UNC 磁盘共享。
pub(super) fn enumerate_windows_network_volumes() -> Vec<MountedNetworkVolume> {
    let mut volumes = Vec::new();
    let mut seen_roots = HashSet::<String>::new();

    collect_mapped_remote_drives(&mut volumes, &mut seen_roots);
    collect_connected_unc_shares(&mut volumes, &mut seen_roots);

    volumes
}

/// 调用 `WNetUseConnectionW` 建立到指定 UNC 共享的连接，返回原始 Win32 状态码。
pub(super) fn wnet_use_connection(
    wnet_unc: &str,
    username: Option<&str>,
    allows_interaction: bool,
) -> u32 {
    let mut remote_wide = to_wide_null(wnet_unc);
    let user_wide = username.map(to_wide_null);

    let resource = NETRESOURCEW {
        dwScope: 0,
        dwType: RESOURCETYPE_DISK,
        dwDisplayType: 0,
        dwUsage: 0,
        lpLocalName: std::ptr::null_mut(),
        lpRemoteName: remote_wide.as_mut_ptr(),
        lpComment: std::ptr::null_mut(),
        lpProvider: std::ptr::null_mut(),
    };

    let flags = if allows_interaction {
        CONNECT_INTERACTIVE
    } else {
        0
    };

    let user_ptr = user_wide
        .as_ref()
        .map_or(std::ptr::null(), |buffer| buffer.as_ptr());

    // SAFETY: `resource` 与 `user_ptr` 指向本调用期间存活且以 NUL 结尾的 UTF-16 缓冲区，口令始终传 `NULL`。
    unsafe {
        WNetUseConnectionW(
            std::ptr::null_mut(),
            &resource,
            std::ptr::null(),
            user_ptr,
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    }
}

/// 尽力断开指定 UNC 共享连接（不移除持久配置、不强杀打开的句柄）。
pub(super) fn wnet_cancel_connection(wnet_unc: &str) {
    let remote_wide = to_wide_null(wnet_unc);

    // SAFETY: `remote_wide` 为以 NUL 结尾的 UTF-16 路径缓冲区，`dwFlags = 0`、`fForce = 0`。
    unsafe {
        let _ = WNetCancelConnection2W(remote_wide.as_ptr(), 0, 0);
    }
}

/// 枚举指定服务器根 `\\<unc_host>` 上可见的磁盘共享 UNC 列表；必要时先建立服务器会话再枚举。
pub(super) fn enumerate_server_disk_shares(
    unc_host: &str,
    allows_interaction: bool,
) -> Result<Vec<String>, u32> {
    let server_unc = format!(r"\\{unc_host}");
    let mut server_wide = to_wide_null(&server_unc);

    let server_resource = NETRESOURCEW {
        dwScope: RESOURCE_GLOBALNET,
        dwType: RESOURCETYPE_DISK,
        dwDisplayType: 0,
        dwUsage: RESOURCEUSAGE_CONTAINER,
        lpLocalName: std::ptr::null_mut(),
        lpRemoteName: server_wide.as_mut_ptr(),
        lpComment: std::ptr::null_mut(),
        lpProvider: std::ptr::null_mut(),
    };

    let mut raw_handle: HANDLE = std::ptr::null_mut();

    // SAFETY: 枚举指定服务器根下的全局磁盘共享资源。
    let mut open_status = unsafe {
        WNetOpenEnumW(
            RESOURCE_GLOBALNET,
            RESOURCETYPE_DISK,
            0,
            &server_resource,
            &mut raw_handle,
        )
    };

    // 首次枚举失败时先对服务器根建立 IPC / 服务器会话连接（允许交互时触发系统凭据框），随后重试枚举。
    if open_status != NO_ERROR || raw_handle.is_null() {
        let connect_status = wnet_connect_server_session(&server_unc, allows_interaction);

        if connect_status != NO_ERROR
            && connect_status != ERROR_ALREADY_ASSIGNED
            && connect_status != ERROR_DEVICE_ALREADY_REMEMBERED
        {
            return Err(connect_status);
        }

        raw_handle = std::ptr::null_mut();

        // SAFETY: 服务器会话建立后重新枚举服务器根下的磁盘共享。
        open_status = unsafe {
            WNetOpenEnumW(
                RESOURCE_GLOBALNET,
                RESOURCETYPE_DISK,
                0,
                &server_resource,
                &mut raw_handle,
            )
        };

        if open_status != NO_ERROR || raw_handle.is_null() {
            return Err(open_status);
        }
    }

    let guard = WNetEnumGuard { handle: raw_handle };
    let mut normal_shares = Vec::new();
    let mut hidden_shares = Vec::new();
    let mut seen = HashSet::new();
    let mut buffer = vec![0u64; 2048];

    loop {
        let mut count = u32::MAX;
        let mut buffer_bytes =
            u32::try_from(buffer.len() * std::mem::size_of::<u64>()).unwrap_or(u32::MAX);

        // SAFETY: `guard.handle` 有效，`buffer` 按 8 字节对齐且字节容量与 `buffer_bytes` 一致。
        let status = unsafe {
            WNetEnumResourceW(
                guard.handle,
                &mut count,
                buffer.as_mut_ptr().cast(),
                &mut buffer_bytes,
            )
        };

        if status == ERROR_MORE_DATA {
            let needed_bytes = (buffer_bytes as usize).min(MAX_WNET_BUFFER_BYTES);
            let current_bytes = buffer.len() * std::mem::size_of::<u64>();

            if needed_bytes <= current_bytes {
                break;
            }

            let words = needed_bytes.div_ceil(std::mem::size_of::<u64>());
            buffer.resize(words, 0);
            continue;
        }

        if status == ERROR_NO_MORE_ITEMS || status != NO_ERROR {
            break;
        }

        let entry_count = count as usize;
        let max_entries =
            (buffer.len() * std::mem::size_of::<u64>()) / std::mem::size_of::<NETRESOURCEW>();
        let safe_count = entry_count.min(max_entries);

        if safe_count == 0 {
            break;
        }

        // SAFETY: `WNetEnumResourceW` 在 8 字节对齐的 `buffer` 开头填充了 `safe_count` 个 `NETRESOURCEW`。
        let entries = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr().cast::<NETRESOURCEW>(), safe_count)
        };

        for entry in entries {
            let Some(remote_name) = read_wide_ptr(entry.lpRemoteName) else {
                continue;
            };

            let Some((_server, share)) = parse_unc_server_and_share(&remote_name) else {
                continue;
            };

            if is_ipc_share(&share) {
                continue;
            }

            let normalized = normalize_unc_root(&remote_name);

            if !seen.insert(normalized.to_ascii_lowercase()) {
                continue;
            }

            if share.ends_with('$') {
                hidden_shares.push(normalized);
            } else {
                normal_shares.push(normalized);
            }
        }
    }

    normal_shares.sort();
    hidden_shares.sort();
    normal_shares.extend(hidden_shares);

    Ok(normal_shares)
}

/// 将 Win32 错误码格式化为可读说明；遇到 `ERROR_EXTENDED_ERROR` 时补充查询 `WNetGetLastErrorW`。
pub(super) fn format_win32_error(code: u32) -> String {
    if code == ERROR_EXTENDED_ERROR
        && let Some(extended) = query_wnet_extended_error()
    {
        return extended;
    }

    let mut buffer = vec![0u16; 512];

    // SAFETY: 仅查询系统预定义错误文案，传入 `FORMAT_MESSAGE_IGNORE_INSERTS` 避免格式化占位符解引用。
    let len = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            std::ptr::null(),
            code,
            0,
            buffer.as_mut_ptr(),
            u32::try_from(buffer.len()).unwrap_or(0),
            std::ptr::null(),
        )
    };

    if len > 0 {
        let message = String::from_utf16_lossy(&buffer[..len as usize])
            .trim()
            .to_owned();

        if !message.is_empty() {
            return message;
        }
    }

    format!("Win32 error {code}")
}

/// 检查路径在 Windows 上是否为已存在的卷根目录或目录挂载点（盘符根、UNC 共享根、目录重解析点或 `GetVolumePathNameW` 匹配的挂载点）。
pub(super) fn is_windows_volume_root(folder: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(folder) else {
        return false;
    };

    if !metadata.is_dir() {
        return false;
    }

    let folder_text = folder.to_string_lossy();

    if is_windows_volume_root_syntax(&folder_text) {
        return true;
    }

    let wide = to_wide_null_os(folder.as_os_str());

    // 先检查文件属性：常规目录与挂载点均应具备目录属性；目录重解析点（如 WinFsp 目录挂载点或 NTFS 卷挂载点）直接识别为有效挂载目录。
    // SAFETY: `wide` 以 NUL 结尾。
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };

    if attributes == INVALID_FILE_ATTRIBUTES || (attributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        return false;
    }

    if (attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return true;
    }

    if let Some(volume_path) = query_volume_path_name(&wide) {
        if paths_match_windows_volume_root(&folder_text, &volume_path) {
            return true;
        }

        if let Ok(canonical) = std::fs::canonicalize(folder) {
            let stripped = strip_windows_verbatim_prefix(&canonical);

            if paths_match_windows_volume_root(&stripped.to_string_lossy(), &volume_path) {
                return true;
            }
        }
    }

    false
}

/// 从 Windows 注册表读取 SSHFS-Win 的安装目录（先查原生视图，再查 `WOW6432Node`）。
pub(super) fn query_sshfs_win_registry_dir() -> Option<PathBuf> {
    const SUBKEYS: [&str; 2] = [r"SOFTWARE\SSHFS-Win", r"SOFTWARE\WOW6432Node\SSHFS-Win"];

    for subkey in SUBKEYS {
        if let Some(dir) = read_hklm_string_value(subkey, "InstallDir") {
            let trimmed = dir.trim();

            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }

    None
}

/// 通过 `GetLogicalDrives` + `GetDriveTypeW` 收集全部 `DRIVE_REMOTE` 映射盘及其 UNC 路径。
fn collect_mapped_remote_drives(
    volumes: &mut Vec<MountedNetworkVolume>,
    seen_roots: &mut HashSet<String>,
) {
    // SAFETY: 无参数 Win32 位掩码查询。
    let mask = unsafe { GetLogicalDrives() };

    for index in 0..26u8 {
        if (mask & (1u32 << index)) == 0 {
            continue;
        }

        let letter = (b'A' + index) as char;
        let drive_root = format!("{letter}:\\");
        let root_wide = to_wide_null(&drive_root);

        // SAFETY: `root_wide` 是形如 `Z:\` 的 NUL 结尾宽字符串。
        let drive_type = unsafe { GetDriveTypeW(root_wide.as_ptr()) };

        if drive_type != DRIVE_REMOTE {
            continue;
        }

        // `WNetGetConnectionW` 要求不带末尾反斜杠的 `Z:`，失败时回退 `WNetGetUniversalNameW("Z:\\")`。
        let local_device = format!("{letter}:");
        let remote_unc =
            query_wnet_connection(&local_device).or_else(|| query_wnet_universal_name(&drive_root));

        let Some(remote_unc) = remote_unc else {
            continue;
        };

        if !is_usable_disk_unc(&remote_unc) {
            continue;
        }

        let key = drive_root.to_ascii_lowercase();

        if seen_roots.insert(key) {
            volumes.push(MountedNetworkVolume {
                local_root: drive_root,
                remote_unc,
            });
        }
    }
}

/// 通过 `WNetOpenEnumW(RESOURCE_CONNECTED, RESOURCETYPE_DISK)` 收集已连接的无盘符 UNC 磁盘共享。
fn collect_connected_unc_shares(
    volumes: &mut Vec<MountedNetworkVolume>,
    seen_roots: &mut HashSet<String>,
) {
    let mut raw_handle: HANDLE = std::ptr::null_mut();

    // SAFETY: 枚举当前会话已连接的磁盘网络资源，句柄交由 `WNetEnumGuard` 自动关闭。
    let open_status = unsafe {
        WNetOpenEnumW(
            RESOURCE_CONNECTED,
            RESOURCETYPE_DISK,
            0,
            std::ptr::null(),
            &mut raw_handle,
        )
    };

    if open_status != NO_ERROR || raw_handle.is_null() {
        return;
    }

    let guard = WNetEnumGuard { handle: raw_handle };

    // 使用 `Vec<u64>` 保证满足 `NETRESOURCEW` 的指针与结构体对齐要求。
    let mut buffer = vec![0u64; 2048];

    loop {
        let mut count = u32::MAX;
        let mut buffer_bytes =
            u32::try_from(buffer.len() * std::mem::size_of::<u64>()).unwrap_or(u32::MAX);

        // SAFETY: `guard.handle` 有效，`buffer` 已按 8 字节对齐且长度与 `buffer_bytes` 一致。
        let status = unsafe {
            WNetEnumResourceW(
                guard.handle,
                &mut count,
                buffer.as_mut_ptr().cast(),
                &mut buffer_bytes,
            )
        };

        if status == ERROR_MORE_DATA {
            let needed_bytes = (buffer_bytes as usize).min(MAX_WNET_BUFFER_BYTES);
            let current_bytes = buffer.len() * std::mem::size_of::<u64>();

            if needed_bytes <= current_bytes {
                break;
            }

            let words = needed_bytes.div_ceil(std::mem::size_of::<u64>());
            buffer.resize(words, 0);
            continue;
        }

        if status == ERROR_NO_MORE_ITEMS || status != NO_ERROR {
            break;
        }

        let entry_count = count as usize;
        let max_entries =
            (buffer.len() * std::mem::size_of::<u64>()) / std::mem::size_of::<NETRESOURCEW>();
        let safe_count = entry_count.min(max_entries);

        // 防止非标准 WNet 提供程序返回 `NO_ERROR` 且 `count == 0` 造成死循环。
        if safe_count == 0 {
            break;
        }

        // SAFETY: `WNetEnumResourceW` 在 `buffer` 开头填充了 `safe_count` 个连续的 `NETRESOURCEW`。
        let entries = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr().cast::<NETRESOURCEW>(), safe_count)
        };

        for entry in entries {
            let Some(remote_name) = read_wide_ptr(entry.lpRemoteName) else {
                continue;
            };

            if !is_usable_disk_unc(&remote_name) {
                continue;
            }

            let normalized_remote = normalize_unc_root(&remote_name);

            let local_root = match read_wide_ptr(entry.lpLocalName) {
                Some(local_name) if !local_name.is_empty() => {
                    normalize_mapped_drive_root(&local_name)
                }

                _ => normalized_remote.clone(),
            };

            let key = local_root.to_ascii_lowercase();

            if seen_roots.insert(key) {
                volumes.push(MountedNetworkVolume {
                    local_root,
                    remote_unc: normalized_remote,
                });
            }
        }
    }
}

/// 调用 `WNetGetConnectionW` 查询映射盘（如 `Z:`）指向的远端 UNC 路径。
fn query_wnet_connection(local_device: &str) -> Option<String> {
    let local_wide = to_wide_null(local_device);
    let mut buffer = vec![0u16; 260];

    for _ in 0..3 {
        let mut length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);

        // SAFETY: `local_wide` 以 NUL 结尾，`buffer` 长度与 `length` 匹配。
        let status =
            unsafe { WNetGetConnectionW(local_wide.as_ptr(), buffer.as_mut_ptr(), &mut length) };

        if status == NO_ERROR {
            return Some(decode_wide_null_terminated(&buffer));
        }

        if status == ERROR_MORE_DATA {
            let needed = (length as usize).min(MAX_WNET_PATH_CHARS);

            if needed <= buffer.len() {
                return None;
            }

            buffer.resize(needed, 0);
            continue;
        }

        return None;
    }

    None
}

/// 调用 `WNetGetUniversalNameW` 查询映射盘根（如 `Z:\`）对应的远端 UNC 路径。
fn query_wnet_universal_name(drive_root: &str) -> Option<String> {
    let root_wide = to_wide_null(drive_root);
    let mut buffer = vec![0u64; 128];

    for _ in 0..3 {
        let mut buffer_bytes =
            u32::try_from(buffer.len() * std::mem::size_of::<u64>()).unwrap_or(u32::MAX);

        // SAFETY: `root_wide` 以 NUL 结尾，`buffer` 满足 `UNIVERSAL_NAME_INFOW` 对齐要求。
        let status = unsafe {
            WNetGetUniversalNameW(
                root_wide.as_ptr(),
                UNIVERSAL_NAME_INFO_LEVEL,
                buffer.as_mut_ptr().cast(),
                &mut buffer_bytes,
            )
        };

        if status == NO_ERROR {
            // SAFETY: `WNetGetUniversalNameW` 成功时在缓冲区开头写入 `UNIVERSAL_NAME_INFOW`。
            let info = unsafe { &*buffer.as_ptr().cast::<UNIVERSAL_NAME_INFOW>() };
            return read_wide_ptr(info.lpUniversalName);
        }

        if status == ERROR_MORE_DATA {
            let needed_bytes = (buffer_bytes as usize).min(MAX_WNET_BUFFER_BYTES);
            let current_bytes = buffer.len() * std::mem::size_of::<u64>();

            if needed_bytes <= current_bytes {
                return None;
            }

            buffer.resize(needed_bytes.div_ceil(std::mem::size_of::<u64>()), 0);
            continue;
        }

        return None;
    }

    None
}

/// 调用 `WNetGetLastErrorW` 提取网络提供程序的扩展错误描述。
fn query_wnet_extended_error() -> Option<String> {
    let mut provider_error = 0u32;
    let mut description = vec![0u16; 512];
    let mut provider_name = vec![0u16; 256];

    // SAFETY: 输出缓冲区指针与各自长度严格对应。
    let status = unsafe {
        WNetGetLastErrorW(
            &mut provider_error,
            description.as_mut_ptr(),
            u32::try_from(description.len()).unwrap_or(0),
            provider_name.as_mut_ptr(),
            u32::try_from(provider_name.len()).unwrap_or(0),
        )
    };

    if status != NO_ERROR {
        return None;
    }

    let message = decode_wide_null_terminated(&description).trim().to_owned();

    if message.is_empty() {
        None
    } else {
        Some(message)
    }
}

/// 调用 `GetVolumePathNameW` 读取给定路径所在的卷挂载点路径。
fn query_volume_path_name(wide_path: &[u16]) -> Option<String> {
    let mut buffer = vec![0u16; wide_path.len().max(260) + 64];

    for _ in 0..3 {
        // SAFETY: `wide_path` 以 NUL 结尾，`buffer` 长度按 UTF-16 码元传入。
        let ok = unsafe {
            GetVolumePathNameW(
                wide_path.as_ptr(),
                buffer.as_mut_ptr(),
                u32::try_from(buffer.len()).unwrap_or(u32::MAX),
            )
        };

        if ok != 0 {
            let text = decode_wide_null_terminated(&buffer);
            return (!text.is_empty()).then_some(text);
        }

        // SAFETY: 紧随失败的 Win32 调用读取当前线程错误码。
        let last_error = unsafe { GetLastError() };

        if (last_error != ERROR_FILENAME_EXCED_RANGE && last_error != ERROR_INSUFFICIENT_BUFFER)
            || buffer.len() >= MAX_WNET_PATH_CHARS
        {
            return None;
        }

        buffer.resize((buffer.len() * 2).min(MAX_WNET_PATH_CHARS), 0);
    }

    None
}

/// 从 `HKEY_LOCAL_MACHINE` 读取字符串类型的注册表键值（`REG_SZ`）。
fn read_hklm_string_value(subkey: &str, value_name: &str) -> Option<String> {
    let subkey_wide = to_wide_null(subkey);
    let value_wide = to_wide_null(value_name);
    let mut raw_key: HKEY = std::ptr::null_mut();

    // SAFETY: 只读方式打开 HKLM 子键，由 `RegKeyGuard` 负责关闭。
    let open_status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey_wide.as_ptr(),
            0,
            KEY_READ,
            &mut raw_key,
        )
    };

    if open_status != NO_ERROR || raw_key.is_null() {
        return None;
    }

    let key_guard = RegKeyGuard { key: raw_key };
    let mut value_type = 0u32;
    let mut byte_len = 0u32;

    // SAFETY: 首次调用仅查询所需缓冲区字节长度与值类型。
    let query_size = unsafe {
        RegQueryValueExW(
            key_guard.key,
            value_wide.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };

    if query_size != NO_ERROR
        || byte_len == 0
        || value_type != REG_SZ
        || (byte_len as usize) > MAX_WNET_PATH_CHARS * 2
    {
        return None;
    }

    let word_len = (byte_len as usize).div_ceil(2);
    let mut buffer = vec![0u16; word_len];
    let mut actual_bytes = u32::try_from(buffer.len() * 2).unwrap_or(0);

    // SAFETY: `buffer` 具有足够字节容量承接 `RegQueryValueExW` 写入的 UTF-16 字符串。
    let query_value = unsafe {
        RegQueryValueExW(
            key_guard.key,
            value_wide.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            buffer.as_mut_ptr().cast::<u8>(),
            &mut actual_bytes,
        )
    };

    if query_value != NO_ERROR || value_type != REG_SZ {
        return None;
    }

    let valid_words = ((actual_bytes as usize) / 2).min(buffer.len());
    let decoded = decode_wide_null_terminated(&buffer[..valid_words]);
    (!decoded.is_empty()).then_some(decoded)
}

/// 过滤掉非合法 UNC 或管理性 `IPC$` 共享，仅保留可浏览的磁盘 UNC 根。
fn is_usable_disk_unc(unc: &str) -> bool {
    let Some((_server, share)) = parse_unc_server_and_share(unc) else {
        return false;
    };

    !is_ipc_share(&share)
}

/// 将 `WNetEnumResourceW` 返回的盘符名（如 `Z:`）规范为带反斜杠的盘符根（`Z:\`）。
fn normalize_mapped_drive_root(local_name: &str) -> String {
    let bytes = local_name.as_bytes();

    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("{local_name}\\");
    }

    local_name.to_owned()
}

/// 剥离 UNC 共享路径末尾多余的反斜杠，避免同一共享因尾部斜杠差异重复入列。
fn normalize_unc_root(unc: &str) -> String {
    if let Some(tail) = unc.strip_prefix(r"\\") {
        let trimmed = tail.trim_end_matches(['\\', '/']);

        if !trimmed.is_empty() {
            return format!(r"\\{trimmed}");
        }
    }

    unc.to_owned()
}

/// 将 UTF-8 字符串编码为以 NUL 结尾的 UTF-16 缓冲区。
fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 将 `OsStr` 编码为以 NUL 结尾的 UTF-16 缓冲区。
fn to_wide_null_os(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// 从定长 UTF-16 切片中截断至首个 NUL 码元并解码为 `String`。
fn decode_wide_null_terminated(buffer: &[u16]) -> String {
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());

    String::from_utf16_lossy(&buffer[..len])
}

/// 对服务器根 `\\<unc_host>` 建立用于共享枚举的通用会话连接（允许交互时使用 `CONNECT_INTERACTIVE`）。
fn wnet_connect_server_session(server_unc: &str, allows_interaction: bool) -> u32 {
    let mut remote_wide = to_wide_null(server_unc);

    let resource = NETRESOURCEW {
        dwScope: 0,
        dwType: RESOURCETYPE_ANY,
        dwDisplayType: 0,
        dwUsage: 0,
        lpLocalName: std::ptr::null_mut(),
        lpRemoteName: remote_wide.as_mut_ptr(),
        lpComment: std::ptr::null_mut(),
        lpProvider: std::ptr::null_mut(),
    };

    let flags = if allows_interaction {
        CONNECT_INTERACTIVE
    } else {
        0
    };

    // SAFETY: `resource` 指向本调用期间存活的 NUL 结尾宽字符串，不传递明文口令。
    unsafe {
        WNetUseConnectionW(
            std::ptr::null_mut(),
            &resource,
            std::ptr::null(),
            std::ptr::null(),
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    }
}

/// 从以 NUL 结尾的只读宽字符指针安全读取 `String`（允许任意字节对齐，空指针返回 `None`）。
fn read_wide_ptr(ptr: *const u16) -> Option<String> {
    // SAFETY: Win32 WNet 返回的宽字符串以 NUL 结尾且可能处于非 2 字节对齐偏移，委托未对齐安全读取。
    unsafe { super::read_wide_ptr_unaligned(ptr, MAX_WNET_PATH_CHARS) }
}
