//! 跨平台标准应用数据目录与缓存目录解析。

use std::path::{Path, PathBuf};

/// 目录解析所使用的目标操作系统类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StoragePlatform {
    /// macOS 平台（`~/Library/Application Support/Spooky` 与 `~/Library/Caches/Spooky`）。
    MacOs,

    /// Windows 平台（`%APPDATA%\Spooky` 与 `%LOCALAPPDATA%\Spooky\Cache`）。
    Windows,

    /// Linux 及其他类 Unix 平台（遵循 XDG Base Directory 规范）。
    Linux,
}

/// 跨平台持久化数据与缓存的标准目录对。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageDirectories {
    /// 应用持久数据与配置根目录。
    pub application_support: PathBuf,

    /// 应用可重建缓存根目录。
    pub caches: PathBuf,
}

/// 返回当前编译目标对应的默认存储平台。
pub const fn current_storage_platform() -> StoragePlatform {
    #[cfg(target_os = "macos")]
    {
        StoragePlatform::MacOs
    }

    #[cfg(windows)]
    {
        StoragePlatform::Windows
    }

    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        StoragePlatform::Linux
    }
}

/// 按指定平台、环境变量查询函数与兜底主目录解析应用数据与缓存目录。
///
/// 该函数为纯函数，不读取或修改当前进程环境变量，便于在任意宿主机上验证三大平台路径规则。
pub fn resolve_storage_directories_for<F>(
    platform: StoragePlatform,
    env_lookup: F,
    fallback_home: Option<&Path>,
) -> StorageDirectories
where
    F: Fn(&str) -> Option<String>,
{
    match platform {
        StoragePlatform::MacOs => resolve_macos(&env_lookup, fallback_home),
        StoragePlatform::Windows => resolve_windows(&env_lookup, fallback_home),
        StoragePlatform::Linux => resolve_linux(&env_lookup, fallback_home),
    }
}

/// 解析当前宿主操作系统上的默认应用数据目录与缓存目录。
pub fn default_storage_directories() -> StorageDirectories {
    let fallback_home = default_fallback_home();

    resolve_storage_directories_for(
        current_storage_platform(),
        |name| std::env::var(name).ok(),
        fallback_home.as_deref(),
    )
}

/// 解析 macOS 下的应用数据与缓存目录。
fn resolve_macos<F>(env_lookup: &F, fallback_home: Option<&Path>) -> StorageDirectories
where
    F: Fn(&str) -> Option<String>,
{
    let home = lookup_non_empty(env_lookup, "HOME")
        .map(PathBuf::from)
        .or_else(|| non_empty_path(fallback_home))
        .unwrap_or_else(std::env::temp_dir);

    StorageDirectories {
        application_support: home
            .join("Library")
            .join("Application Support")
            .join("Spooky"),
        caches: home.join("Library").join("Caches").join("Spooky"),
    }
}

/// 解析 Windows 下的应用数据与缓存目录，按优先级逐级回退。
fn resolve_windows<F>(env_lookup: &F, fallback_home: Option<&Path>) -> StorageDirectories
where
    F: Fn(&str) -> Option<String>,
{
    let user_home = lookup_windows_env(env_lookup, &["USERPROFILE", "UserProfile", "userprofile"])
        .or_else(|| lookup_windows_env(env_lookup, &["HOME", "home"]))
        .map(PathBuf::from)
        .or_else(|| non_empty_path(fallback_home));

    let temp_fallback = || {
        lookup_windows_env(env_lookup, &["TEMP", "Temp", "temp", "TMP", "Tmp", "tmp"])
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("Spooky")
    };

    let application_support = lookup_windows_env(env_lookup, &["APPDATA", "AppData", "appdata"])
        .map(|base| PathBuf::from(base).join("Spooky"))
        .or_else(|| {
            user_home
                .as_ref()
                .map(|home| home.join("AppData").join("Roaming").join("Spooky"))
        })
        .unwrap_or_else(&temp_fallback);

    let caches = lookup_windows_env(
        env_lookup,
        &["LOCALAPPDATA", "LocalAppData", "localappdata"],
    )
    .map(|base| PathBuf::from(base).join("Spooky").join("Cache"))
    .or_else(|| {
        user_home.as_ref().map(|home| {
            home.join("AppData")
                .join("Local")
                .join("Spooky")
                .join("Cache")
        })
    })
    .unwrap_or_else(temp_fallback);

    StorageDirectories {
        application_support,
        caches,
    }
}

