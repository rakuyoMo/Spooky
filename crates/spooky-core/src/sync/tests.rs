//! 同步模块单元测试：porcelain 解析、地址主机提取、获取、拉取、合并、变基、推送与三步同步契约。

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::git::test_support::TempGitRepo;
use crate::git::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, GitOutputEvent, GitRunner,
    PushLog, PushResult,
};
use crate::references::{self, ReferenceError};
use crate::runtime::CancelToken;
use crate::ssh::{SshError, SshErrorKind};
use crate::working_copy::{
    self, RepositoryOperationState, StatusEntryKind, WorkingCopyServiceError,
};

use super::{
    ForcePushPreview, ForcePushStatus, MergeOptions, MergeOutcome, MergePreview, PushOptions,
    RemoteReferenceUpdate, SubmodulePushMode, SyncError, SyncEventSink, SyncOptions, SyncStep,
    auto_fetch_targets, fetch, force_push_preview, merge, parse_fetch, parse_fetch_line,
    parse_push, parse_skipped_remotes, preview_merge, pull, push, push_branches_and_tags,
    push_revision, rebase, remote_address_host, sync, update_branch,
};

/// 同步事件流里的单条可观察事件，用于校验同流顺序与 `emit_remote` 契约。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedEvent {
    /// 开始进入某个同步步骤。
    Step(SyncStep),

    /// 开始获取某个远端。
    Remote(String),

    /// 收到一条非空 Git 流式输出事件。
    Output,
}

/// 统一记录步骤切换、远端通知与命令输出的测试接收端。
#[derive(Default)]
struct RecordingSink {
    /// 按发生顺序收集的事件列表。
    events: Mutex<Vec<RecordedEvent>>,

    /// 仅记录已触发的远端名称。
    remotes: Mutex<Vec<String>>,

    /// 仅记录已进入的步骤。
    steps: Mutex<Vec<SyncStep>>,

    /// 收到同步步骤回调时是否执行一次异步让出，用于验证异步 `on_step` 真正被等待。
    yield_on_step: bool,
}

impl RecordingSink {
    /// 创建带异步步进让出控制的测试接收端。
    fn new(yield_on_step: bool) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            remotes: Mutex::new(Vec::new()),
            steps: Mutex::new(Vec::new()),
            yield_on_step,
        })
    }

    /// 返回当前记录的事件序列快照。
    fn events(&self) -> Vec<RecordedEvent> {
        self.events.lock().expect("events mutex poisoned").clone()
    }

    /// 返回当前记录的远端名称快照。
    fn remotes(&self) -> Vec<String> {
        self.remotes.lock().expect("remotes mutex poisoned").clone()
    }

    /// 返回当前记录的步骤序列快照。
    fn steps(&self) -> Vec<SyncStep> {
        self.steps.lock().expect("steps mutex poisoned").clone()
    }

    /// 清空全部已记录事件，准备下一轮观察。
    fn reset(&self) {
        self.events.lock().expect("events mutex poisoned").clear();
        self.remotes.lock().expect("remotes mutex poisoned").clear();
        self.steps.lock().expect("steps mutex poisoned").clear();
    }
}

impl SyncEventSink for RecordingSink {
    fn on_remote(&self, name: &str) {
        self.remotes
            .lock()
            .expect("remotes mutex poisoned")
            .push(name.to_owned());

        self.events
            .lock()
            .expect("events mutex poisoned")
            .push(RecordedEvent::Remote(name.to_owned()));
    }

    fn on_output(&self, _event: GitOutputEvent) {
        self.events
            .lock()
            .expect("events mutex poisoned")
            .push(RecordedEvent::Output);
    }

    fn on_step(&self, step: SyncStep) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let yield_now = self.yield_on_step;

        Box::pin(async move {
            if yield_now {
                tokio::task::yield_now().await;
            }

            self.steps.lock().expect("steps mutex poisoned").push(step);
            self.events
                .lock()
                .expect("events mutex poisoned")
                .push(RecordedEvent::Step(step));
        })
    }
}

/// 包含一个本地工作区、一个裸远端和按需初始化的协作克隆的测试夹具。
struct SyncFixture {
    /// 本地临时仓库及其隔离运行时。
    repo: TempGitRepo,

    /// 裸远端仓库路径字符串。
    bare: String,
}

impl SyncFixture {
    /// 初始化本地工作区、裸远端 `origin`，并发布初始 `main` 分支。
    async fn make() -> Self {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();
        let bare = repo.path().join("remote.git");
        let bare_str = bare.to_string_lossy().into_owned();

        // 裸远端、协作克隆与子模块上游均放在工作区目录下，写入 exclude 保持工作区干净。
        repo.write_file(".git/info/exclude", b"remote.git/\nother/\nlibrary/\n");

        run_ok(&runner, &["init", "--bare", &bare_str], &cancel).await;
        run_ok(&runner, &["remote", "add", "origin", &bare_str], &cancel).await;
        run_ok(&runner, &["commit", "--allow-empty", "-m", "root"], &cancel).await;

        push(
            &runner,
            "main",
            "origin",
            "main",
            true,
            PushOptions::default(),
            None,
            None,
            cancel,
        )
        .await
        .expect("初始发布 main 分支失败");

        Self {
            repo,
            bare: bare_str,
        }
    }

    /// 返回本地工作区默认执行器。
    fn runner(&self) -> GitRunner {
        self.repo.runner()
    }

    /// 按需从裸远端克隆出 `other` 协作工作区并写入本地提交身份。
    async fn other(&self) -> GitRunner {
        let other_path = self.repo.path().join("other");
        let clone = self.repo.runner_at(&other_path);

        if other_path.exists() {
            return clone;
        }

        let cancel = CancelToken::new();
        let other_str = other_path.to_string_lossy().into_owned();

        run_ok(
            &self.runner(),
            &["clone", "-q", "-b", "main", &self.bare, &other_str],
            &cancel,
        )
        .await;

        run_ok(
            &clone,
            &["config", "--local", "user.name", "Other"],
            &cancel,
        )
        .await;
        run_ok(
            &clone,
            &["config", "--local", "user.email", "other@example.invalid"],
            &cancel,
        )
        .await;
        run_ok(
            &clone,
            &["config", "--local", "commit.gpgSign", "false"],
            &cancel,
        )
        .await;

        clone
    }

    /// 模拟其他协作者在裸远端 `main` 上推送一次空提交。
    async fn push_from_other(&self, message: &str) {
        let clone = self.other().await;
        let cancel = CancelToken::new();

        run_ok(&clone, &["fetch", "-q", "origin"], &cancel).await;
        run_ok(&clone, &["reset", "-q", "--hard", "origin/main"], &cancel).await;
        run_ok(&clone, &["commit", "--allow-empty", "-m", message], &cancel).await;
        run_ok(&clone, &["push", "-q", "origin", "HEAD:main"], &cancel).await;
    }

    /// 读取裸远端上指定引用指向的提交哈希。
    async fn remote_object(&self, reference: &str) -> String {
        let remote_runner = self.repo.runner_at(Path::new(&self.bare));
        let out = run_ok(
            &remote_runner,
            &["rev-parse", "--verify", reference],
            &CancelToken::new(),
        )
        .await;

        String::from_utf8_lossy(&out)
            .trim_matches(['\r', '\n'])
            .to_owned()
    }

    /// 读取本地工作区中指定版本解析后的提交哈希。
    async fn local_object(&self, revision: &str) -> String {
        references::branches::resolve(&self.runner(), revision, CancelToken::new())
            .await
            .expect("解析本地引用失败")
    }

