//! GPG 签名与验签回调包装逻辑，负责 loopback 模式下的口令中继交互。

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

use crate::client::relay_request;
use crate::modes::{configured_program, exec_program, require_session_env};

/// 读取 GPG 标准错误输出时的分片缓冲区大小（4 KiB）。
const STDERR_CHUNK_BYTES: usize = 4096;

/// 跨平台命令管道创建结果，包含父进程保留的写端与待继承给子进程的读端守卫。
struct CommandPipe {
    /// 供子进程 `--command-fd` 使用的只读句柄整数标识。
    child_fd_arg: String,

    /// 父进程向子进程发送口令的写入端；关闭后子进程会收到 EOF。
    writer: File,

    /// 子进程继承的读取端守卫，在 `spawn` 完成后于父进程侧立即释放。
    reader_guard: ChildReadGuard,
}

/// 平台相关的只读管道句柄类型，确保创建失败或派发结束后不发生描述符泄漏。
#[cfg(unix)]
type ChildReadGuard = std::os::fd::OwnedFd;

/// 平台相关的只读管道句柄类型，确保创建失败或派发结束后不发生句柄泄漏。
#[cfg(windows)]
type ChildReadGuard = std::os::windows::io::OwnedHandle;

/// 执行 `gpg` 回调：验签附加离线参数，签名附加 loopback 中继通道，其余调用原样透传。
pub(crate) fn run_gpg(args: &[OsString]) -> i32 {
    let program = configured_program("^gpg\\.(openpgp\\.)?program$", "gpg");

    if args.iter().any(|arg| arg == "--verify") {
        let mut verify_args = Vec::with_capacity(args.len() + 2);
        verify_args.push(OsString::from("--no-auto-key-retrieve"));
        verify_args.push(OsString::from("--no-auto-check-trustdb"));
        verify_args.extend(args.iter().cloned());

        return exec_program(&program, &verify_args, &[]);
    }

    if !args.iter().any(|arg| arg == "-bsau") {
        return exec_program(&program, args, &[]);
    }

    sign_with_relay(&program, args)
}

/// 通过 `--pinentry-mode loopback --command-fd` 代理 GPG 签名，并在需要口令时询问回调中继。
fn sign_with_relay(program: &OsStr, args: &[OsString]) -> i32 {
    let (session, operation) = match require_session_env() {
        Ok(env) => env,

        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let CommandPipe {
        child_fd_arg,
        writer,
        reader_guard,
    } = match create_command_pipe() {
        Ok(pipe) => pipe,

        Err(_) => {
            eprintln!("signing channel unavailable");
            return 1;
        }
    };

    let mut command = Command::new(program);

    command
        .env_remove("SPOOKY_CALLBACK_MODE")
        .arg("--pinentry-mode")
        .arg("loopback")
        .arg("--command-fd")
        .arg(&child_fd_arg)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(child) => child,

        Err(err) => {
            eprintln!("fatal: cannot exec '{}': {err}", program.to_string_lossy());
            return 127;
        }
    };

    // 子进程已继承读端，父进程必须立即关闭读端副本以确保写端关闭时子进程收到 EOF。
    drop(reader_guard);

    let mut cmd_writer = Some(writer);

    let Some(mut child_stderr) = child.stderr.take() else {
        eprintln!("signing channel unavailable");
        let _ = child.kill();
        let _ = child.wait();
        return 1;
    };

    forward_stderr_and_relay(&mut child_stderr, &mut cmd_writer, &session, &operation);

    drop(cmd_writer);

    match child.wait() {
        Ok(status) => exit_status_code(status),
        Err(_) => 1,
    }
}

