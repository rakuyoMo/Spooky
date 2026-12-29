//! Win32 Credential Manager（`advapi32.dll`）底层后端实现。

use std::ffi::c_void;
use std::ptr;

use spooky_core::platform::SecretStoreError;
use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME, GetLastError};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW,
    CredEnumerateW, CredFree, CredReadW, CredWriteW,
};

use super::CredentialBackend;
use super::encoding::{
    MAX_GENERIC_TARGET_NAME_UTF16_LEN, MAX_USERNAME_UTF16_LEN, ZeroizingBytes, ZeroizingWideString,
};

/// 基于 Win32 Credential Manager 的真实凭据后端。
pub(super) struct Win32CredentialBackend {
    /// 写入通用凭据时使用的持久化级别，默认为 `CRED_PERSIST_LOCAL_MACHINE`。
    persist: CRED_PERSIST,
}

impl Default for Win32CredentialBackend {
    fn default() -> Self {
        Self {
            persist: CRED_PERSIST_LOCAL_MACHINE,
        }
    }
}

impl Win32CredentialBackend {
    /// 清理指定命名空间前缀下的全部通用凭据，供 Windows 集成测试收尾守卫调用。
    #[cfg(test)]
    pub(super) fn delete_all_with_prefix(&self, prefix: &str) {
        let filter = format!("{prefix}*");

        if let Ok(targets) = self.enumerate_targets(&filter) {
            for target in targets {
                let _ = self.delete(&target);
            }
        }
    }
}

impl CredentialBackend for Win32CredentialBackend {
    fn read_blob(&self, target_name: &str) -> Result<Option<ZeroizingBytes>, SecretStoreError> {
        let target_wide = ZeroizingWideString::from_str_nul(target_name);
        let mut raw_credential: *mut CREDENTIALW = ptr::null_mut();

        // SAFETY: `target_wide` 为以 NUL 结尾的有效 UTF-16 指针，`raw_credential` 为有效输出槽位。
        let succeeded = unsafe {
            CredReadW(
                target_wide.as_ptr(),
                CRED_TYPE_GENERIC,
                0,
                &mut raw_credential,
            )
        };

        if succeeded == 0 {
            // SAFETY: Win32 调用失败后立即在同线程读取最后错误码。
            let code = unsafe { GetLastError() };

            if code == ERROR_NOT_FOUND {
                return Ok(None);
            }

            return Err(SecretStoreError::Exit(code as i32));
        }

        // 立即装入 RAII 守卫，确保后续任何分支或提前返回都会调用 `CredFree` 释放系统内存。
        let guard = CredGuard(raw_credential);

        if guard.0.is_null() {
            return Err(SecretStoreError::UnsupportedItem);
        }

        // SAFETY: `CredReadW` 成功返回且指针非空，结构体在 `guard` 生命周期内只读有效。
        let credential = unsafe { &*guard.0 };

        if credential.CredentialBlobSize == 0 {
            return Ok(Some(ZeroizingBytes::new(Vec::new())));
        }

        if credential.CredentialBlob.is_null() {
            return Err(SecretStoreError::UnsupportedItem);
        }

        let blob_len = usize::try_from(credential.CredentialBlobSize)
            .map_err(|_| SecretStoreError::UnsupportedItem)?;

        // SAFETY: `CredentialBlob` 非空且由 CredMan 分配了 `CredentialBlobSize` 字节，在 `guard` 释放前有效。
        let blob_slice = unsafe { std::slice::from_raw_parts(credential.CredentialBlob, blob_len) };

        Ok(Some(ZeroizingBytes::new(blob_slice.to_vec())))
    }

    fn write_blob(
        &self,
        target_name: &str,
        user_name: Option<&str>,
        blob: &[u8],
    ) -> Result<(), SecretStoreError> {
        let mut target_wide = ZeroizingWideString::from_str_nul(target_name);
        let mut user_wide = user_name
            .filter(|name| !name.is_empty())
            .and_then(encode_optional_username);
        let mut blob_buf = ZeroizingBytes::new(blob.to_vec());

        let blob_len =
            u32::try_from(blob_buf.len()).map_err(|_| SecretStoreError::UnsupportedItem)?;

        // 空密码传入空指针，避免将空 `Vec` 的非空悬垂对齐地址送入 Win32 RPC 封送。
        let blob_ptr = if blob_len == 0 {
            ptr::null_mut()
        } else {
            blob_buf.as_mut_ptr()
        };

        let user_ptr = user_wide
            .as_mut()
            .map_or(ptr::null_mut(), ZeroizingWideString::as_mut_ptr);

        let credential = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target_wide.as_mut_ptr(),
            Comment: ptr::null_mut(),
            LastWritten: FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: blob_len,
            CredentialBlob: blob_ptr,
            Persist: self.persist,
            AttributeCount: 0,
            Attributes: ptr::null_mut(),
            TargetAlias: ptr::null_mut(),
            UserName: user_ptr,
        };

        // SAFETY: `credential` 内部所有非空指针均指向本函数栈上仍存活的缓冲区，仅在调用期间借用。
        let succeeded = unsafe { CredWriteW(&credential, 0) };

        if succeeded == 0 {
            // SAFETY: Win32 调用失败后立即在同线程读取最后错误码。
            let code = unsafe { GetLastError() };

            return Err(SecretStoreError::Exit(code as i32));
        }

