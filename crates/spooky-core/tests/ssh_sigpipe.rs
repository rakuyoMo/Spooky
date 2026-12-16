//! 在独立测试进程中检测 SSH 管道写入向宿主发送的信号。

#![cfg(target_os = "macos")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use spooky_core::process::{
    DEFAULT_STDERR_LIMIT, DEFAULT_STDOUT_LIMIT, OutputMode, ProcessEnvironment,
};
use spooky_core::runtime::{CancelToken, runtime};
use spooky_core::ssh::{ChannelError, SshChannel, SshChannelSpawn, SshStdin};

/// 写任务运行在 Tokio 工作线程上，测试线程在通道回收后检查信号。
static RECEIVED_SIGPIPE: AtomicBool = AtomicBool::new(false);

/// 信号处理器只做原子标记，让测试进程能在断管后正常清理子进程。
extern "C" fn record_sigpipe(_: libc::c_int) {
    RECEIVED_SIGPIPE.store(true, Ordering::Relaxed);
}

/// SSH 关闭标准输入后，首帧写入失败应返回未执行并回收通道。
#[test]
fn closed_ssh_stdin_returns_not_executed() {
    // Rust 可执行文件默认忽略 SIGPIPE，单看写入错误会漏掉 Swift 宿主可能收到的信号。
    let handler = record_sigpipe as *const () as libc::sighandler_t;
    let previous = unsafe { libc::signal(libc::SIGPIPE, handler) };
    assert_ne!(previous, libc::SIG_ERR);

    runtime().block_on(async {
        // 先关读端再发送 READY，保持输出端打开，确保写入失败先于通道退出。
        let script = r#"
            close STDIN or die;
            syswrite STDOUT, pack("NCNC", 6, 0, 3, 0) or die;

            POSIX::pause();
        "#;

        let channel = SshChannel::spawn(SshChannelSpawn {
            executable: "/usr/bin/perl".to_owned(),
            arguments: vec!["-MPOSIX".to_owned(), "-e".to_owned(), script.to_owned()],
            environment: ProcessEnvironment::default(),
            initial_raw_stdin: None,
            has_preamble: false,
            preamble_arguments: Vec::new(),
            callback_core: None,
            readiness_timeout: Duration::from_secs(5),
            cancellation_grace: Duration::from_millis(200),
            on_disconnect: None,
        });

        assert!(channel.wait_until_ready().await);

        // 首帧未送达，调用方必须能将这次请求与执行中断线区分开。
        let arguments = ["inspect".to_owned(), "/tmp".to_owned()];
        let execution = channel
            .execute(
                &arguments,
                SshStdin::None,
                &arguments,
                OutputMode::Buffered,
                DEFAULT_STDOUT_LIMIT,
                DEFAULT_STDERR_LIMIT,
                None,
                CancelToken::new(),
            )
            .await;

        channel.close_and_wait().await;
        assert!(matches!(execution.result, Err(ChannelError::NotExecuted)));
    });

    // 通道只能改变自身管道的行为，宿主的信号处理器必须保留。
    let installed = unsafe { libc::signal(libc::SIGPIPE, previous) };
    assert_eq!(installed, handler);
    assert!(!RECEIVED_SIGPIPE.load(Ordering::Relaxed));
}
