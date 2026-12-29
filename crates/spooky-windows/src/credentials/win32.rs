//! Win32 Credential Manager（`advapi32.dll`）底层后端与跨进程命名互斥锁实现。

use std::ffi::c_void;
use std::ptr;

use spooky_core::platform::SecretStoreError;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NOT_FOUND, FILETIME, GetLastError, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW,
    CredEnumerateW, CredFree, CredReadW, CredWriteW,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject,
};

use super::encoding::{
    MAX_GENERIC_TARGET_NAME_UTF16_LEN, MAX_USERNAME_UTF16_LEN, ZeroizingBytes, ZeroizingWideString,
    cross_process_mutex_name, zeroize_raw_bytes,
};
use super::{CredentialBackend, CrossProcessLockGuard};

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
    fn acquire_cross_process_lock(
        &self,
        namespace_prefix: &str,
    ) -> Result<CrossProcessLockGuard, SecretStoreError> {
        let mutex_name = cross_process_mutex_name(namespace_prefix);
        let guard = NamedMutexGuard::acquire(&mutex_name)?;

        Ok(CrossProcessLockGuard::from_guard(guard))
    }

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

        // 立即装入 RAII 守卫，确保后续任何分支或提前返回都会先擦零明文再调用 `CredFree` 释放系统内存。
        let guard = CredReadGuard(raw_credential);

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

        let total = usize::try_from(count).unwrap_or(0);

        // 立即装入 RAII 守卫并记录条目数，确保析构时逐条擦零所有 `CredentialBlob` 后再释放整块系统内存。
        let guard = CredEnumerateGuard {
            ptr: raw_credentials,
            count: total,
        };

        if total == 0 || guard.ptr.is_null() {
            return Ok(Vec::new());
        }

        // SAFETY: `CredEnumerateW` 保证返回 `count` 个指针槽位，在 `guard` 释放前有效。
        let entries = unsafe { std::slice::from_raw_parts(guard.ptr, total) };
        let mut targets = Vec::with_capacity(entries.len());

        for &entry_ptr in entries {
            if entry_ptr.is_null() {
                continue;
            }

            // SAFETY: 非空条目指针位于 `CredEnumerateW` 分配块内，在 `guard` 生命周期内有效。
            let credential = unsafe { &*entry_ptr };

            // 仅收集通用凭据条目的 `TargetName`，绝不读取或复制不需要的 `CredentialBlob` 明文。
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

/// 单个 `CREDENTIALW` 指针的 RAII 守卫：析构时先强制擦零 `CredentialBlob`，再调用 `CredFree`。
struct CredReadGuard(*mut CREDENTIALW);

impl Drop for CredReadGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 指针由 `CredReadW` 分配，在释放前对其明文缓冲区逐字节易失擦零。
            unsafe {
                zeroize_credential_blob(self.0);
                CredFree(self.0.cast::<c_void>());
            }
        }
    }
}

/// `CredEnumerateW` 指针数组的 RAII 守卫：析构时遍历全部条目擦零 `CredentialBlob`，再调用 `CredFree`。
struct CredEnumerateGuard {
    /// `CredEnumerateW` 分配的 `CREDENTIALW` 指针数组首地址。
    ptr: *mut *mut CREDENTIALW,

    /// 指针数组的有效条目总数。
    count: usize,
}

impl Drop for CredEnumerateGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: 指针数组由 `CredEnumerateW` 分配并包含 `self.count` 项，在 `CredFree` 前逐条擦零明文。
            unsafe {
                for index in 0..self.count {
                    let entry_ptr = *self.ptr.add(index);
                    zeroize_credential_blob(entry_ptr);
                }

                CredFree(self.ptr.cast::<c_void>());
            }
        }
    }
}

/// 尚未获取所有权的 Win32 句柄临时守卫，防止等待互斥锁失败时泄漏内核句柄。
struct PendingHandleGuard {
    /// 已创建的 Win32 内核句柄。
    handle: HANDLE,
}

impl PendingHandleGuard {
    /// 转移句柄所有权并解除自动关闭。
    fn take(mut self) -> HANDLE {
        let handle = self.handle;
        self.handle = ptr::null_mut();
        handle
    }
}

impl Drop for PendingHandleGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: 句柄尚未被转移，仅在此处关闭一次。
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

/// Windows 跨进程命名内核互斥锁 RAII 守卫；持有 `!Send` 句柄确保在加锁同一线程调用 `ReleaseMutex`。
struct NamedMutexGuard {
    /// 当前线程已占有所有权的命名互斥锁句柄。
    handle: HANDLE,
}

impl NamedMutexGuard {
    /// 打开或创建命名互斥锁并阻塞等待获取所有权（同时接受正常获取与崩溃恢复的 `WAIT_ABANDONED`）。
    fn acquire(name: &str) -> Result<Self, SecretStoreError> {
        let wide_name = ZeroizingWideString::from_str_nul(name);

        // SAFETY: `wide_name` 为以 NUL 结尾的有效 UTF-16 指针，默认安全属性创建当前登录会话互斥锁。
        let raw_handle = unsafe { CreateMutexW(ptr::null(), 0, wide_name.as_ptr()) };

        if raw_handle.is_null() {
            // SAFETY: Win32 调用失败后立即在同线程读取最后错误码。
            let code = unsafe { GetLastError() };
            return Err(SecretStoreError::Exit(code as i32));
        }

        let pending = PendingHandleGuard { handle: raw_handle };

        // SAFETY: `pending.handle` 为有效的互斥锁内核句柄。
        let wait_result = unsafe { WaitForSingleObject(pending.handle, INFINITE) };

        if wait_result == WAIT_OBJECT_0 || wait_result == WAIT_ABANDONED {
            return Ok(Self {
                handle: pending.take(),
            });
        }

        // SAFETY: `WaitForSingleObject` 失败后立即读取最后错误码；`pending` 离开作用域时自动关闭句柄。
        let code = unsafe { GetLastError() };
        Err(SecretStoreError::Exit(code as i32))
    }
}

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: 当前线程确切持有该互斥锁所有权，先释放锁再关闭内核句柄。
            unsafe {
                ReleaseMutex(self.handle);
                CloseHandle(self.handle);
            }
        }
    }
}

/// 对单个非空 `CREDENTIALW` 结构体中的 `CredentialBlob` 缓冲区执行强制易失擦零。
///
/// # Safety
/// 当 `credential` 非空时，调用方必须保证其指向有效且尚未释放的 `CREDENTIALW`，
/// 且其 `(CredentialBlob, CredentialBlobSize)` 描述一段可写缓冲区。
unsafe fn zeroize_credential_blob(credential: *mut CREDENTIALW) {
    if credential.is_null() {
        return;
    }

    // SAFETY: 调用方保证 `credential` 指向有效的未释放结构体。
    let blob = unsafe { (*credential).CredentialBlob };
    let blob_len = usize::try_from(unsafe { (*credential).CredentialBlobSize }).unwrap_or(0);

    // SAFETY: `CredentialBlob` 在 `CredFree` 前属于当前调用独占的可写系统堆内存。
    unsafe {
        zeroize_raw_bytes(blob, blob_len);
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
