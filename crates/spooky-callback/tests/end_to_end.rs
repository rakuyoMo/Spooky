//! `spooky-callback` 二进制端到端集成测试，通过真实 `TcpCallbackRelay` 验证所有回调模式、超时与安全拦截。

use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use spooky_core::callback::{CallbackHandler, CallbackKind, CallbackRequest, TcpCallbackRelay};
use spooky_core::files::strip_windows_verbatim_prefix;
use spooky_core::git::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, GitRunner, GitRuntime, LocalGitSettings,
    global_git_options,
};
use spooky_core::history::{SignatureStatus, verify_commit_signatures, verify_tag_signature};
use spooky_core::process::platform::{null_device_path, resolve_executable};
use spooky_core::process::{EnvOverride, ProcessEnvironment};
use spooky_core::runtime::{CancelToken, runtime};

/// 编译期注入的 `spooky-callback` 原生可执行文件路径。
const CALLBACK_BIN: &str = env!("CARGO_BIN_EXE_spooky-callback");

/// 生成隔离临时测试目录的递增序号。
static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// 测试用临时目录守卫，退出作用域时自动删除整个目录树。
struct TempDirGuard {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDirGuard {
    /// 创建带 `0700` 权限的隔离测试临时目录。
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();

        let base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);

        let path = base.join(format!("spooky-cb-e2e-{label}-{pid}-{seq}"));
        fs::create_dir_all(&path).expect("create e2e temp directory");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("set 0700 permissions on temp dir");
        }

        Self { path }
    }

    /// 在当前临时目录下创建用于中继鉴权的 `session.json` 文件。
    fn write_session_json(&self, port: u16, token: &str) {
        let session_file = self.path.join("session.json");
        let payload = format!(r#"{{"port":{port},"token":"{token}"}}"#);
        fs::write(&session_file, payload).expect("write session.json");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&session_file, fs::Permissions::from_mode(0o600))
                .expect("set 0600 permissions on session.json");
        }
    }

    /// 在 Unix 平台上创建指向 `spooky-callback` 的模式后缀符号链接。
    #[cfg(unix)]
    fn create_callback_symlink(&self, suffix: &str) -> PathBuf {
        let link_path = self.path.join(format!("callback{suffix}"));
        std::os::unix::fs::symlink(CALLBACK_BIN, &link_path).expect("create callback symlink");
        link_path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 端到端测试用回调应答生成器类型别名。
type MockResponder = Box<dyn Fn(&CallbackRequest) -> Option<String> + Send + Sync>;

/// 可记录请求历史与取消通知的同步/挂起回调处理器。
struct MockHandler {
    /// 收到请求时用于生成应答的闭包；返回 `None` 代表用户拒绝。
    responder: MockResponder,

    /// 是否永远挂起请求，用于触发中继超时取消。
    hang_forever: bool,

    /// 已接收到的全部请求记录。
    requests: Mutex<Vec<CallbackRequest>>,

    /// 每次收到取消回调时写入请求标识的无丢失通道发送端。
    cancel_tx: Mutex<mpsc::Sender<String>>,
}

impl MockHandler {
    /// 创建立即返回指定应答的测试处理器，并同时返回取消通知接收端。
    fn immediate<F>(responder: F) -> (Arc<Self>, mpsc::Receiver<String>)
    where
        F: Fn(&CallbackRequest) -> Option<String> + Send + Sync + 'static,
    {
        let (cancel_tx, cancel_rx) = mpsc::channel();

        let handler = Arc::new(Self {
            responder: Box::new(responder),
            hang_forever: false,
            requests: Mutex::new(Vec::new()),
            cancel_tx: Mutex::new(cancel_tx),
        });

        (handler, cancel_rx)
    }

    /// 创建永远挂起直到超时或注销才结束的测试处理器。
    fn hanging() -> (Arc<Self>, mpsc::Receiver<String>) {
        let (cancel_tx, cancel_rx) = mpsc::channel();

        let handler = Arc::new(Self {
            responder: Box::new(|_| None),
            hang_forever: true,
            requests: Mutex::new(Vec::new()),
            cancel_tx: Mutex::new(cancel_tx),
        });

        (handler, cancel_rx)
    }

    /// 返回当前已记录的回调请求列表快照。
    fn recorded_requests(&self) -> Vec<CallbackRequest> {
        self.requests.lock().expect("mock requests lock").clone()
    }
}

impl CallbackHandler for MockHandler {
    fn handle(
        &self,
        request: CallbackRequest,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
        let answer = (self.responder)(&request);

        self.requests
            .lock()
            .expect("mock requests lock")
            .push(request);

        if self.hang_forever {
            return Box::pin(std::future::pending());
        }

        Box::pin(std::future::ready(answer))
    }

    fn cancel(&self, request_id: &str) {
        let _ = self
            .cancel_tx
            .lock()
            .expect("cancel_tx lock")
            .send(request_id.to_owned());
    }
}

/// 构造指向测试中继会话的回调子进程命令。
fn build_callback_command(
    program: &Path,
    session_dir: &Path,
    operation: &str,
    args: &[&str],
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("SPOOKY_SESSION", session_dir)
        .env("SPOOKY_OPERATION", operation)
        .env_remove("SPOOKY_SIGNING")
        .env_remove("SSH_ASKPASS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    cmd
}

/// 向子进程喂入指定标准输入并收集完整退出输出。
fn run_with_stdin(mut cmd: Command, stdin_bytes: &[u8]) -> Output {
    cmd.stdin(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn callback binary");

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(stdin_bytes).expect("write child stdin");
    }

    child.wait_with_output().expect("wait callback binary")
}

/// 在临时目录初始化隔离配置 Git 仓库并设置指定配置键。
#[cfg(unix)]
fn init_isolated_git_repo(repo_dir: &Path, config_key: &str, config_value: &Path) {
    let init_status = Command::new("git")
        .arg("init")
        .current_dir(repo_dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run git init");

    assert!(init_status.success(), "git init should succeed");

    let cfg_status = Command::new("git")
        .args(["config", config_key])
        .arg(config_value)
        .current_dir(repo_dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run git config");

    assert!(cfg_status.success(), "git config should succeed");
}

/// 写出带可执行权限的 Unix 测试模拟脚本。
#[cfg(unix)]
fn write_executable_script(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    let mut file = fs::File::create(path).expect("create mock script");
    file.write_all(script.as_bytes())
        .expect("write mock script");
    drop(file);

    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 on mock script");
}

#[test]
fn credential_get_erase_store_and_rejection_fallback() {
    let dir = TempDirGuard::new("credential");
    let (handler, _) = MockHandler::immediate(|req| {
        assert_eq!(req.kind, CallbackKind::Credential);

        match req.prompt.as_str() {
            "get" => Some("username=octocat\npassword=top-secret\n".to_owned()),
            "erase" => Some(String::new()),
            _ => None,
        }
    });

    let relay = TcpCallbackRelay::start("cred-host".to_owned(), handler.clone())
        .expect("start credential relay");
    relay.register("op-cred", true);
    dir.write_session_json(relay.port(), relay.token());

    // `get` 必须过滤掉 password / capability / wwwauth 行，且按原样输出（不额外补 `\n`）。
    let get_input = concat!(
        "capability[]=authtype\n",
        "protocol=https\r\n",
        "host=github.com\r\n",
        "path=rakuyo/spooky.git\n",
        "username=stale\n",
        "password=leaked\n",
        "wwwauth[]=Bearer\n",
        "\n",
    );

    let get_out = run_with_stdin(
        build_callback_command(
            Path::new(CALLBACK_BIN),
            &dir.path,
            "op-cred",
            &["credential", "get"],
        ),
        get_input.as_bytes(),
    );

    assert!(get_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&get_out.stdout),
        "username=octocat\npassword=top-secret\n"
    );

    // `erase` 应发送到中继并保持标准输出为空。
    let erase_out = run_with_stdin(
        build_callback_command(
            Path::new(CALLBACK_BIN),
            &dir.path,
            "op-cred",
            &["credential", "erase"],
        ),
        b"protocol=https\nhost=github.com\npassword=secret\n\n",
    );

    assert!(erase_out.status.success());
    assert!(erase_out.stdout.is_empty());

    // `store` 不得触达中继。
    let store_out = run_with_stdin(
        build_callback_command(
            Path::new(CALLBACK_BIN),
            &dir.path,
            "op-cred",
            &["credential", "store"],
        ),
        b"protocol=https\nhost=github.com\nusername=u\npassword=p\n\n",
    );

    assert!(store_out.status.success());
    assert!(store_out.stdout.is_empty());

    let recorded = handler.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].prompt, "get");
    assert_eq!(
        recorded[0].content.as_deref(),
        Some("https://github.com/rakuyo/spooky.git")
    );
    assert_eq!(recorded[1].prompt, "erase");
    assert_eq!(recorded[1].content.as_deref(), Some("https://github.com/"));

    // 被中继拒绝时必须吞掉错误、退出码 0 且 stdout 为空，让 Git 回退至 askpass。
    let (reject_handler, _) = MockHandler::immediate(|_| None);
    let reject_relay = TcpCallbackRelay::start("cred-reject".to_owned(), reject_handler)
        .expect("start reject relay");
    reject_relay.register("op-cred-rej", true);
    dir.write_session_json(reject_relay.port(), reject_relay.token());

    let reject_out = run_with_stdin(
        build_callback_command(
            Path::new(CALLBACK_BIN),
            &dir.path,
            "op-cred-rej",
            &["credential", "get"],
        ),
        b"protocol=https\nhost=example.com\n\n",
    );

    assert_eq!(reject_out.status.code(), Some(0));
    assert!(reject_out.stdout.is_empty());
}

#[test]
fn askpass_symlink_and_subcommand_handle_success_and_rejection() {
    let dir = TempDirGuard::new("askpass");

    let (handler, _) = MockHandler::immediate(|req| {
        if req.prompt.contains("reject") {
            None
        } else {
            Some("secret-token-42".to_owned())
        }
    });

    let relay = TcpCallbackRelay::start("askpass-host".to_owned(), handler.clone())
        .expect("start askpass relay");
    relay.register("op-ask", true);
    dir.write_session_json(relay.port(), relay.token());

    let sub_ok = build_callback_command(
        Path::new(CALLBACK_BIN),
        &dir.path,
        "op-ask",
        &["askpass", "Password for 'https://github.com':"],
    )
    .output()
    .expect("run askpass subcommand");

    assert!(sub_ok.status.success());
    assert_eq!(String::from_utf8_lossy(&sub_ok.stdout), "secret-token-42\n");

    let sub_rej = build_callback_command(
        Path::new(CALLBACK_BIN),
        &dir.path,
        "op-ask",
        &["askpass", "please reject"],
    )
    .output()
    .expect("run rejected askpass");

    assert_eq!(sub_rej.status.code(), Some(1));
    assert!(sub_rej.stdout.is_empty());

    #[cfg(unix)]
    {
        let git_askpass_link = dir.create_callback_symlink("-git-askpass");

        let link_ok = build_callback_command(
            &git_askpass_link,
            &dir.path,
            "op-ask",
            &["Username for 'https://github.com':"],
        )
        .output()
        .expect("run -git-askpass symlink");

        assert!(link_ok.status.success());
        assert_eq!(
            String::from_utf8_lossy(&link_ok.stdout),
            "secret-token-42\n"
        );
    }

    let recorded = handler.recorded_requests();
    assert!(recorded.iter().all(|req| req.kind == CallbackKind::Askpass));
}

#[cfg(unix)]
#[test]
fn ssh_askpass_symlink_dispatches_between_ssh_askpass_and_signing() {
    let dir = TempDirGuard::new("ssh-askpass");
    let askpass_link = dir.create_callback_symlink("-askpass");

    let (handler, _) = MockHandler::immediate(|req| Some(format!("kind={}", req.kind.as_str())));

    let relay = TcpCallbackRelay::start("ssh-host".to_owned(), handler.clone())
        .expect("start ssh-askpass relay");
    relay.register("op-ssh", true);
    dir.write_session_json(relay.port(), relay.token());

    // 未设置 `SPOOKY_SIGNING` 时保持 `ssh-askpass`。
    let out_unset = build_callback_command(
        &askpass_link,
        &dir.path,
        "op-ssh",
        &["Enter passphrase for key:"],
    )
    .output()
    .expect("run -askpass unset");
    assert!(out_unset.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_unset.stdout),
        "kind=ssh-askpass\n"
    );

    // `SPOOKY_SIGNING=0` 时保持 `ssh-askpass`。
    let mut cmd_zero = build_callback_command(
        &askpass_link,
        &dir.path,
        "op-ssh",
        &["Enter passphrase for key:"],
    );
    cmd_zero.env("SPOOKY_SIGNING", "0");
    let out_zero = cmd_zero.output().expect("run -askpass SPOOKY_SIGNING=0");
    assert!(out_zero.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_zero.stdout),
        "kind=ssh-askpass\n"
    );

    // `SPOOKY_SIGNING=1` 时升级为 `signing`。
    let mut cmd_one = build_callback_command(
        &askpass_link,
        &dir.path,
        "op-ssh",
        &["Enter passphrase for signing key:"],
    );
    cmd_one.env("SPOOKY_SIGNING", "1");
    let out_one = cmd_one.output().expect("run -askpass SPOOKY_SIGNING=1");
    assert!(out_one.status.success());
    assert_eq!(String::from_utf8_lossy(&out_one.stdout), "kind=signing\n");
}

