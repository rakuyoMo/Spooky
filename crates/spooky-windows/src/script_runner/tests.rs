//! `WindowsScriptRunner` 解释器路由、64 KiB UTF-8 尾部缓冲、安全回环回调服务端与端到端集成测试。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex, OnceLock};

use spooky_core::engine::wire::EngineRepositoryLocation;
use spooky_core::platform::{
    SCRIPT_COMMAND_USAGE, ScriptCallbackCommand, ScriptDiffViewAction, ScriptExecutionRequest,
    ScriptRunnerError, ScriptRunnerPort, ScriptSidebarAction,
};
use spooky_core::process::ProcessOutputSink;
use spooky_core::process::platform::TargetPlatform;
use spooky_core::runtime::CancelToken;

use super::interpreter::{
    CMD_INTERNAL_QUOTE_ENV, CMD_INTERNAL_SCRIPT_ENV, InterpreterSearchContext,
    POWERSHELL_INTERNAL_SCRIPT_ENV, POWERSHELL_UTF8_BOOTSTRAP, ScriptFileSpec, UTF8_BOM_BYTES,
    is_cmd_unsupported_working_directory, parse_shebang, plan_script_invocation_with,
    validate_invocation_working_directory,
};
use super::output::{SCRIPT_OUTPUT_LIMIT, TailOutputBuffer};
use super::relay::{
    MAX_CONCURRENT_CLIENTS, MAX_REQUEST_ID_BYTES, MAX_TOOLBAR_MESSAGE_BYTES, ToolbarCallbackCore,
    ToolbarCallbackServer, spawn_client_stream,
};
use super::{
    TOOLBAR_SESSION_DIR_ENV, WindowsScriptRunner, prepare_script_environment,
    prepare_session_files, remove_dir_retrying_windows_in_use_with, resolve_working_directory,
};

/// 隔离临时测试目录递增序号。
static RUNNER_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// 缓存定位或构建完成的 `spooky-callback` 原生可执行文件路径。
static CALLBACK_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();

/// 测试用临时目录守卫，退出作用域时自动删除整个目录树。
struct TempDirGuard {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDirGuard {
    /// 创建带隔离前缀的临时目录。
    fn new(label: &str) -> Self {
        let seq = RUNNER_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();

        let base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);

        let path = base.join(format!("spooky-win-script-{label}-{pid}-{seq}"));
        fs::create_dir_all(&path).expect("create temp test directory");

        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 构造用于纯内存路由测试的 Windows 基础环境变量表。
fn sample_windows_env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("SystemRoot".to_owned(), r"C:\Windows".to_owned());
    env.insert("ProgramFiles".to_owned(), r"C:\Program Files".to_owned());
    env.insert(
        "Path".to_owned(),
        r"C:\Windows\System32;C:\Program Files\Git\cmd;C:\Python312;C:\Node".to_owned(),
    );
    env
}

/// 构造不区分大小写的虚拟 Windows 可执行文件判定闭包。
fn mock_windows_fs(files: &[&str]) -> impl Fn(&Path) -> bool {
    let set: HashSet<String> = files.iter().map(|path| path.to_ascii_lowercase()).collect();
    move |candidate: &Path| set.contains(&candidate.to_string_lossy().to_ascii_lowercase())
}

/// 定位当前 Cargo profile 下的 `spooky-callback` 可执行文件；若尚未编译则在独立临时目录编译一份。
fn spooky_callback_binary() -> PathBuf {
    CALLBACK_BIN_PATH
        .get_or_init(|| {
            let bin_name = if cfg!(windows) {
                "spooky-callback.exe"
            } else {
                "spooky-callback"
            };

            // 向上遍历当前测试可执行文件的祖先目录（兼容 `target/<profile>/deps/` 与新版 `target/<profile>/build/<pkg>/<hash>/out/` 布局）。
            if let Ok(current_exe) = std::env::current_exe() {
                for ancestor in current_exe.ancestors().skip(1) {
                    let candidate = ancestor.join(bin_name);

                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }

            // 仅当目标目录中尚不存在 `spooky-callback` 时，使用隔离 target 目录按需编译，避免与外层 cargo 争抢锁。
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let workspace_root = manifest_dir
                .parent()
                .and_then(Path::parent)
                .expect("resolve workspace root");

            let fallback_target = std::env::temp_dir().join("spooky-script-runner-test-cb-target");

            let status = Command::new(env!("CARGO"))
                .args([
                    "build",
                    "--package",
                    "spooky-callback",
                    "--bin",
                    "spooky-callback",
                    "--target-dir",
                ])
                .arg(&fallback_target)
                .current_dir(workspace_root)
                .status()
                .expect("build spooky-callback for integration tests");

            assert!(status.success(), "building spooky-callback failed");

            let built = fallback_target.join("debug").join(bin_name);
            assert!(
                built.is_file(),
                "built spooky-callback not found at {built:?}"
            );
            built
        })
        .clone()
}

/// 构造包含当前宿主基础环境变量的测试环境表，确保子进程能定位系统工具与运行库。
fn inherited_test_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

/// 向本地回环工具栏回调服务端发送单行原始载荷并读取单行 JSON 应答文本。
fn send_raw_line(port: u16, payload: &[u8]) -> Option<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).ok()?;
    let _ = stream.write_all(payload);
    let _ = stream.write_all(b"\n");
    let _ = stream.flush();

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    let read = reader.read_line(&mut line).ok()?;

    if read == 0 {
        return None;
    }

    Some(line)
}

#[test]
fn tail_output_buffer_preserves_under_limit_and_truncates_at_utf8_boundaries() {
    // 1. 未超限时完整保留（含 stdout 与 stderr 交错顺序）。
    let small = TailOutputBuffer::with_default_limit();
    small.on_output(b"stdout-1\n", false);
    small.on_output(b"stderr-2\n", true);
    small.on_output("中文日志\n".as_bytes(), false);
    assert_eq!(small.to_utf8_string(), "stdout-1\nstderr-2\n中文日志\n");

    // 2. 恰好等于上限时不触发左截断。
    let exact = TailOutputBuffer::new(10);
    exact.push(b"0123456789");
    assert_eq!(exact.to_utf8_string(), "0123456789");

    // 3. 3 字节中文字符（“中”）在所有左截断偏移（0 / 1 / 2）下均不能产生 U+FFFD。
    for limit in [6, 7, 8, 9] {
        let buf = TailOutputBuffer::new(limit);
        let text = "中".repeat(10);
        buf.push(text.as_bytes());
        let decoded = buf.to_utf8_string();

        assert!(decoded.len() <= limit);
        assert!(
            !decoded.contains('\u{FFFD}'),
            "unexpected replacement char for limit={limit}: {decoded:?}"
        );
        assert!(decoded.chars().all(|ch| ch == '中'));
        assert_eq!(decoded.chars().count(), limit / 3);
    }

    // 4. 4 字节 Emoji（“👻”）在所有左截断偏移（0 / 1 / 2 / 3）下均不能产生 U+FFFD。
    for limit in [8, 9, 10, 11] {
        let buf = TailOutputBuffer::new(limit);
        let text = "👻".repeat(10);

        for chunk in text.as_bytes().chunks(3) {
            buf.push(chunk);
        }

        let decoded = buf.to_utf8_string();
        assert!(decoded.len() <= limit);
        assert!(!decoded.contains('\u{FFFD}'));
        assert_eq!(decoded.chars().count(), limit / 4);
    }

    // 5. 连续非 UTF-8 续字节左截断时最多跳过 3 字节，不会静默吞掉整段输出。
    let binary = TailOutputBuffer::new(10);
    binary.push(&[0x80; 20]);
    let decoded_binary = binary.to_utf8_string();
    assert_eq!(decoded_binary.chars().count(), 7);

    // 6. 海量分片写入超过 64 KiB 后精确保留末尾合法 UTF-8 尾部。
    let large = TailOutputBuffer::with_default_limit();
    let unit = "幽灵输出测试行\n".as_bytes();

    for _ in 0..8_000 {
        large.on_output(unit, false);
    }

    large.on_output(b"END_MARKER", true);

    let result = large.to_utf8_string();
    assert!(result.len() <= SCRIPT_OUTPUT_LIMIT);
    assert!(!result.contains('\u{FFFD}'));
    assert!(result.ends_with("END_MARKER"));
}