    /// 计算本地 `main` 相对 `origin/main` 的安全强推预览。
    async fn preview_main(&self) -> ForcePushPreview {
        force_push_preview(
            &self.runner(),
            "refs/heads/main",
            "refs/remotes/origin/main",
            CancelToken::new(),
        )
        .await
        .expect("生成强推预览失败")
    }

    /// 将本地 `main` 推送到远端 `origin/main`。
    async fn push_main(
        &self,
        options: PushOptions,
        lease: Option<&str>,
    ) -> Result<Vec<RemoteReferenceUpdate>, SyncError> {
        push(
            &self.runner(),
            "main",
            "origin",
            "main",
            false,
            options,
            lease,
            None,
            CancelToken::new(),
        )
        .await
    }
}

/// 读取 `Tests/SpookyKitTests/Fixtures/` 中的固定夹具字节。
fn read_fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Tests/SpookyKitTests/Fixtures")
        .join(name);

    std::fs::read(&path).unwrap_or_else(|err| panic!("failed to read fixture {name}: {err}"))
}

/// 执行预期必然成功的 Git 命令并返回原始标准输出。
async fn run_ok(runner: &GitRunner, arguments: &[&str], cancel: &CancelToken) -> Vec<u8> {
    let owned: Vec<String> = arguments.iter().map(|item| (*item).to_owned()).collect();
    runner
        .run(&owned, None, cancel.clone())
        .await
        .unwrap_or_else(|err| panic!("git {arguments:?} failed: {err}"))
}

/// 跨平台写入 Git hook 脚本文件，在 Unix 平台显式授予可执行权限。
fn write_hook_script(hook_path: &Path, content: &str) {
    if let Some(parent) = hook_path.parent() {
        std::fs::create_dir_all(parent).expect("创建 hooks 目录失败");
    }

    std::fs::write(hook_path, content.as_bytes()).expect("写入 hook 脚本失败");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let permissions = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(hook_path, permissions).expect("设置 hook 可执行权限失败");
    }
}

/// 在 `base` 提交上分叉出 `side` 与 `main` 两个分支，可选在 `main` 上额外写入不冲突文件。
async fn create_diverged_branches(
    repo: &TempGitRepo,
    runner: &GitRunner,
    side_content: &str,
    main_content: &str,
    other_file_content: Option<&str>,
    cancel: &CancelToken,
) {
    repo.write_file("file", b"base\n");
    run_ok(runner, &["add", "-A"], cancel).await;
    run_ok(runner, &["commit", "-q", "-m", "base"], cancel).await;

    run_ok(runner, &["checkout", "-q", "-b", "side"], cancel).await;
    repo.write_file("file", side_content.as_bytes());
    run_ok(runner, &["commit", "-q", "-am", "side"], cancel).await;

    run_ok(runner, &["checkout", "-q", "main"], cancel).await;
    repo.write_file("file", main_content.as_bytes());

    if let Some(other) = other_file_content {
        repo.write_file("other", other.as_bytes());
    }

    run_ok(runner, &["add", "-A"], cancel).await;
    run_ok(runner, &["commit", "-q", "-m", "main"], cancel).await;
}

/// 读取 `HEAD` 提交的标题字符串。
async fn head_subject(runner: &GitRunner) -> String {
    let out = run_ok(runner, &["log", "-1", "--format=%s"], &CancelToken::new()).await;
    String::from_utf8_lossy(&out)
        .trim_matches(['\r', '\n'])
        .to_owned()
}

/// 标准化本地路径分隔符，确保跨平台路径比较兼容 `/` 与 `\`。
fn normalize_path_separators(text: &str) -> String {
    text.replace('\\', "/")
}

/// 验证错误类型转换、`MergeOptions` 默认值与 `SyncStep` 顺序语义。
#[test]
fn sync_models_and_error_conversions() {
    assert!(SyncStep::Fetch < SyncStep::Pull);
    assert!(SyncStep::Pull < SyncStep::Push);

    let default_merge = MergeOptions::default();
    assert!(default_merge.commit);
    assert!(!default_merge.squash);
    assert!(!default_merge.always_create_commit);
    assert!(!default_merge.verify_signatures);
    assert!(!default_merge.skip_hooks);

    assert_eq!(SubmodulePushMode::OnDemand.as_str(), "on-demand");
    assert_eq!(SubmodulePushMode::Check.as_str(), "check");

    // `ReferenceError` 中通用变体应扁平化进入 `SyncError`，特定变体保留在 `Reference`。
    assert_eq!(
        SyncError::from(ReferenceError::InvalidQuery),
        SyncError::InvalidQuery
    );
    assert_eq!(
        SyncError::from(ReferenceError::MalformedOutput("ref".to_owned())),
        SyncError::MalformedOutput("ref".to_owned())
    );
    assert_eq!(
        SyncError::from(ReferenceError::Ssh(SshError::new(
            SshErrorKind::Unavailable
        ))),
        SyncError::Ssh(SshError::new(SshErrorKind::Unavailable))
    );
    assert_eq!(
        SyncError::from(ReferenceError::CurrentBranch("main".to_owned())),
        SyncError::Reference(ReferenceError::CurrentBranch("main".to_owned()))
    );

    // `WorkingCopyServiceError` 同样应正确映射到对应 `SyncError`。
    let cancelled_git = GitError::cancelled(&["status".to_owned()]);
    assert!(
        SyncError::from(WorkingCopyServiceError::Execution(GitExecutionError::Git(
            cancelled_git.clone(),
        )))
        .is_cancelled()
    );
    assert_eq!(
        SyncError::from(WorkingCopyServiceError::MalformedOutput(
            "status".to_owned()
        )),
        SyncError::MalformedOutput("status".to_owned())
    );
    assert_eq!(
        SyncError::from(WorkingCopyServiceError::InvalidQuery),
        SyncError::InvalidQuery
    );
    assert_eq!(
        SyncError::from(WorkingCopyServiceError::Internal("boom".to_owned())),
        SyncError::Internal("boom".to_owned())
    );
    assert_eq!(
        SyncError::from(WorkingCopyServiceError::ConflictVersionUnavailable),
        SyncError::Internal("conflict version is unavailable".to_owned())
    );

    let dummy_result = GitCommandResult::new(vec!["merge".to_owned()], vec![], vec![], None, false);
    assert!(!dummy_result.is_cancelled);
}