#[cfg(unix)]
#[test]
fn signing_subcommand_ssh_keygen_and_gpg_loopback_end_to_end() {
    let dir = TempDirGuard::new("signing");

    // 1. 直接调用 `signing` 子命令。
    let (direct_handler, _) = MockHandler::immediate(|req| {
        assert_eq!(req.kind, CallbackKind::Signing);
        Some("direct-pin".to_owned())
    });

    let direct_relay =
        TcpCallbackRelay::start("sign-host".to_owned(), direct_handler).expect("start relay");
    direct_relay.register("op-sign-direct", true);
    dir.write_session_json(direct_relay.port(), direct_relay.token());

    let direct_out = build_callback_command(
        Path::new(CALLBACK_BIN),
        &dir.path,
        "op-sign-direct",
        &["signing", "PIN:"],
    )
    .output()
    .expect("run direct signing");
    assert!(direct_out.status.success());
    assert_eq!(String::from_utf8_lossy(&direct_out.stdout), "direct-pin\n");

    // 2. `-ssh-keygen` 符号链接 + 隔离仓库 `gpg.ssh.program`。
    let ssh_repo = dir.path.join("ssh-repo");
    fs::create_dir_all(&ssh_repo).expect("create ssh repo");
    let mock_ssh_keygen = dir.path.join("mock-ssh-keygen.sh");
    let ssh_record = dir.path.join("ssh-keygen-env.txt");

    write_executable_script(
        &mock_ssh_keygen,
        r#"#!/bin/sh
set -eu
{
    printf 'SSH_ASKPASS=%s\n' "${SSH_ASKPASS:-}"
    printf 'SSH_ASKPASS_REQUIRE=%s\n' "${SSH_ASKPASS_REQUIRE:-}"
    printf 'DISPLAY=%s\n' "${DISPLAY:-}"
    printf 'SPOOKY_SIGNING=%s\n' "${SPOOKY_SIGNING:-}"
    for arg in "$@"; do
        printf 'ARG=%s\n' "$arg"
    done
} > "$SPOOKY_SSH_OUT"
exit 0
"#,
    );

    init_isolated_git_repo(&ssh_repo, "gpg.ssh.program", &mock_ssh_keygen);

    let ssh_keygen_link = dir.create_callback_symlink("-ssh-keygen");
    let expected_askpass = dir.path.join("callback-askpass");

    // 额外注入 `GIT_CONFIG_COUNT` 以验证 `configured_program` 会忽略外部 `-c` 覆盖参数。
    let ssh_out = build_callback_command(
        &ssh_keygen_link,
        &dir.path,
        "op-ssh-keygen",
        &["-Y", "sign", "-n", "git"],
    )
    .current_dir(&ssh_repo)
    .env("SPOOKY_SSH_OUT", &ssh_record)
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_CONFIG_SYSTEM", "/dev/null")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env("GIT_CONFIG_COUNT", "1")
    .env("GIT_CONFIG_KEY_0", "gpg.ssh.program")
    .env("GIT_CONFIG_VALUE_0", "/nonexistent/ignored-program")
    .output()
    .expect("run -ssh-keygen");

    assert!(ssh_out.status.success());

    let recorded_ssh = fs::read_to_string(&ssh_record).expect("read ssh-keygen env dump");
    assert!(recorded_ssh.contains(&format!("SSH_ASKPASS={}", expected_askpass.display())));
    assert!(recorded_ssh.contains("SSH_ASKPASS_REQUIRE=force\n"));
    assert!(recorded_ssh.contains("DISPLAY=spooky:0\n"));
    assert!(recorded_ssh.contains("SPOOKY_SIGNING=1\n"));
    assert!(recorded_ssh.contains("ARG=-Y\nARG=sign\nARG=-n\nARG=git\n"));

    // 3. `-gpg` 符号链接 + 模拟 loopback `gpg` 脚本全场景。
    let gpg_repo = dir.path.join("gpg-repo");
    fs::create_dir_all(&gpg_repo).expect("create gpg repo");
    let mock_gpg = dir.path.join("mock-gpg.sh");
    let gpg_out_file = dir.path.join("gpg-out.txt");

    write_executable_script(
        &mock_gpg,
        r#"#!/bin/sh
set -eu
cmd_fd=""
prev=""
for arg in "$@"; do
    if [ "$prev" = "--command-fd" ]; then
        cmd_fd="$arg"
        prev=""
        continue
    fi
    if [ "$arg" = "--command-fd" ]; then
        prev="--command-fd"
    fi
done

case "${SPOOKY_GPG_CASE:-}" in
    verify)
        printf '%s\n' "$@" > "$SPOOKY_GPG_OUT"
        exit 0
        ;;
    no-passphrase)
        printf '[GNUPG:] SIG_CREATED D 1 8 00 1700000000 0000\n' >&2
        exit 0
        ;;
    with-passphrase)
        printf '[GNUPG:] USERID_HINT KEY123 Alice <alice@example.com>\n' >&2
        printf '[GNUPG:] GET_HIDDEN passphrase.enter\n' >&2
        if eval "IFS= read -r pass <&$cmd_fd"; then
            printf '%s' "$pass" > "$SPOOKY_GPG_OUT"
            exit 0
        fi
        exit 2
        ;;
    cancel)
        printf '[GNUPG:] USERID_HINT KEY456 Bob\n' >&2
        printf '[GNUPG:] GET_HIDDEN passphrase.enter\n' >&2
        if eval "IFS= read -r _pass <&$cmd_fd"; then
            exit 99
        fi
        printf 'eof-closed\n' > "$SPOOKY_GPG_OUT"
        exit 2
        ;;
    wrong-passphrase)
        printf '[GNUPG:] USERID_HINT KEY789 Carol\n' >&2
        printf '[GNUPG:] GET_HIDDEN passphrase.enter\n' >&2
        eval "IFS= read -r _pass <&$cmd_fd" || true
        printf 'gpg: signing failed: Bad passphrase\n' >&2
        exit 2
        ;;
    get-bool)
        printf '[GNUPG:] GET_BOOL untrusted_key.override\n' >&2
        if eval "IFS= read -r _ans <&$cmd_fd"; then
            exit 99
        fi
        printf 'bool-eof-closed\n' > "$SPOOKY_GPG_OUT"
        exit 2
        ;;