#[test]
fn windows_interpreter_routing_default_ps1_bom_fallback_and_explicit_powershell() {
    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");
    let base_env = sample_windows_env();

    let ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &base_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    // 1. 无 `#!`：默认生成带 UTF-8 BOM 的 `.ps1`，优先选用 `pwsh.exe`。
    let ps_script = "Write-Output '你好，Spooky'";
    let plan = plan_script_invocation_with(
        ps_script,
        session_dir,
        &ctx,
        mock_windows_fs(&[
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ]),
    )
    .expect("default ps1 should pick pwsh");

    assert_eq!(plan.file.file_name, "script.ps1");
    assert!(plan.file.contents.starts_with(UTF8_BOM_BYTES));
    assert_eq!(&plan.file.contents[3..], ps_script.as_bytes());
    assert_eq!(plan.executable, r"C:\Program Files\PowerShell\7\pwsh.exe");
    assert_eq!(
        plan.arguments,
        vec![
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            POWERSHELL_UTF8_BOOTSTRAP,
        ]
    );
    assert_eq!(
        plan.extra_environment,
        vec![(
            POWERSHELL_INTERNAL_SCRIPT_ENV.to_owned(),
            r"C:\Temp\Spooky-Script-1\script.ps1".to_owned(),
        )]
    );
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains('"'));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains('\n'));
    assert_eq!(plan.shebang_line, None);

    // 2. 若原脚本已携带 UTF-8 BOM，不得重复写入第二份 BOM；无 `pwsh.exe` 时回退 Windows PowerShell 5.1。
    let bom_script = "\u{FEFF}Write-Output '已带 BOM'";
    let fallback_plan = plan_script_invocation_with(
        bom_script,
        session_dir,
        &ctx,
        mock_windows_fs(&[r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"]),
    )
    .expect("fallback to Windows PowerShell 5.1");

    assert_eq!(fallback_plan.file.contents, bom_script.as_bytes());
    assert_eq!(
        fallback_plan.executable,
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    );
    assert_eq!(
        fallback_plan.extra_environment,
        vec![(
            POWERSHELL_INTERNAL_SCRIPT_ENV.to_owned(),
            r"C:\Temp\Spooky-Script-1\script.ps1".to_owned(),
        )]
    );

    // 3. 带引号的含空格路径与省略 `.exe` 的显式 PowerShell 路径均须保留 `.ps1` 与末尾 `-Command` UTF-8 引导。
    let quoted_ps = "#!\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoExit\nWrite-Output 'ok'";
    let quoted_plan = plan_script_invocation_with(
        quoted_ps,
        session_dir,
        &ctx,
        mock_windows_fs(&[r"C:\Program Files\PowerShell\7\pwsh.exe"]),
    )
    .expect("quoted pwsh shebang should resolve");

    assert_eq!(quoted_plan.file.file_name, "script.ps1");
    assert_eq!(
        quoted_plan.executable,
        r"C:\Program Files\PowerShell\7\pwsh.exe"
    );
    assert_eq!(
        quoted_plan.arguments,
        vec![
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-NoExit",
            "-Command",
            POWERSHELL_UTF8_BOOTSTRAP,
        ]
    );
    assert_eq!(
        quoted_plan.extra_environment,
        vec![(
            POWERSHELL_INTERNAL_SCRIPT_ENV.to_owned(),
            r"C:\Temp\Spooky-Script-1\script.ps1".to_owned(),
        )]
    );

    let extless_ps = "#!C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell\nWrite-Output 1";
    let extless_plan = plan_script_invocation_with(
        extless_ps,
        session_dir,
        &ctx,
        mock_windows_fs(&[r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"]),
    )
    .expect("extensionless explicit powershell should resolve with .ps1");

    assert_eq!(extless_plan.file.file_name, "script.ps1");
    assert_eq!(
        extless_plan.executable,
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.EXE"
    );

    // 4. 空 `ProgramFiles` / `SystemRoot` 不得拼接相对路径导致当前目录劫持。
    let mut empty_dir_env = HashMap::new();
    empty_dir_env.insert("ProgramFiles".to_owned(), String::new());
    empty_dir_env.insert("ProgramFiles(x86)".to_owned(), String::new());
    empty_dir_env.insert("SystemRoot".to_owned(), String::new());
    empty_dir_env.insert("Path".to_owned(), String::new());

    let empty_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &empty_dir_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let hijack_err = plan_script_invocation_with(
        "Write-Output 'safe'",
        session_dir,
        &empty_ctx,
        mock_windows_fs(&[
            r"PowerShell\7\pwsh.exe",
            r"System32\WindowsPowerShell\v1.0\powershell.exe",
        ]),
    )
    .expect_err("empty ProgramFiles/SystemRoot must never probe relative paths");

    assert!(matches!(hijack_err, ScriptRunnerError::LaunchFailed { .. }));
}

#[test]
fn windows_interpreter_routing_git_bash_wsl_exclusion_and_dual_path_merge() {
    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");
    let base_env = sample_windows_env();

    let ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &base_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let git_files = [
        r"C:\Windows\System32\bash.exe",
        r"C:\Program Files\Git\cmd\git.exe",
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"C:\Program Files\Git\bin\sh.exe",
    ];

    // 1. `/bin/bash`、`/bin/sh`、`env bash`、`env sh` 优先选用 `Git\bin\*` 官方包装器，
    // 规范化 LF，并将传给 MSYS2 解释器的脚本路径转为正斜杠 `/` 避免 `dirname "$0"` 与 `globify` 异常。
    for (script, expected_exe, expected_extra) in [
        (
            "\u{FEFF}#!/bin/bash\r\necho hi\r\n",
            r"C:\Program Files\Git\bin\bash.exe",
            None,
        ),
        (
            "#!/usr/bin/bash -e\necho hi\n",
            r"C:\Program Files\Git\bin\bash.exe",
            Some("-e"),
        ),
        (
            "#!/usr/bin/env bash\necho hi\n",
            r"C:\Program Files\Git\bin\bash.exe",
            None,
        ),
        (
            "#!/bin/env sh\necho hi\n",
            r"C:\Program Files\Git\bin\sh.exe",
            None,
        ),
        (
            "#!/bin/sh -u\r\necho hi\r\n",
            r"C:\Program Files\Git\bin\sh.exe",
            Some("-u"),
        ),
    ] {
        let plan =
            plan_script_invocation_with(script, session_dir, &ctx, mock_windows_fs(&git_files))
                .expect("git bash routing should succeed");

        assert_eq!(plan.file.file_name, "script.sh");
        assert!(!plan.file.contents.starts_with(UTF8_BOM_BYTES));
        assert!(!plan.file.contents.windows(2).any(|pair| pair == b"\r\n"));
        assert_eq!(plan.executable, expected_exe);

        let mut expected_args = Vec::new();

        if let Some(arg) = expected_extra {
            expected_args.push(arg.to_owned());
        }

        expected_args.push("C:/Temp/Spooky-Script-1/script.sh".to_owned());
        assert_eq!(plan.arguments, expected_args);
    }

    // 1b. 缺失 `bin\bash.exe` 时仍能回退 `usr\bin\bash.exe`；`/bin/sh` 无 `bin\sh.exe` 时优先选 `bin\bash.exe` 而非 `usr\bin\sh.exe`。
    let usr_only_plan = plan_script_invocation_with(
        "#!/bin/bash\necho ok",
        session_dir,
        &ctx,
        mock_windows_fs(&[
            r"C:\Program Files\Git\cmd\git.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ]),
    )
    .expect("should fall back to usr\\bin\\bash.exe when bin\\bash.exe absent");

    assert_eq!(
        usr_only_plan.executable,
        r"C:\Program Files\Git\usr\bin\bash.exe"
    );

    let sh_prefers_bin_bash = plan_script_invocation_with(
        "#!/bin/sh\necho ok",
        session_dir,
        &ctx,
        mock_windows_fs(&[
            r"C:\Program Files\Git\cmd\git.exe",
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\sh.exe",
        ]),
    )
    .expect("sh should prefer bin\\bash.exe over usr\\bin\\sh.exe");

    assert_eq!(
        sh_prefers_bin_bash.executable,
        r"C:\Program Files\Git\bin\bash.exe"
    );

    // 2. 排除全部 WSL 桩路径（含尾随双斜杠 `System32\\` 与相对路径 `System32\bash.exe`）。
    let mut wsl_env = HashMap::new();
    wsl_env.insert(
        "Path".to_owned(),
        r"C:\Windows\System32\\;System32;C:\Windows\Sysnative;C:\Windows\SysWOW64;C:\Users\dev\AppData\Local\Microsoft\WindowsApps".to_owned(),
    );

    let wsl_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &wsl_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let wsl_only_err = plan_script_invocation_with(
        "#!/bin/bash\necho hi",
        session_dir,
        &wsl_ctx,
        mock_windows_fs(&[
            r"C:\Windows\System32\\bash.exe",
            r"System32\bash.exe",
            r"C:\Windows\System32\bash.exe",
            r"C:\Windows\Sysnative\bash.exe",
            r"C:\Windows\SysWOW64\bash.exe",
            r"C:\Users\dev\AppData\Local\Microsoft\WindowsApps\bash.exe",
        ]),
    )
    .expect_err("must skip all WSL bash.exe stubs including double-slash and relative paths");

    match wsl_only_err {
        ScriptRunnerError::LaunchFailed { diagnostic } => {
            assert!(diagnostic.starts_with("#!/bin/bash\n"), "got: {diagnostic}");
        }

        other => panic!("unexpected error: {other:?}"),
    }

    // 3. 自定义注入 `git_bash_search_paths` 优先级高于系统探测；省略 `.exe` 的显式 `bash` 也走 `.sh` 封装并转正斜杠。
    let custom_git_paths = vec![PathBuf::from(r"D:\CustomGit\bin\bash.exe")];
    let custom_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &base_env,
        git_bash_search_paths: &custom_git_paths,
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let custom_bash_plan = plan_script_invocation_with(
        "#!/usr/bin/env bash\necho ok",
        session_dir,
        &custom_ctx,
        mock_windows_fs(&[
            r"D:\CustomGit\bin\bash.exe",
            r"C:\Program Files\Git\bin\bash.exe",
        ]),
    )
    .expect("custom git bash path should win");

    assert_eq!(custom_bash_plan.executable, r"D:\CustomGit\bin\bash.exe");

    let extless_bash = plan_script_invocation_with(
        "#!D:\\Git\\bin\\bash\r\necho ok\r\n",
        session_dir,
        &ctx,
        mock_windows_fs(&[r"D:\Git\bin\bash.exe"]),
    )
    .expect("extensionless explicit bash should produce .sh with forward slashes");

    assert_eq!(extless_bash.file.file_name, "script.sh");
    assert_eq!(
        extless_bash.arguments,
        vec!["C:/Temp/Spooky-Script-1/script.sh"]
    );
    assert!(!extless_bash.file.contents.windows(2).any(|p| p == b"\r\n"));

    // 4. 同时存在 `PATH` 与 `Path` 键时，解释器查找须合并两者的目录，与子进程环境口径一致。
    let mut dual_path_env = HashMap::new();
    dual_path_env.insert("PATH".to_owned(), r"C:\EmptyTools".to_owned());
    dual_path_env.insert("Path".to_owned(), r"C:\Node".to_owned());

    let dual_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &dual_path_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let node_from_path = plan_script_invocation_with(
        "#!/usr/bin/env node\nconsole.log(1)",
        session_dir,
        &dual_ctx,
        mock_windows_fs(&[r"C:\Node\node.EXE"]),
    )
    .expect("dual PATH/Path merge should find node in Path");

    assert_eq!(node_from_path.executable, r"C:\Node\node.EXE");
}

#[test]
fn windows_interpreter_routing_cmd_injection_guards_generic_and_errors() {
    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");
    let base_env = sample_windows_env();

    let ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &base_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let cmd_fs = mock_windows_fs(&[r"C:\Windows\System32\cmd.exe"]);

    let expected_cmd_args = vec![
        "/d",
        "/v:off",
        "/s",
        "/c",
        "chcp",
        "65001",
        ">nul",
        "2>&1",
        "&",
        "ver",
        ">nul",
        "&",
        "set",
        "__SPOOKY_CMD_QUOTE__=&set",
        "__SPOOKY_CMD_SCRIPT__=&if",
        "1==1",
        "%__SPOOKY_CMD_QUOTE__%%__SPOOKY_CMD_SCRIPT__%%__SPOOKY_CMD_QUOTE__%",
    ];

    // 1. `#!cmd.exe` 与省略 `.exe` 的 `#!C:\Windows\System32\cmd` 均通过 Phase 1 单次环境变量展开安全传径。
    for script in [
        "\u{FEFF}#!cmd.exe\n@echo off\necho hello\n",
        "#!C:\\Windows\\System32\\cmd\n@echo off\necho hello\n",
    ] {
        let plan =
            plan_script_invocation_with(script, session_dir, &ctx, &cmd_fs).expect("cmd route");

        assert_eq!(plan.file.file_name, "script.cmd");
        assert_eq!(plan.file.contents, b"@echo off\r\necho hello\r\n");
        assert_eq!(plan.arguments, expected_cmd_args);
        assert_eq!(
            plan.extra_environment,
            vec![
                (CMD_INTERNAL_QUOTE_ENV.to_owned(), "\"".to_owned()),
                (
                    CMD_INTERNAL_SCRIPT_ENV.to_owned(),
                    r"C:\Temp\Spooky-Script-1\script.cmd".to_owned(),
                ),
            ]
        );
    }

    // 2. 含 ASCII 空格、全角空格 `\u{3000}`、`%OS%` 及全部批处理元字符的路径，均不进入命令行参数、仅经内部环境变量传递。
    let hostile_dir = Path::new("C:\\Users\\My\u{3000}Lord %OS% & R(a,b=c;d)!1^2\\Spooky-Script-1");
    let hostile_plan =
        plan_script_invocation_with("#!/usr/bin/env cmd\necho ok", hostile_dir, &ctx, &cmd_fs)
            .expect("hostile cmd path should route safely via env indirection");

    assert_eq!(hostile_plan.arguments, expected_cmd_args);
    assert!(
        hostile_plan
            .arguments
            .iter()
            .all(|arg| !arg.chars().any(char::is_whitespace) && !arg.contains('"'))
    );
    assert_eq!(
        hostile_plan.extra_environment,
        vec![
            (CMD_INTERNAL_QUOTE_ENV.to_owned(), "\"".to_owned()),
            (
                CMD_INTERNAL_SCRIPT_ENV.to_owned(),
                "C:\\Users\\My\u{3000}Lord %OS% & R(a,b=c;d)!1^2\\Spooky-Script-1\\script.cmd"
                    .to_owned(),
            ),
        ]
    );

    // 3. 含 `"`、`\r`、`\n` 或 `\0` 的非法路径必须直接拒绝。
    for bad_path in [
        "C:\\Temp\\bad\"dir",
        "C:\\Temp\\bad\rdir",
        "C:\\Temp\\bad\ndir",
        "C:\\Temp\\bad\0dir",
    ] {
        let bad_err =
            plan_script_invocation_with("#!cmd\necho ok", Path::new(bad_path), &ctx, &cmd_fs)
                .expect_err("unsafe cmd path must be rejected");

        assert!(matches!(
            bad_err,
            ScriptRunnerError::PreparationFailed { .. }
        ));
    }

    // 5. `python3`（含 `env -S`）路由与缺失解释器诊断保留 `#!` 首行。
    let py_plan = plan_script_invocation_with(
        "#!/usr/bin/env -S python3 -u\nprint('ok')\n",
        session_dir,
        &ctx,
        mock_windows_fs(&[r"C:\Python312\python3.EXE"]),
    )
    .expect("python3 env -S should resolve");

    assert_eq!(py_plan.executable, r"C:\Python312\python3.EXE");
    assert_eq!(
        py_plan.arguments,
        vec!["-u", r"C:\Temp\Spooky-Script-1\script"]
    );

    let missing_err = plan_script_invocation_with(
        "#!/nonexistent/custom-runtime --strict\r\necho nope",
        session_dir,
        &ctx,
        mock_windows_fs(&[]),
    )
    .expect_err("missing interpreter should fail");

    match missing_err {
        ScriptRunnerError::LaunchFailed { diagnostic } => {
            assert!(
                diagnostic.starts_with("#!/nonexistent/custom-runtime --strict\n"),
                "expected shebang header in diagnostic, got: {diagnostic}"
            );
        }

        other => panic!("unexpected error: {other:?}"),
    }

    // 6. 单独的 `#!` 解析行为验证。
    let parsed =
        parse_shebang("\u{FEFF}#!/usr/bin/env   python3\r\nprint(1)").expect("parse shebang");
    assert_eq!(parsed.raw_line, "#!/usr/bin/env   python3");
    assert_eq!(parsed.interpreter, "/usr/bin/env");
    assert_eq!(parsed.argument.as_deref(), Some("python3"));
}

#[test]
fn prepare_script_environment_updates_windows_path_case_insensitively_without_duplicates() {
    let commands_dir = Path::new(r"C:\Temp\Spooky-Script-1\bin");
    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");

    // 1. 仅存在 `Path` 键时原地更新 `Path`，绝不产生 `PATH` + `Path` 双键冲突；同时清理陈旧的内部变量变体并注入附加内部变量。
    let mut win_env = HashMap::new();
    win_env.insert("Path".to_owned(), r"C:\Windows\System32".to_owned());
    win_env.insert("spooky_callback_mode".to_owned(), "askpass".to_owned());
    win_env.insert(
        "spooky_toolbar_session_dir".to_owned(),
        r"C:\Old".to_owned(),
    );
    win_env.insert(
        "__spooky_cmd_script__".to_owned(),
        r"C:\Stale.cmd".to_owned(),
    );
    win_env.insert(
        "__spooky_ps_script__".to_owned(),
        r"C:\Stale.ps1".to_owned(),
    );
    win_env.insert("SPOOKY_BRANCH".to_owned(), "main".to_owned());

    let extra_env = vec![
        (CMD_INTERNAL_QUOTE_ENV.to_owned(), "\"".to_owned()),
        (
            CMD_INTERNAL_SCRIPT_ENV.to_owned(),
            r"C:\Temp\Spooky-Script-1\script.cmd".to_owned(),
        ),
    ];

    let overrides = prepare_script_environment(
        &win_env,
        commands_dir,
        session_dir,
        &extra_env,
        TargetPlatform::Windows,
    );

    let cmd_script_keys: Vec<_> = overrides
        .iter()
        .filter(|item| item.key.eq_ignore_ascii_case(CMD_INTERNAL_SCRIPT_ENV))
        .collect();

    assert_eq!(cmd_script_keys.len(), 1);
    assert_eq!(cmd_script_keys[0].key, CMD_INTERNAL_SCRIPT_ENV);
    assert_eq!(
        cmd_script_keys[0].value.as_deref(),
        Some(r"C:\Temp\Spooky-Script-1\script.cmd")
    );

    // 继承环境中的陈旧 `__spooky_ps_script__` 在未注入时必须被无条件剔除。
    assert!(!overrides.iter().any(|item| {
        item.key
            .eq_ignore_ascii_case(POWERSHELL_INTERNAL_SCRIPT_ENV)
    }));

    let path_keys: Vec<_> = overrides
        .iter()
        .filter(|item| item.key.eq_ignore_ascii_case("PATH"))
        .collect();

    assert_eq!(path_keys.len(), 1);
    assert_eq!(path_keys[0].key, "Path");
    assert_eq!(
        path_keys[0].value.as_deref(),
        Some(r"C:\Temp\Spooky-Script-1\bin;C:\Windows\System32")
    );

    assert!(
        !overrides
            .iter()
            .any(|item| item.key.eq_ignore_ascii_case("SPOOKY_CALLBACK_MODE"))
    );

    let session_keys: Vec<_> = overrides
        .iter()
        .filter(|item| item.key.eq_ignore_ascii_case(TOOLBAR_SESSION_DIR_ENV))
        .collect();

    assert_eq!(session_keys.len(), 1);
    assert_eq!(session_keys[0].key, TOOLBAR_SESSION_DIR_ENV);
    assert_eq!(
        session_keys[0].value.as_deref(),
        Some(r"C:\Temp\Spooky-Script-1")
    );

    // 2. 同时存在 `Path` 与 `PATH` 时合并为单一 `Path` 键。
    let mut dup_env = HashMap::new();
    dup_env.insert("Path".to_owned(), r"C:\Windows\System32".to_owned());
    dup_env.insert("PATH".to_owned(), r"C:\Git\cmd".to_owned());

    let merged = prepare_script_environment(
        &dup_env,
        commands_dir,
        session_dir,
        &[],
        TargetPlatform::Windows,
    );

    let merged_paths: Vec<_> = merged
        .iter()
        .filter(|item| item.key.eq_ignore_ascii_case("PATH"))
        .collect();

    assert_eq!(merged_paths.len(), 1);
    assert_eq!(merged_paths[0].key, "Path");

    let value = merged_paths[0].value.as_deref().unwrap_or("");
    assert!(value.starts_with(r"C:\Temp\Spooky-Script-1\bin;"));
    assert!(value.contains(r"C:\Windows\System32"));
    assert!(value.contains(r"C:\Git\cmd"));

    // 3. Unix 下按 `:` 前置 `PATH` 并移除 `SPOOKY_CALLBACK_MODE` 与陈旧内部启动变量。
    let mut unix_env = HashMap::new();
    unix_env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    unix_env.insert("SPOOKY_CALLBACK_MODE".to_owned(), "editor".to_owned());
    unix_env.insert(
        POWERSHELL_INTERNAL_SCRIPT_ENV.to_owned(),
        "/stale/script.ps1".to_owned(),
    );

    let unix_overrides = prepare_script_environment(
        &unix_env,
        Path::new("/tmp/s1/bin"),
        Path::new("/tmp/s1"),
        &[],
        TargetPlatform::Unix,
    );

    let unix_path = unix_overrides
        .iter()
        .find(|item| item.key == "PATH")
        .expect("unix PATH present");

    assert_eq!(
        unix_path.value.as_deref(),
        Some("/tmp/s1/bin:/usr/bin:/bin")
    );
    assert!(
        !unix_overrides
            .iter()
            .any(|item| item.key == "SPOOKY_CALLBACK_MODE")
    );
    assert!(
        !unix_overrides
            .iter()
            .any(|item| item.key == POWERSHELL_INTERNAL_SCRIPT_ENV)
    );
}

#[test]
fn powershell_bootstrap_cmd_flags_shebang_split_and_unc_guard_behave_safely() {
    // 1. PowerShell 引导命令经 `Parser::ParseFile` 获取 `ScriptBlock` 执行，与原生 `pwsh -File` 退出码契约对齐，
    // 透传显式 `exit` 并在正常执行至文件末尾时返回 `0`，且不泄漏陈旧 `$LASTEXITCODE`。
    assert!(POWERSHELL_UTF8_BOOTSTRAP.contains("$global:LASTEXITCODE = $null"));
    assert!(POWERSHELL_UTF8_BOOTSTRAP.contains("Parser]::ParseFile"));
    assert!(POWERSHELL_UTF8_BOOTSTRAP.contains("GetScriptBlock()"));
    assert!(POWERSHELL_UTF8_BOOTSTRAP.ends_with("& $private:__spookyAst.GetScriptBlock(); exit 0"));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains("if (-not $?)"));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains("exit $LASTEXITCODE"));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains('"'));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains('\n'));

    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");
    let base_env = sample_windows_env();

    let ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &base_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    // 2. `cmd.exe` 默认包含 `/v:off`，过滤重复或冲突开关（`/c`、`/k`、`/v:on`）并保留合法附加开关。
    let cmd_plan = plan_script_invocation_with(
        "#!cmd /v:on /c /k /d /s /e:on\necho ok\n",
        session_dir,
        &ctx,
        mock_windows_fs(&[r"C:\Windows\System32\cmd.exe"]),
    )
    .expect("cmd route should succeed");

    assert!(cmd_plan.uses_cmd_exe);
    assert_eq!(&cmd_plan.arguments[..4], &["/d", "/v:off", "/s", "/e:on"]);
    assert_eq!(
        cmd_plan
            .arguments
            .iter()
            .filter(|arg| arg.eq_ignore_ascii_case("/c"))
            .count(),
        1
    );
    assert!(
        !cmd_plan
            .arguments
            .iter()
            .any(|arg| arg.eq_ignore_ascii_case("/v:on") || arg.eq_ignore_ascii_case("/k"))
    );

    // 3. `cmd.exe` 启动前拒绝全部无盘符 UNC 工作目录（含 `\\?\UNC\` 逐字前缀），同时放行盘符与其它解释器。
    for unc_dir in [
        r"\\server\share\repo",
        "//server/share/repo",
        r"\\?\UNC\server\share\repo",
        r"\\?\unc\server\share\repo",
        "//?/UNC/server/share/repo",
    ] {
        assert!(
            is_cmd_unsupported_working_directory(Path::new(unc_dir)),
            "expected UNC detection for {unc_dir}"
        );

        let err = validate_invocation_working_directory(
            &cmd_plan,
            Path::new(unc_dir),
            TargetPlatform::Windows,
        )
        .expect_err("cmd.exe must refuse UNC working directory");

        match err {
            ScriptRunnerError::LaunchFailed { diagnostic } => {
                assert!(diagnostic.contains("UNC"), "got: {diagnostic}");
                assert!(
                    diagnostic.starts_with("#!cmd /v:on /c /k /d /s /e:on\n"),
                    "got: {diagnostic}"
                );
            }

            other => panic!("expected LaunchFailed, got: {other:?}"),
        }
    }

    for drive_dir in [r"C:\Work\Repo", r"\\?\C:\Work\Repo"] {
        assert!(!is_cmd_unsupported_working_directory(Path::new(drive_dir)));
        validate_invocation_working_directory(
            &cmd_plan,
            Path::new(drive_dir),
            TargetPlatform::Windows,
        )
        .expect("drive path must be allowed for cmd.exe");
    }

    // 4. 非 `env` 多标志 shebang 按空白切分并过滤与运行器内置冲突的参数；PowerShell 与 Git Bash 允许 UNC 工作目录。
    let ps_multi_plan = plan_script_invocation_with(
        "#!pwsh -NoProfile -Sta -ExecutionPolicy RemoteSigned -File -Command\nWrite-Output 'ok'\n",
        session_dir,
        &ctx,
        mock_windows_fs(&[r"C:\Program Files\PowerShell\7\pwsh.exe"]),
    )
    .expect("pwsh multi-flag shebang should resolve");

    assert!(!ps_multi_plan.uses_cmd_exe);
    assert_eq!(
        ps_multi_plan.arguments,
        vec![
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Sta",
            "-Command",
            POWERSHELL_UTF8_BOOTSTRAP,
        ]
    );
    validate_invocation_working_directory(
        &ps_multi_plan,
        Path::new(r"\\server\share\repo"),
        TargetPlatform::Windows,
    )
    .expect("PowerShell must allow UNC working directory");

    let bash_multi_plan = plan_script_invocation_with(
        "#!/bin/bash -e -u\necho ok\n",
        session_dir,
        &ctx,
        mock_windows_fs(&[
            r"C:\Program Files\Git\cmd\git.exe",
            r"C:\Program Files\Git\bin\bash.exe",
        ]),
    )
    .expect("bash multi-flag shebang should resolve");

    assert!(!bash_multi_plan.uses_cmd_exe);
    assert_eq!(
        bash_multi_plan.arguments,
        vec!["-e", "-u", "C:/Temp/Spooky-Script-1/script.sh"]
    );
    validate_invocation_working_directory(
        &bash_multi_plan,
        Path::new(r"\\server\share\repo"),
        TargetPlatform::Windows,
    )
    .expect("Git Bash must allow UNC working directory");
}

#[test]
fn windows_store_python_stub_skipping_and_git_registry_and_scoop_discovery() {
    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");

    // 1. 跳过 `\Microsoft\WindowsApps\python3.exe` 空壳桩并命中后续真实 `python3.exe`。
    let mut store_py_env = HashMap::new();
    store_py_env.insert(
        "Path".to_owned(),
        r"C:\Users\dev\AppData\Local\Microsoft\WindowsApps;C:\Python312".to_owned(),
    );

    let store_py_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &store_py_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let real_py3 = plan_script_invocation_with(
        "#!/usr/bin/env python3\nprint('ok')\n",
        session_dir,
        &store_py_ctx,
        mock_windows_fs(&[
            r"C:\Users\dev\AppData\Local\Microsoft\WindowsApps\python3.exe",
            r"C:\Python312\python3.exe",
        ]),
    )
    .expect("must skip WindowsApps stub and find real python3.exe");

    assert_eq!(real_py3.executable, r"C:\Python312\python3.EXE");

    // 2. 仅存在真实 `python.exe` 时，`env python3` 与 `/usr/bin/python3` 跳过商店桩并回退真实 `python.exe`。
    for shebang in [
        "#!/usr/bin/env python3\nprint(1)",
        "#!/usr/bin/python3\nprint(1)",
    ] {
        let fallback_py = plan_script_invocation_with(
            shebang,
            session_dir,
            &store_py_ctx,
            mock_windows_fs(&[
                r"C:\Users\dev\AppData\Local\Microsoft\WindowsApps\python3.exe",
                r"C:\Users\dev\AppData\Local\Microsoft\WindowsApps\python.exe",
                r"C:\Python312\python.exe",
            ]),
        )
        .expect("must skip WindowsApps stubs and fall back to real python.exe");

        assert_eq!(fallback_py.executable, r"C:\Python312\python.EXE");
    }

    // 3. 机器上仅有 `WindowsApps` 空壳桩且无真实 Python 安装时，返回清晰 `LaunchFailed` 而不误报 9009。
    let stub_only_err = plan_script_invocation_with(
        "#!/usr/bin/env python3\nprint(1)",
        session_dir,
        &store_py_ctx,
        mock_windows_fs(&[
            r"C:\Users\dev\AppData\Local\Microsoft\WindowsApps\python3.exe",
            r"C:\Users\dev\AppData\Local\Microsoft\WindowsApps\python.exe",
        ]),
    )
    .expect_err("stub-only WindowsApps python must not be launched");

    assert!(matches!(
        stub_only_err,
        ScriptRunnerError::LaunchFailed { .. }
    ));

    // 4. 真实磁盘上 0 字节 `Microsoft/WindowsApps/python3.exe` 也会被识别跳过并回退真实非空 `python.exe`。
    let disk_temp = TempDirGuard::new("winapps-disk-stub");
    let winapps_dir = disk_temp.path.join("Microsoft").join("WindowsApps");
    let real_py_dir = disk_temp.path.join("Python312");
    fs::create_dir_all(&winapps_dir).expect("create winapps dir");
    fs::create_dir_all(&real_py_dir).expect("create real py dir");

    let zero_stub = winapps_dir.join("python3.exe");
    let real_py_exe = real_py_dir.join("python.exe");
    fs::write(&zero_stub, b"").expect("write 0-byte stub");
    fs::write(&real_py_exe, b"MZ-real-python").expect("write real python");

    let mut disk_env = HashMap::new();
    disk_env.insert(
        "Path".to_owned(),
        format!("{};{}", winapps_dir.display(), real_py_dir.display()),
    );

    let disk_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &disk_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let disk_plan = plan_script_invocation_with(
        "#!/usr/bin/env python3\nprint(1)",
        session_dir,
        &disk_ctx,
        |candidate| {
            let text = candidate.to_string_lossy();
            let normalized = text.replace('\\', "/");

            if normalized.ends_with("/WindowsApps/python3.EXE")
                || normalized.ends_with("/WindowsApps/python3.exe")
            {
                return zero_stub.is_file();
            }

            if normalized.ends_with("/Python312/python.EXE")
                || normalized.ends_with("/Python312/python.exe")
            {
                return real_py_exe.is_file();
            }

            false
        },
    )
    .expect("real disk 0-byte WindowsApps stub must be skipped");

    assert!(
        disk_plan
            .executable
            .to_ascii_lowercase()
            .ends_with("python312\\python.exe"),
        "got: {}",
        disk_plan.executable
    );

    // 5. `resolve_git_shell` 支持注册表 `Software\GitForWindows` 路径（并忽略相对路径防劫持）与 Scoop Git。
    let empty_env = HashMap::new();
    let registry_paths = vec![
        r"relative\Git".to_owned(),
        r#""D:\CustomRegistry\Git""#.to_owned(),
    ];

    let reg_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &empty_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &registry_paths,
    };

    let reg_plan = plan_script_invocation_with(
        "#!/bin/sh\necho ok\n",
        session_dir,
        &reg_ctx,
        mock_windows_fs(&[
            r"relative\Git\bin\sh.exe",
            r"D:\CustomRegistry\Git\usr\bin\sh.exe",
        ]),
    )
    .expect("registry Git install path should be discovered");

    assert_eq!(reg_plan.executable, r"D:\CustomRegistry\Git\usr\bin\sh.exe");

    let mut scoop_env = HashMap::new();
    scoop_env.insert("USERPROFILE".to_owned(), r"C:\Users\dev".to_owned());
    scoop_env.insert("Path".to_owned(), r"C:\Users\dev\scoop\shims".to_owned());

    let scoop_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &scoop_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let scoop_plan = plan_script_invocation_with(
        "#!/bin/bash\necho ok\n",
        session_dir,
        &scoop_ctx,
        mock_windows_fs(&[
            r"C:\Users\dev\scoop\shims\git.exe",
            r"C:\Users\dev\scoop\apps\git\current\bin\bash.exe",
        ]),
    )
    .expect("Scoop Git bash.exe should be discovered");

    assert_eq!(
        scoop_plan.executable,
        r"C:\Users\dev\scoop\apps\git\current\bin\bash.exe"
    );
}