/// 验证 fetch / push 固定夹具解析、行首空格标志保留、CRLF 兼容及畸形输出拒收。
#[test]
fn parse_fetch_and_push_fixtures_and_malformed() {
    let fetched = parse_fetch(&read_fixture("fetch.txt")).expect("fetch 夹具解析失败");
    let fetch_flags: HashMap<&str, char> = fetched
        .iter()
        .map(|item| (item.reference.as_str(), item.flag))
        .collect();

    assert_eq!(fetched.len(), 5);
    assert_eq!(
        fetch_flags.get("refs/remotes/origin/gone-local"),
        Some(&'-')
    );
    assert_eq!(fetch_flags.get("refs/remotes/origin/main"), Some(&' '));
    assert_eq!(fetch_flags.get("refs/remotes/origin/fresh"), Some(&'*'));
    assert_eq!(fetch_flags.get("refs/remotes/origin/side"), Some(&'+'));
    assert_eq!(fetch_flags.get("refs/tags/v2.0"), Some(&'*'));
    assert!(
        fetched
            .iter()
            .find(|item| item.flag == '*')
            .and_then(|item| item.old_object.as_deref())
            .is_some_and(|oid| oid.bytes().all(|byte| byte == b'0'))
    );

    // 验证 CRLF 换行仍保留行首快进空格标志 `' '`。
    let crlf_fetch = b"  c0425e17227ee476f1cb847b43c1158644a802a8 a8be1303bc6db0490fd2b42fad744083c876b058 refs/remotes/origin/main\r\n\r\n";
    let crlf_parsed = parse_fetch(crlf_fetch).expect("CRLF fetch 输出应解析成功");
    assert_eq!(crlf_parsed.len(), 1);
    assert_eq!(crlf_parsed[0].flag, ' ');
    assert!(parse_fetch_line("bad line").is_none());
    assert_eq!(
        parse_fetch(b"bad line\n"),
        Err(SyncError::MalformedOutput("fetch --porcelain".to_owned()))
    );

    // 验证 push.txt：跳过 To / Done 行，保留快进、新建与被拒状态。
    let pushed = parse_push(&read_fixture("push.txt")).expect("push 夹具解析失败");
    let push_flags: Vec<char> = pushed.iter().map(|item| item.flag).collect();
    assert_eq!(push_flags, vec![' ', '*', '!']);
    assert_eq!(pushed[1].reference, "refs/heads/published");
    assert_eq!(pushed[2].source.as_deref(), Some("refs/heads/side"));
    assert_eq!(
        pushed[2].summary.as_deref(),
        Some("[rejected] (non-fast-forward)")
    );

    // 验证 push-results.txt：中文引用、推送结果分类与删除条目。
    let updates = parse_push(&read_fixture("push-results.txt")).expect("push-results 夹具解析失败");
    let results: HashMap<&str, Option<PushResult>> = updates
        .iter()
        .map(|item| (item.reference.as_str(), item.push_result()))
        .collect();

    assert_eq!(updates.len(), 6);
    assert_eq!(
        results.get("refs/heads/功能/发布"),
        Some(&Some(PushResult::Created))
    );
    assert_eq!(
        results.get("refs/tags/v2"),
        Some(&Some(PushResult::Created))
    );
    assert_eq!(
        results.get("refs/heads/main"),
        Some(&Some(PushResult::Updated))
    );
    assert_eq!(
        results.get("refs/heads/same"),
        Some(&Some(PushResult::UpToDate))
    );
    assert_eq!(
        results.get("refs/tags/v1"),
        Some(&Some(PushResult::UpToDate))
    );
    assert_eq!(results.get("refs/heads/old"), Some(&None));

    for bad_line in ["?\trefs/heads/main:refs/heads/main\t[x]", "*\t[new branch]"] {
        assert_eq!(
            parse_push(bad_line.as_bytes()),
            Err(SyncError::MalformedOutput("push --porcelain".to_owned()))
        );
    }
}

/// 验证远端地址主机提取的 17 种标准与边界用例（与 Swift `RemoteAddressTests` 一致）。
#[test]
fn remote_address_host_cases() {
    let cases = [
        (
            "https://user:secret@github.com:8443/a/b.git",
            Some("github.com"),
        ),
        ("ssh://git@[2001:db8::1]:22/repo.git", Some("2001:db8::1")),
        ("git://Host.example/repo", Some("Host.example")),
        ("git@github.com:a/b.git", Some("github.com")),
        ("[git@host.example:2222]:repo.git", Some("host.example")),
        ("[::1]:repo.git", Some("::1")),
        ("file:///srv/repo.git", None),
        ("/srv/repo.git", None),
        ("./dir:name/repo.git", None),
        ("../repo.git", None),
        (r"C:\Users\runner\repo.git", None),
        ("c:/Users/runner/repo.git", None),
        (r".\dir:name\repo.git", None),
        (r"\\server\share\dir:name\repo.git", None),
        ("foo://host/repo.git", None),
        ("ext::ssh -p 22 host %S repo", None),
        (":repo.git", None),
    ];

    for (url, expected) in cases {
        assert_eq!(remote_address_host(url).as_deref(), expected, "url: {url}");
    }
}

/// 验证 `skipFetchAll` 配置解析：支持远端名带点、中文与空白、后值覆盖前值及畸形拒绝。
#[test]
fn parse_skipped_remotes_supports_dots_and_last_value_wins() {
    let records = [
        "remote.origin.skipfetchall\ntrue",
        "remote.my.mirror.skipfetchall",
        "remote.备份 远端.skipfetchall\nyes",
        "remote.later.skipfetchall\ntrue",
        "remote.later.skipfetchall\nfalse",
    ];

    let mut data = records.join("\0").into_bytes();
    data.push(0);

    let skipped = parse_skipped_remotes(&data).expect("skipFetchAll 解析失败");
    assert_eq!(
        skipped,
        HashSet::from([
            "origin".to_owned(),
            "my.mirror".to_owned(),
            "备份 远端".to_owned(),
        ])
    );

    assert!(
        parse_skipped_remotes(b"")
            .expect("空配置应返回空集合")
            .is_empty()
    );

    assert_eq!(
        parse_skipped_remotes(b"branch.main.remote\norigin\0"),
        Err(SyncError::MalformedOutput("remote config".to_owned()))
    );
}

