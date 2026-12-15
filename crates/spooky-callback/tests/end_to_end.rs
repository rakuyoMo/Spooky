//! `spooky-callback` 二进制端到端集成测试，通过真实 `TcpCallbackRelay` 验证所有回调模式、超时与安全拦截。

use std::fs::{self, File};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use spooky_core::callback::{CallbackHandler, CallbackKind, CallbackRequest, TcpCallbackRelay};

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

    let mut file = File::create(path).expect("create mock script");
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