esac
"#,
    );

    init_isolated_git_repo(&gpg_repo, "gpg.program", &mock_gpg);
    let gpg_link = dir.create_callback_symlink("-gpg");

    let (gpg_handler, _) = MockHandler::immediate(|req| {
        assert_eq!(req.kind, CallbackKind::Signing);

        if req.prompt.contains("KEY456") {
            None
        } else {
            Some("中文口令-🔑-123".to_owned())
        }
    });

    let gpg_relay =
        TcpCallbackRelay::start("gpg-host".to_owned(), gpg_handler.clone()).expect("start relay");
    gpg_relay.register("op-gpg", true);
    dir.write_session_json(gpg_relay.port(), gpg_relay.token());

    // 3a. 无口令时不询问中继。
    let no_pass_out = build_callback_command(&gpg_link, &dir.path, "op-gpg", &["-bsau", "KEY0"])
        .current_dir(&gpg_repo)
        .env("SPOOKY_GPG_CASE", "no-passphrase")
        .env("SPOOKY_GPG_OUT", &gpg_out_file)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run gpg no-passphrase");
    assert!(no_pass_out.status.success());
    assert!(gpg_handler.recorded_requests().is_empty());

    // 3b. 需口令时携带 `USERID_HINT` 与 UTF-8 中文口令。
    let with_pass_out =
        build_callback_command(&gpg_link, &dir.path, "op-gpg", &["-bsau", "KEY123"])
            .current_dir(&gpg_repo)
            .env("SPOOKY_GPG_CASE", "with-passphrase")
            .env("SPOOKY_GPG_OUT", &gpg_out_file)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("run gpg with-passphrase");
    assert!(with_pass_out.status.success());
    assert_eq!(
        fs::read_to_string(&gpg_out_file).expect("read gpg passphrase"),
        "中文口令-🔑-123"
    );

    let gpg_requests = gpg_handler.recorded_requests();
    assert_eq!(gpg_requests.len(), 1);
    assert_eq!(gpg_requests[0].prompt, "KEY123 Alice <alice@example.com>");

    // 3c. 中继拒绝时关闭 `--command-fd`，mock gpg 应读到 EOF。
    let cancel_out = build_callback_command(&gpg_link, &dir.path, "op-gpg", &["-bsau", "KEY456"])
        .current_dir(&gpg_repo)
        .env("SPOOKY_GPG_CASE", "cancel")
        .env("SPOOKY_GPG_OUT", &gpg_out_file)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run gpg cancel");
    assert_eq!(cancel_out.status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(&gpg_out_file).expect("read cancel marker"),
        "eof-closed\n"
    );

    // 3d. 口令错误时原样转发 stderr。
    let wrong_out = build_callback_command(&gpg_link, &dir.path, "op-gpg", &["-bsau", "KEY789"])
        .current_dir(&gpg_repo)
        .env("SPOOKY_GPG_CASE", "wrong-passphrase")
        .env("SPOOKY_GPG_OUT", &gpg_out_file)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run gpg wrong-passphrase");
    assert_eq!(wrong_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&wrong_out.stderr).contains("gpg: signing failed: Bad passphrase")
    );

    // 3d-2. 遇到 `GET_BOOL ` 时立即关闭 `--command-fd`。
    let get_bool_out = build_callback_command(&gpg_link, &dir.path, "op-gpg", &["-bsau", "KEY789"])
        .current_dir(&gpg_repo)
        .env("SPOOKY_GPG_CASE", "get-bool")
        .env("SPOOKY_GPG_OUT", &gpg_out_file)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run gpg get-bool");
    assert_eq!(get_bool_out.status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(&gpg_out_file).expect("read get-bool marker"),
        "bool-eof-closed\n"
    );

    // 3e. `--verify` 自动附加 `--no-auto-key-retrieve` 与 `--no-auto-check-trustdb`。
    let verify_out = build_callback_command(
        &gpg_link,
        &dir.path,
        "op-gpg",
        &["--verify", "sig.asc", "payload"],
    )
    .current_dir(&gpg_repo)
    .env("SPOOKY_GPG_CASE", "verify")
    .env("SPOOKY_GPG_OUT", &gpg_out_file)
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_CONFIG_SYSTEM", "/dev/null")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .output()
    .expect("run gpg --verify");
    assert!(verify_out.status.success());
    assert_eq!(
        fs::read_to_string(&gpg_out_file).expect("read verify args"),
        "--no-auto-key-retrieve\n--no-auto-check-trustdb\n--verify\nsig.asc\npayload\n"
    );

    // 3f. 配置指向不存在的程序时输出 `fatal: cannot exec` 并以 127 退出。
    let missing_prog = dir.path.join("missing-gpg-bin");
    init_isolated_git_repo(&gpg_repo, "gpg.program", &missing_prog);

    let missing_out = build_callback_command(&gpg_link, &dir.path, "op-gpg", &["-bsau", "KEY0"])
        .current_dir(&gpg_repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run missing gpg");
    assert_eq!(missing_out.status.code(), Some(127));
    assert!(String::from_utf8_lossy(&missing_out.stderr).contains("fatal: cannot exec"));
}

