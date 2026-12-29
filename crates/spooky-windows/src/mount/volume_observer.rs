//! Windows 系统卷挂载 / 卸载变更监听适配器（`VolumeObserverPort`）。
//!
//! Windows 仅向顶层窗口广播 `WM_DEVICECHANGE`（`HWND_MESSAGE` 无法收到广播），
//! 因此后台专用线程创建不可见的普通顶层窗口（`WS_OVERLAPPED`，不调用 `ShowWindow`），
//! 并在 `stop()` 与 `Drop` 时经 `PostMessageW(hwnd, WM_SPOOKY_STOP, 0, 0)` 幂等销毁窗口并回收线程。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use spooky_core::platform::{VolumeObserverPort, VolumeObserverToken};

/// Windows `WM_DEVICECHANGE` 设备到达广播码。
pub const DBT_DEVICEARRIVAL: usize = 0x8000;

/// Windows `WM_DEVICECHANGE` 设备移除完成广播码。
pub const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;

/// Windows `WM_DEVICECHANGE` 设备节点变更广播码（不携带卷广播头，用于显式过滤）。
pub const DBT_DEVNODES_CHANGED: usize = 0x0007;

/// Windows `DEV_BROADCAST_HDR::dbch_devicetype` 卷设备类型码（`DBT_DEVTYP_VOLUME`）。
pub const DBT_DEVTYP_VOLUME: u32 = 0x0000_0002;

/// Win32 `ERROR_INVALID_WINDOW_HANDLE` 错误码，表示目标窗口句柄已销毁。
pub(crate) const WIN32_ERROR_INVALID_WINDOW_HANDLE: u32 = 1400;

/// 与 Win32 `DEV_BROADCAST_HDR` 二进制布局一致的广播头结构。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DevBroadcastHdr {
    /// 广播结构体总字节大小（至少等于 `size_of::<DevBroadcastHdr>()`）。
    pub dbch_size: u32,

    /// 广播设备类型（卷事件为 `DBT_DEVTYP_VOLUME = 2`）。
    pub dbch_devicetype: u32,

    /// 系统保留字段。
    pub dbch_reserved: u32,
}

/// 判断 `WM_DEVICECHANGE` 的 `wParam` 与解析出的 `DEV_BROADCAST_HDR::dbch_devicetype` 是否属于卷到达或移除事件。
pub const fn should_notify_device_change(wparam: usize, device_type: Option<u32>) -> bool {
    matches!(wparam, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE)
        && matches!(device_type, Some(DBT_DEVTYP_VOLUME))
}

/// 综合判定一条 `WM_DEVICECHANGE` 消息是否应通知会话重查网络卷。
///
/// # Safety
/// 当 `wparam` 为 `DBT_DEVICEARRIVAL` 或 `DBT_DEVICEREMOVECOMPLETE` 且 `lparam != 0` 时，
/// 调用方须保证 `lparam` 指向至少 `size_of::<DevBroadcastHdr>()` 字节的可读内存。
#[cfg(any(windows, test))]
pub(crate) unsafe fn should_notify_device_change_message(wparam: usize, lparam: isize) -> bool {
    if !matches!(wparam, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) || lparam == 0 {
        return false;
    }

    // SAFETY: 调用方保证有效非空 `lparam` 指向可读的 `DEV_BROADCAST_HDR` 头部。
    let device_type = unsafe { read_device_broadcast_type(lparam) };
    should_notify_device_change(wparam, device_type)
}

/// 从非空 `lParam` 指针使用未对齐安全读取提取 `DEV_BROADCAST_HDR::dbch_devicetype`。
///
/// # Safety
/// 调用方须保证 `lparam == 0` 或其指向至少 `size_of::<DevBroadcastHdr>()` 字节的可读内存。
#[cfg(any(windows, test))]
pub(crate) unsafe fn read_device_broadcast_type(lparam: isize) -> Option<u32> {
    if lparam == 0 {
        return None;
    }

    // SAFETY: 遵循调用方指针有效性契约，使用 `read_unaligned` 避免对齐要求触发未定义行为。
    let header = unsafe { std::ptr::read_unaligned(lparam as *const DevBroadcastHdr) };

    if (header.dbch_size as usize) < std::mem::size_of::<DevBroadcastHdr>() {
        return None;
    }

    Some(header.dbch_devicetype)
}

