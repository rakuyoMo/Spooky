//! 回调中继核心、线缆协议、回环 TCP 传输与脱敏规则单元测试。

use std::future::Future;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};

use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, SpookyTracingSubscriber,
};
use crate::process::platform::TargetPlatform;
use crate::runtime::runtime;

use super::core::{CallbackCore, constant_time_eq, extract_secret, redact_bytes};
use super::protocol::{
    WireRequest, WireResponse, git_config_path_value, quote_git_shell_command,
    quote_git_shell_path, quote_posix_shell_arg, quote_windows_argv,
};
use super::tcp::TcpCallbackRelay;
use super::{CallbackHandler, CallbackKind, CallbackRequest, MAX_MESSAGE_BYTES};

/// 测试用回调应答生成器类型别名。
type MockResponder = Box<dyn Fn(&CallbackRequest) -> Option<String> + Send + Sync>;

/// 测试用可编程回调处理器，支持固定应答、阻塞挂起与记录取消通知。
struct MockHandler {
    /// 可选的阻塞等待信号；设置后请求会在收到通知前一直挂起。
    gate: Option<Arc<Notify>>,

    /// 每次收到请求后发送就绪信号的无界通道发送端，避免通知先于等待发生而丢失唤醒。
    entered_tx: mpsc::UnboundedSender<()>,

    /// 供测试方按顺序等待请求进入处理器的接收端。
    entered_rx: AsyncMutex<mpsc::UnboundedReceiver<()>>,

    /// 预设的按顺序或按类别返回的应答生成回调。
    responder: MockResponder,

    /// 已收到的回调请求历史快照。
    requests: Mutex<Vec<CallbackRequest>>,

    /// 已收到取消通知的请求标识列表。
    cancelled_ids: Mutex<Vec<String>>,
}

impl MockHandler {
    /// 创建立即返回指定应答映射的测试处理器。
    fn immediate<F>(responder: F) -> Arc<Self>
    where
        F: Fn(&CallbackRequest) -> Option<String> + Send + Sync + 'static,
    {
        let (entered_tx, entered_rx) = mpsc::unbounded_channel();

        Arc::new(Self {
            gate: None,
            entered_tx,
            entered_rx: AsyncMutex::new(entered_rx),
            responder: Box::new(responder),
            requests: Mutex::new(Vec::new()),
            cancelled_ids: Mutex::new(Vec::new()),
        })
    }

    /// 创建在应答前先等待外部通知放行的挂起测试处理器。
    fn gated<F>(gate: Arc<Notify>, responder: F) -> Arc<Self>
    where
        F: Fn(&CallbackRequest) -> Option<String> + Send + Sync + 'static,
    {
        let (entered_tx, entered_rx) = mpsc::unbounded_channel();

        Arc::new(Self {
            gate: Some(gate),
            entered_tx,
            entered_rx: AsyncMutex::new(entered_rx),
            responder: Box::new(responder),
            requests: Mutex::new(Vec::new()),
            cancelled_ids: Mutex::new(Vec::new()),
        })
    }

    /// 等待下一次请求进入处理器，带 5 秒超时防止前置线程异常导致测试永久挂死。
    async fn wait_entered(&self) {
        let mut rx = self.entered_rx.lock().await;

        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for handler entry")
            .expect("entered channel should remain open");
    }

    /// 取出已记录的请求列表快照。
    fn recorded_requests(&self) -> Vec<CallbackRequest> {
        self.requests.lock().expect("mock requests lock").clone()
    }

    /// 取出已收到取消通知的请求标识快照。
    fn cancelled_ids(&self) -> Vec<String> {
        self.cancelled_ids
            .lock()
            .expect("mock cancelled lock")
            .clone()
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
        let _ = self.entered_tx.send(());

        let gate = self.gate.clone();

        Box::pin(async move {
            if let Some(notify) = gate {
                notify.notified().await;
            }

            answer
        })
    }

    fn cancel(&self, request_id: &str) {
        self.cancelled_ids
            .lock()
            .expect("mock cancelled lock")
            .push(request_id.to_owned());
    }
}