/// 验证只有未跟踪文件时拉取与合并正常完成，同名文件冲突由 Git 拒绝且不改动工作区和 HEAD。
#[tokio::test]
async fn untracked_files_and_same_name_conflicts() {
    let fixture = SyncFixture::make().await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    let notes_path = fixture.repo.path().join("notes.txt");
    std::fs::write(&notes_path, b"mine\n").expect("写入未跟踪笔记失败");

    // 协作克隆推送新文件，本地拉取不应触动未跟踪文件。
    let other = fixture.other().await;
    let incoming_other = fixture.repo.path().join("other/incoming.txt");
    std::fs::write(&incoming_other, b"remote\n").expect("写入远端文件失败");
    run_ok(&other, &["add", "incoming.txt"], &cancel).await;
    run_ok(&other, &["commit", "-m", "incoming.txt"], &cancel).await;
    run_ok(&other, &["push", "origin", "main"], &cancel).await;

    pull(
        &runner,
        None,
        None,
        false,
        false,
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("拉取新文件应成功");

    assert!(fixture.repo.path().join("incoming.txt").exists());
    assert_eq!(
        std::fs::read_to_string(&notes_path).expect("读取未跟踪笔记失败"),
        "mine\n"
    );

    // 本地新建领先分支验证合并预览与快进合并。
    run_ok(&runner, &["switch", "-q", "-c", "topic"], &cancel).await;
    fixture.repo.write_file("topic.txt", b"topic\n");
    run_ok(&runner, &["add", "topic.txt"], &cancel).await;
    run_ok(&runner, &["commit", "-m", "topic"], &cancel).await;
    run_ok(&runner, &["switch", "-q", "main"], &cancel).await;

    assert_eq!(
        preview_merge(&runner, "refs/heads/topic", cancel.clone()).await,
        Ok(MergePreview::Clean)
    );
    assert_eq!(
        preview_merge(&runner, "refs/heads/main", cancel.clone()).await,
        Ok(MergePreview::Unchanged)
    );
    assert_eq!(
        merge(
            &runner,
            "refs/heads/topic",
            MergeOptions::default(),
            None,
            cancel.clone(),
        )
        .await,
        Ok(MergeOutcome::Merged)
    );
    assert_eq!(
        preview_merge(&runner, "refs/heads/topic", cancel.clone()).await,
        Ok(MergePreview::Unchanged)
    );
    assert_eq!(
        std::fs::read_to_string(&notes_path).expect("合并后读取未跟踪笔记失败"),
        "mine\n"
    );

    // 远端提交与本地未跟踪文件同名的 `clash.txt`，拉取和直接合并均应被 Git 拒绝。
    let clash_other = fixture.repo.path().join("other/clash.txt");
    std::fs::write(&clash_other, b"remote\n").expect("写入远端同名文件失败");
    run_ok(&other, &["add", "clash.txt"], &cancel).await;
    run_ok(&other, &["commit", "-m", "clash.txt"], &cancel).await;
    run_ok(&other, &["push", "origin", "main"], &cancel).await;

    let clash_local = fixture.repo.path().join("clash.txt");
    std::fs::write(&clash_local, b"mine\n").expect("写入本地未跟踪同名文件失败");
    let head_before = fixture.local_object("HEAD").await;

    let pull_err = pull(
        &runner,
        None,
        None,
        false,
        false,
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect_err("会覆盖未跟踪文件的拉取应失败");

    match pull_err {
        SyncError::Git(git_err) => {
            let msg = String::from_utf8_lossy(&git_err.result.stderr);
            assert!(msg.contains("untracked working tree files would be overwritten"));
        }

        other_err => panic!("期望 GitError，实际为 {other_err:?}"),
    }

    let merge_err = merge(
        &runner,
        "refs/remotes/origin/main",
        MergeOptions::default(),
        None,
        cancel.clone(),
    )
    .await
    .expect_err("会覆盖未跟踪文件的合并应失败");

    match merge_err {
        SyncError::Git(git_err) => {
            let msg = String::from_utf8_lossy(&git_err.result.stderr);
            assert!(msg.contains("untracked working tree files would be overwritten"));
        }

        other_err => panic!("期望 GitError，实际为 {other_err:?}"),
    }

    assert_eq!(
        std::fs::read_to_string(&clash_local).expect("读取本地 clash.txt 失败"),
        "mine\n"
    );
    assert_eq!(fixture.local_object("HEAD").await, head_before);
}

/// 验证推送全部分支与标签：空仓失败保留 Git 原文、仅无上游分支设置上游、缺少远端报错。
#[tokio::test]
async fn push_branches_and_tags_lifecycle() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();
    let old_bare = repo.path().join("old.git").to_string_lossy().into_owned();
    let new_bare = repo.path().join("new.git").to_string_lossy().into_owned();

    repo.write_file(".git/info/exclude", b"old.git/\nnew.git/\n");
    run_ok(&runner, &["init", "-q", "--bare", &old_bare], &cancel).await;
    run_ok(&runner, &["init", "-q", "--bare", &new_bare], &cancel).await;
    run_ok(&runner, &["remote", "add", "new", &new_bare], &cancel).await;

    // 仓库没有任何分支与标签时应直接返回 Git 错误且不写入分支上游配置。
    let empty_err = push_branches_and_tags(&runner, "new", None, cancel.clone())
        .await
        .expect_err("空仓库发布应失败");

    match empty_err {
        SyncError::Git(git_err) => {
            assert_eq!(git_err.exit_code(), Some(1));
            let stderr = String::from_utf8_lossy(&git_err.result.stderr);
            assert!(stderr.contains("No refs in common"));
        }

        other_err => panic!("期望 GitError，实际为 {other_err:?}"),
    }

    let config_out = run_ok(&runner, &["config", "--local", "--list"], &cancel).await;
    let config_text = String::from_utf8_lossy(&config_out);
    assert!(
        config_text
            .lines()
            .any(|line| line == format!("remote.new.url={new_bare}"))
    );
    assert!(!config_text.lines().any(|line| line.starts_with("branch.")));

    // 提交并设置一个已有上游的分支、一个无上游的分支以及一条附注标签。
    run_ok(&runner, &["commit", "--allow-empty", "-m", "root"], &cancel).await;
    run_ok(&runner, &["tag", "-a", "-m", "发布", "v1"], &cancel).await;
    run_ok(&runner, &["remote", "add", "old", &old_bare], &cancel).await;
    run_ok(&runner, &["branch", "feature/中文"], &cancel).await;
    run_ok(
        &runner,
        &["push", "-q", "-u", "old", "feature/中文"],
        &cancel,
    )
    .await;
    run_ok(
        &runner,
        &["update-ref", "refs/remotes/old/x", "HEAD"],
        &cancel,
    )
    .await;

    let expected_pushed = HashSet::from([
        "refs/heads/main".to_owned(),
        "refs/heads/feature/中文".to_owned(),
        "refs/tags/v1".to_owned(),
    ]);

    let updates = push_branches_and_tags(&runner, "new", None, cancel.clone())
        .await
        .expect("发布分支与标签失败");
    let updated_refs: HashSet<String> = updates.into_iter().map(|item| item.reference).collect();
    assert_eq!(updated_refs, expected_pushed);

    // 验证新远端只收到本地分支与标签，没有夹带 `refs/remotes/old/x`。
    let remote_runner = repo.runner_at(Path::new(&new_bare));
    let remote_refs = run_ok(
        &remote_runner,
        &["for-each-ref", "--format=%(refname)"],
        &cancel,
    )
    .await;
    let remote_names: HashSet<String> = String::from_utf8_lossy(&remote_refs)
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(remote_names, expected_pushed);

    // `main` 原无上游应设为跟踪 `new`，`feature/中文` 保留原上游 `old`。
    let snapshot = references::snapshot::snapshot(&runner, cancel.clone())
        .await
        .expect("读取快照失败");
    let upstreams: HashMap<&str, Option<&str>> = snapshot
        .references
        .iter()
        .map(|item| (item.id.as_str(), item.upstream.as_deref()))
        .collect();

    assert_eq!(
        upstreams.get("refs/heads/main"),
        Some(&Some("refs/remotes/new/main"))
    );
    assert_eq!(
        upstreams.get("refs/heads/feature/中文"),
        Some(&Some("refs/remotes/old/feature/中文"))
    );

    assert_eq!(
        push_branches_and_tags(&runner, "missing", None, cancel).await,
        Err(SyncError::MissingRemote)
    );
}

/// 验证普通合并与压缩合并冲突返回 `Conflicts`，钩子失败与 `index.lock` 仍抛出 `GitError`。
#[tokio::test]
async fn merge_conflicts_hook_failure_and_index_lock() {
    // 1. 普通合并与压缩合并的内容冲突。
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    create_diverged_branches(&repo, &runner, "side\n", "main\n", None, &cancel).await;

    let preview = preview_merge(&runner, "refs/heads/side", cancel.clone())
        .await
        .expect("冲突预览不应失败");
    assert_eq!(preview, MergePreview::Conflicts(vec!["file".to_owned()]));

    for squash in [false, true] {
        let options = MergeOptions {
            squash,
            ..MergeOptions::default()
        };

        let outcome = merge(&runner, "refs/heads/side", options, None, cancel.clone())
            .await
            .expect("冲突停顿不应视为失败");

        let status = working_copy::load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败");
        let ctx = working_copy::context(&runner, status.branch.oid.as_deref(), cancel.clone())
            .await
            .expect("读取进度上下文失败");

        assert_eq!(outcome, MergeOutcome::Conflicts);
        assert_eq!(
            ctx.progress.map(|progress| progress.state),
            Some(if squash {
                RepositoryOperationState::Squash
            } else {
                RepositoryOperationState::Merge
            })
        );
        assert_eq!(
            status
                .entries
                .iter()
                .map(|entry| entry.kind)
                .collect::<Vec<_>>(),
            vec![StatusEntryKind::Conflicted]
        );

        if !squash {
            run_ok(&runner, &["merge", "--abort"], &cancel).await;
        }
    }

    // 2. `pre-merge-commit` 钩子以退出码 1 拒绝提交与 `index.lock` 阻挡。
    let hook_repo = TempGitRepo::new();
    let hook_runner = hook_repo.runner();
    create_diverged_branches(
        &hook_repo,
        &hook_runner,
        "side\n",
        "base\n",
        Some("other\n"),
        &cancel,
    )
    .await;

    let hooks_out = run_ok(
        &hook_runner,
        &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
        &cancel,
    )
    .await;
    let hooks_dir =
        Path::new(String::from_utf8_lossy(&hooks_out).trim_matches(['\r', '\n'])).to_path_buf();
    let hook_path = hooks_dir.join("pre-merge-commit");

    write_hook_script(&hook_path, "#!/bin/sh\nexit 1\n");

    let always_commit = MergeOptions {
        always_create_commit: true,
        ..MergeOptions::default()
    };

    let hook_err = merge(
        &hook_runner,
        "refs/heads/side",
        always_commit,
        None,
        cancel.clone(),
    )
    .await
    .expect_err("钩子拒绝提交的合并应返回错误");

    match hook_err {
        SyncError::Git(git_err) => assert_eq!(git_err.exit_code(), Some(1)),
        other => panic!("期望 GitError，实际为 {other:?}"),
    }

    // 清理钩子与合并状态，改用 `index.lock` 阻挡合并。
    run_ok(&hook_runner, &["merge", "--abort"], &cancel).await;
    std::fs::remove_file(&hook_path).expect("删除 hook 文件失败");

    let lock_path = hooks_dir
        .parent()
        .expect("hooks 目录应有上级 .git")
        .join("index.lock");
    std::fs::write(&lock_path, b"").expect("写入 index.lock 失败");

    let lock_err = merge(&hook_runner, "refs/heads/side", always_commit, None, cancel)
        .await
        .expect_err("index.lock 存在时合并应失败");

    match lock_err {
        SyncError::Git(git_err) => {
            assert_eq!(git_err.exit_code(), Some(128));
            assert_eq!(git_err.kind, GitErrorKind::IndexLocked);
            assert!(String::from_utf8_lossy(&git_err.result.stderr).contains("index.lock"));
        }

        other => panic!("期望 GitError，实际为 {other:?}"),
    }

    std::fs::remove_file(&lock_path).expect("清理 index.lock 失败");
}

/// 验证合并、拉取与 `update_branch` 生成符合 Git 默认规则的合并提交说明，同时覆盖 `preview_merge` 取消与降级。
#[tokio::test]
async fn merge_messages_update_branch_and_preview_fallback() {
    let fixture = SyncFixture::make().await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    // 1. 本地分支合并：标题使用短名。
    run_ok(&runner, &["branch", "feature/login"], &cancel).await;
    run_ok(&runner, &["commit", "--allow-empty", "-m", "main"], &cancel).await;
    run_ok(&runner, &["switch", "feature/login"], &cancel).await;
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "login"],
        &cancel,
    )
    .await;
    run_ok(&runner, &["switch", "main"], &cancel).await;

    merge(
        &runner,
        "refs/heads/feature/login",
        MergeOptions::default(),
        None,
        cancel.clone(),
    )
    .await
    .expect("本地合并失败");
    assert_eq!(head_subject(&runner).await, "Merge branch 'feature/login'");

    // 2. 拉取远端：标题包含分支与远端路径（去掉末尾 `.git`）。
    fixture.push_from_other("remote").await;
    pull(
        &runner,
        None,
        None,
        false,
        false,
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("拉取失败");

    let bare_trimmed = fixture.bare.strip_suffix(".git").unwrap_or(&fixture.bare);
    assert_eq!(
        normalize_path_separators(&head_subject(&runner).await),
        normalize_path_separators(&format!("Merge branch 'main' of {bare_trimmed}"))
    );

    // 3. `update_branch`：停在别的分支时先检出目标分支，并入父分支后生成 `into <分支>`；并验证变基更新与脏工作区拦截。
    run_ok(&runner, &["switch", "-c", "topic", "HEAD~1"], &cancel).await;
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "topic"],
        &cancel,
    )
    .await;
    run_ok(&runner, &["switch", "main"], &cancel).await;

    update_branch(
        &runner,
        "refs/heads/topic",
        "refs/heads/main",
        false,
        MergeOptions::default(),
        None,
        cancel.clone(),
    )
    .await
    .expect("update_branch 失败");
    assert_eq!(
        head_subject(&runner).await,
        "Merge branch 'main' into topic"
    );

    // 在 `main` 再推进一个提交，从 `main` 调用 `rebase: true` 切换到 `topic` 并线性变基。
    run_ok(&runner, &["switch", "-q", "main"], &cancel).await;
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "main-rebase-target"],
        &cancel,
    )
    .await;

    update_branch(
        &runner,
        "refs/heads/topic",
        "refs/heads/main",
        true,
        MergeOptions::default(),
        None,
        cancel.clone(),
    )
    .await
    .expect("update_branch 变基失败");

    let current_after_rebase =
        run_ok(&runner, &["rev-parse", "--abbrev-ref", "HEAD"], &cancel).await;
    assert_eq!(
        String::from_utf8_lossy(&current_after_rebase).trim_matches(['\r', '\n']),
        "topic"
    );

    let rebased_parents = run_ok(
        &runner,
        &["rev-list", "--parents", "-n", "1", "HEAD"],
        &cancel,
    )
    .await;
    assert_eq!(
        String::from_utf8_lossy(&rebased_parents)
            .split_whitespace()
            .count(),
        2
    );
    assert_eq!(head_subject(&runner).await, "topic");

    // 工作区存在未跟踪文件时，无论合并还是变基都在切换分支前被拦截。
    run_ok(&runner, &["switch", "-q", "main"], &cancel).await;
    fixture.repo.write_file("dirty.txt", b"dirty\n");

    assert_eq!(
        update_branch(
            &runner,
            "refs/heads/topic",
            "refs/heads/main",
            false,
            MergeOptions::default(),
            None,
            cancel.clone(),
        )
        .await,
        Err(SyncError::DirtyWorkingCopy { rebase: false })
    );
    assert_eq!(
        update_branch(
            &runner,
            "refs/heads/topic",
            "refs/heads/main",
            true,
            MergeOptions::default(),
            None,
            cancel.clone(),
        )
        .await,
        Err(SyncError::DirtyWorkingCopy { rebase: true })
    );

    let stayed_on = run_ok(&runner, &["rev-parse", "--abbrev-ref", "HEAD"], &cancel).await;
    assert_eq!(
        String::from_utf8_lossy(&stayed_on).trim_matches(['\r', '\n']),
        "main"
    );

    std::fs::remove_file(fixture.repo.path().join("dirty.txt")).expect("删除 dirty.txt 失败");

    // 非法参数组合应在进事务前被拒绝。
    assert_eq!(
        update_branch(
            &runner,
            "topic",
            "refs/heads/main",
            false,
            MergeOptions::default(),
            None,
            cancel.clone(),
        )
        .await,
        Err(SyncError::InvalidQuery)
    );
    assert_eq!(
        update_branch(
            &runner,
            "refs/heads/topic",
            "refs/heads/topic",
            false,
            MergeOptions::default(),
            None,
            cancel.clone(),
        )
        .await,
        Err(SyncError::InvalidQuery)
    );

    // 4. `preview_merge` 不可用分支降级与取消检查。
    let unavailable = preview_merge(&runner, "no-such-revision", cancel)
        .await
        .expect("缺失版本预览应降级为 Unavailable");
    assert!(matches!(unavailable, MergePreview::Unavailable(_)));

    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(
        preview_merge(&runner, "refs/heads/main", cancelled).await,
        Err(SyncError::Cancelled)
    );
}