/// 观察令牌与窗口消息回调之间共享的停止门控与 HWND 有效槽位。
///
/// `WM_NCDESTROY` 在窗口句柄归还 Windows 句柄池之前同步持锁将 `hwnd` 置为 `None`，
/// 保证 `stop()` 中的 `PostMessageW` 绝不会误投递给进程内复用了同一句柄值的新窗口。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct ObserverSharedState {
    /// 停止标志：成功投递停止消息或窗口销毁后置 `true`，阻止队列里残留消息继续回调。
    pub(crate) stopped: AtomicBool,

    /// 当前归本观察器独占的有效窗口句柄（已销毁后置为 `None`）。
    pub(crate) hwnd: Mutex<Option<isize>>,
}

/// 受互斥锁保护的共享门控与后台消息线程句柄。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct ActiveObserver {
    /// 共享的停止门控与 HWND 有效槽位。
    pub(crate) shared: Arc<ObserverSharedState>,

    /// 后台消息循环线程句柄。
    pub(crate) thread: JoinHandle<()>,
}

/// 使用可注入的消息投递函数执行安全停止流程：投递遇到非 `ERROR_INVALID_WINDOW_HANDLE` 错误时保留 `active` 句柄不提前丢弃。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn try_stop_active_observer<F>(
    active_slot: &Mutex<Option<ActiveObserver>>,
    post_stop: F,
) -> Result<(), u32>
where
    F: FnOnce(isize) -> Result<(), u32>,
{
    let taken = {
        let mut active_guard = active_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let Some(observer) = active_guard.as_ref() else {
            return Ok(());
        };

        // 先在持有 `hwnd` 锁期间完成异步停止消息投递，防止句柄在投递前被系统回收复用。
        let hwnd_guard = observer
            .shared
            .hwnd
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(raw_hwnd) = *hwnd_guard
            && let Err(code) = post_stop(raw_hwnd)
            && code != WIN32_ERROR_INVALID_WINDOW_HANDLE
        {
            // 投递失败且窗口仍有效时必须保留后台线程句柄与活跃状态，允许调用方或 `Drop` 后续重试。
            return Err(code);
        }

        drop(hwnd_guard);

        // 仅在停止消息已入队或窗口句柄确认已销毁后，置位停止门控并取出线程句柄。
        observer.shared.stopped.store(true, Ordering::Release);
        active_guard.take()
    };

    // 释放全部锁后再等待后台线程退出；在观察线程自身回调内调用时跳过 `join()` 避免自死锁。
    if let Some(ActiveObserver { thread, .. }) = taken
        && thread.thread().id() != std::thread::current().id()
    {
        let _ = thread.join();
    }

    Ok(())
}

/// 基于隐藏顶层消息窗口与 `WM_DEVICECHANGE` 的 Windows 卷变更观察器。
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsVolumeObserver;

impl WindowsVolumeObserver {
    /// 创建 Windows 系统卷挂载 / 卸载变更观察器实例。
    pub const fn new() -> Self {
        Self
    }
}

impl VolumeObserverPort for WindowsVolumeObserver {
    fn observe_volume_changes(
        &self,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn VolumeObserverToken> {
        #[cfg(windows)]
        {
            Box::new(windows_impl::start_observer_token(on_change))
        }

        #[cfg(not(windows))]
        {
            let _ = on_change;
            Box::new(non_windows_impl::StubVolumeObserverToken::new())
        }
    }
}

#[cfg(not(windows))]
mod non_windows_impl {
    use std::sync::atomic::{AtomicBool, Ordering};

    use spooky_core::platform::VolumeObserverToken;

    /// 非 Windows 平台占位观察令牌，保证跨平台编译与幂等停止语义一致。
    pub(super) struct StubVolumeObserverToken {
        /// 是否已停止。
        stopped: AtomicBool,
    }

    impl StubVolumeObserverToken {
        /// 创建处于活跃状态的占位令牌。
        pub(super) const fn new() -> Self {
            Self {
                stopped: AtomicBool::new(false),
            }
        }
    }

    impl VolumeObserverToken for StubVolumeObserverToken {
        fn stop(&self) {
            self.stopped.store(true, Ordering::Release);
        }
    }

    impl Drop for StubVolumeObserverToken {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(windows)]
pub(super) mod windows_impl {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex, OnceLock};