/// 捕获结构化诊断日志以验证脱敏与隐私边界的内存接收端。
#[derive(Default)]
struct CapturingSink {
    /// 收集到的所有日志消息与字段文本。
    entries: Mutex<Vec<(DiagnosticLevel, String, Vec<DiagnosticEntry>)>>,
}

impl CapturingSink {
    /// 返回已捕获的诊断日志快照。
    fn snapshot(&self) -> Vec<(DiagnosticLevel, String, Vec<DiagnosticEntry>)> {
        self.entries.lock().expect("sink lock").clone()
    }
}

impl DiagnosticsSink for CapturingSink {
    fn log(
        &self,
        _category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        self.entries
            .lock()
            .expect("sink lock")
            .push((level, message.to_owned(), fields.to_vec()));
    }
}

/// 构造测试用 JSON 请求字节串。
fn make_wire_json(
    token: &str,
    id: &str,
    operation: &str,
    kind: &str,
    prompt: Option<&str>,
    content: Option<&str>,
) -> Vec<u8> {
    let request = WireRequest {
        token: token.to_owned(),
        id: id.to_owned(),
        operation: operation.to_owned(),
        kind: kind.to_owned(),
        prompt: prompt.map(str::to_owned),
        content: content.map(str::to_owned),
    };

    serde_json::to_vec(&request).expect("serialize WireRequest")
}

/// 通过回环 TCP 向中继发送单行 JSON 请求并解析响应。
fn send_tcp_request(port: u16, payload: &[u8]) -> WireResponse {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect(addr).expect("connect loopback relay");

    stream.write_all(payload).expect("write request payload");
    stream.write_all(b"\n").expect("write newline terminator");
    stream.flush().expect("flush request");

    let mut response_bytes = Vec::new();
    stream
        .read_to_end(&mut response_bytes)
        .expect("read response");

    serde_json::from_slice(&response_bytes).expect("parse WireResponse")
}

#[test]
fn constant_time_eq_covers_equal_diff_length_and_empty_slices() {
    assert!(constant_time_eq(b"abcdef012345", b"abcdef012345"));
    assert!(!constant_time_eq(b"abcdef012345", b"abcdef012346"));
    assert!(!constant_time_eq(b"abcdef012345", b"abcdef01234"));
    assert!(!constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"", b"a"));
    assert!(!constant_time_eq(b"a", b""));
}

#[test]
fn core_handles_all_five_callback_kinds_and_heartbeat_without_tcp() {
    let sink = Arc::new(CapturingSink::default());
    let subscriber =
        SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

    let handler = MockHandler::immediate(|req| match req.kind {
        CallbackKind::Credential => Some("username=alice\npassword=top-secret-cred".to_owned()),
        CallbackKind::Askpass => Some("askpass-secret".to_owned()),
        CallbackKind::SshAskpass => Some("ssh-passphrase".to_owned()),
        CallbackKind::Signing => Some("gpg-pin".to_owned()),
        CallbackKind::Editor => Some("commit message body".to_owned()),
    });

    let core = CallbackCore::new("prod-box".to_owned(), handler.clone()).expect("create core");
    assert_eq!(core.token().len(), 64);
    assert_eq!(core.host(), "prod-box");

    core.register("op-1", true);

    tracing::subscriber::with_default(subscriber, || {
        runtime().block_on(async {
            // 心跳不要求操作已登记，也不消耗一次性请求标识。
            let hb_1 = make_wire_json(core.token(), "hb-shared-id", "", "heartbeat", None, None);
            let hb_2 = make_wire_json(
                core.token(),
                "hb-shared-id",
                "unregistered-op",
                "heartbeat",
                None,
                None,
            );

            assert_eq!(
                core.handle_raw_request(&hb_1).await,
                WireResponse::accepted(String::new())
            );
            assert_eq!(
                core.handle_raw_request(&hb_2).await,
                WireResponse::accepted(String::new())
            );

            let cases = [
                ("id-1", "credential", Some("credential prompt"), None),
                ("id-2", "askpass", Some("Password:"), None),
                ("id-3", "ssh-askpass", Some("Enter passphrase:"), None),
                ("id-4", "signing", Some("Enter PIN:"), None),
                ("id-5", "editor", Some("Edit"), Some("initial text")),
            ];

            for (id, kind, prompt, content) in cases {
                let payload = make_wire_json(core.token(), id, "op-1", kind, prompt, content);
                let resp = core.handle_raw_request(&payload).await;
                assert!(resp.accepted, "kind {kind} should succeed");
            }
        });
    });

    let recorded = handler.recorded_requests();
    assert_eq!(recorded.len(), 5);
    assert_eq!(recorded[4].content.as_deref(), Some("initial text"));
    assert!(recorded.iter().all(|req| req.is_interactive));

    // 验证诊断日志只包含公开的 kind 字段，绝不泄露 token、prompt、content 或口令值。
    let logs = sink.snapshot();
    assert_eq!(logs.len(), 10);

    for (_, msg, fields) in &logs {
        assert!(!msg.contains(core.token()));
        assert!(!msg.contains("top-secret-cred"));
        assert!(!msg.contains("initial text"));

        for entry in fields {
            assert_eq!(entry.label, "kind");
            assert!(matches!(entry.value, DiagnosticField::Public(_)));
        }
    }
}