#[test]
fn editor_subcommand_symlink_rejection_and_size_limit() {
    let dir = TempDirGuard::new("editor");

    let (handler, _) = MockHandler::immediate(|req| {
        assert_eq!(req.kind, CallbackKind::Editor);

        if req.content.as_deref() == Some("reject-me") {
            None
        } else {
            Some("edited commit message\n".to_owned())
        }
    });

    let relay = TcpCallbackRelay::start("editor-host".to_owned(), handler.clone())
        .expect("start editor relay");
    relay.register("op-edit", true);
    dir.write_session_json(relay.port(), relay.token());

    // 子命令成功读入原内容并写回新内容。
    let edit_file = dir.path.join("COMMIT_EDITMSG");
    fs::write(&edit_file, "initial draft\n").expect("write initial draft");

    let edit_arg = edit_file.to_string_lossy().into_owned();
    let edit_out = build_callback_command(
        Path::new(CALLBACK_BIN),
        &dir.path,
        "op-edit",
        &["editor", &edit_arg],
    )
    .output()
    .expect("run editor subcommand");

    assert!(edit_out.status.success());
    assert_eq!(
        fs::read_to_string(&edit_file).expect("read edited file"),
        "edited commit message\n"
    );

    // `-editor` 符号链接同样工作。
    #[cfg(unix)]
    {
        let editor_link = dir.create_callback_symlink("-editor");
        fs::write(&edit_file, "second draft\n").expect("write second draft");

        let link_out = build_callback_command(&editor_link, &dir.path, "op-edit", &[&edit_arg])
            .output()
            .expect("run -editor symlink");

        assert!(link_out.status.success());
        assert_eq!(
            fs::read_to_string(&edit_file).expect("read symlink edited file"),
            "edited commit message\n"
        );
    }

    // 拒绝时绝对不能修改原文件，且必须非零退出。
    let reject_file = dir.path.join("REJECT_EDITMSG");
    fs::write(&reject_file, "reject-me").expect("write reject file");
    let reject_arg = reject_file.to_string_lossy().into_owned();

    let reject_out = build_callback_command(
        Path::new(CALLBACK_BIN),
        &dir.path,
        "op-edit",
        &["editor", &reject_arg],
    )
    .output()
    .expect("run rejected editor");

    assert_eq!(reject_out.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(&reject_file).expect("reject file should remain untouched"),
        "reject-me"
    );

    // 超过 4 MiB 的文件必须在本地直接拒绝，不得联系中继。
    let count_before_large = handler.recorded_requests().len();
    let large_file = dir.path.join("LARGE_EDITMSG");
    fs::write(&large_file, vec![b'a'; 4 * 1024 * 1024 + 1]).expect("write oversized editor file");
    let large_arg = large_file.to_string_lossy().into_owned();

    let large_out = build_callback_command(
        Path::new(CALLBACK_BIN),
        &dir.path,
        "op-edit",
        &["editor", &large_arg],
    )
    .output()
    .expect("run oversized editor");

    assert_eq!(large_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&large_out.stderr).contains("editor input too large"));
    assert_eq!(handler.recorded_requests().len(), count_before_large);
}

#[test]
fn timeout_security_validation_and_unregistered_operation_rejections() {
    // 1. 慢 handler 超时：`askpass` 非零退出且触发 `handler.cancel(id)`；`credential get` 退出 0 且输出为空。
    let slow_dir = TempDirGuard::new("timeout");
    let (slow_handler, cancel_rx) = MockHandler::hanging();

    let slow_relay = TcpCallbackRelay::start_with_timeout(
        "slow-host".to_owned(),
        Duration::from_millis(120),
        slow_handler,
    )
    .expect("start timeout relay");
    slow_relay.register("op-timeout", true);
    slow_dir.write_session_json(slow_relay.port(), slow_relay.token());

    let askpass_timeout = build_callback_command(
        Path::new(CALLBACK_BIN),
        &slow_dir.path,
        "op-timeout",
        &["askpass", "Password:"],
    )
    .output()
    .expect("run timed out askpass");

    assert_eq!(askpass_timeout.status.code(), Some(1));
    let cancelled_1 = cancel_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("askpass timeout should trigger handler.cancel");
    assert_eq!(cancelled_1.len(), 48);

    let cred_timeout = run_with_stdin(
        build_callback_command(
            Path::new(CALLBACK_BIN),
            &slow_dir.path,
            "op-timeout",
            &["credential", "get"],
        ),
        b"protocol=https\nhost=github.com\n\n",
    );

    assert_eq!(cred_timeout.status.code(), Some(0));
    assert!(cred_timeout.stdout.is_empty());
    let cancelled_2 = cancel_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("credential timeout should trigger handler.cancel");
    assert_eq!(cancelled_2.len(), 48);

    // 2. 令牌伪造、未登记操作、权限过宽与符号链接会话目录均应被拒绝。
    let sec_dir = TempDirGuard::new("security");
    let (sec_handler, _) = MockHandler::immediate(|_| Some("never-reached".to_owned()));
    let sec_relay = TcpCallbackRelay::start("sec-host".to_owned(), sec_handler.clone())
        .expect("start security relay");
    sec_relay.register("op-valid", true);

    // 2a. 伪造令牌被中继拒绝，handler 不会被调用。
    sec_dir.write_session_json(sec_relay.port(), &"0".repeat(64));
    let forged_out = build_callback_command(
        Path::new(CALLBACK_BIN),
        &sec_dir.path,
        "op-valid",
        &["askpass", "PW:"],
    )
    .output()
    .expect("run forged token");
    assert_eq!(forged_out.status.code(), Some(1));
    assert!(sec_handler.recorded_requests().is_empty());

    // 2b. 未登记操作被拒绝，handler 不会被调用。
    sec_dir.write_session_json(sec_relay.port(), sec_relay.token());
    let unreg_out = build_callback_command(
        Path::new(CALLBACK_BIN),
        &sec_dir.path,
        "op-unregistered",
        &["askpass", "PW:"],
    )
    .output()
    .expect("run unregistered operation");
    assert_eq!(unreg_out.status.code(), Some(1));
    assert!(sec_handler.recorded_requests().is_empty());

    // 2c. Unix 会话目录权限过宽（0755）或为符号链接时在本地直接拒绝且不联系中继。
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        fs::set_permissions(&sec_dir.path, fs::Permissions::from_mode(0o755))
            .expect("set 0755 on session dir");

        let wide_out = build_callback_command(
            Path::new(CALLBACK_BIN),
            &sec_dir.path,
            "op-valid",
            &["askpass", "PW:"],
        )
        .output()
        .expect("run wide permission dir");
        assert_eq!(wide_out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&wide_out.stderr).contains("invalid session directory"));

        fs::set_permissions(&sec_dir.path, fs::Permissions::from_mode(0o700))
            .expect("restore 0700 on session dir");

        let link_parent = TempDirGuard::new("symlink-parent");
        let symlink_session = link_parent.path.join("session-symlink");
        symlink(&sec_dir.path, &symlink_session).expect("create symlink session dir");

        let symlink_out = build_callback_command(
            Path::new(CALLBACK_BIN),
            &symlink_session,
            "op-valid",
            &["askpass", "PW:"],
        )
        .output()
        .expect("run symlink session dir");
        assert_eq!(symlink_out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&symlink_out.stderr).contains("invalid session directory"));
        assert!(sec_handler.recorded_requests().is_empty());
    }
}