#[test]
fn windows_environment_dedup_msys2_wrapper_and_temp_dir_retry_cleanup() {
    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");

    // 1. Windows 环境变量覆盖按 Unicode 大小写不敏感消除 `Temp`/`TEMP`、`Tmp`/`TMP` 等重复键。
    let mut dup_case_env = HashMap::new();
    dup_case_env.insert("Temp".to_owned(), r"C:\OldTemp".to_owned());
    dup_case_env.insert("TEMP".to_owned(), r"C:\NewTemp".to_owned());
    dup_case_env.insert("Tmp".to_owned(), r"C:\OldTmp".to_owned());
    dup_case_env.insert("TMP".to_owned(), r"C:\NewTmp".to_owned());
    dup_case_env.insert("ä_var".to_owned(), "old".to_owned());
    dup_case_env.insert("Ä_VAR".to_owned(), "new".to_owned());

    let deduped = prepare_script_environment(
        &dup_case_env,
        Path::new(r"C:\Temp\Spooky-Script-1\bin"),
        session_dir,
        &[],
        TargetPlatform::Windows,
    );

    for (expected_key, expected_value) in [
        ("TEMP", r"C:\NewTemp"),
        ("TMP", r"C:\NewTmp"),
        ("Ä_VAR", "new"),
    ] {
        let matches: Vec<_> = deduped
            .iter()
            .filter(|item| item.key.to_lowercase() == expected_key.to_lowercase())
            .collect();

        assert_eq!(
            matches.len(),
            1,
            "expected single deduped entry for {expected_key}, got: {matches:?}"
        );
        assert_eq!(matches[0].value.as_deref(), Some(expected_value));
    }

    // 2. `.exe` 回调入口自动同时准备 `bin/spooky.exe` 与 UTF-8 LF POSIX 包装脚本 `bin/spooky`。
    let temp = TempDirGuard::new("msys-wrapper");
    let fake_exe = temp.path.join("spooky-callback.exe");
    fs::write(&fake_exe, b"MZ-fake-callback").expect("write fake exe");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&fake_exe, fs::Permissions::from_mode(0o755))
            .expect("mark fake exe executable");
    }

    let session = temp.path.join("session");
    fs::create_dir_all(&session).expect("create session dir");

    let script_spec = ScriptFileSpec {
        file_name: "script.sh",
        contents: b"echo hi\n".to_vec(),
    };

    let commands_dir =
        prepare_session_files(&session, &fake_exe, &script_spec, 45678, &"a".repeat(64))
            .expect("prepare session files");

    assert!(commands_dir.join("spooky.exe").is_file());

    let wrapper_path = commands_dir.join("spooky");
    let wrapper_bytes = fs::read(&wrapper_path).expect("read bin/spooky wrapper");
    let wrapper_text = String::from_utf8(wrapper_bytes).expect("wrapper must be UTF-8");
    assert!(!wrapper_text.contains('\r'));
    assert_eq!(
        wrapper_text,
        "#!/bin/sh\nMSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' exec \"$(dirname \"$0\")/spooky.exe\" \"$@\"\n"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(&wrapper_path)
            .expect("wrapper metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);
    }

    // 3. 临时目录清理退避：覆盖 Windows 瞬时共享锁（`32` / `33` / `5`）、`NotFound` 与非瞬时错误快速失败。
    let mut attempts = 0usize;
    let mut backoffs = Vec::new();
    let transient_codes = [
        spooky_core::files::ERROR_SHARING_VIOLATION,
        spooky_core::files::ERROR_LOCK_VIOLATION,
        spooky_core::files::ERROR_ACCESS_DENIED,
    ];

    remove_dir_retrying_windows_in_use_with(
        || {
            let idx = attempts;
            attempts += 1;

            if let Some(&code) = transient_codes.get(idx) {
                Err(std::io::Error::from_raw_os_error(code))
            } else {
                Ok(())
            }
        },
        |delay_ms| backoffs.push(delay_ms),
    )
    .expect("transient Windows 32/33/5 lock errors should succeed after bounded retries");

    assert_eq!(attempts, 4);
    assert_eq!(
        backoffs,
        spooky_core::files::WINDOWS_IO_RETRY_BACKOFF_MS[..3]
    );

    // 目录已不存在直接视为成功且零重试。
    let mut not_found_backoffs = Vec::new();
    remove_dir_retrying_windows_in_use_with(
        || Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone")),
        |delay| not_found_backoffs.push(delay),
    )
    .expect("NotFound should be treated as already cleaned");
    assert!(not_found_backoffs.is_empty());

    // 非瞬时错误立即返回，不无谓重试。
    let mut hard_attempts = 0usize;
    let hard_err = remove_dir_retrying_windows_in_use_with(
        || {
            hard_attempts += 1;
            Err(std::io::Error::other("non-transient"))
        },
        |_| panic!("non-transient error must not back off"),
    )
    .expect_err("non-transient error should propagate");
    assert_eq!(hard_attempts, 1);
    assert_eq!(hard_err.kind(), std::io::ErrorKind::Other);
}