#[test]
fn tcp_relay_end_to_end_security_replay_and_unregister_cancellation() {
    let handler = MockHandler::immediate(|req| Some(format!("reply-for-{}", req.kind.as_str())));

    let relay =
        TcpCallbackRelay::start("dev-server".to_owned(), handler.clone()).expect("start tcp relay");

    relay.register("op-sync", false);

    // 验证全部 5 种回调通过真实 127.0.0.1 TCP 端到端往返。
    let kinds = ["credential", "askpass", "ssh-askpass", "signing", "editor"];

    for (idx, kind) in kinds.iter().enumerate() {
        let req_id = format!("tcp-req-{idx}");
        let payload = make_wire_json(
            relay.token(),
            &req_id,
            "op-sync",
            kind,
            Some("Prompt"),
            None,
        );

        let response = send_tcp_request(relay.port(), &payload);
        assert_eq!(
            response,
            WireResponse::accepted(format!("reply-for-{kind}"))
        );
    }

    let requests = handler.recorded_requests();
    assert_eq!(requests.len(), 5);
    assert!(requests.iter().all(|req| !req.is_interactive));

    // 伪造令牌应被拒绝。
    let bad_token_payload = make_wire_json(
        &"0".repeat(64),
        "req-bad-token",
        "op-sync",
        "askpass",
        Some("Password:"),
        None,
    );
    assert_eq!(
        send_tcp_request(relay.port(), &bad_token_payload),
        WireResponse::rejected()
    );

    // 重复请求标识应被防重放拦截。
    let replay_payload = make_wire_json(
        relay.token(),
        "tcp-req-0",
        "op-sync",
        "askpass",
        Some("Password:"),
        None,
    );
    assert_eq!(
        send_tcp_request(relay.port(), &replay_payload),
        WireResponse::rejected()
    );

    // 未登记的操作应被拒绝。
    let unknown_op_payload = make_wire_json(
        relay.token(),
        "req-unknown-op",
        "op-missing",
        "askpass",
        Some("Password:"),
        None,
    );
    assert_eq!(
        send_tcp_request(relay.port(), &unknown_op_payload),
        WireResponse::rejected()
    );

    // 验证在途请求在操作 unregister 时被立即取消，并触发 handler.cancel(id)。
    let cancel_gate = Arc::new(Notify::new());
    let cancel_handler = MockHandler::gated(cancel_gate, |_| Some("late".to_owned()));
    let cancel_relay = TcpCallbackRelay::start("dev-server".to_owned(), cancel_handler.clone())
        .expect("start second relay");
    cancel_relay.register("op-cancel", true);

    let port = cancel_relay.port();
    let token = cancel_relay.token().to_owned();

    let client_thread = std::thread::spawn(move || {
        let payload = make_wire_json(
            &token,
            "inflight-id",
            "op-cancel",
            "askpass",
            Some("Password:"),
            None,
        );
        send_tcp_request(port, &payload)
    });

    runtime().block_on(cancel_handler.wait_entered());

    cancel_relay.unregister("op-cancel");

    let inflight_response = client_thread.join().expect("join client thread");
    assert_eq!(inflight_response, WireResponse::rejected());
    assert_eq!(
        cancel_handler.cancelled_ids(),
        vec!["inflight-id".to_owned()]
    );

    // 操作注销后发起新请求也应被拒绝。
    let post_unreg = make_wire_json(
        cancel_relay.token(),
        "after-unreg",
        "op-cancel",
        "askpass",
        Some("Password:"),
        None,
    );
    assert_eq!(
        send_tcp_request(cancel_relay.port(), &post_unreg),
        WireResponse::rejected()
    );
}

