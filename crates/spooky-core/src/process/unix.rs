//! 类 Unix 平台进程组会话隔离、进程树清理与退出状态映射。

use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout_at};

use super::ProcessTerminationStatus;

/// 发送 `SIGTERM` 后检测孙进程是否仍存活的轮询间隔。
const GRACE_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 发送 `SIGKILL` 后等待内核彻底回收进程组的轮询间隔。
const KILL_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// 发送 `SIGKILL` 后等待进程组清空的最长时限。
const KILL_REAP_TIMEOUT: Duration = Duration::from_millis(500);

/// 为子进程配置独立会话与进程组，重置信号掩码并对继承描述符设置 `FD_CLOEXEC`，
/// 避免信号阻塞或宿主无关描述符泄漏到子进程并确保取消时按 `-pid` 清理整棵进程树。
pub(crate) fn configure_command(cmd: &mut Command) {
    // 提前在父进程上下文计算文件描述符上限，确保 fork 后的 pre_exec 仅执行严格异步信号安全调用。
    let max_fd = resolve_max_fd();

    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }

            reset_signal_mask();
            mark_inherited_fds_cloexec(max_fd);

            Ok(())
        });
    }
}

/// 进程组兜底守卫，防止异步任务被提前丢弃时遗留孤儿进程组。
pub(crate) struct ProcessGroupGuard {
    /// 与子进程会话领头进程一致的进程组 ID。
    pid: libc::pid_t,

    /// 是否仍需要在析构时执行强制清理。
    active: bool,
}

impl ProcessGroupGuard {
    /// 为刚启动的子进程创建激活态进程组守卫。
    pub(crate) fn new(pid: libc::pid_t) -> Self {
        Self { pid, active: true }
    }

    /// 进程树已被显式回收后解除兜底强杀。
    pub(crate) fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.active && self.pid > 0 {
            unsafe {
                libc::kill(-self.pid, libc::SIGKILL);
            }
        }
    }
}

/// 先温和终止整个进程组并在宽限期到期后升级为 `SIGKILL` 彻底回收全部后代。
pub(crate) async fn terminate_process_tree(
    child: Option<&mut Child>,
    pid: libc::pid_t,
    grace: Duration,
) {
    if pid <= 0 {
        if let Some(child) = child {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }

        return;
    }

    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }

    let deadline = Instant::now() + grace;

    if let Some(child) = child
        && timeout_at(deadline, child.wait()).await.is_err()
    {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }

        let _ = child.wait().await;
        wait_until_process_group_reaped(pid).await;
        return;
    }

    while is_process_group_alive(pid) && Instant::now() < deadline {
        sleep(GRACE_POLL_INTERVAL).await;
    }

    if is_process_group_alive(pid) {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }

        wait_until_process_group_reaped(pid).await;
    }
}

/// 将 Unix `ExitStatus` 映射为跨平台进程终止状态。
pub(crate) fn termination_status(status: ExitStatus) -> ProcessTerminationStatus {
    if let Some(code) = status.code() {
        return ProcessTerminationStatus::Exited(code);
    }

    if let Some(signal) = status.signal() {
        return ProcessTerminationStatus::Signaled(signal);
    }

    ProcessTerminationStatus::Exited(-1)
}

/// 检查进程组内是否仍有活跃进程存在。
fn is_process_group_alive(pid: libc::pid_t) -> bool {
    unsafe { libc::kill(-pid, 0) == 0 }
}

/// 检查进程组是否已被内核彻底回收（返回 `ESRCH`）。
fn is_process_group_gone(pid: libc::pid_t) -> bool {
    let result = unsafe { libc::kill(-pid, 0) };

    if result == -1 {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    }

    false
}

/// 在 `SIGKILL` 之后短暂轮询直至整个进程组从内核进程表中消失。
async fn wait_until_process_group_reaped(pid: libc::pid_t) {
    let reap_deadline = Instant::now() + KILL_REAP_TIMEOUT;

    while !is_process_group_gone(pid) && Instant::now() < reap_deadline {
        sleep(KILL_POLL_INTERVAL).await;
    }
}

/// 在 `fork` 之后清空继承自宿主线程的阻塞信号掩码，确保 `SIGTERM` 等终止信号可正常送达子进程。
unsafe fn reset_signal_mask() {
    let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();

    unsafe {
        if libc::sigemptyset(empty.as_mut_ptr()) == 0 {
            libc::sigprocmask(libc::SIG_SETMASK, empty.as_ptr(), std::ptr::null_mut());
        }
    }
}

/// 查询父进程文件描述符软上限并收敛到安全巡检上限，供 `fork` 后按值捕获避免调用非信号安全的 `getrlimit`。
fn resolve_max_fd() -> libc::c_int {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();

    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) == 0 {
            let current = limit.assume_init().rlim_cur;

            if current == libc::RLIM_INFINITY {
                65_536
            } else {
                libc::c_int::try_from(current).unwrap_or(65_536).min(65_536)
            }
        } else {
            65_536
        }
    }
}

/// 在 `fork` 之后为标准输入输出之外的已打开描述符设置 `FD_CLOEXEC`，防止宿主描述符泄漏给子进程。
unsafe fn mark_inherited_fds_cloexec(max_fd: libc::c_int) {
    #[cfg(target_os = "macos")]
    unsafe {
        // 在子进程里取快照，覆盖其它线程直到 fork 前一刻打开的描述符。
        // Darwin 的 proc_pidinfo 直接进入内核，缓冲区放在栈上，避免在此处分配内存。
        let mut entries = [std::mem::MaybeUninit::<libc::proc_fdinfo>::uninit(); 1024];
        let capacity = std::mem::size_of_val(&entries) as libc::c_int;
        let bytes = libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDLISTFDS,
            0,
            entries.as_mut_ptr().cast(),
            capacity,
        );

        // 返回值恰好填满时无法区分完整列表与截断，和查询失败一样走逐个标记。
        if bytes > 0 && bytes < capacity && bytes % libc::PROC_PIDLISTFD_SIZE == 0 {
            let count = (bytes / libc::PROC_PIDLISTFD_SIZE) as usize;

            for entry in &entries[..count] {
                let fd = entry.assume_init_ref().proc_fd;

                if fd >= 3 {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }

            return;
        }
    }

    #[cfg(target_os = "linux")]
    unsafe {
        // Linux 5.9+ 优先通过 close_range 一次标记区间描述符，不支持或失败时回退到逐个 fcntl。
        if libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        ) == 0
        {
            return;
        }
    }

    for fd in 3..max_fd {
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
}