#[tokio::test(flavor = "current_thread")]
async fn relay_queues_over_32_clients_and_offloads_blocking_callbacks_without_stalling_worker() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader};
    use tokio::sync::Semaphore;
    use tokio::task::JoinSet;

    // 1. 超过 32 并发连接（40 路并发双工流）必须异步排队并全部返回 `{"accepted":true}\n`，绝不丢包断连。
    let delivered = Arc::new(Mutex::new(Vec::<String>::new()));
    let delivered_sink = Arc::clone(&delivered);

    let core = Arc::new(
        ToolbarCallbackCore::new(Arc::new(move |cmd| {
            if let ScriptCallbackCommand::Notify { title, .. } = cmd {
                delivered_sink.lock().expect("delivered lock").push(title);
            }
        }))
        .expect("create callback core"),
    );

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CLIENTS));
    let force_shutdown = CancelToken::new();
    let mut in_flight = JoinSet::new();
    let total_clients = MAX_CONCURRENT_CLIENTS + 8;
    let mut client_tasks = Vec::with_capacity(total_clients);

    for idx in 0..total_clients {
        let (server_side, mut client_side) = tokio::io::duplex(4096);
        spawn_client_stream(
            server_side,
            &semaphore,
            &core,
            &force_shutdown,
            &mut in_flight,
        );

        let token = core.token().to_owned();
        client_tasks.push(tokio::spawn(async move {
            let line = format!(
                r#"{{"token":"{token}","id":"burst-{idx}","payload":{{"command":"notify","title":"msg-{idx}","body":""}}}}"#
            );
            client_side.write_all(line.as_bytes()).await.unwrap();
            client_side.write_all(b"\n").await.unwrap();
            client_side.flush().await.unwrap();

            let mut reply = String::new();
            let mut reader = AsyncBufReader::new(client_side);
            reader.read_line(&mut reply).await.unwrap();
            reply
        }));
    }

    for handle in client_tasks {
        let reply = handle.await.expect("client task should join");
        assert_eq!(reply, "{\"accepted\":true}\n");
    }

    while in_flight.join_next().await.is_some() {}
    assert_eq!(
        delivered.lock().expect("delivered lock").len(),
        total_clients
    );

    // 2. 在单线程 Tokio 运行时（`current_thread`）下，阻塞型模态回调必须运行于 `spawn_blocking`，
    // 不得卡死异步 I/O 线程：连接 1 阻塞期间，连接 2 必须能立即完成鉴权拒绝应答。
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let entered_slot = Arc::new(Mutex::new(Some(entered_tx)));
    let release_slot = Arc::new(Mutex::new(Some(release_rx)));

    let blocking_core = Arc::new(
        ToolbarCallbackCore::new(Arc::new(move |_| {
            if let Some(tx) = entered_slot.lock().expect("entered lock").take() {
                let _ = tx.send(());
            }

            if let Some(rx) = release_slot.lock().expect("release lock").take() {
                let _ = rx.recv();
            }
        }))
        .expect("create blocking core"),
    );

    let blocking_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CLIENTS));
    let blocking_shutdown = CancelToken::new();
    let mut blocking_in_flight = JoinSet::new();

    let (srv1, mut cli1) = tokio::io::duplex(4096);
    spawn_client_stream(
        srv1,
        &blocking_sem,
        &blocking_core,
        &blocking_shutdown,
        &mut blocking_in_flight,
    );

    let modal_req = format!(
        r#"{{"token":"{}","id":"modal-1","payload":{{"command":"dialog","title":"Confirm","message":"Wait","content":""}}}}"#,
        blocking_core.token()
    );
    cli1.write_all(modal_req.as_bytes()).await.unwrap();
    cli1.write_all(b"\n").await.unwrap();
    cli1.flush().await.unwrap();

    // 确定性等到模态回调确切进入阻塞等待态。
    entered_rx.await.expect("modal callback should start");

    // 此时模态回调仍在阻塞，连接 2 在同一单线程运行时上立即完成交互并收到应答。
    let (srv2, mut cli2) = tokio::io::duplex(4096);
    spawn_client_stream(
        srv2,
        &blocking_sem,
        &blocking_core,
        &blocking_shutdown,
        &mut blocking_in_flight,
    );

    let probe_req = r#"{"token":"wrong-token","id":"probe-2","payload":{"command":"notify","title":"x","body":""}}"#;
    cli2.write_all(probe_req.as_bytes()).await.unwrap();
    cli2.write_all(b"\n").await.unwrap();
    cli2.flush().await.unwrap();

    let mut probe_reply = String::new();
    let mut probe_reader = AsyncBufReader::new(cli2);
    probe_reader.read_line(&mut probe_reply).await.unwrap();
    assert_eq!(probe_reply, "{\"accepted\":false}\n");
    drop(probe_reader);

    // 放行模态回调并验证连接 1 正常收到 `{"accepted":true}\n`。
    release_tx.send(()).expect("release modal callback");

    let mut modal_reply = String::new();
    let mut modal_reader = AsyncBufReader::new(cli1);
    modal_reader.read_line(&mut modal_reply).await.unwrap();
    assert_eq!(modal_reply, "{\"accepted\":true}\n");
    drop(modal_reader);

    while blocking_in_flight.join_next().await.is_some() {}

    // 3. 并发许可耗尽时，排队等待信号量的连接在 `force_shutdown.cancel()` 后必须立即唤醒退出。
    let full_sem = Arc::new(Semaphore::new(1));
    let _held_permit = full_sem.clone().acquire_owned().await.unwrap();
    let queued_shutdown = CancelToken::new();
    let mut queued_set = JoinSet::new();

    let (srv_q, _cli_q) = tokio::io::duplex(1024);
    spawn_client_stream(srv_q, &full_sem, &core, &queued_shutdown, &mut queued_set);

    queued_shutdown.cancel();
    assert!(queued_set.join_next().await.is_some());
}

