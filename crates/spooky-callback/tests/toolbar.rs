//! `spooky-callback` 工具栏命令模式（`spooky` / `toolbar`）端到端集成测试。

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::Deserialize;
use spooky_core::callback::constant_time_eq;
use spooky_core::platform::{
    SCRIPT_COMMAND_USAGE, ScriptCallbackCommand, ScriptDiffViewAction, ScriptSidebarAction,
};

/// 编译期注入的 `spooky-callback` 原生可执行文件路径。
const CALLBACK_BIN: &str = env!("CARGO_BIN_EXE_spooky-callback");

/// 生成隔离临时测试目录的递增序号。
static TOOLBAR_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// 工具栏回调服务端解析单行 JSON 请求所用的线缆信封。
#[derive(Debug, Deserialize)]
struct ReceivedToolbarRequest {
    /// 256 位十六进制随机会话令牌。
    token: String,

    /// 一次性防重放请求标识。
    id: String,

    /// 与 `ScriptCallbackCommand` 线格式一致的回调载荷。
    payload: ScriptCallbackCommand,
}

/// 测试用临时目录守卫，析构时自动清理目录树。
struct TempDirGuard {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDirGuard {
    /// 创建带 `0700` 权限的隔离测试临时目录。
    fn new(label: &str) -> Self {
        let seq = TOOLBAR_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();

        let base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);

        let path = base.join(format!("spooky-cb-toolbar-{label}-{pid}-{seq}"));
        fs::create_dir_all(&path).expect("create toolbar test temp dir");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("set 0700 permissions on temp dir");
        }

        Self { path }
    }

    /// 在当前临时目录下写入受保护的 `session.json` 文件。
    fn write_session_json(&self, port: u16, token: &str) -> PathBuf {
        let session_file = self.path.join("session.json");
        let payload = format!(r#"{{"port":{port},"token":"{token}"}}"#);
        fs::write(&session_file, payload).expect("write session.json");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&session_file, fs::Permissions::from_mode(0o600))
                .expect("set 0600 permissions on session.json");
        }

        session_file
    }

    /// 在当前临时目录下创建 `bin/spooky`（或 Windows 上的 `bin/spooky.exe`）可执行入口。
    fn create_spooky_entry(&self) -> PathBuf {
        let bin_dir = self.path.join("bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o700))
                .expect("set 0700 on bin dir");
        }

        let name = if cfg!(windows) {
            "spooky.exe"
        } else {
            "spooky"
        };

        let target = bin_dir.join(name);

        if fs::hard_link(CALLBACK_BIN, &target).is_err() {
            fs::copy(CALLBACK_BIN, &target).expect("copy spooky-callback as spooky");

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                fs::set_permissions(&target, fs::Permissions::from_mode(0o700))
                    .expect("set 0700 on copied spooky");
            }
        }

        target
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 轻量同步回环服务端，用于确定性验收 `spooky-callback` 工具栏模式发出的请求并回复确认或拒绝。
struct StubToolbarServer {
    /// 绑定的本地回环端口。
    port: u16,

    /// 已按到达顺序接收的合法指令列表。
    received: Arc<Mutex<Vec<ScriptCallbackCommand>>>,

    /// 已见过的请求标识集合（用于断言客户端不重复发送相同 `id`）。
    seen_ids: Arc<Mutex<HashSet<String>>>,

    /// 服务端退出标记。
    stopped: Arc<AtomicBool>,

    /// 后台接受线程句柄。
    thread: Option<thread::JoinHandle<()>>,
}

impl StubToolbarServer {
    /// 启动回环测试服务端；`accept_all` 为 `false` 时始终回复 `{"accepted":false}`。
    fn start(token: String, accept_all: bool) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback server");
        let port = listener.local_addr().expect("read bound addr").port();

        let received = Arc::new(Mutex::new(Vec::new()));
        let seen_ids = Arc::new(Mutex::new(HashSet::new()));
        let stopped = Arc::new(AtomicBool::new(false));

        let expected_token = token;
        let received_clone = Arc::clone(&received);
        let seen_ids_clone = Arc::clone(&seen_ids);
        let stopped_clone = Arc::clone(&stopped);

        let handle = thread::spawn(move || {
            for incoming in listener.incoming() {
                if stopped_clone.load(Ordering::Acquire) {
                    break;
                }

                let Ok(mut stream) = incoming else {
                    break;
                };

                let mut line = String::new();

                let read_ok = {
                    let mut reader = BufReader::new(&stream);
                    reader.read_line(&mut line).is_ok()
                };

                if !read_ok || line.is_empty() {
                    let _ = stream.write_all(b"{\"accepted\":false}\n");
                    continue;
                }

                let parsed = serde_json::from_str::<ReceivedToolbarRequest>(line.trim_end());

                let accepted = match parsed {
                    Ok(req)
                        if accept_all
                            && constant_time_eq(
                                expected_token.as_bytes(),
                                req.token.as_bytes(),
                            )
                            && !req.id.is_empty() =>
                    {
                        let mut ids = seen_ids_clone.lock().expect("seen ids lock");

                        if ids.insert(req.id) {
                            received_clone
                                .lock()
                                .expect("received commands lock")
                                .push(req.payload);

                            true
                        } else {
                            false
                        }
                    }

                    _ => false,
                };

                let reply = if accepted {
                    "{\"accepted\":true}\n"
                } else {
                    "{\"accepted\":false}\n"
                };

                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });

        Self {
            port,
            received,
            seen_ids,
            stopped,
            thread: Some(handle),
        }
    }