/// 持续转发子进程标准错误到自身标准错误，并解析 `[GNUPG:]` 状态行按需提供签名口令。
fn forward_stderr_and_relay(
    child_stderr: &mut impl Read,
    cmd_writer: &mut Option<File>,
    session: &Path,
    operation: &str,
) {
    let mut pending = Vec::new();
    let mut hint = String::new();
    let mut chunk = [0u8; STDERR_CHUNK_BYTES];
    let mut stderr = std::io::stderr().lock();

    loop {
        let bytes_read = match child_stderr.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };

        let slice = &chunk[..bytes_read];
        let _ = stderr.write_all(slice);
        let _ = stderr.flush();

        if cmd_writer.is_none() {
            continue;
        }

        pending.extend_from_slice(slice);

        while let Some(newline_pos) = pending.iter().position(|&byte| byte == b'\n') {
            let line_bytes: Vec<u8> = pending.drain(..=newline_pos).collect();

            if cmd_writer.is_none() {
                pending.clear();
                break;
            }

            let trimmed = strip_line_ending(&line_bytes);
            let line_text = String::from_utf8_lossy(trimmed);

            handle_gnupg_line(&line_text, &mut hint, cmd_writer, session, operation);
        }
    }
}

/// 解析单行 `[GNUPG:]` 状态输出，维护 `USERID_HINT` 并在要求口令时经中继写入命令管道。
fn handle_gnupg_line(
    line_text: &str,
    hint: &mut String,
    cmd_writer: &mut Option<File>,
    session: &Path,
    operation: &str,
) {
    if let Some(rest) = line_text.strip_prefix("[GNUPG:] USERID_HINT ") {
        *hint = rest.to_owned();
        return;
    }

    if line_text.starts_with("[GNUPG:] GET_HIDDEN passphrase.enter") {
        let Some(writer) = cmd_writer.as_mut() else {
            return;
        };

        let response = relay_request(session, operation, "signing", Some(hint.clone()), None);

        match response {
            Ok(value) => {
                if writer.write_all(value.as_bytes()).is_err()
                    || writer.write_all(b"\n").is_err()
                    || writer.flush().is_err()
                {
                    *cmd_writer = None;
                }
            }

            Err(_) => {
                *cmd_writer = None;
            }
        }

        return;
    }

    // 签名不应再出现其余布尔确认或文本提问，直接关闭命令写端结束交互。
    if line_text.starts_with("[GNUPG:] GET_BOOL ") || line_text.starts_with("[GNUPG:] GET_LINE ") {
        *cmd_writer = None;
    }
}

/// 剥离行尾的 `\n` 及可选 `\r`。
fn strip_line_ending(line: &[u8]) -> &[u8] {
    let without_lf = line.strip_suffix(b"\n").unwrap_or(line);
    without_lf.strip_suffix(b"\r").unwrap_or(without_lf)
}

/// 在 Unix 上通过 `libc::pipe` 创建命令管道：写端设置 `FD_CLOEXEC`，读端清除 `FD_CLOEXEC` 以供继承。
#[cfg(unix)]
fn create_command_pipe() -> Result<CommandPipe, ()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let mut fds = [0 as libc::c_int; 2];

    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(());
    }

    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

    if unsafe { libc::fcntl(write_fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(());
    }

    if unsafe { libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFD, 0) } == -1 {
        return Err(());
    }

    let child_fd_arg = read_fd.as_raw_fd().to_string();

    Ok(CommandPipe {
        child_fd_arg,
        writer: File::from(write_fd),
        reader_guard: read_fd,
    })
}

/// 在 Windows 上通过 `CreatePipe` 创建可继承管道，并仅关闭写端继承权以保证子进程读取端可收到 EOF。
#[cfg(windows)]
fn create_command_pipe() -> Result<CommandPipe, ()> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Pipes::CreatePipe;

    let mut read_raw: HANDLE = std::ptr::null_mut();
    let mut write_raw: HANDLE = std::ptr::null_mut();

    let security = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };

    if unsafe {
        CreatePipe(
            &raw mut read_raw,
            &raw mut write_raw,
            &raw const security,
            0,
        )
    } == 0
    {
        return Err(());
    }

    let read_handle = unsafe { OwnedHandle::from_raw_handle(read_raw) };
    let write_handle = unsafe { OwnedHandle::from_raw_handle(write_raw) };

    if unsafe { SetHandleInformation(write_raw, HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(());
    }

    let child_fd_arg = (read_raw as usize).to_string();

    Ok(CommandPipe {
        child_fd_arg,
        writer: File::from(write_handle),
        reader_guard: read_handle,
    })
}

/// 将子进程退出状态映射为进程退出码；Unix 下被信号终止时返回 `128 + signal`。
fn exit_status_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }

    1
}