#[tokio::test]
async fn toolbar_callback_server_rejects_forged_token_replay_empty_title_and_oversized_payload() {
    let received = Arc::new(Mutex::new(Vec::<ScriptCallbackCommand>::new()));
    let received_sink = Arc::clone(&received);

    let server = ToolbarCallbackServer::start(Arc::new(move |cmd| {
        received_sink.lock().expect("received lock").push(cmd);
    }))
    .expect("start toolbar callback server");

    let port = server.port();
    let token = server.token().to_owned();

    // 1. 合法请求必须被接受并同步交付。
    let valid_payload = format!(
        r#"{{"token":"{token}","id":"req-1","payload":{{"command":"notify","title":"Hello","body":"World"}}}}"#
    );

    let reply = tokio::task::spawn_blocking(move || send_raw_line(port, valid_payload.as_bytes()))
        .await
        .expect("join client");

    assert_eq!(reply.as_deref(), Some("{\"accepted\":true}\n"));
    assert_eq!(received.lock().expect("lock").len(), 1);

    // 2. 重放相同 `id` 必须被拒绝，且不得再次调用 `on_command`。
    let replay_payload = format!(
        r#"{{"token":"{token}","id":"req-1","payload":{{"command":"diff-view","action":"toggle"}}}}"#
    );

    let replay_reply =
        tokio::task::spawn_blocking(move || send_raw_line(port, replay_payload.as_bytes()))
            .await
            .expect("join replay client");

    assert_eq!(replay_reply.as_deref(), Some("{\"accepted\":false}\n"));
    assert_eq!(received.lock().expect("lock").len(), 1);

    // 3. 伪造令牌（同长度差 1 位、短令牌、空令牌）必须全部拒绝。
    let mut forged_token = token.clone();
    let replacement = if forged_token.ends_with('0') {
        '1'
    } else {
        '0'
    };
    forged_token.pop();
    forged_token.push(replacement);

    for (idx, bad_token) in [forged_token.as_str(), "short-token", ""]
        .iter()
        .enumerate()
    {
        let bad_payload = format!(
            r#"{{"token":"{bad_token}","id":"forged-{idx}","payload":{{"command":"sidebar","action":"show"}}}}"#
        );

        let res = tokio::task::spawn_blocking(move || send_raw_line(port, bad_payload.as_bytes()))
            .await
            .expect("join forged client");

        assert_eq!(res.as_deref(), Some("{\"accepted\":false}\n"));
    }

    // 4. 空 `id`、超长 `id`（> 128 字节）、空标题（绕过 CLI 直接发 JSON）与非法 JSON 均必须拒绝。
    let max_id = "x".repeat(MAX_REQUEST_ID_BYTES);
    let max_id_payload = format!(
        r#"{{"token":"{token}","id":"{max_id}","payload":{{"command":"diff-view","action":"unified"}}}}"#
    );

    let max_id_res =
        tokio::task::spawn_blocking(move || send_raw_line(port, max_id_payload.as_bytes()))
            .await
            .expect("join max id client");

    assert_eq!(max_id_res.as_deref(), Some("{\"accepted\":true}\n"));

    let oversized_id = "y".repeat(MAX_REQUEST_ID_BYTES + 1);

    for bad_raw in [
        format!(
            r#"{{"token":"{token}","id":"","payload":{{"command":"diff-view","action":"unified"}}}}"#
        ),
        format!(
            r#"{{"token":"{token}","id":"{oversized_id}","payload":{{"command":"diff-view","action":"unified"}}}}"#
        ),
        format!(
            r#"{{"token":"{token}","id":"empty-notify","payload":{{"command":"notify","title":"","body":"x"}}}}"#
        ),
        format!(
            r#"{{"token":"{token}","id":"empty-dialog","payload":{{"command":"dialog","title":"","message":"m","content":"c"}}}}"#
        ),
        "{not-json".to_owned(),
    ] {
        let res = tokio::task::spawn_blocking(move || send_raw_line(port, bad_raw.as_bytes()))
            .await
            .expect("join malformed client");

        assert_eq!(res.as_deref(), Some("{\"accepted\":false}\n"));
    }

    // 5. 超过 8 MiB 的单条报文必须被拒绝，且服务端保持健壮继续接受后续合法请求。
    let oversized_res = tokio::task::spawn_blocking(move || {
        let mut huge = Vec::with_capacity(MAX_TOOLBAR_MESSAGE_BYTES + 256);
        huge.extend_from_slice(br#"{"token":""#);
        huge.extend_from_slice(&vec![b'a'; MAX_TOOLBAR_MESSAGE_BYTES + 128]);
        send_raw_line(port, &huge)
    })
    .await
    .expect("join oversized client");

    assert!(
        oversized_res.is_none() || oversized_res.as_deref() == Some("{\"accepted\":false}\n"),
        "expected oversized request rejection, got: {oversized_res:?}"
    );

    let after_huge = format!(
        r#"{{"token":"{token}","id":"req-after-huge","payload":{{"command":"sidebar","action":"floating"}}}}"#
    );

    let after_res = tokio::task::spawn_blocking(move || send_raw_line(port, after_huge.as_bytes()))
        .await
        .expect("join recovery client");

    assert_eq!(after_res.as_deref(), Some("{\"accepted\":true}\n"));

    server.finish_gracefully().await;

    let commands = received.lock().expect("lock").clone();
    assert_eq!(
        commands,
        vec![
            ScriptCallbackCommand::Notify {
                title: "Hello".to_owned(),
                body: "World".to_owned(),
            },
            ScriptCallbackCommand::DiffView {
                action: ScriptDiffViewAction::Unified,
            },
            ScriptCallbackCommand::Sidebar {
                action: ScriptSidebarAction::Floating,
            },
        ]
    );
}

#[tokio::test]
async fn toolbar_callback_server_delivers_connected_client_payload_after_finish_gracefully_starts()
{
    let received = Arc::new(Mutex::new(Vec::<ScriptCallbackCommand>::new()));
    let received_sink = Arc::clone(&received);

    let server = ToolbarCallbackServer::start(Arc::new(move |cmd| {
        received_sink.lock().expect("received lock").push(cmd);
    }))
    .expect("start callback server");

    let port = server.port();
    let token = server.token().to_owned();
    let mut listener_closed_rx = server.listener_closed_watcher();

    // 1. 在 `finish_gracefully()` 调用之前先建立 TCP 连接，但暂不发送请求行。
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect before close");

    // 2. 启动 `finish_gracefully()` 并确定性等待其关闭监听套接字（此时已连上的连接已进入在途排空集合）。
    let finish_task = tokio::spawn(server.finish_gracefully());

    listener_closed_rx
        .wait_for(|&closed| closed)
        .await
        .expect("listener closed watcher should report true");

    // 3. 监听关闭后，再经原有已连接套接字写入完整 JSON 行，仍须被完整交付并收到 `{"accepted":true}\n`。
    let payload = format!(
        r#"{{"token":"{token}","id":"post-finish-write","payload":{{"command":"notify","title":"late-write","body":"delivered"}}}}"#
    );

    let reply = tokio::task::spawn_blocking(move || {
        stream.write_all(payload.as_bytes()).expect("write payload");
        stream.write_all(b"\n").expect("write newline");
        stream.flush().expect("flush payload");

        let mut line = String::new();
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut line).expect("read reply");
        line
    })
    .await
    .expect("join client writer");

    assert_eq!(reply, "{\"accepted\":true}\n");

    finish_task
        .await
        .expect("finish_gracefully should join cleanly");

    assert_eq!(
        *received.lock().expect("received lock"),
        vec![ScriptCallbackCommand::Notify {
            title: "late-write".to_owned(),
            body: "delivered".to_owned(),
        }]
    );
}