    /// 返回当前已记录的指令列表快照。
    fn received_commands(&self) -> Vec<ScriptCallbackCommand> {
        self.received.lock().expect("received lock").clone()
    }

    /// 返回当前已记录的唯一请求标识数量。
    fn unique_id_count(&self) -> usize {
        self.seen_ids.lock().expect("seen ids lock").len()
    }
}

impl Drop for StubToolbarServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);

        // 仅当回环唤醒连接成功送达时再等待后台线程退出，防止受限沙盒禁止回环连接导致析构挂起。
        if std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).is_ok()
            && let Some(handle) = self.thread.take()
        {
            let _ = handle.join();
        }
    }
}

#[test]
fn toolbar_mode_delivers_all_four_commands_in_order_across_all_invocation_forms() {
    let token = "0123456789abcdef".repeat(4);
    let server = StubToolbarServer::start(token.clone(), true);

    let session_dir = TempDirGuard::new("valid-roundtrip");
    session_dir.write_session_json(server.port, &token);

    let spooky_bin = session_dir.create_spooky_entry();

    // 1. 通过 `bin/spooky(.exe)` 依次发送 4 类命令（含空格、引号、中文、换行符）。
    let calls: &[&[&str]] = &[
        &["notify", "构建完成 \"v1.8\"", "全部测试通过\n耗时 3 秒"],
        &["notify", "纯标题通知"],
        &[
            "dialog",
            "发布确认",
            "准备推送 'main' 分支",
            "包含 2 个提交\n无冲突",
        ],
        &["dialog", "仅标题对话框"],
        &["diff-view", "side-by-side"],
        &["diff-view", "unified"],
        &["diff-view", "toggle"],
        &["sidebar", "toggle-visibility"],
        &["sidebar", "fixed"],
        &["sidebar", "floating"],
        &["sidebar", "toggle"],
        &["sidebar", "show"],
        &["sidebar", "hide"],
    ];

    for args in calls {
        let output = Command::new(&spooky_bin)
            .args(*args)
            .env("SPOOKY_TOOLBAR_SESSION_DIR", &session_dir.path)
            .env_remove("SPOOKY_CALLBACK_SESSION_DIR")
            .env_remove("SPOOKY_CALLBACK_MODE")
            .stdin(Stdio::null())
            .output()
            .expect("spawn bin/spooky");

        assert!(
            output.status.success(),
            "spooky {args:?} failed with status {:?}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // 2. 通过 `SPOOKY_CALLBACK_MODE=toolbar` 与回退环境变量 `SPOOKY_CALLBACK_SESSION_DIR` 发送。
    let env_mode_output = Command::new(CALLBACK_BIN)
        .args(["notify", "环境模式", "回退会话目录"])
        .env("SPOOKY_CALLBACK_MODE", "toolbar")
        .env_remove("SPOOKY_TOOLBAR_SESSION_DIR")
        .env("SPOOKY_CALLBACK_SESSION_DIR", &session_dir.path)
        .stdin(Stdio::null())
        .output()
        .expect("spawn SPOOKY_CALLBACK_MODE=toolbar");

    assert!(env_mode_output.status.success());

    // 3. 通过 `toolbar` 子命令发送，并验证 `SPOOKY_TOOLBAR_SESSION_DIR` 优先于无效的 `SPOOKY_CALLBACK_SESSION_DIR`。
    let subcmd_output = Command::new(CALLBACK_BIN)
        .args(["toolbar", "dialog", "子命令标题", "说明"])
        .env_remove("SPOOKY_CALLBACK_MODE")
        .env("SPOOKY_TOOLBAR_SESSION_DIR", &session_dir.path)
        .env("SPOOKY_CALLBACK_SESSION_DIR", "/nonexistent/spooky-session")
        .stdin(Stdio::null())
        .output()
        .expect("spawn toolbar subcommand");

    assert!(subcmd_output.status.success());

    let expected = vec![
        ScriptCallbackCommand::Notify {
            title: "构建完成 \"v1.8\"".to_owned(),
            body: "全部测试通过\n耗时 3 秒".to_owned(),
        },
        ScriptCallbackCommand::Notify {
            title: "纯标题通知".to_owned(),
            body: String::new(),
        },
        ScriptCallbackCommand::Dialog {
            title: "发布确认".to_owned(),
            message: "准备推送 'main' 分支".to_owned(),
            content: "包含 2 个提交\n无冲突".to_owned(),
        },
        ScriptCallbackCommand::Dialog {
            title: "仅标题对话框".to_owned(),
            message: String::new(),
            content: String::new(),
        },
        ScriptCallbackCommand::DiffView {
            action: ScriptDiffViewAction::SideBySide,
        },
        ScriptCallbackCommand::DiffView {
            action: ScriptDiffViewAction::Unified,
        },
        ScriptCallbackCommand::DiffView {
            action: ScriptDiffViewAction::Toggle,
        },
        ScriptCallbackCommand::Sidebar {
            action: ScriptSidebarAction::ToggleVisibility,
        },
        ScriptCallbackCommand::Sidebar {
            action: ScriptSidebarAction::Fixed,
        },
        ScriptCallbackCommand::Sidebar {
            action: ScriptSidebarAction::Floating,
        },
        ScriptCallbackCommand::Sidebar {
            action: ScriptSidebarAction::Toggle,
        },
        ScriptCallbackCommand::Sidebar {
            action: ScriptSidebarAction::Show,
        },
        ScriptCallbackCommand::Sidebar {
            action: ScriptSidebarAction::Hide,
        },
        ScriptCallbackCommand::Notify {
            title: "环境模式".to_owned(),
            body: "回退会话目录".to_owned(),
        },
        ScriptCallbackCommand::Dialog {
            title: "子命令标题".to_owned(),
            message: "说明".to_owned(),
            content: String::new(),
        },
    ];

    assert_eq!(server.received_commands(), expected);
    assert_eq!(server.unique_id_count(), expected.len());
}

#[test]
fn toolbar_mode_rejects_invalid_arguments_with_exit_code_2_and_exact_usage() {
    let session_dir = TempDirGuard::new("invalid-args");
    let spooky_bin = session_dir.create_spooky_entry();
    let expected_stderr = format!("{SCRIPT_COMMAND_USAGE}\n");

    let invalid_cases: &[&[&str]] = &[
        &[],
        &["unknown"],
        &["notify"],
        &["notify", ""],
        &["notify", "a", "b", "c"],
        &["dialog"],
        &["dialog", ""],
        &["dialog", "a", "b", "c", "d"],
        &["diff-view"],
        &["diff-view", "split"],
        &["diff-view", "unified", "extra"],
        &["sidebar"],
        &["sidebar", "open"],
        &["sidebar", "fixed", "extra"],
    ];

    for args in invalid_cases {
        let output = Command::new(&spooky_bin)
            .args(*args)
            .env_remove("SPOOKY_TOOLBAR_SESSION_DIR")
            .env_remove("SPOOKY_CALLBACK_SESSION_DIR")
            .stdin(Stdio::null())
            .output()
            .expect("spawn spooky with invalid args");

        assert_eq!(
            output.status.code(),
            Some(2),
            "expected exit code 2 for args={args:?}"
        );

        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected_stderr,
            "usage mismatch for args={args:?}"
        );
    }

    // Unix 下非法非 UTF-8 参数同样必须返回退出码 2 与标准用法说明。
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let output = Command::new(&spooky_bin)
            .arg("notify")
            .arg(OsString::from_vec(vec![0xFF, 0xFE]))
            .stdin(Stdio::null())
            .output()
            .expect("spawn spooky with non-utf8 arg");

        assert_eq!(output.status.code(), Some(2));
        assert_eq!(String::from_utf8_lossy(&output.stderr), expected_stderr);
    }
}

