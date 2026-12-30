//! 本机进程标准输入准备模块，使用隔离临时文件消除大输入管道阻塞与 `SIGPIPE`。

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Stdio;

use crate::foundation::random_bytes;

use super::ProcessStdin;

/// 已准备就绪、可直接交给 `Command::stdin` 的标准输入句柄封装。
pub(crate) struct PreparedStdin {
    /// 供子进程继承的标准输入描述符或句柄。
    stdio: Stdio,
}

impl PreparedStdin {
    /// 取出内部 `Stdio` 句柄以配置子进程命令。
    pub(crate) fn into_stdio(self) -> Stdio {
        self.stdio
    }
}

/// 根据请求输入类型准备子进程标准输入。
pub(crate) fn prepare_stdin(stdin: &ProcessStdin) -> std::io::Result<PreparedStdin> {
    match stdin {
        ProcessStdin::None => Ok(PreparedStdin {
            stdio: Stdio::null(),
        }),

        ProcessStdin::Bytes(data) if data.is_empty() => Ok(PreparedStdin {
            stdio: Stdio::null(),
        }),

        ProcessStdin::Bytes(data) => prepare_bytes_stdin(data),

        ProcessStdin::FilePath(path) => {
            let file = File::open(path)?;

            Ok(PreparedStdin {
                stdio: Stdio::from(file),
            })
        }

        ProcessStdin::PipedSecret(secret) if secret.is_empty() => Ok(PreparedStdin {
            stdio: Stdio::null(),
        }),

        // 敏感输入仅通过匿名内存管道送入子进程，绝不落盘。
        ProcessStdin::PipedSecret(_) => Ok(PreparedStdin {
            stdio: Stdio::piped(),
        }),
    }
}

/// 将非空字节数据写入仅当前用户可读写的一次性临时文件并复位读取偏移。
fn prepare_bytes_stdin(data: &[u8]) -> std::io::Result<PreparedStdin> {
    let mut file = create_isolated_temp_file()?;

    file.write_all(data)?;
    file.seek(SeekFrom::Start(0))?;

    Ok(PreparedStdin {
        stdio: Stdio::from(file),
    })
}

/// 生成唯一的随机临时文件路径。
fn unique_temp_input_path() -> std::io::Result<PathBuf> {
    let bytes = random_bytes(16).map_err(std::io::Error::other)?;
    let mut name = String::with_capacity("spooky-input-".len() + bytes.len() * 2);

    name.push_str("spooky-input-");

    for byte in bytes {
        let _ = write!(name, "{byte:02x}");
    }

    Ok(std::env::temp_dir().join(name))
}

/// 创建仅当前用户可访问的匿名化临时文件，确保无论正常退出还是异常中止都不残留文件。
#[cfg(unix)]
fn create_isolated_temp_file() -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    let path = unique_temp_input_path()?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;

    // 打开句柄后立即移除目录项，子进程仍可通过已打开的文件描述符读取直至关闭。
    std::fs::remove_file(&path)?;

    Ok(file)
}

/// 创建带 `FILE_FLAG_DELETE_ON_CLOSE` 标志的临时文件，所有句柄关闭后由 Windows 内核回收。
#[cfg(windows)]
fn create_isolated_temp_file() -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    /// 允许子进程继承与并发读写的共享标志（对应 `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`）。
    const SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;

    /// 关闭最后一个句柄时由内核自动删除文件（对应 `FILE_FLAG_DELETE_ON_CLOSE`）。
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;

    let path = unique_temp_input_path()?;

    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(SHARE_ALL)
        .custom_flags(DELETE_ON_CLOSE)
        .open(&path)
}