#[tokio::test]
async fn toolbar_callback_server_abort_and_join_unblocks_silent_connected_client_immediately() {
    let server = ToolbarCallbackServer::start(Arc::new(|_| {})).expect("start callback server");

    let port = server.port();
    let mut accepted_rx = server.accepted_count_watcher();

    // 连上 TCP 后保持静默不发 `\n` 且不关闭套接字，确定性等到服务端已接收该连接并阻塞在读取循环中。
    let silent_stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect silent");

    accepted_rx
        .wait_for(|&count| count >= 1)
        .await
        .expect("server should accept silent connection");

    // 在静默连接仍保持打开的情况下调用 `abort_and_join()`，必须立刻干净退出而不卡在读超时。
    server.abort_and_join().await;

    drop(silent_stream);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn toolbar_callback_server_prevents_ghost_delivery_when_closed_mid_concurrent_requests() {
    // 使用确定性屏障让 C1 持锁停在回调内，期间并发到达的 C2 排队等待交付锁；
    // 关闭核心后放行 C1，C2 获得交付锁后必须复检 `closed` 并被拒绝，严禁产生幽灵回调。
    let entered_c1 = Arc::new(Barrier::new(2));
    let release_c1 = Arc::new(Barrier::new(2));
    let received = Arc::new(Mutex::new(Vec::<ScriptCallbackCommand>::new()));

    let entered_cb = Arc::clone(&entered_c1);
    let release_cb = Arc::clone(&release_c1);
    let received_cb = Arc::clone(&received);

    let server = ToolbarCallbackServer::start(Arc::new(move |cmd| {
        received_cb.lock().expect("received lock").push(cmd);

        if received_cb.lock().expect("received lock").len() == 1 {
            entered_cb.wait();
            release_cb.wait();
        }
    }))
    .expect("start callback server for concurrency race test");

    let port = server.port();
    let token = server.token().to_owned();

    let payload_c1 = format!(
        r#"{{"token":"{token}","id":"race-c1","payload":{{"command":"notify","title":"first","body":""}}}}"#
    );
    let payload_c2 = format!(
        r#"{{"token":"{token}","id":"race-c2","payload":{{"command":"notify","title":"ghost","body":""}}}}"#
    );

    let c1_task = tokio::task::spawn_blocking(move || send_raw_line(port, payload_c1.as_bytes()));

    // 等待 C1 确切进入 `on_command`（此时已持有 `delivery_lock`）。
    let entered_waiter = Arc::clone(&entered_c1);
    tokio::task::spawn_blocking(move || entered_waiter.wait())
        .await
        .expect("join c1 entry barrier");

    // 启动 C2 并确保其已把完整请求行写入套接字（随后阻塞在 `delivery_lock` 上）。
    let c2_stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect c2");
    let mut c2_writer = c2_stream.try_clone().expect("clone c2 stream");
    c2_writer
        .write_all(payload_c2.as_bytes())
        .and_then(|()| c2_writer.write_all(b"\n"))
        .and_then(|()| c2_writer.flush())
        .expect("write c2 request");

    let c2_task = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        let mut reader = BufReader::new(c2_stream);
        let _ = reader.read_line(&mut line);
        line
    });

    // 关闭回调核心后再放行 C1；无论 C2 何时拿到 `delivery_lock`，都必须看到 `closed == true` 并被拒绝。
    server.close_core();

    let release_waiter = Arc::clone(&release_c1);
    tokio::task::spawn_blocking(move || release_waiter.wait())
        .await
        .expect("join c1 release barrier");

    let c1_reply = c1_task.await.expect("join c1");
    let c2_reply = c2_task.await.expect("join c2");

    assert_eq!(c1_reply.as_deref(), Some("{\"accepted\":true}\n"));
    assert_eq!(c2_reply, "{\"accepted\":false}\n");

    server.finish_gracefully().await;

    assert_eq!(
        *received.lock().expect("received lock"),
        vec![ScriptCallbackCommand::Notify {
            title: "first".to_owned(),
            body: String::new(),
        }]
    );
}

#[tokio::test]
async fn end_to_end_script_runner_delivers_commands_in_order_and_cleans_temp_dir() {
    let repo_dir = TempDirGuard::new("e2e-repo");
    let temp_root = TempDirGuard::new("e2e-temp-root");

    let runner = WindowsScriptRunner::new(spooky_callback_binary()).with_temp_root(&temp_root.path);

    let received = Arc::new(Mutex::new(Vec::<ScriptCallbackCommand>::new()));
    let received_sink = Arc::clone(&received);

    #[cfg(windows)]
    let script = concat!(
        "if ($null -ne $env:__SPOOKY_PS_SCRIPT__) { exit 99 }\r\n",
        "spooky notify '构建完成 \"v1\"' \"第一行`n第二行\"\r\n",
        "spooky dialog '发布确认' '含空格 说明' \"详情`n内容\"\r\n",
        "spooky diff-view side-by-side\r\n",
        "spooky sidebar toggle-visibility\r\n",
        "Write-Output '标准输出-中文'\r\n",
        "[Console]::Error.WriteLine('标准错误-提示')\r\n",
        "Remove-Item -LiteralPath 'Z:\\spooky-definitely-missing-file' -ErrorAction SilentlyContinue\r\n",
    );

    #[cfg(not(windows))]
    let script = "\u{FEFF}#!/bin/sh\r\n\
set -eu\r\n\
spooky notify '构建完成 \"v1\"' '第一行\n第二行'\r\n\
spooky dialog '发布确认' '含空格 说明' '详情\n内容'\r\n\
spooky diff-view side-by-side\r\n\
spooky sidebar toggle-visibility\r\n\
printf '标准输出-中文\\n'\r\n\
printf '标准错误-提示\\n' >&2\r\n";

    let request = ScriptExecutionRequest {
        script: script.to_owned(),
        repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
        environment: inherited_test_env(),
    };

    let result = runner
        .run(
            request,
            Arc::new(move |cmd| {
                received_sink.lock().expect("received lock").push(cmd);
            }),
            CancelToken::new(),
        )
        .await
        .expect("toolbar script should succeed");

    assert_eq!(result.exit_code, Some(0));
    assert_eq!(result.termination_signal, None);
    assert!(result.output.contains("标准输出-中文"));
    assert!(result.output.contains("标准错误-提示"));

    assert_eq!(
        *received.lock().expect("received lock"),
        vec![
            ScriptCallbackCommand::Notify {
                title: "构建完成 \"v1\"".to_owned(),
                body: "第一行\n第二行".to_owned(),
            },
            ScriptCallbackCommand::Dialog {
                title: "发布确认".to_owned(),
                message: "含空格 说明".to_owned(),
                content: "详情\n内容".to_owned(),
            },
            ScriptCallbackCommand::DiffView {
                action: ScriptDiffViewAction::SideBySide,
            },
            ScriptCallbackCommand::Sidebar {
                action: ScriptSidebarAction::ToggleVisibility,
            },
        ]
    );

    // 运行完成后私有临时会话目录必须被彻底移除，不得残留。
    let remaining: Vec<_> = fs::read_dir(&temp_root.path)
        .expect("read temp root")
        .collect();
    assert!(
        remaining.is_empty(),
        "expected temp root to be empty after completion, found {remaining:?}"
    );
}