#[test]
fn tcp_relay_rejects_slow_handler_and_slow_incomplete_client_on_timeout() {
    let never_gate = Arc::new(Notify::new());
    let handler = MockHandler::gated(never_gate, |_| Some("too-late".to_owned()));

    let relay = TcpCallbackRelay::start_with_timeout(
        "timeout-host".to_owned(),
        Duration::from_millis(120),
        handler.clone(),
    )
    .expect("start short timeout relay");

    relay.register("op-slow", true);

    // 慢 handler 超时：客户端应收到 accepted: false，且 handler.cancel(id) 被触发。
    let slow_handler_payload = make_wire_json(
        relay.token(),
        "slow-handler-id",
        "op-slow",
        "askpass",
        Some("Password:"),
        None,
    );

    let resp = send_tcp_request(relay.port(), &slow_handler_payload);
    assert_eq!(resp, WireResponse::rejected());
    assert_eq!(handler.cancelled_ids(), vec!["slow-handler-id".to_owned()]);

    // 慢客户端只发送半行且不发换行符，到达超时后服务端应主动返回 rejected。
    let addr = SocketAddr::from(([127, 0, 0, 1], relay.port()));
    let mut partial_stream = TcpStream::connect(addr).expect("connect for slow client");
    partial_stream
        .write_all(b"{\"token\":\"incomplete")
        .expect("write half line");
    partial_stream.flush().expect("flush half line");

    let mut raw_reply = Vec::new();
    partial_stream
        .read_to_end(&mut raw_reply)
        .expect("read timeout rejection");

    let parsed: WireResponse = serde_json::from_slice(&raw_reply).expect("parse timeout response");
    assert_eq!(parsed, WireResponse::rejected());
}

#[test]
fn tcp_relay_rejects_oversized_messages_exceeding_max_limit() {
    let handler = MockHandler::immediate(|_| Some("unused".to_owned()));
    let relay = TcpCallbackRelay::start("size-host".to_owned(), handler).expect("start relay");
    relay.register("op-size", true);

    let addr = SocketAddr::from(([127, 0, 0, 1], relay.port()));
    let mut stream = TcpStream::connect(addr).expect("connect loopback relay");
    let oversized = vec![b'x'; MAX_MESSAGE_BYTES + 128];

    // 服务端读取到超出上限后可能立即回写拒绝并关闭连接，客户端继续写入会触发 BrokenPipe 或 ConnectionReset，应忽略写错误并继续读取拒绝应答。
    if stream.write_all(&oversized).is_ok() {
        let _ = stream.write_all(b"\n");
        let _ = stream.flush();
    }

    let mut response_bytes = Vec::new();
    stream
        .read_to_end(&mut response_bytes)
        .expect("read oversized rejection response");

    let resp: WireResponse = serde_json::from_slice(&response_bytes).expect("parse WireResponse");
    assert_eq!(resp, WireResponse::rejected());
}