/// 验证 fetch 的 `skipFetchAll`、`on_remote` 与输出同流顺序、显式远端、prune、标签、子模块及 `auto_fetch_targets`。
#[tokio::test]
async fn fetch_options_stream_order_submodules_and_auto_fetch_targets() {
    let fixture = SyncFixture::make().await;
    let runner = fixture.runner();
    let other = fixture.other().await;
    let cancel = CancelToken::new();

    run_ok(
        &runner,
        &["remote", "add", "mirror.backup", &fixture.bare],
        &cancel,
    )
    .await;
    run_ok(
        &runner,
        &[
            "config",
            "--local",
            "remote.mirror.backup.skipFetchAll",
            "true",
        ],
        &cancel,
    )
    .await;
    run_ok(
        &other,
        &["push", "-q", "origin", "HEAD:refs/heads/gone"],
        &cancel,
    )
    .await;
    run_ok(&other, &["tag", "v1"], &cancel).await;
    run_ok(&other, &["push", "-q", "origin", "v1"], &cancel).await;
    run_ok(
        &runner,
        &["remote", "add", "second", &fixture.bare],
        &cancel,
    )
    .await;

    let sink = RecordingSink::new(false);

    let all = fetch(
        &runner,
        None,
        false,
        false,
        true,
        Some(sink.clone()),
        cancel.clone(),
    )
    .await
    .expect("fetch 全部远端失败");

    assert!(
        all.iter()
            .all(|item| !item.reference.starts_with("refs/remotes/mirror.backup/"))
    );
    assert!(
        all.iter()
            .any(|item| item.reference == "refs/remotes/origin/gone")
    );
    assert!(
        all.iter()
            .any(|item| item.reference == "refs/remotes/second/gone")
    );
    assert_eq!(sink.remotes(), vec!["origin", "second"]);

    // 校验同流严格顺序：`on_remote("origin")` → `origin` 输出 → `on_remote("second")` → `second` 输出。
    let events = sink.events();
    let origin_pos = events
        .iter()
        .position(|ev| *ev == RecordedEvent::Remote("origin".to_owned()))
        .expect("应记录 origin 远端通知");
    let second_pos = events
        .iter()
        .position(|ev| *ev == RecordedEvent::Remote("second".to_owned()))
        .expect("应记录 second 远端通知");

    assert_eq!(origin_pos, 0);
    assert!(origin_pos < second_pos);
    assert!(events[origin_pos + 1..second_pos].contains(&RecordedEvent::Output));
    assert!(events[second_pos + 1..].contains(&RecordedEvent::Output));

    // 明确指定 `mirror.backup` 时即使启用 `skipFetchAll` 也照常获取。
    sink.reset();
    let explicit = fetch(
        &runner,
        Some("mirror.backup"),
        false,
        true,
        false,
        Some(sink.clone()),
        cancel.clone(),
    )
    .await
    .expect("显式获取 mirror.backup 失败");

    assert_eq!(sink.remotes(), vec!["mirror.backup"]);
    assert!(
        explicit
            .iter()
            .any(|item| item.reference == "refs/remotes/mirror.backup/main")
    );
    let _ = fixture.local_object("refs/tags/v1").await;

    // 远端删除引用后，启用 `prune` 应产生 `-` 更新。
    run_ok(
        &other,
        &["push", "-q", "origin", ":refs/heads/gone"],
        &cancel,
    )
    .await;
    let pruned = fetch(
        &runner,
        Some("origin"),
        true,
        false,
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("prune fetch 失败");
    assert!(
        pruned
            .iter()
            .any(|item| item.flag == '-' && item.reference == "refs/remotes/origin/gone")
    );

    assert_eq!(
        fetch(
            &runner,
            Some("missing"),
            false,
            false,
            false,
            None,
            cancel.clone()
        )
        .await,
        Err(SyncError::MissingRemote)
    );

    // `auto_fetch_targets`：过滤 `skipFetchAll`，本机路径在 `requires_host = true` 时被跳过。
    run_ok(
        &runner,
        &[
            "remote",
            "add",
            "hosted",
            "https://github.com/example/repo.git",
        ],
        &cancel,
    )
    .await;
    let candidate_remotes = vec![
        "origin".to_owned(),
        "mirror.backup".to_owned(),
        "second".to_owned(),
        "hosted".to_owned(),
    ];

    assert_eq!(
        auto_fetch_targets(&runner, &candidate_remotes, false, cancel.clone()).await,
        Ok(vec![
            "origin".to_owned(),
            "second".to_owned(),
            "hosted".to_owned(),
        ])
    );
    assert_eq!(
        auto_fetch_targets(&runner, &candidate_remotes, true, cancel.clone()).await,
        Ok(vec!["hosted".to_owned()])
    );

    // 递归子模块获取：主仓获取完之后更新已检出子模块。
    let library_dir = fixture.repo.path().join("library");
    let library_str = library_dir.to_string_lossy().into_owned();
    let upstream = fixture.repo.runner_at(&library_dir);

    run_ok(
        &runner,
        &["init", "-q", "-b", "main", &library_str],
        &cancel,
    )
    .await;
    run_ok(
        &upstream,
        &["config", "--local", "user.name", "Library"],
        &cancel,
    )
    .await;
    run_ok(
        &upstream,
        &["config", "--local", "user.email", "library@example.invalid"],
        &cancel,
    )
    .await;
    run_ok(
        &upstream,
        &["commit", "-q", "--allow-empty", "-m", "first"],
        &cancel,
    )
    .await;

    run_ok(
        &runner,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &library_str,
            "子模块 lib",
        ],
        &cancel,
    )
    .await;
    run_ok(&runner, &["commit", "-q", "-m", "add submodule"], &cancel).await;
    run_ok(
        &upstream,
        &["commit", "-q", "--allow-empty", "-m", "second"],
        &cancel,
    )
    .await;

    let submodule_runner = fixture
        .repo
        .runner_at(&fixture.repo.path().join("子模块 lib"));
    run_ok(
        &submodule_runner,
        &["config", "--local", "protocol.file.allow", "always"],
        &cancel,
    )
    .await;

    let latest = references::branches::resolve(&upstream, "HEAD", cancel.clone())
        .await
        .expect("解析子模块上游 HEAD 失败");

    fetch(
        &runner,
        Some("origin"),
        false,
        false,
        true,
        None,
        cancel.clone(),
    )
    .await
    .expect("递归子模块 fetch 失败");

    let fetched_sub =
        references::branches::resolve(&submodule_runner, "refs/remotes/origin/main", cancel)
            .await
            .expect("解析子模块跟踪分支失败");
    assert_eq!(fetched_sub, latest);
}