#[tokio::test]
async fn end_to_end_script_runner_propagates_invalid_spooky_usage_and_nonzero_exit() {
    let repo_dir = TempDirGuard::new("e2e-usage-repo");
    let temp_root = TempDirGuard::new("e2e-usage-temp");

    let runner = WindowsScriptRunner::new(spooky_callback_binary()).with_temp_root(&temp_root.path);

    #[cfg(windows)]
    let script = "spooky diff-view invalid-mode\r\nexit $LASTEXITCODE\r\n";

    #[cfg(not(windows))]
    let script = "spooky diff-view invalid-mode\ncode=$?\nexit \"$code\"\n";

    let request = ScriptExecutionRequest {
        script: script.to_owned(),
        repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
        environment: inherited_test_env(),
    };

    let result = runner
        .run(request, Arc::new(|_| {}), CancelToken::new())
        .await
        .expect("script exits cleanly with status 2");

    assert_eq!(result.exit_code, Some(2));
    assert!(
        result.output.contains(SCRIPT_COMMAND_USAGE),
        "expected SCRIPT_COMMAND_USAGE in output, got:\n{}",
        result.output
    );

    assert_eq!(
        fs::read_dir(&temp_root.path)
            .expect("read temp root")
            .count(),
        0
    );
}

#[tokio::test]
async fn end_to_end_script_runner_preserves_shebang_rejects_bad_binary_and_validates_workdir() {
    let repo_dir = TempDirGuard::new("e2e-shebang-repo");
    let temp_root = TempDirGuard::new("e2e-shebang-temp");

    let runner = WindowsScriptRunner::new(spooky_callback_binary()).with_temp_root(&temp_root.path);

    // 1. 不存在的解释器必须返回 `LaunchFailed` 且诊断文本保留 `#!` 首行。
    let missing_interp_request = ScriptExecutionRequest {
        script: "#!/nonexistent/spooky-missing-interpreter-999\necho never\n".to_owned(),
        repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
        environment: inherited_test_env(),
    };

    let err = runner
        .run(missing_interp_request, Arc::new(|_| {}), CancelToken::new())
        .await
        .expect_err("missing interpreter should fail");

    match err {
        ScriptRunnerError::LaunchFailed { diagnostic } => {
            assert!(
                diagnostic.starts_with("#!/nonexistent/spooky-missing-interpreter-999\n"),
                "expected shebang first line in diagnostic, got: {diagnostic}"
            );
        }

        other => panic!("expected LaunchFailed, got: {other:?}"),
    }

    assert_eq!(
        fs::read_dir(&temp_root.path)
            .expect("read temp root")
            .count(),
        0
    );

    // 2. 悬空符号链接或不可执行文件作为 `spooky-callback` 必须在准备阶段直接返回 `PreparationFailed` 并清理临时目录。
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let bad_dir = TempDirGuard::new("e2e-bad-cb");
        let dangling_link = bad_dir.path.join("dangling-spooky-callback");
        symlink(bad_dir.path.join("missing-target"), &dangling_link)
            .expect("create dangling symlink");

        let dangling_runner =
            WindowsScriptRunner::new(&dangling_link).with_temp_root(&temp_root.path);

        let dangling_err = dangling_runner
            .run(
                ScriptExecutionRequest {
                    script: "echo hi".to_owned(),
                    repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
                    environment: inherited_test_env(),
                },
                Arc::new(|_| {}),
                CancelToken::new(),
            )
            .await
            .expect_err("dangling symlink must fail preparation");

        assert!(matches!(
            dangling_err,
            ScriptRunnerError::PreparationFailed { .. }
        ));

        let non_exec = bad_dir.path.join("non-exec-callback");
        fs::write(&non_exec, b"not executable").expect("write non-exec file");
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o600)).expect("set 0600");

        let non_exec_runner = WindowsScriptRunner::new(&non_exec).with_temp_root(&temp_root.path);

        let non_exec_err = non_exec_runner
            .run(
                ScriptExecutionRequest {
                    script: "echo hi".to_owned(),
                    repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
                    environment: inherited_test_env(),
                },
                Arc::new(|_| {}),
                CancelToken::new(),
            )
            .await
            .expect_err("non-executable callback binary must fail preparation");

        assert!(matches!(
            non_exec_err,
            ScriptRunnerError::PreparationFailed { .. }
        ));

        assert_eq!(
            fs::read_dir(&temp_root.path)
                .expect("read temp root")
                .count(),
            0
        );
    }

    // 3. 不存在的本机仓库工作目录必须返回清晰 `LaunchFailed`。
    let missing_dir = repo_dir.path.join("does-not-exist");
    let missing_dir_err = runner
        .run(
            ScriptExecutionRequest {
                script: "echo hi".to_owned(),
                repository: EngineRepositoryLocation::local(missing_dir.to_string_lossy()),
                environment: inherited_test_env(),
            },
            Arc::new(|_| {}),
            CancelToken::new(),
        )
        .await
        .expect_err("missing local workdir must fail");

    assert!(matches!(
        missing_dir_err,
        ScriptRunnerError::LaunchFailed { .. }
    ));

    // 4. 远端仓库位置解析到用户主目录（`USERPROFILE` / `HOME`）。
    let custom_home = TempDirGuard::new("e2e-remote-home");
    let mut remote_env = inherited_test_env();

    remote_env.insert(
        "HOME".to_owned(),
        custom_home.path.to_string_lossy().into_owned(),
    );
    remote_env.insert(
        "USERPROFILE".to_owned(),
        custom_home.path.to_string_lossy().into_owned(),
    );

    let resolved_win = resolve_working_directory(
        &EngineRepositoryLocation::remote("devbox", "/srv/app"),
        &remote_env,
        TargetPlatform::Windows,
    )
    .expect("resolve remote workdir on Windows");
    assert_eq!(resolved_win, custom_home.path);

    let resolved_unix = resolve_working_directory(
        &EngineRepositoryLocation::remote("devbox", "/srv/app"),
        &remote_env,
        TargetPlatform::Unix,
    )
    .expect("resolve remote workdir on Unix");
    assert_eq!(resolved_unix, custom_home.path);
}

#[tokio::test]
async fn end_to_end_script_runner_truncates_over_64kib_multibyte_utf8_output_cleanly() {
    let repo_dir = TempDirGuard::new("e2e-large-out-repo");
    let temp_root = TempDirGuard::new("e2e-large-out-temp");

    let runner = WindowsScriptRunner::new(spooky_callback_binary()).with_temp_root(&temp_root.path);

    // 产生超过 100 KiB 的多字节 UTF-8 中文输出，并在末尾附带可验证的哨兵标记。
    #[cfg(windows)]
    let script = concat!(
        "$chunk = ('幽灵中文测试输出块' * 64) + \"`n\"\r\n",
        "for ($i = 0; $i -lt 80; $i++) { [Console]::Out.Write($chunk) }\r\n",
        "[Console]::Out.Write('__TAIL_END_MARKER__')\r\n",
    );

    #[cfg(not(windows))]
    let script = "#!/bin/sh\n\
set -eu\n\
chunk='幽灵中文测试输出块幽灵中文测试输出块幽灵中文测试输出块幽灵中文测试输出块'\n\
i=0\n\
while [ \"$i\" -lt 1000 ]; do\n\
    printf '%s\\n' \"$chunk\"\n\
    i=$((i + 1))\n\
done\n\
printf '__TAIL_END_MARKER__'\n";

    let request = ScriptExecutionRequest {
        script: script.to_owned(),
        repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
        environment: inherited_test_env(),
    };

    let result = runner
        .run(request, Arc::new(|_| {}), CancelToken::new())
        .await
        .expect("large output script should succeed");

    assert_eq!(result.exit_code, Some(0));
    assert!(result.output.len() <= SCRIPT_OUTPUT_LIMIT);
    assert!(
        result.output.len() > SCRIPT_OUTPUT_LIMIT - 64,
        "expected rolling tail near 64 KiB, got {} bytes",
        result.output.len()
    );
    assert!(
        !result.output.contains('\u{FFFD}'),
        "truncated UTF-8 output must not contain replacement character"
    );
    assert!(result.output.ends_with("__TAIL_END_MARKER__"));
}