#[test]
fn toolbar_mode_exits_with_code_1_on_missing_session_refusal_or_insecure_permissions() {
    let token = "fedcba9876543210".repeat(4);
    let rejecting_server = StubToolbarServer::start(token.clone(), false);

    let session_dir = TempDirGuard::new("failure-paths");
    let session_file = session_dir.write_session_json(rejecting_server.port, &token);
    let spooky_bin = session_dir.create_spooky_entry();

    // 1. 缺失会话目录环境变量。
    let missing_env = Command::new(&spooky_bin)
        .args(["notify", "Title"])
        .env_remove("SPOOKY_TOOLBAR_SESSION_DIR")
        .env_remove("SPOOKY_CALLBACK_SESSION_DIR")
        .stdin(Stdio::null())
        .output()
        .expect("spawn without session env");

    assert_eq!(missing_env.status.code(), Some(1));
    assert!(!missing_env.stderr.is_empty());

    // 2. 服务端拒绝请求（`{"accepted":false}`）。
    let refused = Command::new(&spooky_bin)
        .args(["notify", "Title"])
        .env("SPOOKY_TOOLBAR_SESSION_DIR", &session_dir.path)
        .stdin(Stdio::null())
        .output()
        .expect("spawn against rejecting server");

    assert_eq!(refused.status.code(), Some(1));
    assert!(!refused.stderr.is_empty());

    // 3. Unix 下 `session.json` 权限过宽（`0644`）时客户端必须拒绝加载并返回 `1`。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&session_file, fs::Permissions::from_mode(0o644))
            .expect("widen session.json permissions");

        let insecure = Command::new(&spooky_bin)
            .args(["notify", "Title"])
            .env("SPOOKY_TOOLBAR_SESSION_DIR", &session_dir.path)
            .stdin(Stdio::null())
            .output()
            .expect("spawn with insecure session.json");

        assert_eq!(insecure.status.code(), Some(1));
    }

    let _ = session_file;
}