#[test]
fn secret_extraction_redaction_and_unregister_cleanup() {
    // 5 类回调提取策略与 Username 大小写豁免。
    assert_eq!(
        extract_secret(CallbackKind::Editor, "Edit", "commit msg"),
        None
    );
    assert_eq!(
        extract_secret(
            CallbackKind::Askpass,
            "Username for 'https://github.com'",
            "alice"
        ),
        None
    );
    assert_eq!(
        extract_secret(CallbackKind::SshAskpass, "USERNAME:", "alice"),
        None
    );
    assert_eq!(
        extract_secret(CallbackKind::Signing, "username prompt", "alice"),
        None
    );
    assert_eq!(
        extract_secret(CallbackKind::Askpass, "Password:", "pw123"),
        Some(b"pw123".to_vec())
    );
    assert_eq!(
        extract_secret(CallbackKind::SshAskpass, "Passphrase:", "ssh-key-pass"),
        Some(b"ssh-key-pass".to_vec())
    );
    assert_eq!(
        extract_secret(CallbackKind::Signing, "PIN:", "998877"),
        Some(b"998877".to_vec())
    );

    // credential 仅提取 password= 行，兼容 \r\n 并保留 username=。
    let cred_reply = "protocol=https\r\nusername=octocat\r\npassword=ghp_super_secret\r\n";
    assert_eq!(
        extract_secret(CallbackKind::Credential, "", cred_reply),
        Some(b"ghp_super_secret".to_vec())
    );
    assert_eq!(
        extract_secret(
            CallbackKind::Credential,
            "",
            "username=octocat\npassword=\n"
        ),
        None
    );

    // 多口令按字节长度降序脱敏，避免短前缀抢先匹配导致长口令尾段泄露。
    let secrets = vec![b"pass".to_vec(), b"pass_longer_secret".to_vec()];
    let raw_log = b"user=octocat pass=pass_longer_secret fallback=pass end";
    let redacted = redact_bytes(raw_log, &secrets);
    assert_eq!(
        redacted,
        b"user=octocat [REDACTED]=[REDACTED] fallback=[REDACTED] end"
    );

    // 验证通过核心执行后敏感值保留在操作条目中，并在 unregister 后被彻底清空。
    let handler = MockHandler::immediate(|req| match req.kind {
        CallbackKind::Credential => Some("username=octo\r\npassword=token-abc\r\n".to_owned()),
        CallbackKind::Askpass if req.prompt.starts_with("Username") => Some("octo".to_owned()),
        CallbackKind::Askpass => Some("token-xyz".to_owned()),
        _ => None,
    });

    let core = CallbackCore::new("host".to_owned(), handler).expect("create core");
    core.register("op-redact", true);

    runtime().block_on(async {
        let p1 = make_wire_json(core.token(), "s-1", "op-redact", "credential", None, None);
        let p2 = make_wire_json(
            core.token(),
            "s-2",
            "op-redact",
            "askpass",
            Some("Username for host"),
            None,
        );
        let p3 = make_wire_json(
            core.token(),
            "s-3",
            "op-redact",
            "askpass",
            Some("Password for host"),
            None,
        );

        assert!(core.handle_raw_request(&p1).await.accepted);
        assert!(core.handle_raw_request(&p2).await.accepted);
        assert!(core.handle_raw_request(&p3).await.accepted);
    });

    assert_eq!(
        core.sensitive_values("op-redact"),
        vec![b"token-abc".to_vec(), b"token-xyz".to_vec()]
    );
    assert_eq!(
        core.redact_output("op-redact", b"octo used token-abc and token-xyz"),
        b"octo used [REDACTED] and [REDACTED]"
    );

    core.unregister("op-redact");
    assert!(core.sensitive_values("op-redact").is_empty());
}