/// 解析 Linux 下的 XDG 配置与缓存目录；XDG 变量仅在非空且为 POSIX 绝对路径时采纳。
fn resolve_linux<F>(env_lookup: &F, fallback_home: Option<&Path>) -> StorageDirectories
where
    F: Fn(&str) -> Option<String>,
{
    let home = lookup_non_empty(env_lookup, "HOME")
        .map(PathBuf::from)
        .or_else(|| non_empty_path(fallback_home))
        .unwrap_or_else(std::env::temp_dir);

    let application_support = lookup_non_empty(env_lookup, "XDG_CONFIG_HOME")
        .filter(|value| is_posix_absolute(value))
        .map(|base| PathBuf::from(base).join("spooky"))
        .unwrap_or_else(|| home.join(".config").join("spooky"));

    let caches = lookup_non_empty(env_lookup, "XDG_CACHE_HOME")
        .filter(|value| is_posix_absolute(value))
        .map(|base| PathBuf::from(base).join("spooky"))
        .unwrap_or_else(|| home.join(".cache").join("spooky"));

    StorageDirectories {
        application_support,
        caches,
    }
}

/// 查询单个非空环境变量值。
fn lookup_non_empty<F>(env_lookup: &F, name: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    env_lookup(name).filter(|value| !value.is_empty())
}

/// 按候选大小写顺序查询 Windows 环境变量，返回首个非空结果。
fn lookup_windows_env<F>(env_lookup: &F, candidates: &[&str]) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    candidates
        .iter()
        .find_map(|name| lookup_non_empty(env_lookup, name))
}

/// 过滤空路径引用并拷贝为 `PathBuf`。
fn non_empty_path(path: Option<&Path>) -> Option<PathBuf> {
    path.filter(|value| !value.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// 判断字符串是否为 POSIX 绝对路径（不依赖当前宿主操作系统，保证 Windows CI 也能验证 Linux 规则）。
fn is_posix_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// Unix 平台在 `HOME` 未设置时通过 `getpwuid_r` 查询当前有效用户的主目录作为兜底。
#[cfg(unix)]
fn default_fallback_home() -> Option<PathBuf> {
    if std::env::var_os("HOME").is_some_and(|value| !value.is_empty()) {
        return None;
    }

    unix_passwd_home_dir()
}

/// 非 Unix 平台不查询 POSIX passwd 数据库。
#[cfg(not(unix))]
fn default_fallback_home() -> Option<PathBuf> {
    None
}

/// 调用 `libc::getpwuid_r` 读取当前有效用户的主目录路径。
#[cfg(unix)]
fn unix_passwd_home_dir() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    // 初始缓冲区取系统建议值，遇到 `ERANGE` 时倍增重试至 64 KiB 上限。
    let initial_size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buf_size = if initial_size > 0 {
        initial_size as usize
    } else {
        1024
    };

    let uid = unsafe { libc::geteuid() };

    for _ in 0..8 {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut buffer = vec![0u8; buf_size];
        let mut result: *mut libc::passwd = std::ptr::null_mut();

        let status = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buffer.as_mut_ptr().cast::<libc::c_char>(),
                buffer.len(),
                &mut result,
            )
        };

        if status == 0 {
            if result.is_null() {
                return None;
            }

            let pw_dir = unsafe { (*result).pw_dir };

            if pw_dir.is_null() {
                return None;
            }

            let bytes = unsafe { CStr::from_ptr(pw_dir) }.to_bytes();

            if bytes.is_empty() {
                return None;
            }

            return Some(PathBuf::from(OsStr::from_bytes(bytes)));
        }

        if status == libc::ERANGE && buf_size < 65_536 {
            buf_size = buf_size.saturating_mul(2).min(65_536);
            continue;
        }

        return None;
    }

    None
}
