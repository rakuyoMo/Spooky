//! Windows 平台控制台隐藏、Job Object 绑定与进程树清理映射。

use std::process::ExitStatus;
use std::time::Duration;

use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

use super::ProcessTerminationStatus;

/// 隐藏子进程控制台窗口并创建独立进程组，避免中断信号误伤宿主进程。
pub(crate) fn configure_command(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}

/// Windows Job Object 句柄封装，确保取消或异常退出时连同子进程树完整回收。
pub(crate) struct JobObject {
    /// 启用了随句柄关闭自动强杀限制的底层 Job Object 句柄。
    handle: HANDLE,
}

unsafe impl Send for JobObject {}
unsafe impl Sync for JobObject {}

impl JobObject {
    /// 创建配置好 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的匿名 Job Object。
    pub(crate) fn create() -> Option<Self> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };

        if handle.is_null() {
            tracing::warn!(target: "spooky.process", "创建 Windows Job Object 失败");
            return None;
        }

        let mut limits = unsafe { std::mem::zeroed::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let info_size =
            u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap_or(0);

        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast::<core::ffi::c_void>(),
                info_size,
            )
        };

        if configured == 0 {
            tracing::warn!(target: "spooky.process", "配置 Windows Job Object 退出限制失败");

            unsafe {
                CloseHandle(handle);
            }

            return None;
        }

        Some(Self { handle })
    }

    /// 将已启动的子进程绑定至当前 Job Object。
    pub(crate) fn assign(&self, child: &Child) {
        let Some(raw_handle) = child.raw_handle() else {
            return;
        };

        let assigned = unsafe { AssignProcessToJobObject(self.handle, raw_handle as HANDLE) };

        if assigned == 0 {
            tracing::warn!(target: "spooky.process", "绑定子进程到 Windows Job Object 失败");
        }
    }

    /// 终止当前 Job Object 内的全部进程与后代进程。
    pub(crate) fn terminate(&self) {
        let terminated = unsafe { TerminateJobObject(self.handle, 1) };

        if terminated == 0 {
            tracing::warn!(target: "spooky.process", "终止 Windows Job Object 失败");
        }
    }
}

impl Drop for JobObject {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// 通过 Job Object 与 `Child` 句柄终止并回收 Windows 子进程树。
pub(crate) async fn terminate_process_tree(
    child: Option<&mut Child>,
    job: Option<&JobObject>,
    _grace: Duration,
) {
    if let Some(job_object) = job {
        job_object.terminate();
    }

    if let Some(child_process) = child {
        let _ = child_process.kill().await;
        let _ = child_process.wait().await;
    }
}

/// 将 Windows `ExitStatus` 映射为跨平台进程终止状态。
pub(crate) fn termination_status(status: ExitStatus) -> ProcessTerminationStatus {
    ProcessTerminationStatus::Exited(status.code().unwrap_or(-1))
}