        // `blob_buf`、`target_wide` 与 `user_wide` 在此处离开作用域并自动执行 `write_volatile` 擦零。
        Ok(())
    }

    fn delete(&self, target_name: &str) -> Result<bool, SecretStoreError> {
        let target_wide = ZeroizingWideString::from_str_nul(target_name);

        // SAFETY: `target_wide` 为以 NUL 结尾的有效 UTF-16 指针。
        let succeeded = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };

        if succeeded != 0 {
            return Ok(true);
        }

        // SAFETY: Win32 调用失败后立即在同线程读取最后错误码。
        let code = unsafe { GetLastError() };

        if code == ERROR_NOT_FOUND {
            return Ok(false);
        }

        Err(SecretStoreError::Exit(code as i32))
    }

    fn enumerate_targets(&self, filter: &str) -> Result<Vec<String>, SecretStoreError> {
        let filter_wide = ZeroizingWideString::from_str_nul(filter);
        let mut count: u32 = 0;
        let mut raw_credentials: *mut *mut CREDENTIALW = ptr::null_mut();

        // SAFETY: `filter_wide` 为以 NUL 结尾的有效 UTF-16 指针，`count` 与 `raw_credentials` 为有效输出槽位。
        let succeeded =
            unsafe { CredEnumerateW(filter_wide.as_ptr(), 0, &mut count, &mut raw_credentials) };

        if succeeded == 0 {
            // SAFETY: Win32 调用失败后立即在同线程读取最后错误码。
            let code = unsafe { GetLastError() };

            if code == ERROR_NOT_FOUND {
                return Ok(Vec::new());
            }

            return Err(SecretStoreError::Exit(code as i32));
        }

        // 立即装入 RAII 守卫，确保后续任何分支都会释放 `CredEnumerateW` 分配的整块内存。
        let guard = CredArrayGuard(raw_credentials);

        if count == 0 || guard.0.is_null() {
            return Ok(Vec::new());
        }

        let total = usize::try_from(count).map_err(|_| SecretStoreError::UnsupportedItem)?;

        // SAFETY: `CredEnumerateW` 保证返回 `count` 个指针槽位，在 `guard` 释放前只读有效。
        let entries = unsafe { std::slice::from_raw_parts(guard.0, total) };
        let mut targets = Vec::with_capacity(entries.len());

        for &entry_ptr in entries {
            if entry_ptr.is_null() {
                continue;
            }

            // SAFETY: 非空条目指针位于 `CredEnumerateW` 分配块内，在 `guard` 生命周期内有效。
            let credential = unsafe { &*entry_ptr };

            // 仅收集通用凭据条目，跳过同前缀的域凭据或证书凭据。
            if credential.Type != CRED_TYPE_GENERIC || credential.TargetName.is_null() {
                continue;
            }

            // SAFETY: `TargetName` 为 CredMan 返回的以 NUL 结尾的 UTF-16 指针。
            if let Some(target) = unsafe { decode_pwstr(credential.TargetName) } {
                targets.push(target);
            }
        }

        Ok(targets)
    }
}

/// 单个 `CREDENTIALW` 指针的 RAII 释放守卫。
struct CredGuard(*mut CREDENTIALW);

impl Drop for CredGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 指针由 `CredReadW` 分配，且仅在此处释放一次。
            unsafe {
                CredFree(self.0.cast::<c_void>());
            }
        }
    }
}

/// `CredEnumerateW` 指针数组的 RAII 释放守卫。
struct CredArrayGuard(*mut *mut CREDENTIALW);

impl Drop for CredArrayGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 指针由 `CredEnumerateW` 分配，且仅在此处释放一次。
            unsafe {
                CredFree(self.0.cast::<c_void>());
            }
        }
    }
}

/// 在不超出 Win32 `CRED_MAX_USERNAME_LENGTH`（513 码元含 NUL）时编码展示用 `UserName`；超限时省略以避免写入失败。
fn encode_optional_username(account: &str) -> Option<ZeroizingWideString> {
    let encoded = ZeroizingWideString::from_str_nul(account);

    if encoded.len() <= MAX_USERNAME_UTF16_LEN {
        Some(encoded)
    } else {
        None
    }
}

/// 将 Win32 返回的以 NUL 结尾的 UTF-16 宽字符串解码为 Rust `String`；空指针或非法代理对返回 `None`。
///
/// # Safety
/// 调用方必须保证非空指针指向由 CredMan 分配、以 `0u16` 结尾且在调用期间保持只读有效的宽字符串。
unsafe fn decode_pwstr(pointer: *const u16) -> Option<String> {
    if pointer.is_null() {
        return None;
    }

    let mut len = 0usize;
    let mut found_nul = false;

    // 按 `CRED_MAX_GENERIC_TARGET_NAME_LENGTH` 设界扫描 NUL 终止符，防止异常指针越界。
    while len < MAX_GENERIC_TARGET_NAME_UTF16_LEN {
        // SAFETY: 调用方保证指针在遇到终止 NUL 前持续可读。
        if unsafe { *pointer.add(len) } == 0 {
            found_nul = true;
            break;
        }

        len += 1;
    }

    if !found_nul {
        return None;
    }

    // SAFETY: `0..len` 范围内全部码元均已逐项验证可读且非零。
    let slice = unsafe { std::slice::from_raw_parts(pointer, len) };

    String::from_utf16(slice).ok()
}