#[test]
fn cross_platform_argument_and_path_escaping_covers_edge_cases() {
    // POSIX 单引号转义：保留特殊符号与环境变量字面值，仅转义单引号。
    assert_eq!(quote_posix_shell_arg(""), "''");
    assert_eq!(quote_posix_shell_arg("simple"), "'simple'");
    assert_eq!(quote_posix_shell_arg("a'b"), "'a'\\''b'");
    assert_eq!(
        quote_posix_shell_arg("$VAR %VAR% & ( ) !"),
        "'$VAR %VAR% & ( ) !'"
    );
    assert_eq!(
        quote_posix_shell_arg("/tmp/中文 路径/run.sh"),
        "'/tmp/中文 路径/run.sh'"
    );

    // Windows CommandLineToArgvW 转义规则验证。
    assert_eq!(quote_windows_argv(""), "\"\"");
    assert_eq!(quote_windows_argv("plain"), "plain");
    assert_eq!(quote_windows_argv(r"C:\plain\path\"), r"C:\plain\path\");
    assert_eq!(quote_windows_argv("$VAR"), "$VAR");
    assert_eq!(quote_windows_argv("%VAR%"), "%VAR%");
    assert_eq!(quote_windows_argv("& ( ) !"), "\"& ( ) !\"");
    assert_eq!(
        quote_windows_argv(r"C:\Program Files\Spooky\"),
        r#""C:\Program Files\Spooky\\""#
    );
    assert_eq!(quote_windows_argv(r#"a"b"#), r#""a\"b""#);
    assert_eq!(quote_windows_argv(r#"a\"b\"#), r#""a\\\"b\\""#);
    assert_eq!(
        quote_windows_argv(r"\\server\share\中文 目录\helper.exe"),
        r#""\\server\share\中文 目录\helper.exe""#
    );

    // Git shell 路径与命令拼装：Windows 上需把反斜杠规范为正斜杠以适配 MSYS2 sh.exe。
    assert_eq!(
        quote_git_shell_path(
            r"C:\Program Files\Spooky\ask'pass.exe",
            TargetPlatform::Windows
        ),
        "'C:/Program Files/Spooky/ask'\\''pass.exe'"
    );
    assert_eq!(
        quote_git_shell_path("/usr/local/bin/helper", TargetPlatform::Unix),
        "'/usr/local/bin/helper'"
    );
    assert_eq!(
        quote_git_shell_command(
            r"C:\Tools\cb.exe",
            &["--host", "my'host", "%VAR%"],
            TargetPlatform::Windows,
        ),
        "'C:/Tools/cb.exe' '--host' 'my'\\''host' '%VAR%'"
    );
    assert_eq!(
        git_config_path_value(r"C:\Users\dev\中文\helper.exe", TargetPlatform::Windows),
        "C:/Users/dev/中文/helper.exe"
    );
    assert_eq!(
        git_config_path_value("/Users/dev/helper", TargetPlatform::Unix),
        "/Users/dev/helper"
    );
}

#[test]
fn stop_closes_listening_port_and_cancels_inflight_requests() {
    let gate = Arc::new(Notify::new());
    let handler = MockHandler::gated(gate, |_| Some("should-cancel".to_owned()));
    let relay =
        TcpCallbackRelay::start("stop-host".to_owned(), handler.clone()).expect("start relay");

    relay.register("op-stop", true);

    let port = relay.port();
    let token = relay.token().to_owned();

    let inflight = std::thread::spawn(move || {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect(addr).expect("connect inflight");
        let payload = make_wire_json(
            &token,
            "stop-req-1",
            "op-stop",
            "askpass",
            Some("PW:"),
            None,
        );

        stream.write_all(&payload).expect("write payload");
        stream.write_all(b"\n").expect("write newline");
        stream.flush().expect("flush");

        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        buf
    });

    runtime().block_on(handler.wait_entered());

    relay.stop();
    assert!(relay.core().is_closed());

    // 在途请求对应的连接应立即结束，且上层收到取消通知。
    let raw_reply = inflight.join().expect("join inflight thread");

    if !raw_reply.is_empty() {
        let parsed: WireResponse = serde_json::from_slice(&raw_reply).expect("valid response");
        assert!(!parsed.accepted);
    }

    assert_eq!(handler.cancelled_ids(), vec!["stop-req-1".to_owned()]);

    // 后台接受循环收到关闭信号后会立即释放监听套接字，短时间轮询确认端口已关闭。
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut closed = false;

    for _ in 0..50 {
        if TcpStream::connect(addr).is_err() {
            closed = true;
            break;
        }

        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(closed, "listening port should be closed after stop()");
}