    use spooky_core::platform::VolumeObserverToken;
    use windows_sys::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
        GetMessageW, GetWindowLongPtrW, HCURSOR, HICON, IsWindow, MSG, PostMessageW,
        PostQuitMessage, SetWindowLongPtrW, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
        WM_DEVICECHANGE, WM_NCDESTROY, WNDPROC, WS_OVERLAPPED,
    };

    use super::{
        ActiveObserver, ObserverSharedState, should_notify_device_change_message,
        try_stop_active_observer,
    };

    /// 专用于停止隐藏消息窗口的自定义应用消息，避免与外部 `WM_CLOSE` 语义混淆。
    const WM_SPOOKY_STOP: u32 = WM_APP + 1;

    /// 与 Win32 `WNDCLASSEXW` 二进制布局一致的窗口类描述结构（避免额外依赖 `Win32_Graphics_Gdi` 特性）。
    #[repr(C)]
    struct RawWndClassExW {
        /// 结构体字节大小。
        cb_size: u32,

        /// 窗口类样式位。
        style: u32,

        /// 窗口消息回调过程。
        lpfn_wnd_proc: WNDPROC,

        /// 类附加字节数。
        cb_cls_extra: i32,

        /// 窗口实例附加字节数。
        cb_wnd_extra: i32,

        /// 所属模块句柄。
        h_instance: HINSTANCE,

        /// 大图标句柄。
        h_icon: HICON,

        /// 光标句柄。
        h_cursor: HCURSOR,

        /// 背景画刷句柄（隐藏窗口恒为空指针）。
        hbr_background: *mut core::ffi::c_void,

        /// 菜单资源名称指针。
        lpsz_menu_name: *const u16,

        /// 窗口类名称指针。
        lpsz_class_name: *const u16,

        /// 小图标句柄。
        h_icon_sm: HICON,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        /// 注册顶层隐藏消息窗口类。
        fn RegisterClassExW(lpwcx: *const RawWndClassExW) -> u16;
    }

    /// 进程级隐藏窗口类注册状态（仅注册一次，避免多实例并发注册 / 反注册竞争）。
    static WINDOW_CLASS_REGISTERED: OnceLock<Result<(), u32>> = OnceLock::new();

    /// 隐藏顶层消息窗口类名（UTF-16 含末尾 NUL）。
    const WINDOW_CLASS_NAME: &[u16] = &[
        b'S' as u16,
        b'p' as u16,
        b'o' as u16,
        b'o' as u16,
        b'k' as u16,
        b'y' as u16,
        b'V' as u16,
        b'o' as u16,
        b'l' as u16,
        b'u' as u16,
        b'm' as u16,
        b'e' as u16,
        b'O' as u16,
        b'b' as u16,
        b's' as u16,
        b'e' as u16,
        b'r' as u16,
        b'v' as u16,
        b'e' as u16,
        b'r' as u16,
        0,
    ];

    /// 存放在窗口 `GWLP_USERDATA` 中的回调上下文。
    struct WindowCallbackState {
        /// 卷变化通知回调。
        on_change: Arc<dyn Fn() + Send + Sync>,

        /// 共享的停止门控与 HWND 有效槽位。
        shared: Arc<ObserverSharedState>,
    }

    /// Windows 卷变更观察令牌，确保 `stop()` 与 `Drop` 均幂等、无死锁、零句柄泄漏且无 HWND 复用误关。
    pub(crate) struct WindowsVolumeObserverToken {
        /// 当前活跃的观察器状态；仅在确认停止消息送达或窗口已销毁后置为 `None`。
        active: Mutex<Option<ActiveObserver>>,
    }

    impl WindowsVolumeObserverToken {
        /// 测试辅助：返回当前底层窗口句柄原始值（已停止或窗口已销毁时为 `None`）。
        #[cfg(test)]
        pub(crate) fn raw_hwnd(&self) -> Option<HWND> {
            let shared = self
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .map(|observer| Arc::clone(&observer.shared))?;

            let hwnd = *shared
                .hwnd
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            hwnd.map(|value| value as HWND)
        }