/// 验证 pull 显式变基、push 选项与 `PushLog` 写入、以及 `push_revision`（含 `refs/for/` 与附注标签）。
#[tokio::test]
async fn pull_rebase_push_options_push_log_and_push_revision() {
    let fixture = SyncFixture::make().await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    // 1. 显式变基拉取忽略 `pull.rebase=false`，保留线性提交历史。
    run_ok(
        &runner,
        &["config", "--local", "pull.rebase", "false"],
        &cancel,
    )
    .await;
    fixture.push_from_other("remote").await;
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "local"],
        &cancel,
    )
    .await;

    pull(
        &runner,
        None,
        None,
        true,
        false,
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("变基拉取失败");

    let parents_out = run_ok(
        &runner,
        &["rev-list", "--parents", "-n", "1", "HEAD"],
        &cancel,
    )
    .await;
    assert_eq!(
        String::from_utf8_lossy(&parents_out)
            .split_whitespace()
            .count(),
        2
    );
    let status = working_copy::load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败");
    assert_eq!(status.branch.behind, 0);

    // 2. `push` 选项写入与 `PushLog` 记录。
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "tagged"],
        &cancel,
    )
    .await;
    run_ok(&runner, &["tag", "-a", "-m", "发布", "v1.0"], &cancel).await;

    let push_log = PushLog::new();
    let logged_runner = runner.recording(None, Some(push_log.clone()));

    let push_options = PushOptions {
        all_tags: true,
        submodules: Some(SubmodulePushMode::Check),
        skip_hooks: false,
    };

    let updates = push(
        &logged_runner,
        "main",
        "origin",
        "main",
        false,
        push_options,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("带选项推送失败");

    assert!(
        updates
            .iter()
            .any(|item| item.reference == "refs/tags/v1.0" && item.flag == '*')
    );
    assert_eq!(
        push_log.result_of("refs/heads/main", "origin"),
        Some(PushResult::Updated)
    );
    assert_eq!(
        push_log.result_of("refs/tags/v1.0", "origin"),
        Some(PushResult::Created)
    );
    assert_eq!(
        fixture.remote_object("refs/tags/v1.0^{commit}").await,
        fixture.local_object("HEAD").await
    );

    // 3. `push_revision` 支持 `refs/for/`、附注标签对象保留与非法目标拒绝，且不写 `PushLog`。
    let count_before_rev = push_log.entries().len();
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "full reference"],
        &cancel,
    )
    .await;

    let for_updates = push_revision(
        &logged_runner,
        "main",
        "origin",
        "refs/for/主分支",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("推送到 refs/for/ 失败");

    assert!(
        for_updates
            .iter()
            .any(|item| item.reference == "refs/for/主分支")
    );
    assert_eq!(
        fixture.remote_object("refs/for/主分支").await,
        fixture.local_object("HEAD").await
    );

    push_revision(
        &logged_runner,
        "HEAD~1",
        "origin",
        "功能/新分支",
        true,
        None,
        cancel.clone(),
    )
    .await
    .expect("推送到分支短名失败");
    assert_eq!(
        fixture.remote_object("refs/heads/功能/新分支").await,
        fixture.local_object("HEAD~1").await
    );

    run_ok(&runner, &["tag", "-a", "-m", "发布", "v1"], &cancel).await;
    push_revision(
        &logged_runner,
        "v1",
        "origin",
        "refs/tags/v1",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("推送附注标签对象失败");

    let tag_obj_out = run_ok(&runner, &["rev-parse", "--verify", "refs/tags/v1"], &cancel).await;
    let tag_obj = String::from_utf8_lossy(&tag_obj_out)
        .trim_matches(['\r', '\n'])
        .to_owned();
    assert_eq!(fixture.remote_object("refs/tags/v1").await, tag_obj);
    assert_eq!(
        fixture.remote_object("refs/tags/v1^{commit}").await,
        fixture.local_object("HEAD").await
    );
    assert_eq!(push_log.entries().len(), count_before_rev);

    assert_eq!(
        push_revision(
            &runner,
            "main",
            "origin",
            "--force",
            false,
            None,
            cancel.clone()
        )
        .await,
        Err(SyncError::InvalidQuery)
    );
    assert!(matches!(
        push_revision(
            &runner,
            "main",
            "origin",
            "bad..name",
            false,
            None,
            cancel.clone()
        )
        .await,
        Err(SyncError::Git(_))
    ));
    assert_eq!(
        push_revision(
            &runner,
            "main",
            "missing",
            "main",
            false,
            None,
            cancel.clone()
        )
        .await,
        Err(SyncError::MissingRemote)
    );
    assert!(matches!(
        push_revision(
            &runner,
            "no-such-revision",
            "origin",
            "main",
            false,
            None,
            cancel
        )
        .await,
        Err(SyncError::Git(_))
    ));
}

/// 验证 `force_push_preview` 的 5 种状态与 `--force-with-lease` 陈旧/最新租约行为。
#[tokio::test]
async fn force_push_preview_five_states_and_lease() {
    let fixture = SyncFixture::make().await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    // 1. `FastForward` 与 `SameRevision`。
    assert_eq!(
        fixture.preview_main().await.status,
        ForcePushStatus::SameRevision
    );

    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "pushed"],
        &cancel,
    )
    .await;
    let ahead_preview = fixture.preview_main().await;
    assert_eq!(ahead_preview.status, ForcePushStatus::FastForward);
    assert_eq!(ahead_preview.introduced, 1);
    assert_eq!(ahead_preview.overwritten, 0);

    fixture
        .push_main(PushOptions::default(), None)
        .await
        .expect("普通推送失败");
    let pushed = fixture.local_object("HEAD").await;

    // 2. `MatchesLastKnown`：改写已推送提交，远端仍是改写前版本。
    run_ok(
        &runner,
        &["commit", "--amend", "--allow-empty", "-m", "rewritten"],
        &cancel,
    )
    .await;
    let matching = fixture.preview_main().await;
    assert_eq!(matching.status, ForcePushStatus::MatchesLastKnown);
    assert_eq!(matching.introduced, 1);
    assert_eq!(matching.overwritten, 1);
    assert_eq!(matching.destination, pushed);

    // 3. `NewerOnRemote(1)` 与陈旧租约拒收。
    fixture.push_from_other("newer").await;
    fetch(
        &runner,
        Some("origin"),
        false,
        false,
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("获取新远端提交失败");

    let newer = fixture.preview_main().await;
    assert_eq!(newer.status, ForcePushStatus::NewerOnRemote(1));
    assert_eq!(newer.overwritten, 2);

    let stale_err = fixture
        .push_main(PushOptions::default(), Some(&pushed))
        .await
        .expect_err("陈旧租约必须被拒绝");

    match stale_err {
        SyncError::Git(git_err) => {
            assert_eq!(git_err.kind, GitErrorKind::PushRejected);
            assert!(String::from_utf8_lossy(&git_err.result.stdout).contains("stale info"));
        }

        other => panic!("期望 GitError，实际为 {other:?}"),
    }

    assert_eq!(
        fixture.remote_object("refs/heads/main").await,
        newer.destination
    );

    fixture
        .push_main(PushOptions::default(), Some(&newer.destination))
        .await
        .expect("核对过的最新租约强推应成功");
    assert_eq!(
        fixture.remote_object("refs/heads/main").await,
        fixture.local_object("HEAD").await
    );
    assert_eq!(
        fixture.preview_main().await.status,
        ForcePushStatus::SameRevision
    );

    assert_eq!(
        fixture
            .push_main(PushOptions::default(), Some("HEAD"))
            .await,
        Err(SyncError::InvalidQuery)
    );

    // 4. `DiffersFromLastKnown`：推出 A，再提交 B 后硬重置到 A^ 并提交 C。
    run_ok(&runner, &["commit", "--allow-empty", "-m", "A"], &cancel).await;
    fixture
        .push_main(PushOptions::default(), None)
        .await
        .expect("推送 A 失败");
    run_ok(&runner, &["commit", "--allow-empty", "-m", "B"], &cancel).await;
    run_ok(&runner, &["reset", "-q", "--hard", "HEAD~2"], &cancel).await;
    run_ok(&runner, &["commit", "--allow-empty", "-m", "C"], &cancel).await;

    let differs = fixture.preview_main().await;
    assert_eq!(differs.status, ForcePushStatus::DiffersFromLastKnown);
    assert_eq!(differs.overwritten, 1);

    assert_eq!(
        force_push_preview(&runner, "main", "origin/main", cancel).await,
        Err(SyncError::InvalidQuery)
    );
}