#[tokio::test]
async fn end_to_end_script_runner_cancels_deterministically_on_ready_signal_and_cleans_up() {
    let repo_dir = TempDirGuard::new("e2e-cancel-repo");
    let temp_root = TempDirGuard::new("e2e-cancel-temp");

    let runner = WindowsScriptRunner::new(spooky_callback_binary()).with_temp_root(&temp_root.path);

    // 1. 预先取消的令牌必须立即返回 `Cancelled` 且不创建临时会话目录。
    let pre_cancelled = CancelToken::new();
    pre_cancelled.cancel();

    let pre_err = runner
        .run(
            ScriptExecutionRequest {
                script: "echo never".to_owned(),
                repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
                environment: inherited_test_env(),
            },
            Arc::new(|_| {}),
            pre_cancelled,
        )
        .await
        .expect_err("pre-cancelled token should immediately cancel");

    assert_eq!(pre_err, ScriptRunnerError::Cancelled);
    assert_eq!(
        fs::read_dir(&temp_root.path)
            .expect("read temp root")
            .count(),
        0
    );

    // 2. 运行中取消：脚本发出 `spooky notify "ready"` 同步报到后立即在回调内触发取消（零 sleep 延时）。
    let cancel = CancelToken::new();
    let cancel_on_ready = cancel.clone();
    let saw_ready = Arc::new(Mutex::new(false));
    let saw_ready_sink = Arc::clone(&saw_ready);

    #[cfg(windows)]
    let blocking_script = concat!(
        "spooky notify 'ready'\r\n",
        "if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }\r\n",
        "Wait-Event\r\n",
    );

    #[cfg(not(windows))]
    let blocking_script = "#!/bin/sh\n\
spooky notify 'ready' || exit 1\n\
tail -f /dev/null &\n\
wait\n";

    let err = runner
        .run(
            ScriptExecutionRequest {
                script: blocking_script.to_owned(),
                repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
                environment: inherited_test_env(),
            },
            Arc::new(move |cmd| {
                if matches!(&cmd, ScriptCallbackCommand::Notify { title, .. } if title == "ready") {
                    *saw_ready_sink.lock().expect("saw_ready lock") = true;
                    cancel_on_ready.cancel();
                }
            }),
            cancel,
        )
        .await
        .expect_err("script should be cancelled after ready notification");

    assert_eq!(err, ScriptRunnerError::Cancelled);
    assert!(*saw_ready.lock().expect("saw_ready lock"));

    // 取消并回收进程树后，私有临时会话目录必须已被彻底删除。
    let remaining: Vec<_> = fs::read_dir(&temp_root.path)
        .expect("read temp root")
        .collect();
    assert!(
        remaining.is_empty(),
        "expected temp root to be empty after cancellation, found {remaining:?}"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn end_to_end_windows_cmd_utf8_and_powershell_terminating_error() {
    let repo_dir = TempDirGuard::new("e2e-win-utf8-repo");
    let temp_root = TempDirGuard::new("e2e-win-utf8-temp");

    let runner = WindowsScriptRunner::new(spooky_callback_binary()).with_temp_root(&temp_root.path);

    let received = Arc::new(Mutex::new(Vec::<ScriptCallbackCommand>::new()));
    let received_sink = Arc::clone(&received);

    // 1. `#!cmd` 经 `chcp 65001` 与内部变量清空后应无损输出中文 UTF-8 并送达回调。
    let cmd_script = concat!(
        "#!cmd\r\n",
        "@echo off\r\n",
        "if defined __SPOOKY_CMD_QUOTE__ exit /b 98\r\n",
        "if defined __SPOOKY_CMD_SCRIPT__ exit /b 99\r\n",
        "echo 批处理中文输出\r\n",
        "spooky notify \"批处理通知\" \"UTF-8 正常\"\r\n",
    );

    let cmd_result = runner
        .run(
            ScriptExecutionRequest {
                script: cmd_script.to_owned(),
                repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
                environment: inherited_test_env(),
            },
            Arc::new(move |cmd| {
                received_sink.lock().expect("received lock").push(cmd);
            }),
            CancelToken::new(),
        )
        .await
        .expect("cmd script should succeed");

    assert_eq!(cmd_result.exit_code, Some(0));
    assert!(
        cmd_result.output.contains("批处理中文输出"),
        "expected UTF-8 output from cmd.exe, got: {:?}",
        cmd_result.output
    );
    assert_eq!(
        *received.lock().expect("received lock"),
        vec![ScriptCallbackCommand::Notify {
            title: "批处理通知".to_owned(),
            body: "UTF-8 正常".to_owned(),
        }]
    );

    // 2. PowerShell 未捕获终止异常必须以 UTF-8 输出异常文案并返回非零退出码 `1`。
    let ps_throw = runner
        .run(
            ScriptExecutionRequest {
                script: "throw '中文终止异常'".to_owned(),
                repository: EngineRepositoryLocation::local(repo_dir.path.to_string_lossy()),
                environment: inherited_test_env(),
            },
            Arc::new(|_| {}),
            CancelToken::new(),
        )
        .await
        .expect("throwing PowerShell script should return exit status");

    assert_eq!(ps_throw.exit_code, Some(1));
    assert!(
        ps_throw.output.contains("中文终止异常"),
        "expected UTF-8 error message from PowerShell throw, got: {:?}",
        ps_throw.output
    );

    assert_eq!(
        fs::read_dir(&temp_root.path)
            .expect("read temp root")
            .count(),
        0
    );
}

#[test]
fn windows_interpreter_validates_env_paths_blocks_cmd_volume_guid_and_fixes_ps_bootstrap() {
    let session_dir = Path::new(r"C:\Temp\Spooky-Script-1");

    // 1. `ProgramFiles` / `ProgramFiles(x86)` / `SystemRoot` / `COMSPEC` 传入相对路径时绝不拼出相对可执行路径。
    let mut relative_env = HashMap::new();
    relative_env.insert("ProgramFiles".to_owned(), r".\evil-pf".to_owned());
    relative_env.insert("ProgramFiles(x86)".to_owned(), r"..\evil-pf86".to_owned());
    relative_env.insert("SystemRoot".to_owned(), r"C:evil-win".to_owned());
    relative_env.insert("COMSPEC".to_owned(), r".\evil-cmd.exe".to_owned());
    relative_env.insert("Path".to_owned(), String::new());

    let relative_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &relative_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let poison_fs = mock_windows_fs(&[
        r".\evil-pf\PowerShell\7\pwsh.exe",
        r"..\evil-pf86\PowerShell\7\pwsh.exe",
        r"C:evil-win\System32\WindowsPowerShell\v1.0\powershell.exe",
        r".\evil-cmd.exe",
        r"C:evil-win\System32\cmd.exe",
    ]);

    assert!(matches!(
        plan_script_invocation_with("Write-Output 1", session_dir, &relative_ctx, &poison_fs),
        Err(ScriptRunnerError::LaunchFailed { .. })
    ));

    assert!(matches!(
        plan_script_invocation_with("#!cmd\necho hi", session_dir, &relative_ctx, &poison_fs),
        Err(ScriptRunnerError::LaunchFailed { .. })
    ));

    // 2. 双引号包裹的合法绝对目录型环境变量与 `COMSPEC` 应去引号后正常解析。
    let mut quoted_env = HashMap::new();
    quoted_env.insert(
        "ProgramFiles".to_owned(),
        r#""D:\Program Files""#.to_owned(),
    );
    quoted_env.insert("SystemRoot".to_owned(), r#""D:\Windows""#.to_owned());
    quoted_env.insert("COMSPEC".to_owned(), r#""E:\CustomCmd\cmd.exe""#.to_owned());

    let quoted_ctx = InterpreterSearchContext {
        platform: TargetPlatform::Windows,
        environment: &quoted_env,
        git_bash_search_paths: &[],
        powershell_search_paths: &[],
        git_registry_install_paths: &[],
    };

    let pwsh_plan = plan_script_invocation_with(
        "Write-Output 1",
        session_dir,
        &quoted_ctx,
        mock_windows_fs(&[r"D:\Program Files\PowerShell\7\pwsh.exe"]),
    )
    .expect("quoted ProgramFiles should resolve pwsh.exe");
    assert_eq!(
        pwsh_plan.executable,
        r"D:\Program Files\PowerShell\7\pwsh.exe"
    );

    let win_ps_plan = plan_script_invocation_with(
        "#!powershell\nWrite-Output 1",
        session_dir,
        &quoted_ctx,
        mock_windows_fs(&[r"D:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"]),
    )
    .expect("quoted SystemRoot should resolve powershell.exe");
    assert_eq!(
        win_ps_plan.executable,
        r"D:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    );

    let comspec_plan = plan_script_invocation_with(
        "#!cmd\necho hi",
        session_dir,
        &quoted_ctx,
        mock_windows_fs(&[r"E:\CustomCmd\cmd.exe"]),
    )
    .expect("quoted COMSPEC should resolve cmd.exe");
    assert_eq!(comspec_plan.executable, r"E:\CustomCmd\cmd.exe");

    // 3. `cmd.exe` 启动前必须拦截 `\\?\Volume{GUID}\...` 无盘符卷工作目录（不区分大小写与斜杠方向）。
    for vol_dir in [
        r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\repo",
        r"\\?\volume{12345678-1234-1234-1234-123456789abc}\repo",
        "//?/Volume{12345678-1234-1234-1234-123456789abc}/repo",
    ] {
        assert!(
            matches!(
                validate_invocation_working_directory(
                    &comspec_plan,
                    Path::new(vol_dir),
                    TargetPlatform::Windows,
                ),
                Err(ScriptRunnerError::LaunchFailed { .. })
            ),
            "expected cmd.exe to reject volume GUID working directory: {vol_dir}"
        );
    }

    // 4. `POWERSHELL_UTF8_BOOTSTRAP` 必须将 `$global:LASTEXITCODE` 清空为 `$null`，
    // 并经 `Parser::ParseFile` + `GetScriptBlock()` 执行后以 `exit 0` 收尾，
    // 与原生 `pwsh -File` 退出码契约对齐：显式 `exit N` 直接透传，未捕获终止错误返回 `1`，
    // 常规命令与非终止错误执行至文件末尾返回 `0` 且绝不泄漏陈旧 `$LASTEXITCODE`。
    assert!(POWERSHELL_UTF8_BOOTSTRAP.contains("$global:LASTEXITCODE = $null"));
    assert!(POWERSHELL_UTF8_BOOTSTRAP.contains("Parser]::ParseFile"));
    assert!(POWERSHELL_UTF8_BOOTSTRAP.contains("GetScriptBlock()"));
    assert!(POWERSHELL_UTF8_BOOTSTRAP.ends_with("& $private:__spookyAst.GetScriptBlock(); exit 0"));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains("if (-not $?)"));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains("exit $LASTEXITCODE"));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains('"'));
    assert!(!POWERSHELL_UTF8_BOOTSTRAP.contains('\n'));
}

#[cfg(windows)]
#[tokio::test]
async fn end_to_end_windows_powershell_write_error_and_exit_code_semantics() {
    let repo_dir = TempDirGuard::new("e2e-win-ps-exit-repo");
    let temp_root = TempDirGuard::new("e2e-win-ps-exit-temp");

    let runner = WindowsScriptRunner::new(spooky_callback_binary()).with_temp_root(&temp_root.path);

    let run_script = |script: &str| {
        let runner = runner.clone();
        let repo = EngineRepositoryLocation::local(repo_dir.path.to_string_lossy());
        let text = script.to_owned();

        async move {
            runner
                .run(
                    ScriptExecutionRequest {
                        script: text,
                        repository: repo,
                        environment: inherited_test_env(),
                    },
                    Arc::new(|_| {}),
                    CancelToken::new(),
                )
                .await
                .expect("script execution should finish")
        }
    };

    // 1. 非终止 `Write-Error` 后显式 `exit 0`，进程退出码必须保持 `0`。
    let write_error_then_exit_0 = run_script("Write-Error 'non-fatal warning'\r\nexit 0\r\n").await;
    assert_eq!(write_error_then_exit_0.exit_code, Some(0));

    // 2. 非终止 `Write-Error` 后显式 `exit 7`，进程退出码必须精确透传 `7`。
    let write_error_then_exit_7 = run_script("Write-Error 'non-fatal warning'\r\nexit 7\r\n").await;
    assert_eq!(write_error_then_exit_7.exit_code, Some(7));

    // 3. 前序原生命令退出 `128` 后触发非终止 `Write-Error`（无 `exit`），与原生 `pwsh -File` 对齐返回 `0` 且不泄漏陈旧 `128`。
    let stale_native_then_non_terminating_write_error =
        run_script("cmd /c \"exit 128\"\r\nWrite-Error 'non-terminating'\r\n").await;
    assert_eq!(
        stale_native_then_non_terminating_write_error.exit_code,
        Some(0)
    );

    // 4. 前序原生命令退出 `128` 后触发终止错误 `Write-Error ... -ErrorAction Stop`，未捕获异常返回 `1` 且不泄漏陈旧 `128`。
    let stale_native_then_terminating_write_error =
        run_script("cmd /c \"exit 128\"\r\nWrite-Error 'powershell failure' -ErrorAction Stop\r\n")
            .await;
    assert_eq!(stale_native_then_terminating_write_error.exit_code, Some(1));

    // 5. 前序原生命令退出 `128` 后被脚本正常处理且无后续错误，退出码必须为 `0`。
    let stale_native_handled =
        run_script("cmd /c \"exit 128\"\r\nWrite-Output 'handled'\r\n").await;
    assert_eq!(stale_native_handled.exit_code, Some(0));

    // 6. 语法错误脚本必须输出诊断并返回 `1`。
    let syntax_error = run_script("if (\r\n").await;
    assert_eq!(syntax_error.exit_code, Some(1));
}