        /// 尝试停止观察器并回收后台线程；若投递 `WM_SPOOKY_STOP` 遇到临时错误则保留句柄并返回错误码。
        pub(crate) fn try_stop(&self) -> Result<(), u32> {
            let outcome = try_stop_active_observer(&self.active, |raw_hwnd| {
                // SAFETY: `raw_hwnd` 仍归本观察器独占且尚未销毁；`PostMessageW` 非阻塞入队，不重入 `WndProc`。
                let posted = unsafe { PostMessageW(raw_hwnd as HWND, WM_SPOOKY_STOP, 0, 0) };

                if posted == 0 {
                    // SAFETY: 紧随失败的 Win32 调用读取当前线程错误码。
                    Err(unsafe { GetLastError() })
                } else {
                    Ok(())
                }
            });

            if let Err(code) = outcome {
                tracing::warn!(
                    target: "spooky.mount",
                    error_code = code,
                    "向 Windows 卷监听隐藏窗口投递停止消息失败"
                );
            }

            outcome
        }
    }

    impl VolumeObserverToken for WindowsVolumeObserverToken {
        fn stop(&self) {
            let _ = self.try_stop();
        }
    }

    impl Drop for WindowsVolumeObserverToken {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// 启动后台消息循环线程、创建隐藏顶层窗口并等待就绪后返回观察令牌。
    pub(crate) fn start_observer_token(
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> WindowsVolumeObserverToken {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<Arc<ObserverSharedState>, u32>>(1);

        let spawn_result = std::thread::Builder::new()
            .name("spooky-win-volume-observer".to_owned())
            .spawn(move || {
                run_message_loop(on_change, ready_tx);
            });

        let Ok(thread) = spawn_result else {
            tracing::warn!(
                target: "spooky.mount",
                "启动 Windows 卷监听后台线程失败"
            );

            return WindowsVolumeObserverToken {
                active: Mutex::new(None),
            };
        };

        match ready_rx.recv() {
            Ok(Ok(shared)) => WindowsVolumeObserverToken {
                active: Mutex::new(Some(ActiveObserver { shared, thread })),
            },

            Ok(Err(code)) => {
                tracing::warn!(
                    target: "spooky.mount",
                    error_code = code,
                    "创建 Windows 卷监听隐藏窗口失败"
                );

                let _ = thread.join();

                WindowsVolumeObserverToken {
                    active: Mutex::new(None),
                }
            }

            Err(_) => {
                let _ = thread.join();

                WindowsVolumeObserverToken {
                    active: Mutex::new(None),
                }
            }
        }
    }

    /// 后台线程入口：注册窗口类、创建不可见顶层窗口并持续派发消息直至收到 `WM_QUIT`。
    fn run_message_loop(
        on_change: Arc<dyn Fn() + Send + Sync>,
        ready_tx: mpsc::SyncSender<Result<Arc<ObserverSharedState>, u32>>,
    ) {
        let hinstance = current_module_instance();

        if let Err(code) = ensure_window_class_registered(hinstance) {
            let _ = ready_tx.send(Err(code));
            return;
        }

        // SAFETY: 类名与标题均以 NUL 结尾；父窗口传 `NULL` 以作为普通顶层窗口接收 `WM_DEVICECHANGE` 广播，
        // 且不带 `WS_VISIBLE`、不调用 `ShowWindow`，确保界面不可见。
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                WINDOW_CLASS_NAME.as_ptr(),
                WINDOW_CLASS_NAME.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };

        if hwnd.is_null() {
            let code = unsafe { GetLastError() };
            let _ = ready_tx.send(Err(code));
            return;
        }

        let shared = Arc::new(ObserverSharedState {
            stopped: AtomicBool::new(false),
            hwnd: Mutex::new(Some(hwnd as isize)),
        });

        // 仅在窗口成功创建后写入回调盒指针，确保 `WM_NCDESTROY` 恰好释放一次，零泄漏零双释。
        let callback_state = Box::into_raw(Box::new(WindowCallbackState {
            on_change,
            shared: Arc::clone(&shared),
        }));

        // SAFETY: `hwnd` 有效且尚未进入消息循环，当前线程独占此窗口实例。
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, callback_state as isize);
        }

        if ready_tx.send(Ok(shared)).is_err() {
            // 接收端已提前释放，立即销毁窗口并退出线程，避免后台线程永久停留在 `GetMessageW`。
            // SAFETY: 在窗口所属线程中销毁刚创建的 `hwnd`，同步触发 `WM_NCDESTROY` 回收回调内存。
            unsafe {
                DestroyWindow(hwnd);
            }

            return;
        }

        let mut msg = unsafe { std::mem::zeroed::<MSG>() };