/// 跨平台查找本机 `git` 可执行文件绝对路径。
fn find_git_executable() -> String {
    let search_path = std::env::var("PATH").ok();
    let pathext = std::env::var("PATHEXT").ok();

    resolve_executable("git", search_path.as_deref(), pathext.as_deref())
        .map(|path| {
            strip_windows_verbatim_prefix(&path)
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| "git".to_owned())
}

/// 构造完全隔离宿主与全局配置的跨平台测试环境变量。
fn build_isolated_git_env(home_dir: &Path) -> ProcessEnvironment {
    let mut overrides = Vec::new();

    for key in [
        "PATH",
        "SYSTEMROOT",
        "COMSPEC",
        "TEMP",
        "TMP",
        "PATHEXT",
        "WINDIR",
    ] {
        if let Ok(value) = std::env::var(key) {
            overrides.push(EnvOverride {
                key: key.to_owned(),
                value: Some(value),
            });
        }
    }

    let home_str = home_dir.to_string_lossy().into_owned();
    let xdg_dir = home_dir.join("xdg");
    fs::create_dir_all(&xdg_dir).expect("create isolated xdg dir");

    overrides.extend([
        EnvOverride {
            key: "GIT_CONFIG_NOSYSTEM".to_owned(),
            value: Some("1".to_owned()),
        },
        EnvOverride {
            key: "GIT_CONFIG_GLOBAL".to_owned(),
            value: Some(null_device_path().to_owned()),
        },
        EnvOverride {
            key: "HOME".to_owned(),
            value: Some(home_str.clone()),
        },
        EnvOverride {
            key: "XDG_CONFIG_HOME".to_owned(),
            value: Some(xdg_dir.to_string_lossy().into_owned()),
        },
        EnvOverride {
            key: "USERPROFILE".to_owned(),
            value: Some(home_str),
        },
        EnvOverride {
            key: "GIT_AUTHOR_NAME".to_owned(),
            value: Some("Spooky Tester".to_owned()),
        },
        EnvOverride {
            key: "GIT_AUTHOR_EMAIL".to_owned(),
            value: Some("tester@spooky.local".to_owned()),
        },
        EnvOverride {
            key: "GIT_AUTHOR_DATE".to_owned(),
            value: Some("1700000000 +0000".to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_NAME".to_owned(),
            value: Some("Spooky Tester".to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_EMAIL".to_owned(),
            value: Some("tester@spooky.local".to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_DATE".to_owned(),
            value: Some("1700000000 +0000".to_owned()),
        },
    ]);

    ProcessEnvironment {
        inherit_current: false,
        overrides,
    }
}

/// 跨平台隔离 Git 仓库封装，负责初始化指定对象格式的仓库并配置 `callback_executable`。
struct IsolatedGitTestRepo {
    /// 隔离根目录守卫（退出作用域后清理）。
    _guard: TempDirGuard,

    /// 规范化后去掉 Windows `\\?\` 前缀的根目录路径。
    root: PathBuf,

    /// 仓库工作区路径。
    repo_path: PathBuf,

    /// 本机 `git` 可执行文件路径。
    git_executable: String,

    /// 隔离的基础子进程环境变量。
    isolated_env: ProcessEnvironment,

    /// 共享 `GitRuntime`。
    runtime: Arc<GitRuntime>,
}

impl IsolatedGitTestRepo {
    /// 初始化指定对象格式（`sha1` 或 `sha256`）的隔离测试仓库。
    fn new(label: &str, object_format: &str) -> Self {
        let guard = TempDirGuard::new(label);
        let canonical = fs::canonicalize(&guard.path).unwrap_or_else(|_| guard.path.clone());
        let root = strip_windows_verbatim_prefix(&canonical);

        let home_dir = root.join("home");
        let repo_path = root.join("repo");
        fs::create_dir_all(&home_dir).expect("create isolated home dir");
        fs::create_dir_all(&repo_path).expect("create isolated repo dir");

        let git_executable = find_git_executable();
        let isolated_env = build_isolated_git_env(&home_dir);

        let repo = Self {
            _guard: guard,
            root,
            repo_path,
            git_executable,
            isolated_env,
            runtime: Arc::new(GitRuntime::new()),
        };

        repo.run_git(
            &[
                "init",
                "-b",
                "main",
                &format!("--object-format={object_format}"),
            ],
            None,
        );

        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut configs = vec![
            ("user.name", "Spooky Tester"),
            ("user.email", "tester@spooky.local"),
            ("core.autocrlf", "false"),
            ("core.eol", "lf"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ];

        #[cfg(windows)]
        configs.push(("core.longpaths", "true"));

        for (key, value) in configs {
            repo.run_git(&["config", key, value], None);
        }

        repo
    }

    /// 构造配置了 `spooky-callback` 与额外环境变量的 `GitRunner`。
    fn runner_with_extra_env(&self, extra_overrides: Vec<EnvOverride>) -> GitRunner {
        let mut env = self.isolated_env.clone();
        env.overrides.extend(extra_overrides);

        GitRunner::new_local(
            self.repo_path.to_string_lossy().into_owned(),
            Arc::clone(&self.runtime),
        )
        .with_base_environment(env)
        .with_fixed_settings(LocalGitSettings {
            git_executable: self.git_executable.clone(),
            callback_executable: Some(CALLBACK_BIN.to_owned()),
            ..LocalGitSettings::default()
        })
    }

    /// 在隔离环境中同步执行一条 Git 命令并返回标准输出字节。
    fn run_git(&self, arguments: &[&str], stdin_bytes: Option<&[u8]>) -> Vec<u8> {
        self.run_git_with_env(arguments, stdin_bytes, &[])
    }

    /// 在隔离环境中附带额外环境变量同步执行一条 Git 命令并返回标准输出字节。
    fn run_git_with_env(
        &self,
        arguments: &[&str],
        stdin_bytes: Option<&[u8]>,
        extra_env: &[(&str, &str)],
    ) -> Vec<u8> {
        let mut command = Command::new(&self.git_executable);
        command.arg("-C").arg(&self.repo_path);
        command.args(global_git_options());
        command.args(arguments);
        command.env_clear();
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        for entry in &self.isolated_env.overrides {
            match &entry.value {
                Some(value) => {
                    command.env(&entry.key, value);
                }

                None => {
                    command.env_remove(&entry.key);
                }
            }
        }

        for key in COMMON_REMOVED_GIT_ENV_VARS {
            command.env_remove(key);
        }

        for (key, value) in FIXED_GIT_ENV_VARS {
            command.env(key, value);
        }

        for &(key, value) in extra_env {
            command.env(key, value);
        }

        let output = if let Some(bytes) = stdin_bytes {
            command.stdin(Stdio::piped());
            let mut child = command.spawn().expect("spawn isolated git");

            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(bytes).expect("write isolated git stdin");
            }

            child.wait_with_output().expect("wait isolated git")
        } else {
            command.stdin(Stdio::null());
            command.output().expect("run isolated git")
        };

        assert!(
            output.status.success(),
            "isolated git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        output.stdout
    }

    /// 构造一个应用了仓库隔离环境的通用子进程命令。
    fn apply_isolated_env(&self, command: &mut Command) {
        command.env_clear();

        for entry in &self.isolated_env.overrides {
            match &entry.value {
                Some(value) => {
                    command.env(&entry.key, value);
                }

                None => {
                    command.env_remove(&entry.key);
                }
            }
        }

        for key in COMMON_REMOVED_GIT_ENV_VARS {
            command.env_remove(key);
        }

        for (key, value) in FIXED_GIT_ENV_VARS {
            command.env(key, value);
        }
    }
}

/// 创建带空格路径的跨平台模拟 `gpg` 脚本，记录参数、`SPOOKY_CALLBACK_MODE` 存在性并按需输出状态行。
fn create_mock_gpg_script(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        let script_path = dir.join("fake gpg.sh");

        let script = r#"#!/bin/sh
set -eu
if [ -n "${SPOOKY_CALLBACK_MODE+x}" ]; then
    printf 'SET:%s\n' "$SPOOKY_CALLBACK_MODE" > "$SPOOKY_GPG_ENV_OUT"
else
    printf 'UNSET\n' > "$SPOOKY_GPG_ENV_OUT"
fi
printf '%s\n' "$@" > "$SPOOKY_GPG_ARG_OUT"
if [ -n "${SPOOKY_GPG_STATUS_FILE:-}" ]; then
    cat "$SPOOKY_GPG_STATUS_FILE"
fi
exit "${SPOOKY_GPG_EXIT:-0}"
"#;

        write_executable_script(&script_path, script);
        script_path
    }

    #[cfg(windows)]
    {
        let script_path = dir.join("fake gpg.cmd");

        let script = concat!(
            "@echo off\r\n",
            "if defined SPOOKY_CALLBACK_MODE (\r\n",
            "    > \"%SPOOKY_GPG_ENV_OUT%\" echo SET:%SPOOKY_CALLBACK_MODE%\r\n",
            ") else (\r\n",
            "    > \"%SPOOKY_GPG_ENV_OUT%\" echo UNSET\r\n",
            ")\r\n",
            "type nul > \"%SPOOKY_GPG_ARG_OUT%\"\r\n",
            ":arg_loop\r\n",
            "if \"%~1\"==\"\" goto args_done\r\n",
            ">> \"%SPOOKY_GPG_ARG_OUT%\" echo(%~1\r\n",
            "shift\r\n",
            "goto arg_loop\r\n",
            ":args_done\r\n",
            "if defined SPOOKY_GPG_STATUS_FILE type \"%SPOOKY_GPG_STATUS_FILE%\"\r\n",
            "if not defined SPOOKY_GPG_EXIT exit /b 0\r\n",
            "exit /b %SPOOKY_GPG_EXIT%\r\n",
        );

        fs::write(&script_path, script).expect("write mock gpg cmd");
        script_path
    }
}

/// 统一按行分割跨平台输出文本（剥离可选 `\r` 与末尾空行）。
fn read_non_empty_lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .expect("read recorded lines")
        .lines()
        .map(|line| line.trim_end_matches('\r').to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

/// 构造包含 `-----BEGIN PGP SIGNATURE-----` 头的伪造已签名提交对象并返回其完整哈希。
fn create_fake_pgp_commit(repo: &IsolatedGitTestRepo, object_format: &str) -> String {
    repo.run_git(
        &["commit", "-q", "--allow-empty", "-m", "base commit"],
        None,
    );

    let base_id = String::from_utf8(repo.run_git(&["rev-parse", "--verify", "HEAD"], None))
        .expect("utf8 base id")
        .trim()
        .to_owned();

    let raw_obj = repo.run_git(&["cat-file", "commit", &base_id], None);
    let obj_text = String::from_utf8(raw_obj).expect("utf8 commit object");

    let header_name = if object_format == "sha256" {
        "gpgsig-sha256"
    } else {
        "gpgsig"
    };

    let fake_header = format!(
        "{header_name} -----BEGIN PGP SIGNATURE-----\n \n iQEz\n -----END PGP SIGNATURE-----\n\n"
    );
    let signed_obj = obj_text.replacen("\n\n", &format!("\n{fake_header}"), 1);

    let out = repo.run_git(
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        Some(signed_obj.as_bytes()),
    );

    String::from_utf8(out)
        .expect("utf8 signed commit id")
        .trim()
        .to_owned()
}

/// 构造包含 `-----BEGIN PGP SIGNATURE-----` 签名块的附注标签并返回标签完整引用名。
fn create_fake_pgp_tag(repo: &IsolatedGitTestRepo, tag_name: &str, commit_id: &str) -> String {
    let tag_object = format!(
        "object {commit_id}\n\
         type commit\n\
         tag {tag_name}\n\
         tagger Spooky Tester <tester@spooky.local> 1700000000 +0000\n\
         \n\
         signed tag message\n\
         -----BEGIN PGP SIGNATURE-----\n\
         \n\
         iQEz\n\
         -----END PGP SIGNATURE-----\n"
    );

    let tag_id_out = repo.run_git(
        &["hash-object", "-t", "tag", "-w", "--stdin"],
        Some(tag_object.as_bytes()),
    );
    let tag_id = String::from_utf8(tag_id_out)
        .expect("utf8 tag id")
        .trim()
        .to_owned();

    let reference = format!("refs/tags/{tag_name}");
    repo.run_git(&["update-ref", &reference, &tag_id], None);
    reference
}

#[test]
fn gpg_mode_verify_injects_offline_flags_and_strips_callback_mode_env() {
    let repo = IsolatedGitTestRepo::new("gpg-mode-verify", "sha1");
    let mock_gpg = create_mock_gpg_script(&repo.root);
    let mock_gpg_str = mock_gpg.to_string_lossy().into_owned();

    repo.run_git(&["config", "--local", "gpg.program", &mock_gpg_str], None);

    let arg_log = repo.root.join("direct-args.txt");
    let env_log = repo.root.join("direct-env.txt");

    let mut command = Command::new(CALLBACK_BIN);
    repo.apply_isolated_env(&mut command);

    command
        .current_dir(&repo.repo_path)
        .args(["--verify", "sig.asc", "payload"])
        .env("SPOOKY_CALLBACK_MODE", "gpg")
        .env("SPOOKY_GIT_EXECUTABLE", &repo.git_executable)
        .env("SPOOKY_GPG_ARG_OUT", &arg_log)
        .env("SPOOKY_GPG_ENV_OUT", &env_log)
        .env("SPOOKY_GPG_EXIT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = command.output().expect("run callback gpg --verify");
    assert!(
        output.status.success(),
        "spooky-callback gpg --verify failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let recorded_args = read_non_empty_lines(&arg_log);
    assert_eq!(
        recorded_args.get(0..2),
        Some(
            [
                "--no-auto-key-retrieve".to_owned(),
                "--no-auto-check-trustdb".to_owned(),
            ]
            .as_slice()
        )
    );
    assert!(recorded_args.iter().any(|arg| arg == "--verify"));
    assert!(recorded_args.iter().any(|arg| arg == "sig.asc"));
    assert!(recorded_args.iter().any(|arg| arg == "payload"));

    let recorded_env = fs::read_to_string(&env_log).expect("read gpg child env");
    assert_eq!(recorded_env.trim(), "UNSET");
}

#[test]
fn verify_commit_and_tag_openpgp_signatures_via_spooky_callback() {
    for object_format in ["sha1", "sha256"] {
        let repo =
            IsolatedGitTestRepo::new(&format!("openpgp-verify-{object_format}"), object_format);
        let mock_gpg = create_mock_gpg_script(&repo.root);
        let mock_gpg_str = mock_gpg.to_string_lossy().into_owned();

        repo.run_git(&["config", "--local", "gpg.program", &mock_gpg_str], None);

        let signed_commit = create_fake_pgp_commit(&repo, object_format);
        let tag_ref = create_fake_pgp_tag(&repo, "pgp-v1", &signed_commit);

        let arg_log = repo.root.join("verify-args.txt");
        let env_log = repo.root.join("verify-env.txt");
        let status_file = repo.root.join("gnupg-status.txt");

        // 1. 校验提交 OpenPGP 签名：确认 `spooky-callback` 被调用并向带空格路径的假 `gpg` 注入离线参数。
        let commit_runner = repo.runner_with_extra_env(vec![
            EnvOverride {
                key: "SPOOKY_GPG_ARG_OUT".to_owned(),
                value: Some(arg_log.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_GPG_ENV_OUT".to_owned(),
                value: Some(env_log.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_GPG_EXIT".to_owned(),
                value: Some("2".to_owned()),
            },
        ]);

        runtime().block_on(async {
            let cancel = CancelToken::new();
            let sigs = verify_commit_signatures(
                &commit_runner,
                std::slice::from_ref(&signed_commit),
                cancel,
            )
            .await
            .expect("verify_commit_signatures should succeed");

            assert_ne!(sigs[&signed_commit].status, SignatureStatus::Good);
        });

        let commit_args = read_non_empty_lines(&arg_log);
        assert_eq!(
            commit_args.get(0..2),
            Some(
                [
                    "--no-auto-key-retrieve".to_owned(),
                    "--no-auto-check-trustdb".to_owned(),
                ]
                .as_slice()
            )
        );
        assert!(commit_args.iter().any(|arg| arg == "--verify"));
        assert_eq!(
            fs::read_to_string(&env_log)
                .expect("read commit gpg env")
                .trim(),
            "UNSET"
        );

        // 2. 校验标签 OpenPGP 签名：模拟返回完整 `[GNUPG:]` 状态行并核对状态、签名人与指纹解析。
        let _ = fs::remove_file(&arg_log);
        let _ = fs::remove_file(&env_log);

        fs::write(
            &status_file,
            "[GNUPG:] GOODSIG ABCDEF0123456789 Spooky Tag <tag@example.invalid>\n\
             [GNUPG:] VALIDSIG SUBKEYFP0123456789 2023-11-14 1700000000 0 4 0 1 8 00 PRIMARYFP0123456789\n\
             [GNUPG:] TRUST_ULTIMATE 0 pgp\n",
        )
        .expect("write mock gnupg status");

        let tag_runner = repo.runner_with_extra_env(vec![
            EnvOverride {
                key: "SPOOKY_GPG_ARG_OUT".to_owned(),
                value: Some(arg_log.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_GPG_ENV_OUT".to_owned(),
                value: Some(env_log.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_GPG_STATUS_FILE".to_owned(),
                value: Some(status_file.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_GPG_EXIT".to_owned(),
                value: Some("0".to_owned()),
            },
        ]);

        runtime().block_on(async {
            let cancel = CancelToken::new();
            let tag_sig = verify_tag_signature(&tag_runner, &tag_ref, cancel)
                .await
                .expect("verify_tag_signature should succeed");

            assert_eq!(tag_sig.status, SignatureStatus::Good);
            assert_eq!(tag_sig.signer, "Spooky Tag <tag@example.invalid>");
            assert_eq!(tag_sig.key, "ABCDEF0123456789");
            assert_eq!(tag_sig.fingerprint, "SUBKEYFP0123456789");
            assert_eq!(tag_sig.primary_fingerprint, "PRIMARYFP0123456789");
        });

        let tag_args = read_non_empty_lines(&arg_log);
        assert_eq!(
            tag_args.get(0..2),
            Some(
                [
                    "--no-auto-key-retrieve".to_owned(),
                    "--no-auto-check-trustdb".to_owned(),
                ]
                .as_slice()
            )
        );
        assert!(tag_args.iter().any(|arg| arg == "--verify"));
        assert_eq!(
            fs::read_to_string(&env_log)
                .expect("read tag gpg env")
                .trim(),
            "UNSET"
        );
    }
}

/// 隔离的临时 `GNUPGHOME` 守卫，退出作用域时先关闭 `gpg-agent` 再删除临时目录。
///
/// 仅在 Unix 下运行真实 `gpg` 集成测试：Windows Git Bash 中的 MSYS2 `gpg.exe` 会按 POSIX 路径解析
/// `GNUPGHOME` 与 `--homedir` 且后台进程可能持有目录句柄，Windows OpenPGP 流程由模拟脚本测试覆盖。
#[cfg(unix)]
struct GpgHomeGuard {
    /// 隔离 `GNUPGHOME` 根目录（保持简短路径以满足 Unix 域套接字长度上限）。
    path: PathBuf,

    /// 可选 `gpgconf` 可执行文件路径，用于在清理前停止关联的 `gpg-agent`。
    gpgconf_exe: Option<PathBuf>,
}

#[cfg(unix)]
impl GpgHomeGuard {
    /// 在系统临时目录下创建权限为 `0700` 的隔离 `GNUPGHOME`。
    fn new(gpgconf_exe: Option<PathBuf>) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("sgpg-{}-{seq}", std::process::id()));

        fs::create_dir_all(&path).expect("create isolated GNUPGHOME");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("set 0700 permissions on GNUPGHOME");
        }

        Self { path, gpgconf_exe }
    }
}

#[cfg(unix)]
impl Drop for GpgHomeGuard {
    fn drop(&mut self) {
        if let Some(gpgconf) = &self.gpgconf_exe {
            let _ = Command::new(gpgconf)
                .arg("--homedir")
                .arg(&self.path)
                .args(["--kill", "gpg-agent"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(unix)]
#[test]
fn verify_real_gpg_commit_and_tag_signatures_when_gpg_available() {
    let search_path = std::env::var("PATH").ok();
    let pathext = std::env::var("PATHEXT").ok();

    let Some(gpg_path) = resolve_executable("gpg", search_path.as_deref(), pathext.as_deref())
    else {
        return;
    };

    let gpg_exe = strip_windows_verbatim_prefix(&gpg_path)
        .to_string_lossy()
        .into_owned();

    let version_ok = Command::new(&gpg_exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());

    if !version_ok {
        return;
    }

    let gpgconf_exe = resolve_executable("gpgconf", search_path.as_deref(), pathext.as_deref())
        .map(|path| strip_windows_verbatim_prefix(&path));

    let gpg_home = GpgHomeGuard::new(gpgconf_exe);
    let gpg_home_str = gpg_home.path.to_string_lossy().into_owned();

    // 在隔离 `GNUPGHOME` 中生成无口令 ed25519 密钥并初始化信任库。
    let batch_spec = concat!(
        "Key-Type: EDDSA\n",
        "Key-Curve: ed25519\n",
        "Key-Usage: sign\n",
        "Name-Real: Spooky PGP\n",
        "Name-Email: pgp@example.invalid\n",
        "Expire-Date: 0\n",
        "%no-protection\n",
        "%commit\n",
    );

    let mut gen_cmd = Command::new(&gpg_exe);
    gen_cmd
        .args(["--homedir", &gpg_home_str, "--batch", "--yes", "--gen-key"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut gen_child = gen_cmd.spawn().expect("spawn gpg --gen-key");

    if let Some(mut stdin) = gen_child.stdin.take() {
        stdin
            .write_all(batch_spec.as_bytes())
            .expect("write gpg batch spec");
    }

    let gen_out = gen_child.wait_with_output().expect("wait gpg --gen-key");
    assert!(
        gen_out.status.success(),
        "gpg --gen-key failed: {}",
        String::from_utf8_lossy(&gen_out.stderr)
    );

    let trust_out = Command::new(&gpg_exe)
        .args(["--homedir", &gpg_home_str, "--batch", "--check-trustdb"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("run gpg --check-trustdb");
    assert!(
        trust_out.status.success(),
        "gpg --check-trustdb failed: {}",
        String::from_utf8_lossy(&trust_out.stderr)
    );

    let list_out = Command::new(&gpg_exe)
        .args([
            "--homedir",
            &gpg_home_str,
            "--batch",
            "--with-colons",
            "--list-secret-keys",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("list secret keys");
    assert!(
        list_out.status.success(),
        "gpg --list-secret-keys failed: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );

    let key_fpr = String::from_utf8_lossy(&list_out.stdout)
        .lines()
        .find(|line| line.starts_with("fpr:"))
        .and_then(|line| line.split(':').nth(9))
        .expect("extract ed25519 key fingerprint")
        .to_owned();

    for object_format in ["sha1", "sha256"] {
        let repo = IsolatedGitTestRepo::new("real-gpg", object_format);

        repo.run_git(&["config", "--local", "gpg.format", "openpgp"], None);
        repo.run_git(&["config", "--local", "gpg.program", &gpg_exe], None);
        repo.run_git(&["config", "--local", "user.signingkey", &key_fpr], None);

        let gpg_env = [("GNUPGHOME", gpg_home_str.as_str())];

        repo.run_git_with_env(
            &["commit", "-q", "--allow-empty", "-S", "-m", "signed pgp"],
            None,
            &gpg_env,
        );
        let good_id = String::from_utf8(repo.run_git(&["rev-parse", "--verify", "HEAD"], None))
            .expect("utf8 good commit id")
            .trim()
            .to_owned();

        repo.run_git_with_env(
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-gpg-sign",
                "-m",
                "unsigned pgp",
            ],
            None,
            &gpg_env,
        );
        let unsigned_id = String::from_utf8(repo.run_git(&["rev-parse", "--verify", "HEAD"], None))
            .expect("utf8 unsigned commit id")
            .trim()
            .to_owned();

        repo.run_git_with_env(
            &["tag", "-s", "-m", "signed pgp tag", "pgp-good-v1"],
            None,
            &gpg_env,
        );

        let raw_good = String::from_utf8(repo.run_git(&["cat-file", "commit", &good_id], None))
            .expect("utf8 signed commit object");
        let edited = raw_good.replacen("signed pgp\n", "tampered pgp\n", 1);
        let tampered_id = String::from_utf8(repo.run_git(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            Some(edited.as_bytes()),
        ))
        .expect("utf8 tampered commit id")
        .trim()
        .to_owned();

        let runner = repo.runner_with_extra_env(vec![EnvOverride {
            key: "GNUPGHOME".to_owned(),
            value: Some(gpg_home_str.clone()),
        }]);

        runtime().block_on(async {
            let cancel = CancelToken::new();

            let sigs = verify_commit_signatures(
                &runner,
                &[good_id.clone(), unsigned_id.clone(), tampered_id.clone()],
                cancel.clone(),
            )
            .await
            .expect("verify_commit_signatures real gpg");

            let good_sig = &sigs[&good_id];
            assert_eq!(good_sig.status, SignatureStatus::Good);
            assert_eq!(good_sig.signer, "Spooky PGP <pgp@example.invalid>");
            assert!(!good_sig.is_ssh());
            assert_eq!(good_sig.primary_fingerprint, key_fpr);
            assert!(!good_sig.fingerprint.is_empty());

            assert_eq!(sigs[&unsigned_id].status, SignatureStatus::Unsigned);
            assert_eq!(sigs[&tampered_id].status, SignatureStatus::Bad);

            let tag_sig = verify_tag_signature(&runner, "refs/tags/pgp-good-v1", cancel)
                .await
                .expect("verify_tag_signature real gpg");

            assert_eq!(tag_sig.status, SignatureStatus::Good);
            assert_eq!(tag_sig.signer, "Spooky PGP <pgp@example.invalid>");
            assert!(!tag_sig.is_ssh());
            assert_eq!(tag_sig.primary_fingerprint, key_fpr);
            assert!(!tag_sig.fingerprint.is_empty());
        });
    }
}

#[test]
fn verify_ssh_commit_and_tag_signatures_when_ssh_keygen_available() {
    let search_path = std::env::var("PATH").ok();
    let pathext = std::env::var("PATHEXT").ok();

    let Some(ssh_keygen_path) =
        resolve_executable("ssh-keygen", search_path.as_deref(), pathext.as_deref())
    else {
        return;
    };

    let ssh_keygen = strip_windows_verbatim_prefix(&ssh_keygen_path)
        .to_string_lossy()
        .into_owned();

    for object_format in ["sha1", "sha256"] {
        let repo = IsolatedGitTestRepo::new("ssh-verify", object_format);
        let keys_dir = repo.root.join("keys");
        fs::create_dir_all(&keys_dir).expect("create ssh keys dir");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&keys_dir, fs::Permissions::from_mode(0o700))
                .expect("chmod 0700 on keys dir");
        }

        let trusted_key = keys_dir.join("trusted key");
        let other_key = keys_dir.join("other key");

        for (key_path, comment) in [(&trusted_key, "trusted key"), (&other_key, "other key")] {
            let status = Command::new(&ssh_keygen)
                .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
                .arg(key_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .status()
                .expect("generate test ed25519 key");

            assert!(status.success(), "ssh-keygen should create {comment}");
        }

        let trusted_pub =
            fs::read_to_string(trusted_key.with_extension("pub")).expect("read trusted public key");
        let signers_file = keys_dir.join("allowed signers");
        fs::write(
            &signers_file,
            format!("spooky@example.invalid {trusted_pub}"),
        )
        .expect("write allowed signers");

        let trusted_str = trusted_key.to_string_lossy().into_owned();
        let other_str = other_key.to_string_lossy().into_owned();
        let signers_str = signers_file.to_string_lossy().into_owned();

        repo.run_git(&["config", "--local", "gpg.format", "ssh"], None);
        repo.run_git(&["config", "--local", "gpg.ssh.program", &ssh_keygen], None);
        repo.run_git(
            &["config", "--local", "user.signingkey", &trusted_str],
            None,
        );
        repo.run_git(
            &[
                "config",
                "--local",
                "gpg.ssh.allowedSignersFile",
                &signers_str,
            ],
            None,
        );

        // 生成受信任签名提交、未签名提交、带签名附注标签、普通附注标签与轻量标签。
        repo.run_git(
            &["commit", "-q", "--allow-empty", "-S", "-m", "signed"],
            None,
        );
        let good_id = String::from_utf8(repo.run_git(&["rev-parse", "--verify", "HEAD"], None))
            .unwrap()
            .trim()
            .to_owned();

        repo.run_git(
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-gpg-sign",
                "-m",
                "unsigned",
            ],
            None,
        );
        let unsigned_id = String::from_utf8(repo.run_git(&["rev-parse", "--verify", "HEAD"], None))
            .unwrap()
            .trim()
            .to_owned();

        repo.run_git(&["tag", "-s", "-m", "good", "签名/v1.0"], None);
        repo.run_git(&["tag", "-a", "-m", "plain", "plain"], None);
        repo.run_git(&["tag", "light"], None);

        // 切换至未登记在 `allowedSignersFile` 中的陌生密钥再签一个提交与标签。
        repo.run_git(&["config", "--local", "user.signingkey", &other_str], None);
        repo.run_git(
            &["commit", "-q", "--allow-empty", "-S", "-m", "other"],
            None,
        );
        let unknown_id = String::from_utf8(repo.run_git(&["rev-parse", "--verify", "HEAD"], None))
            .unwrap()
            .trim()
            .to_owned();

        repo.run_git(&["tag", "-s", "-m", "other", "other"], None);

        // 篡改受信任签名提交的提交信息，保留原始签名头以构造 `Bad` 签名提交。
        let raw_good = String::from_utf8(repo.run_git(&["cat-file", "commit", &good_id], None))
            .expect("utf8 signed commit");
        let edited = raw_good.replacen("signed\n", "tampered\n", 1);
        let tampered_id = String::from_utf8(repo.run_git(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            Some(edited.as_bytes()),
        ))
        .unwrap()
        .trim()
        .to_owned();

        let runner = repo.runner_with_extra_env(Vec::new());

        runtime().block_on(async {
            let cancel = CancelToken::new();

            let sigs = verify_commit_signatures(
                &runner,
                &[
                    good_id.clone(),
                    unsigned_id.clone(),
                    unknown_id.clone(),
                    tampered_id.clone(),
                ],
                cancel.clone(),
            )
            .await
            .expect("verify_commit_signatures ssh");

            let good_sig = &sigs[&good_id];
            assert_eq!(good_sig.status, SignatureStatus::Good);
            assert_eq!(good_sig.signer, "spooky@example.invalid");
            assert!(good_sig.is_ssh());
            assert!(good_sig.fingerprint.starts_with("SHA256:"));
            assert_eq!(
                good_sig.short_key_id(),
                Some(&good_sig.fingerprint[good_sig.fingerprint.len() - 8..])
            );
            assert_eq!(good_sig.name(), None);
            assert_eq!(good_sig.email(), None);

            assert_eq!(sigs[&unsigned_id].status, SignatureStatus::Unsigned);
            assert_eq!(sigs[&unknown_id].status, SignatureStatus::UnknownValidity);
            assert_eq!(sigs[&tampered_id].status, SignatureStatus::Bad);

            // 校验 SSH 签名标签、陌生密钥签名标签、未签名附注标签与轻量标签。
            let good_tag = verify_tag_signature(&runner, "refs/tags/签名/v1.0", cancel.clone())
                .await
                .unwrap();
            assert_eq!(good_tag.status, SignatureStatus::Good);
            assert_eq!(good_tag.signer, "spooky@example.invalid");
            assert!(good_tag.is_ssh());

            assert_eq!(
                verify_tag_signature(&runner, "refs/tags/other", cancel.clone())
                    .await
                    .unwrap()
                    .status,
                SignatureStatus::UnknownValidity
            );
            assert_eq!(
                verify_tag_signature(&runner, "refs/tags/plain", cancel.clone())
                    .await
                    .unwrap()
                    .status,
                SignatureStatus::Unsigned
            );
            assert_eq!(
                verify_tag_signature(&runner, "refs/tags/light", cancel.clone())
                    .await
                    .unwrap()
                    .status,
                SignatureStatus::Unsigned
            );

            // 取消 `allowedSignersFile` 配置后，带签名头的提交与标签均升级为 `CannotCheck`。
            repo.run_git(
                &["config", "--local", "--unset", "gpg.ssh.allowedSignersFile"],
                None,
            );

            let unconfigured = verify_commit_signatures(
                &runner,
                &[good_id.clone(), unsigned_id.clone()],
                cancel.clone(),
            )
            .await
            .unwrap();
            assert_eq!(unconfigured[&good_id].status, SignatureStatus::CannotCheck);
            assert_eq!(unconfigured[&unsigned_id].status, SignatureStatus::Unsigned);

            assert_eq!(
                verify_tag_signature(&runner, "refs/tags/签名/v1.0", cancel)
                    .await
                    .unwrap()
                    .status,
                SignatureStatus::CannotCheck
            );
        });
    }
}