/// 验证 `sync` 异步 `on_step` 严格顺序、`emit_remote = false`、工作区脏拦截以及各步中途失败行为，同时覆盖独立 `rebase`。
#[tokio::test]
async fn sync_three_step_ordering_failures_and_rebase() {
    let fixture = SyncFixture::make().await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();
    let sink = RecordingSink::new(true);

    // 1. 完整 Fetch → Pull(rebase) → Push 三步同步与异步事件流严格顺序。
    fixture.push_from_other("remote").await;
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "local"],
        &cancel,
    )
    .await;

    let rebase_options = SyncOptions {
        rebase: true,
        ..SyncOptions::default()
    };

    sync(
        &runner,
        "origin",
        "refs/heads/main",
        rebase_options,
        Some(sink.clone()),
        cancel.clone(),
    )
    .await
    .expect("三步同步失败");

    assert_eq!(
        sink.steps(),
        vec![SyncStep::Fetch, SyncStep::Pull, SyncStep::Push]
    );

    // `sync` 内部调用 `fetch_locked(..., emit_remote: false)`，不应发出多余 `on_remote`。
    assert!(sink.remotes().is_empty());

    let events = sink.events();
    let fetch_pos = events
        .iter()
        .position(|ev| *ev == RecordedEvent::Step(SyncStep::Fetch))
        .expect("应包含 Fetch 步骤事件");
    let pull_pos = events
        .iter()
        .position(|ev| *ev == RecordedEvent::Step(SyncStep::Pull))
        .expect("应包含 Pull 步骤事件");
    let push_pos = events
        .iter()
        .position(|ev| *ev == RecordedEvent::Step(SyncStep::Push))
        .expect("应包含 Push 步骤事件");
    assert_eq!(fetch_pos, 0);
    assert!(fetch_pos < pull_pos && pull_pos < push_pos);
    assert!(events[fetch_pos + 1..pull_pos].contains(&RecordedEvent::Output));
    assert!(events[pull_pos + 1..push_pos].contains(&RecordedEvent::Output));
    assert!(events[push_pos + 1..].contains(&RecordedEvent::Output));
    assert_eq!(
        fixture.remote_object("refs/heads/main").await,
        fixture.local_object("HEAD").await
    );

    // 2. 独立 `rebase`：未跟踪文件也算脏工作区，清理后成功变基。
    run_ok(&runner, &["switch", "-q", "-c", "side"], &cancel).await;
    run_ok(&runner, &["commit", "--allow-empty", "-m", "side"], &cancel).await;
    run_ok(&runner, &["switch", "-q", "main"], &cancel).await;
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "main-next"],
        &cancel,
    )
    .await;
    run_ok(&runner, &["switch", "-q", "side"], &cancel).await;

    fixture.repo.write_file("untracked.txt", b"dirty\n");

    assert_eq!(
        rebase(&runner, "refs/heads/main", false, None, cancel.clone()).await,
        Err(SyncError::DirtyWorkingCopy { rebase: true })
    );

    std::fs::remove_file(fixture.repo.path().join("untracked.txt")).expect("删除未跟踪文件失败");

    rebase(&runner, "refs/heads/main", false, None, cancel.clone())
        .await
        .expect("独立 rebase 失败");

    run_ok(&runner, &["switch", "-q", "main"], &cancel).await;

    // 3. 远端 `pre-receive` 钩子拒绝推送：停在 Push，前两步已落盘。
    fixture.push_from_other("again").await;
    run_ok(
        &runner,
        &["commit", "--allow-empty", "-m", "local again"],
        &cancel,
    )
    .await;
    sink.reset();

    let remote_hook = Path::new(&fixture.bare).join("hooks/pre-receive");
    write_hook_script(
        &remote_hook,
        "#!/bin/sh\necho 'rejected by policy' >&2\nexit 1\n",
    );

    let rejected = sync(
        &runner,
        "origin",
        "refs/heads/main",
        SyncOptions::default(),
        Some(sink.clone()),
        cancel.clone(),
    )
    .await
    .expect_err("被 pre-receive 拒绝的推送应失败");

    match rejected {
        SyncError::Git(git_err) => {
            assert_eq!(git_err.kind, GitErrorKind::PushRejected);
            assert!(String::from_utf8_lossy(&git_err.result.stderr).contains("rejected by policy"));
        }

        other => panic!("期望 GitError，实际为 {other:?}"),
    }

    assert_eq!(
        sink.steps(),
        vec![SyncStep::Fetch, SyncStep::Pull, SyncStep::Push]
    );
    assert_eq!(
        working_copy::load_status(&runner, false, cancel.clone())
            .await
            .expect("读取状态失败")
            .branch
            .behind,
        0
    );

    // 4. 工作区不干净时一步都不开始。
    fixture.repo.write_file("dirty", b"dirty\n");
    sink.reset();

    assert_eq!(
        sync(
            &runner,
            "origin",
            "refs/heads/main",
            SyncOptions::default(),
            Some(sink.clone()),
            cancel.clone(),
        )
        .await,
        Err(SyncError::DirtyWorkingCopy { rebase: false })
    );
    assert!(sink.steps().is_empty());

    std::fs::remove_file(fixture.repo.path().join("dirty")).expect("删除 dirty 文件失败");

    // 5. 远端仓库不存在时停在 Fetch，本地引用与 HEAD 保持不变。
    sink.reset();
    let head_before = fixture.local_object("HEAD").await;
    let tracking_before = fixture.local_object("refs/remotes/origin/main").await;

    std::fs::remove_dir_all(&fixture.bare).expect("删除裸远端失败");

    let missing_err = sync(
        &runner,
        "origin",
        "refs/heads/main",
        SyncOptions::default(),
        Some(sink.clone()),
        cancel,
    )
    .await
    .expect_err("远端消失时应失败");

    match missing_err {
        SyncError::Git(git_err) => {
            assert_eq!(git_err.kind, GitErrorKind::RemoteNotFound);
            assert_eq!(git_err.exit_code(), Some(128));
            assert!(!git_err.result.stderr.is_empty());
        }

        other => panic!("期望 GitError，实际为 {other:?}"),
    }

    assert_eq!(sink.steps(), vec![SyncStep::Fetch]);
    assert_eq!(fixture.local_object("HEAD").await, head_before);
    assert_eq!(
        fixture.local_object("refs/remotes/origin/main").await,
        tracking_before
    );
}