        loop {
            // SAFETY: 读取当前线程消息队列中的下一条窗口消息。
            let status = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };

            if status <= 0 {
                break;
            }

            // SAFETY: 派发标准 Win32 消息到 `window_proc`。
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // 若消息循环异常退出而窗口仍存活，显式销毁窗口以触发 `WM_NCDESTROY` 释放句柄与回调内存。
        // SAFETY: 在窗口所属线程中检查并销毁同一线程创建的 `hwnd`。
        unsafe {
            if IsWindow(hwnd) != 0 {
                DestroyWindow(hwnd);
            }
        }
    }

    /// 进程内幂等注册隐藏窗口类。
    fn ensure_window_class_registered(hinstance: HINSTANCE) -> Result<(), u32> {
        *WINDOW_CLASS_REGISTERED.get_or_init(|| {
            let wc = RawWndClassExW {
                cb_size: u32::try_from(std::mem::size_of::<RawWndClassExW>()).unwrap_or(0),
                style: 0,
                lpfn_wnd_proc: Some(window_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinstance,
                h_icon: std::ptr::null_mut(),
                h_cursor: std::ptr::null_mut(),
                hbr_background: std::ptr::null_mut(),
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: WINDOW_CLASS_NAME.as_ptr(),
                h_icon_sm: std::ptr::null_mut(),
            };

            // SAFETY: `wc` 各字段已初始化且类名为静态 NUL 结尾宽字符串。
            let atom = unsafe { RegisterClassExW(&wc) };

            if atom != 0 {
                return Ok(());
            }

            let code = unsafe { GetLastError() };

            if code == ERROR_CLASS_ALREADY_EXISTS {
                Ok(())
            } else {
                Err(code)
            }
        })
    }

    /// 返回当前可执行模块的 `HINSTANCE`。
    fn current_module_instance() -> HINSTANCE {
        // SAFETY: 传空指针获取当前进程主模块句柄。
        unsafe { GetModuleHandleW(std::ptr::null()) }
    }

    /// 隐藏顶层窗口的消息处理回调：处理 `WM_DEVICECHANGE`、`WM_CLOSE`、`WM_DESTROY` 与 `WM_NCDESTROY`。
    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_DEVICECHANGE => {
                // SAFETY: Windows 仅在 `DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE` 且 `lParam != 0` 时传递有效 `DEV_BROADCAST_HDR` 指针。
                let should_notify = unsafe { should_notify_device_change_message(wparam, lparam) };

                if should_notify {
                    // SAFETY: `GWLP_USERDATA` 由本线程写入并在 `WM_NCDESTROY` 前保持有效。
                    let state_ptr = unsafe {
                        GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowCallbackState
                    };

                    let callback = if !state_ptr.is_null() {
                        // SAFETY: 指针在 `WM_NCDESTROY` 前有效；克隆完 `Arc` 即结束借用，避免回调期间悬留原始引用。
                        let state = unsafe { &*state_ptr };

                        if !state.shared.stopped.load(Ordering::Acquire) {
                            Some(Arc::clone(&state.on_change))
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    if let Some(callback) = callback {
                        let _ = catch_unwind(AssertUnwindSafe(move || callback()));
                    }
                }

                1
            }

            WM_SPOOKY_STOP | WM_CLOSE => {
                // SAFETY: 在窗口所属线程中响应停止或关闭请求并销毁窗口。
                unsafe {
                    DestroyWindow(hwnd);
                }

                0
            }

            WM_DESTROY => {
                // SAFETY: 通知当前线程的 `GetMessageW` 消息循环正常退出。
                unsafe {
                    PostQuitMessage(0);
                }

                0
            }

            WM_NCDESTROY => {
                // SAFETY: `WM_NCDESTROY` 是窗口收到的最后一条消息，先清零再释放盒内存，防止重复释放。
                let state_ptr = unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WindowCallbackState
                };

                if !state_ptr.is_null() {
                    // SAFETY: 在句柄归还系统池前同步撤销共享 `hwnd`，并用 `catch_unwind` 防止回调 `Drop` 跨 FFI unwind。
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        let boxed = unsafe { Box::from_raw(state_ptr) };
                        boxed.shared.stopped.store(true, Ordering::Release);

                        *boxed
                            .shared
                            .hwnd
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;

                        drop(boxed);
                    }));
                }

                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}
