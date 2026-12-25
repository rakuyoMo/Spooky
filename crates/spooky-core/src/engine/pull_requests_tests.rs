//! Pull Request / Merge Request、CI 检查轮询、讨论时间线、新建表单与句柄集成零延时单元测试。

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use crate::git::GitRunner;
use crate::git::test_support::TempGitRepo;
use crate::history::HistoryCommit;
use crate::hosting::{
    HostingAuthentication, HostingClient, HostingError, HostingInstance, HostingRuntime,
    HostingService, HostingUser, HttpRequest, HttpResponse, HttpTransport, PullRequest,
    PullRequestBranch, PullRequestCheckState, PullRequestCodeLocation, PullRequestComment,
    PullRequestConflictStatus, PullRequestDiffSide, PullRequestEvent, PullRequestEventKind,
    PullRequestId, PullRequestLabel, PullRequestReviewThread, PullRequestState,
};
use crate::references::comparison::ReferenceDivergence;
use crate::references::remotes::RemoteConfiguration;
use crate::references::snapshot::RepositoryReference;
use crate::runtime::{CancelToken, runtime};

use super::CoreEngine;
use super::activity::{ActivityTarget, ActivityTransfer};
use super::command_plan::RepositoryCommandPlan;
use super::credentials::{PullRequestServices, PullRequestTarget};
use super::hosting_accounts::HostingAccount;
use super::operation::{HostingOperationKind, OperationDescriptor};
use super::ports::{InMemoryPersistence, PersistencePort};
use super::pull_requests::{
    ConversationItemKey, CoreFailure, CreatePullRequestBranchInput, CreatePullRequestFormEngine,
    DiffHunkAnchorInput, DiffHunkLineNumber, DiffSnippetRowKind, DuplicatePullRequestState,
    MergeConflictPreviewState, PrActivitySink, PrClock, PrPollSleeper,
    PullRequestChecksStateEngine, PullRequestDetailPage, PullRequestRemotesChangeAction,
    PullRequestTimelineEntry, RepositoryPullRequestStateEngine, ReviewFileRef,
    accounts_change_requires_reload, anchor_thread_indices_packed, anchor_threads_to_hunks,
    build_timeline, build_timeline_packed, can_check_out_pull_request, can_edit_description,
    can_edit_labels, can_edit_pull_request, can_edit_title, can_modify_comment, can_reply,
    detect_mention, file_review_comment_counts, file_review_comment_counts_packed,
    group_commits_by_day_with_tz_offset, group_timeline_events, group_timeline_events_packed,
    match_mentions, matching_thread_indices_packed, matching_threads_for_file, mention_candidates,
    parse_diff_snippet,
};
use super::repository_handle::RepositoryEngineEvent;
use super::wire::EngineRepositoryLocation;

/// 可手动推进的确定性测试时钟。
struct ManualPrClock {
    /// 当前 Unix 秒时间戳。
    now: Mutex<f64>,
}

impl ManualPrClock {
    /// 以指定初始时刻构造时钟。
    fn new(initial: f64) -> Self {
        Self {
            now: Mutex::new(initial),
        }
    }

    /// 向前推进指定秒数。
    fn advance(&self, delta_secs: f64) {
        let mut guard = self.now.lock().expect("clock lock poisoned");
        *guard += delta_secs;
    }
}

impl PrClock for ManualPrClock {
    fn now_unix_secs(&self) -> f64 {
        *self.now.lock().expect("clock lock poisoned")
    }
}

/// 可精确放行并校验请求间隔的确定性测试轮询延时器（零真实 sleep）。
struct ManualPollSleeper {
    /// 每次进入 `sleep` 时记录的请求秒数。
    requested_secs: Mutex<Vec<u64>>,

    /// 已被消费前的挂起放行许可数。
    permits: Mutex<usize>,

    /// 进入睡眠时通知测试协程。
    entered: Notify,

    /// 放行睡眠时通知被阻塞的轮询协程。
    release: Notify,
}

impl ManualPollSleeper {
    /// 创建手动轮询延时器。
    fn new() -> Self {
        Self {
            requested_secs: Mutex::new(Vec::new()),
            permits: Mutex::new(0),
            entered: Notify::new(),
            release: Notify::new(),
        }
    }

    /// 等待下一次进入睡眠并立即放行一次。
    async fn wait_and_release(&self, expected_count: usize) {
        loop {
            let notified = self.entered.notified();

            if self
                .requested_secs
                .lock()
                .expect("sleeper lock poisoned")
                .len()
                >= expected_count
            {
                break;
            }

            notified.await;
        }

        {
            let mut guard = self.permits.lock().expect("permits lock poisoned");
            *guard += 1;
        }

        self.release.notify_one();
    }

    /// 读取所有请求过的睡眠秒数。
    fn requested(&self) -> Vec<u64> {
        self.requested_secs
            .lock()
            .expect("sleeper lock poisoned")
            .clone()
    }
}

impl PrPollSleeper for ManualPollSleeper {
    fn sleep<'a>(
        &'a self,
        secs: u64,
        cancel: &'a CancelToken,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return false;
            }

            {
                self.requested_secs
                    .lock()
                    .expect("sleeper lock poisoned")
                    .push(secs);
            }

            self.entered.notify_waiters();

            loop {
                let notified = self.release.notified();

                {
                    let mut guard = self.permits.lock().expect("permits lock poisoned");

                    if *guard > 0 {
                        *guard -= 1;
                        return !cancel.is_cancelled();
                    }
                }

                tokio::select! {
                    biased;

                    () = cancel.cancelled() => return false,
                    () = notified => {}
                }
            }
        })
    }
}

/// 单条记录的 Activity 起止信息。
#[derive(Debug, Clone)]
struct RecordedActivity {
    /// 令牌编号。
    token: u64,

    /// 操作描述符。
    operation: OperationDescriptor,

    /// 是否已完成。
    finished: bool,

    /// 是否取消。
    cancelled: bool,

    /// 失败信息（若有）。
    failure: Option<CoreFailure>,
}

/// 记录所有 Activity 调用的测试记账桩。
struct RecordingActivitySink {
    /// 自增令牌生成器。
    next_token: AtomicU64,

    /// 记录列表。
    records: Mutex<Vec<RecordedActivity>>,
}

impl RecordingActivitySink {
    /// 构造空记账桩。
    fn new() -> Self {
        Self {
            next_token: AtomicU64::new(1),
            records: Mutex::new(Vec::new()),
        }
    }

    /// 读取全部记录拷贝。
    fn records(&self) -> Vec<RecordedActivity> {
        self.records.lock().expect("records lock poisoned").clone()
    }
}

impl PrActivitySink for RecordingActivitySink {
    fn begin(
        &self,
        operation: OperationDescriptor,
        _repository: Option<EngineRepositoryLocation>,
    ) -> u64 {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        self.records
            .lock()
            .expect("records lock poisoned")
            .push(RecordedActivity {
                token,
                operation,
                finished: false,
                cancelled: false,
                failure: None,
            });
        token
    }

    fn finish(&self, token: u64, cancelled: bool, failure: Option<CoreFailure>) {
        let mut guard = self.records.lock().expect("records lock poisoned");

        if let Some(entry) = guard.iter_mut().find(|item| item.token == token) {
            entry.finished = true;
            entry.cancelled = cancelled;
            entry.failure = failure;
        }
    }
}

/// 异步 HTTP 桩处理闭包类型别名。
type AsyncHttpHandler = Arc<
    dyn Fn(
            HttpRequest,
            CancelToken,
        ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send>>
        + Send
        + Sync,
>;

/// 零 TCP 内存 HTTP 传输桩，支持请求记录、并发峰值统计与可门控响应。
struct MockHttpTransport {
    /// 响应处理闭包。
    handler: AsyncHttpHandler,

    /// 已发出的请求 URL 列表。
    urls: Mutex<Vec<String>>,

    /// 当前在途并发计数。
    in_flight: AtomicUsize,

    /// 历史最大并发峰值。
    peak_concurrency: AtomicUsize,
}

impl MockHttpTransport {
    /// 以同步路由闭包构造内存 HTTP 桩。
    fn sync<F>(handler: F) -> Arc<Self>
    where
        F: Fn(HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);

        Self::async_handler(move |request, cancel| {
            let h = Arc::clone(&handler);

            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(HostingError::Cancelled);
                }

                h(request)
            })
        })
    }

    /// 以异步路由闭包构造内存 HTTP 桩。
    fn async_handler<F>(handler: F) -> Arc<Self>
    where
        F: Fn(
                HttpRequest,
                CancelToken,
            )
                -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send>>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self {
            handler: Arc::new(handler),
            urls: Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            peak_concurrency: AtomicUsize::new(0),
        })
    }

    /// 返回请求过的全部 URL。
    fn urls(&self) -> Vec<String> {
        self.urls.lock().expect("urls lock poisoned").clone()
    }

    /// 返回曾达到的峰值并发数。
    fn peak_concurrency(&self) -> usize {
        self.peak_concurrency.load(Ordering::SeqCst)
    }
}

impl HttpTransport for MockHttpTransport {
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>> {
        Box::pin(async move {
            {
                self.urls
                    .lock()
                    .expect("urls lock poisoned")
                    .push(request.url.clone());
            }

            let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak_concurrency.fetch_max(active, Ordering::SeqCst);

            let result = (self.handler)(request, cancel).await;

            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            result
        })
    }
}

/// 构造 JSON 200 响应。
fn json_response(body: &str, headers: Vec<(&str, &str)>) -> HttpResponse {
    HttpResponse::new(
        200,
        headers
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        body.as_bytes().to_vec(),
    )
}

/// 构造带静态令牌的内存测试 `HostingClient`。
fn make_client(service: HostingService, transport: Arc<MockHttpTransport>) -> Arc<HostingClient> {
    let instance = match service {
        HostingService::GitHub => HostingInstance::github(),
        HostingService::GitLab => HostingInstance::gitlab_com(),
    };
    let runtime = Arc::new(HostingRuntime::with_transport(transport));

    Arc::new(HostingClient::with_static_token(
        instance,
        "test-token",
        runtime,
    ))
}

/// 生成 GitHub PR JSON 对象字符串。
fn github_pr_json(
    number: i64,
    branch: &str,
    head_sha: &str,
    base_sha: &str,
    mergeable: Option<bool>,
    mergeable_state: Option<&str>,
) -> String {
    let mergeable_field = match mergeable {
        Some(value) => format!(r#""mergeable": {value},"#),
        None => String::new(),
    };
    let mergeable_state_field = match mergeable_state {
        Some(value) => format!(r#""mergeable_state": "{value}","#),
        None => String::new(),
    };

    format!(
        r#"{{
            "number": {number},
            "title": "PR #{number}",
            "body": "Body #{number}",
            "state": "open",
            "draft": false,
            "user": {{"login": "alice", "name": "Alice"}},
            "created_at": "2026-06-01T10:00:00Z",
            "updated_at": "2026-06-01T11:00:00Z",
            "head": {{"ref": "{branch}", "sha": "{head_sha}", "repo": {{"full_name": "owner/repo"}}}},
            "base": {{"ref": "main", "sha": "{base_sha}", "repo": {{"full_name": "owner/repo"}}}},
            "assignees": [],
            "labels": [],
            "html_url": "https://github.com/owner/repo/pull/{number}",
            {mergeable_field}
            {mergeable_state_field}
            "merged_at": null
        }}"#
    )
}

/// 生成完整 GitLab MR 详情 JSON（含 `head_pipeline`）。
fn gitlab_mr_detail_json(
    iid: i64,
    pipeline_id: i64,
    pipeline_status: &str,
    project_id: i64,
) -> String {
    format!(
        r#"{{
            "iid": {iid},
            "title": "MR !{iid}",
            "description": "",
            "state": "opened",
            "draft": false,
            "author": {{"username": "alice", "name": "Alice"}},
            "created_at": "2026-06-01T10:00:00Z",
            "updated_at": "2026-06-01T11:00:00Z",
            "source_branch": "b{iid}",
            "target_branch": "main",
            "source_project_id": {project_id},
            "target_project_id": {project_id},
            "head_pipeline": {{"id": {pipeline_id}, "status": "{pipeline_status}", "project_id": {project_id}}}
        }}"#
    )
}

/// 构造测试用 `PullRequest` 值。
fn sample_pr(
    service: HostingService,
    number: i64,
    branch: &str,
    source_sha: &str,
    target_sha: &str,
    conflict_status: PullRequestConflictStatus,
) -> PullRequest {
    let instance = match service {
        HostingService::GitHub => HostingInstance::github(),
        HostingService::GitLab => HostingInstance::gitlab_com(),
    };

    PullRequest {
        id: PullRequestId {
            instance,
            project: "owner/repo".to_owned(),
            number,
        },
        title: format!("PR #{number}"),
        body: format!("Body #{number}"),
        state: PullRequestState::Open,
        is_draft: false,
        author: HostingUser {
            username: "alice".to_owned(),
            name: Some("Alice".to_owned()),
            avatar_url: None,
        },
        created_at_epoch_secs: 1_000.0,
        updated_at_epoch_secs: 1_100.0,
        source: PullRequestBranch {
            project: Some("owner/repo".to_owned()),
            branch: branch.to_owned(),
            sha: source_sha.to_owned(),
        },
        target: PullRequestBranch {
            project: Some("owner/repo".to_owned()),
            branch: "main".to_owned(),
            sha: target_sha.to_owned(),
        },
        assignees: Vec::new(),
        labels: Vec::new(),
        web_url: Some(format!("https://github.com/owner/repo/pull/{number}")),
        merge_base: None,
        conflict_status,
    }
}

/// 构造测试用 `HostingAccount`。
fn sample_account(id: &str, service: HostingService, needs_reauth: bool) -> HostingAccount {
    let instance = match service {
        HostingService::GitHub => HostingInstance::github(),
        HostingService::GitLab => HostingInstance::gitlab_com(),
    };

    HostingAccount {
        id: id.to_owned(),
        instance,
        username: "alice".to_owned(),
        name: Some("Alice".to_owned()),
        authentication: HostingAuthentication::PersonalAccessToken,
        needs_reauthentication: needs_reauth,
    }
}

/// 生成合法 40 位十六进制提交哈希。
fn fake_sha(seed: u8) -> String {
    format!("{seed:040x}")
}

/// 在临时仓库中执行 Git 命令并返回去换行输出。
async fn git_output(runner: &GitRunner, args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let bytes = runner
        .run(&owned, None, CancelToken::new())
        .await
        .expect("git command should succeed");
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

#[test]
fn terminology_filtering_reload_rules_and_permissions() {
    let persistence = Arc::new(InMemoryPersistence::default());
    let repo = EngineRepositoryLocation::local("/tmp/demo-repo");

    // 1. 远端读出前回退持久化 PullRequestServices，读出后以当前 target 为准。
    PullRequestServices::store(Some(HostingService::GitLab), &repo, persistence.as_ref());

    let engine =
        RepositoryPullRequestStateEngine::new(Arc::clone(&persistence) as Arc<dyn PersistencePort>);
    assert_eq!(
        engine.resolved_service(Some(&repo)),
        Some(HostingService::GitLab)
    );
    assert!(engine.uses_merge_requests(Some(&repo)));

    engine.set_location(Some(repo.clone()));
    engine.set_remotes(vec![RemoteConfiguration {
        name: "origin".to_owned(),
        urls: vec!["https://github.com/owner/repo.git".to_owned()],
        ..Default::default()
    }]);

    let gh_account = sample_account("ACC-1", HostingService::GitHub, false);
    let target = engine.resolve_target(std::slice::from_ref(&gh_account));
    assert!(matches!(target, Some(PullRequestTarget::Resolved { .. })));
    assert_eq!(
        engine.resolved_service(Some(&repo)),
        Some(HostingService::GitHub)
    );
    assert!(!engine.uses_merge_requests(Some(&repo)));
    assert_eq!(
        PullRequestServices::stored(&repo, persistence.as_ref()),
        Some(HostingService::GitHub)
    );

    // 2. 筛选切换与触发重读判定规则。
    assert!(!engine.snapshot().includes_closed);
    assert!(engine.set_includes_closed(true));
    assert!(!engine.set_includes_closed(true));
    assert!(engine.should_reload_on_enter());
    assert!(engine.should_reload_on_restore(true));
    assert!(!engine.should_reload_on_restore(false));
    assert!(engine.should_reload_on_manual_refresh(true));
    assert!(!engine.should_reload_on_manual_refresh(false));

    // 仅新增 needs_reauthentication 绝不触发重读；清除或增删账号触发重读。
    let prev = vec![sample_account("ACC-1", HostingService::GitHub, false)];
    let added_reauth = vec![sample_account("ACC-1", HostingService::GitHub, true)];
    let cleared_reauth = vec![sample_account("ACC-1", HostingService::GitHub, false)];
    let added_account = vec![
        sample_account("ACC-1", HostingService::GitHub, false),
        sample_account("ACC-2", HostingService::GitLab, false),
    ];

    assert!(!accounts_change_requires_reload(&prev, &added_reauth));
    assert!(accounts_change_requires_reload(
        &added_reauth,
        &cleared_reauth
    ));
    assert!(accounts_change_requires_reload(&prev, &added_account));

    // 未加载列表时远端变更仅读远端，无变更返回 None。
    let r1 = HashMap::from([("origin".to_owned(), "d1".to_owned())]);
    let r2 = HashMap::from([("origin".to_owned(), "d2".to_owned())]);
    assert_eq!(
        engine.remotes_change_action(None, Some(&r1)),
        PullRequestRemotesChangeAction::ReadRemotesOnly
    );
    assert_eq!(
        engine.remotes_change_action(Some(&r1), Some(&r2)),
        PullRequestRemotesChangeAction::ReadRemotesOnly
    );
    assert_eq!(
        engine.remotes_change_action(Some(&r1), Some(&r1)),
        PullRequestRemotesChangeAction::None
    );

    // 3. 评论、详情与检出权限规则。
    let normal_comment = PullRequestComment {
        id: 1,
        author: HostingUser {
            username: "Alice".to_owned(),
            name: None,
            avatar_url: None,
        },
        body: "Looks good".to_owned(),
        created_at_epoch_secs: 10.0,
        updated_at_epoch_secs: None,
        is_review_comment: false,
        discussion_id: None,
    };
    let review_comment = PullRequestComment {
        is_review_comment: true,
        ..normal_comment.clone()
    };
    let empty_comment = PullRequestComment {
        body: String::new(),
        ..normal_comment.clone()
    };

    assert!(!can_reply(
        &normal_comment,
        Some(HostingService::GitHub),
        true
    ));
    assert!(can_reply(
        &normal_comment,
        Some(HostingService::GitLab),
        true
    ));
    assert!(can_reply(
        &review_comment,
        Some(HostingService::GitHub),
        true
    ));
    assert!(!can_reply(
        &review_comment,
        Some(HostingService::GitHub),
        false
    ));

    assert!(can_modify_comment(&normal_comment, Some("alice")));
    assert!(!can_modify_comment(&normal_comment, Some("bob")));
    assert!(!can_modify_comment(&empty_comment, Some("alice")));

    let mut pr = sample_pr(
        HostingService::GitHub,
        7,
        "feat",
        &fake_sha(1),
        &fake_sha(2),
        PullRequestConflictStatus::Clean,
    );
    assert!(can_edit_description(&pr, Some("ALICE")));
    assert!(can_edit_title(&pr, Some("alice")));
    assert!(can_edit_labels(true));
    assert!(!can_edit_labels(false));
    assert!(can_edit_pull_request(&pr, Some("alice")));

    pr.source.project = None;
    assert!(!can_edit_pull_request(&pr, Some("alice")));
    pr.source.project = Some("owner/repo".to_owned());

    // 检出权限：跟踪同一远端分支且 ahead > 0 或当前分支已在源提交上时禁检出；Fork 放行。
    let local_branch = RepositoryReference {
        id: "refs/heads/feat".to_owned(),
        object_id: fake_sha(1),
        object_type: "commit".to_owned(),
        upstream: Some("refs/remotes/origin/feat".to_owned()),
        upstream_remote: Some("origin".to_owned()),
        upstream_branch: Some("feat".to_owned()),
        symbolic_target: None,
        timestamp: None,
        message: None,
    };
    let ahead_div = HashMap::from([(
        "refs/heads/feat".to_owned(),
        ReferenceDivergence {
            ahead: 1,
            behind: 0,
        },
    )]);

    assert!(!can_check_out_pull_request(
        &pr,
        true,
        Some("origin"),
        std::slice::from_ref(&local_branch),
        &ahead_div,
        Some("main"),
    ));
    assert!(!can_check_out_pull_request(
        &pr,
        true,
        Some("origin"),
        std::slice::from_ref(&local_branch),
        &HashMap::new(),
        Some("feat"),
    ));
    assert!(can_check_out_pull_request(
        &pr,
        true,
        Some("origin"),
        std::slice::from_ref(&local_branch),
        &HashMap::new(),
        Some("main"),
    ));

    pr.source.project = Some("fork/repo".to_owned());
    assert!(can_check_out_pull_request(
        &pr,
        true,
        Some("origin"),
        std::slice::from_ref(&local_branch),
        &ahead_div,
        Some("feat"),
    ));
}

#[test]
fn list_paging_chase_dedup_clear_missing_selection_and_single_activity() {
    runtime().block_on(async {
        let persistence = Arc::new(InMemoryPersistence::default());
        let engine = RepositoryPullRequestStateEngine::new(persistence);
        let sink = Arc::new(RecordingActivitySink::new());
        let page_requests = Arc::new(Mutex::new(Vec::<i64>::new()));

        let page_requests_for_mock = Arc::clone(&page_requests);
        let mode = Arc::new(Mutex::new(0_u8));
        let mode_for_mock = Arc::clone(&mode);

        let transport = MockHttpTransport::sync(move |request| {
            let page = url::Url::parse(&request.url)
                .ok()
                .and_then(|u| {
                    u.query_pairs()
                        .find(|(k, _)| k == "page")
                        .and_then(|(_, v)| v.parse::<i64>().ok())
                })
                .unwrap_or(1);
            page_requests_for_mock
                .lock()
                .expect("pages lock poisoned")
                .push(page);

            let current_mode = *mode_for_mock.lock().expect("mode lock poisoned");

            // mode 0：3 页（第 2 页与第 1 页有 1 条重复 #2），用于测试 load_more 和追页。
            // mode 1：只返回 #99，原选中 #4 消失。
            if current_mode == 1 {
                let body = format!(
                    "[{}]",
                    github_pr_json(99, "b99", &fake_sha(99), &fake_sha(1), None, None)
                );
                return Ok(json_response(&body, vec![]));
            }

            let (body, link) = match page {
                1 => (
                    format!(
                        "[{}, {}]",
                        github_pr_json(1, "b1", &fake_sha(11), &fake_sha(1), None, None),
                        github_pr_json(2, "b2", &fake_sha(12), &fake_sha(1), None, None)
                    ),
                    vec![(
                        "Link",
                        r#"<https://api.github.com/repos/owner/repo/pulls?page=2>; rel="next""#,
                    )],
                ),

                2 => (
                    // 故意重复 #2 验证跨页去重。
                    format!(
                        "[{}, {}, {}]",
                        github_pr_json(2, "b2", &fake_sha(12), &fake_sha(1), None, None),
                        github_pr_json(3, "b3", &fake_sha(13), &fake_sha(1), None, None),
                        github_pr_json(4, "b4", &fake_sha(14), &fake_sha(1), None, None)
                    ),
                    vec![(
                        "Link",
                        r#"<https://api.github.com/repos/owner/repo/pulls?page=3>; rel="next""#,
                    )],
                ),

                _ => (
                    format!(
                        "[{}]",
                        github_pr_json(5, "b5", &fake_sha(15), &fake_sha(1), None, None)
                    ),
                    vec![],
                ),
            };

            Ok(json_response(&body, link))
        });

        let client = make_client(HostingService::GitHub, transport);
        let cancel = CancelToken::new();

        // 首次加载：未选中任何项，仅拉第 1 页，记 1 条 Activity。
        let first = engine
            .execute_load_list(
                "owner/repo",
                Arc::clone(&client),
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &cancel,
            )
            .await
            .expect("first load should succeed");
        assert_eq!(first.len(), 2);
        assert_eq!(*page_requests.lock().unwrap(), vec![1]);
        assert_eq!(sink.records().len(), 1);
        assert!(sink.records()[0].finished);

        // 翻页加载第 2 页与第 3 页，验证 #2 自动去重。
        let added2 = engine
            .execute_load_more(
                "owner/repo",
                Arc::clone(&client),
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &cancel,
            )
            .await
            .expect("page 2 should succeed");
        assert_eq!(
            added2.iter().map(|i| i.id.number).collect::<Vec<_>>(),
            vec![3, 4]
        );

        let added3 = engine
            .execute_load_more(
                "owner/repo",
                Arc::clone(&client),
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &cancel,
            )
            .await
            .expect("page 3 should succeed");
        assert_eq!(
            added3.iter().map(|i| i.id.number).collect::<Vec<_>>(),
            vec![5]
        );
        assert_eq!(engine.snapshot().items.len(), 5);

        // 选中 #4（在第 2 页），重新加载：应自动追页到第 2 页命中 #4 即停止（不拉第 3 页），且整次追页仅记 1 条 Activity。
        let id4 = PullRequestId {
            instance: HostingInstance::github(),
            project: "owner/repo".to_owned(),
            number: 4,
        };
        engine.select_item(Some(id4.clone()));
        page_requests.lock().unwrap().clear();
        let activities_before = sink.records().len();

        let chased = engine
            .execute_load_list(
                "owner/repo",
                Arc::clone(&client),
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &cancel,
            )
            .await
            .expect("chase load should succeed");
        assert_eq!(*page_requests.lock().unwrap(), vec![1, 2]);
        assert_eq!(
            chased.iter().map(|i| i.id.number).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(sink.records().len(), activities_before + 1);
        assert_eq!(engine.snapshot().selected_id, Some(id4));

        // 选中第 1 页的 #1 重载：第 1 页命中即停。
        let id1 = PullRequestId {
            instance: HostingInstance::github(),
            project: "owner/repo".to_owned(),
            number: 1,
        };
        engine.select_item(Some(id1));
        page_requests.lock().unwrap().clear();

        engine
            .execute_load_list("owner/repo", Arc::clone(&client), None, &cancel)
            .await
            .expect("page 1 hit should succeed");
        assert_eq!(*page_requests.lock().unwrap(), vec![1]);

        // 选中一个不存在的 #42 且之前仅加载了 2 条：追页达到原条数上限（2 条）即停，并清空不存在的选中项。
        let id_missing = PullRequestId {
            instance: HostingInstance::github(),
            project: "owner/repo".to_owned(),
            number: 42,
        };
        engine.select_item(Some(id_missing));
        page_requests.lock().unwrap().clear();

        engine
            .execute_load_list("owner/repo", Arc::clone(&client), None, &cancel)
            .await
            .expect("limit stop should succeed");
        assert_eq!(*page_requests.lock().unwrap(), vec![1]);
        assert!(engine.snapshot().selected_id.is_none());

        // 原选中在远端消失时清空 selected_id 与详情。
        engine.select_item(Some(PullRequestId {
            instance: HostingInstance::github(),
            project: "owner/repo".to_owned(),
            number: 1,
        }));
        *mode.lock().unwrap() = 1;
        engine
            .execute_load_list("owner/repo", client, None, &cancel)
            .await
            .expect("reload mode 1 should succeed");
        assert!(engine.snapshot().selected_id.is_none());
        assert!(engine.snapshot().detail.is_none());
    });
}

#[test]
fn conflict_loading_respects_concurrency_cache_ttl_gitlab_and_cancellation() {
    runtime().block_on(async {
        let persistence = Arc::new(InMemoryPersistence::default());
        let clock = Arc::new(ManualPrClock::new(1_000.0));
        let engine = RepositoryPullRequestStateEngine::with_dependencies(
            persistence,
            Arc::clone(&clock) as Arc<dyn PrClock>,
            Arc::new(ManualPollSleeper::new()),
            None,
            None,
            None,
        );

        let started_count = Arc::new(AtomicUsize::new(0));
        let gate_four = Arc::new(Notify::new());
        let release_all = Arc::new(Notify::new());
        let gate_armed = Arc::new(std::sync::atomic::AtomicBool::new(true));

        let started_c = Arc::clone(&started_count);
        let gate_four_c = Arc::clone(&gate_four);
        let release_c = Arc::clone(&release_all);
        let gate_armed_c = Arc::clone(&gate_armed);

        let transport = MockHttpTransport::async_handler(move |request, cancel| {
            let started = Arc::clone(&started_c);
            let gate_four = Arc::clone(&gate_four_c);
            let release = Arc::clone(&release_c);
            let gate_armed = Arc::clone(&gate_armed_c);

            Box::pin(async move {
                let number = request
                    .url
                    .rsplit('/')
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(1);

                if gate_armed.load(Ordering::SeqCst) {
                    let count = started.fetch_add(1, Ordering::SeqCst) + 1;

                    if count == 4 {
                        gate_four.notify_waiters();
                    }

                    // 每次 await 前先登记通知器，避免主线程先置位 `gate_armed = false` 后错过 `notify_waiters`。
                    loop {
                        let released = release.notified();

                        if !gate_armed.load(Ordering::SeqCst) {
                            break;
                        }

                        tokio::select! {
                            biased;

                            () = cancel.cancelled() => return Err(HostingError::Cancelled),
                            () = released => {}
                        }
                    }
                }

                let is_conflict = number % 2 == 0;
                let body = github_pr_json(
                    number,
                    &format!("feat-{number}"),
                    &fake_sha(number as u8),
                    &fake_sha(100),
                    Some(!is_conflict),
                    Some(if is_conflict { "dirty" } else { "clean" }),
                );

                Ok(json_response(&body, vec![]))
            })
        });

        let client = make_client(HostingService::GitHub, Arc::clone(&transport));

        // 10 个未知状态的 GitHub PR，验证峰值并发严格 <= 4 且真正达到 4。
        let requests: Vec<PullRequest> = (1..=10)
            .map(|n| {
                sample_pr(
                    HostingService::GitHub,
                    n,
                    &format!("feat-{n}"),
                    &fake_sha(n as u8),
                    &fake_sha(100),
                    PullRequestConflictStatus::Unknown,
                )
            })
            .collect();

        let engine_arc = Arc::new(engine);
        let refresh_engine = Arc::clone(&engine_arc);
        let refresh_requests = requests.clone();
        let refresh_client = Arc::clone(&client);

        let task = tokio::spawn(async move {
            refresh_engine
                .execute_refresh_conflicts(
                    &refresh_requests,
                    true,
                    refresh_client,
                    &CancelToken::new(),
                )
                .await;
        });

        // 等前 4 个进入后再放行全部，验证并发上限被 Semaphore 锁死在 4。
        loop {
            let notified = gate_four.notified();

            if started_count.load(Ordering::SeqCst) >= 4 {
                break;
            }

            notified.await;
        }
        assert_eq!(transport.peak_concurrency(), 4);
        gate_armed.store(false, Ordering::SeqCst);
        release_all.notify_waiters();
        task.await.expect("conflict refresh should complete");

        assert!(transport.peak_concurrency() <= 4);
        assert_eq!(transport.urls().len(), 10);
        assert_eq!(
            engine_arc.effective_conflict_status(&requests[0]),
            PullRequestConflictStatus::Clean
        );
        assert_eq!(
            engine_arc.effective_conflict_status(&requests[1]),
            PullRequestConflictStatus::Conflicts
        );

        // 推进 59 秒：同 SHA 命中缓存不发任何请求。
        clock.advance(59.0);
        engine_arc
            .execute_refresh_conflicts(&requests, false, Arc::clone(&client), &CancelToken::new())
            .await;
        assert_eq!(transport.urls().len(), 10);

        // 单个请求 SHA 变化：立即只重查那 1 条。
        let mut changed = requests[0].clone();
        changed.source.sha = fake_sha(201);
        engine_arc
            .execute_refresh_conflicts(&[changed], false, Arc::clone(&client), &CancelToken::new())
            .await;
        assert_eq!(transport.urls().len(), 11);

        // 再推进 1 秒（满 60 秒）：其余 9 条全部过期重查。
        clock.advance(1.0);
        engine_arc
            .execute_refresh_conflicts(&requests, false, Arc::clone(&client), &CancelToken::new())
            .await;
        assert_eq!(transport.urls().len(), 21);

        // GitLab 列表已带已知冲突状态：直接回写且绝不发起 HTTP 请求。
        let gitlab_pr = sample_pr(
            HostingService::GitLab,
            77,
            "gl-feat",
            &fake_sha(77),
            &fake_sha(100),
            PullRequestConflictStatus::Conflicts,
        );
        let before_gitlab = transport.urls().len();
        engine_arc
            .execute_refresh_conflicts(
                std::slice::from_ref(&gitlab_pr),
                false,
                Arc::clone(&client),
                &CancelToken::new(),
            )
            .await;
        assert_eq!(transport.urls().len(), before_gitlab);
        assert_eq!(
            engine_arc.effective_conflict_status(&gitlab_pr),
            PullRequestConflictStatus::Conflicts
        );

        // 关闭状态机时取消在途冲突探测并丢弃迟到响应。
        let late_entered = Arc::new(Notify::new());
        let late_release = Arc::new(Notify::new());
        let late_entered_c = Arc::clone(&late_entered);
        let late_release_c = Arc::clone(&late_release);

        let late_transport = MockHttpTransport::async_handler(move |_req, _cancel| {
            let entered = Arc::clone(&late_entered_c);
            let release = Arc::clone(&late_release_c);

            Box::pin(async move {
                entered.notify_waiters();
                release.notified().await;
                let body = github_pr_json(
                    88,
                    "late",
                    &fake_sha(88),
                    &fake_sha(1),
                    Some(false),
                    Some("dirty"),
                );
                Ok(json_response(&body, vec![]))
            })
        });
        let late_client = make_client(HostingService::GitHub, late_transport);
        let late_pr = sample_pr(
            HostingService::GitHub,
            88,
            "late",
            &fake_sha(88),
            &fake_sha(1),
            PullRequestConflictStatus::Unknown,
        );

        let late_engine = Arc::clone(&engine_arc);
        let late_pr_c = late_pr.clone();
        let late_task = tokio::spawn(async move {
            late_engine
                .execute_refresh_conflicts(&[late_pr_c], true, late_client, &CancelToken::new())
                .await;
        });

        late_entered.notified().await;
        engine_arc.close();
        late_release.notify_waiters();
        late_task.await.expect("late task should finish");

        assert!(engine_arc.snapshot().conflict_statuses.is_empty());
    });
}

#[test]
fn label_edit_lock_prevents_reentry_and_resets_on_clear_and_close() {
    let persistence = Arc::new(InMemoryPersistence::default());
    let engine = RepositoryPullRequestStateEngine::new(persistence);

    assert!(engine.can_edit_labels_now());
    assert!(engine.begin_label_edit());
    assert!(!engine.begin_label_edit());
    assert!(!engine.can_edit_labels_now());

    engine.end_label_edit();
    assert!(engine.can_edit_labels_now());

    assert!(engine.begin_label_edit());
    engine.clear_detail();
    assert!(!engine.snapshot().is_editing_labels);
    assert!(engine.can_edit_labels_now());

    assert!(engine.begin_label_edit());
    engine.close();
    assert!(!engine.snapshot().is_editing_labels);
}

#[test]
fn create_form_prefill_merge_preview_duplicate_check_and_stale_discard() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();

        repo.write_file("shared.txt", b"line1\n");
        repo.commit_all("Initial commit");
        let base_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 分支 1：相对 main 恰好有 1 条独有提交（带标题与正文），可干净合并。
        git_output(&runner, &["checkout", "-b", "one-commit"]).await;
        repo.write_file("feature.txt", b"hello\n");
        repo.commit_all("Feat title\n\nDetailed commit body");
        let one_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 分支 2：相对 main 有 2 条独有提交，与 main 同一行冲突。
        git_output(&runner, &["checkout", "main"]).await;
        git_output(&runner, &["checkout", "-b", "two-conflict"]).await;
        repo.write_file("shared.txt", b"branch-change\n");
        repo.commit_all("First conflict commit");
        repo.write_file("extra.txt", b"more\n");
        repo.commit_all("Second conflict commit");
        let two_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 在 main 上制造冲突修改。
        git_output(&runner, &["checkout", "main"]).await;
        repo.write_file("shared.txt", b"main-change\n");
        repo.commit_all("Main conflict commit");
        let main_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 干净单提交分支基于新 main 创建。
        git_output(&runner, &["checkout", "-b", "clean-one"]).await;
        repo.write_file("clean.txt", b"ok\n");
        repo.commit_all("Single clean subject\n\nSingle clean body");
        let clean_one_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 0 提交分支（与 main 同提交）。
        git_output(&runner, &["checkout", "main"]).await;
        git_output(&runner, &["checkout", "-b", "zero-commit"]).await;
        let zero_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let form = CreatePullRequestFormEngine::new_create(
            "origin".to_owned(),
            "clean-one".to_owned(),
            "owner/repo".to_owned(),
            "origin".to_owned(),
            "main".to_owned(),
            "owner/repo".to_owned(),
        );
        assert_eq!(form.snapshot().title, "clean-one");
        assert!(!form.snapshot().title_was_edited);

        // 1. 独有 1 提交：预填标题与正文 + 合并预览 Clean。
        let out1 = form.update_branches(CreatePullRequestBranchInput {
            source_remote: "origin".to_owned(),
            source_branch: "clean-one".to_owned(),
            source_project: "owner/repo".to_owned(),
            source_oid: clean_one_oid.clone(),
            target_remote: "origin".to_owned(),
            target_branch: "main".to_owned(),
            target_project: "owner/repo".to_owned(),
            target_oid: main_oid.clone(),
        });
        let comp_ticket1 = out1.comparison_ticket.expect("comparison ticket");
        let dup_ticket1 = out1.duplicate_ticket.expect("duplicate ticket");

        // 查重进行中时禁止提交。
        assert_eq!(
            form.snapshot().duplicate_state,
            DuplicatePullRequestState::Checking
        );
        assert!(!form.can_submit(true));

        form.execute_commit_prefill(&comp_ticket1, &runner, &CancelToken::new())
            .await;
        form.execute_conflict_preview(&comp_ticket1, &runner, &CancelToken::new())
            .await;

        let snap1 = form.snapshot();
        assert_eq!(snap1.title, "Single clean subject");
        assert_eq!(snap1.description, "Single clean body");
        assert!(snap1.title_was_auto_filled);
        assert!(snap1.description_was_auto_filled);
        assert_eq!(snap1.conflict_preview, MergeConflictPreviewState::Clean);

        // 2. 用户手改描述后切换分支：未手改的标题回退为新源分支名，手改的描述完整保留。
        form.set_user_description("User custom body".to_owned());

        let out2 = form.update_branches(CreatePullRequestBranchInput {
            source_remote: "origin".to_owned(),
            source_branch: "two-conflict".to_owned(),
            source_project: "owner/repo".to_owned(),
            source_oid: two_oid.clone(),
            target_remote: "origin".to_owned(),
            target_branch: "main".to_owned(),
            target_project: "owner/repo".to_owned(),
            target_oid: main_oid.clone(),
        });
        assert_eq!(form.snapshot().title, "two-conflict");
        assert_eq!(form.snapshot().description, "User custom body");

        let comp_ticket2 = out2.comparison_ticket.expect("ticket 2");
        form.execute_commit_prefill(&comp_ticket2, &runner, &CancelToken::new())
            .await;
        form.execute_conflict_preview(&comp_ticket2, &runner, &CancelToken::new())
            .await;

        // 2 条提交不自动预填，冲突预览命中 shared.txt。
        assert_eq!(form.snapshot().title, "two-conflict");
        assert_eq!(
            form.snapshot().conflict_preview,
            MergeConflictPreviewState::Conflicts(vec!["shared.txt".to_owned()])
        );

        // 3. 0 条独有提交：Unchanged 且不覆盖标题。
        let out3 = form.update_branches(CreatePullRequestBranchInput {
            source_remote: "origin".to_owned(),
            source_branch: "zero-commit".to_owned(),
            source_project: "owner/repo".to_owned(),
            source_oid: zero_oid.clone(),
            target_remote: "origin".to_owned(),
            target_branch: "main".to_owned(),
            target_project: "owner/repo".to_owned(),
            target_oid: main_oid.clone(),
        });
        let comp_ticket3 = out3.comparison_ticket.expect("ticket 3");
        form.execute_commit_prefill(&comp_ticket3, &runner, &CancelToken::new())
            .await;
        form.execute_conflict_preview(&comp_ticket3, &runner, &CancelToken::new())
            .await;
        assert_eq!(
            form.snapshot().conflict_preview,
            MergeConflictPreviewState::Unchanged
        );

        // 4. 过期旧票据（comp_ticket1 / dup_ticket1）异步返回时被直接丢弃，不污染当前状态。
        form.execute_conflict_preview(&comp_ticket1, &runner, &CancelToken::new())
            .await;
        assert_eq!(
            form.snapshot().conflict_preview,
            MergeConflictPreviewState::Unchanged
        );

        // 5. 同方向打开中请求查重：Found 拦截、Absent 放行、Failed 放行。
        let existing_pr_json = github_pr_json(
            55,
            "zero-commit",
            &zero_oid,
            &main_oid,
            Some(true),
            Some("clean"),
        );
        let dup_mode = Arc::new(Mutex::new(0_u8));
        let dup_mode_c = Arc::clone(&dup_mode);

        let dup_transport = MockHttpTransport::sync(move |_req| {
            let m = *dup_mode_c.lock().unwrap();

            match m {
                0 => Ok(json_response(&format!("[{existing_pr_json}]"), vec![])),
                1 => Ok(json_response("[]", vec![])),
                _ => Ok(HttpResponse::new(500, vec![], b"boom".to_vec())),
            }
        });
        let dup_client = make_client(HostingService::GitHub, dup_transport);

        // 先用旧票据查重：被丢弃，状态保持 Checking。
        form.execute_duplicate_check(&dup_ticket1, &dup_client, &CancelToken::new())
            .await;
        assert_eq!(
            form.snapshot().duplicate_state,
            DuplicatePullRequestState::Checking
        );

        let dup_ticket3 = out3.duplicate_ticket.expect("dup ticket 3");
        form.execute_duplicate_check(&dup_ticket3, &dup_client, &CancelToken::new())
            .await;
        assert!(matches!(
            form.snapshot().duplicate_state,
            DuplicatePullRequestState::Found(pr) if pr.id.number == 55
        ));
        assert!(!form.can_submit(true));

        // 切分支至 one-commit，查重返回 Absent → 放行提交。
        *dup_mode.lock().unwrap() = 1;
        let out4 = form.update_branches(CreatePullRequestBranchInput {
            source_remote: "origin".to_owned(),
            source_branch: "one-commit".to_owned(),
            source_project: "owner/repo".to_owned(),
            source_oid: one_oid,
            target_remote: "origin".to_owned(),
            target_branch: "main".to_owned(),
            target_project: "owner/repo".to_owned(),
            target_oid: base_oid,
        });
        let dup_ticket4 = out4.duplicate_ticket.expect("dup ticket 4");
        form.execute_duplicate_check(&dup_ticket4, &dup_client, &CancelToken::new())
            .await;
        assert_eq!(
            form.snapshot().duplicate_state,
            DuplicatePullRequestState::Absent
        );
        assert!(form.can_submit(true));
        assert!(!form.can_submit(false));

        // 查重接口报错 → Failed，不阻断提交。
        *dup_mode.lock().unwrap() = 2;
        let out5 = form.update_branches(CreatePullRequestBranchInput {
            source_remote: "origin".to_owned(),
            source_branch: "two-conflict".to_owned(),
            source_project: "owner/repo".to_owned(),
            source_oid: two_oid,
            target_remote: "origin".to_owned(),
            target_branch: "main".to_owned(),
            target_project: "owner/repo".to_owned(),
            target_oid: main_oid,
        });
        let dup_ticket5 = out5.duplicate_ticket.expect("dup ticket 5");
        form.execute_duplicate_check(&dup_ticket5, &dup_client, &CancelToken::new())
            .await;
        assert_eq!(
            form.snapshot().duplicate_state,
            DuplicatePullRequestState::Failed
        );
        assert!(form.can_submit(true));

        // 6. 编辑模式：豁免查重与冲突预览。
        let editing = sample_pr(
            HostingService::GitHub,
            9,
            "feat",
            &fake_sha(1),
            &fake_sha(2),
            PullRequestConflictStatus::Clean,
        );
        let edit_form = CreatePullRequestFormEngine::new_edit(
            editing,
            "origin".to_owned(),
            "owner/repo".to_owned(),
        );
        assert!(edit_form.can_submit(true));
    });
}

#[test]
fn checks_list_concurrency_ttl_and_single_activity() {
    runtime().block_on(async {
        let clock = Arc::new(ManualPrClock::new(2_000.0));
        let sleeper = Arc::new(ManualPollSleeper::new());
        let checks_engine = Arc::new(PullRequestChecksStateEngine::with_dependencies(
            Arc::clone(&clock) as Arc<dyn PrClock>,
            sleeper,
            None,
        ));
        let sink = Arc::new(RecordingActivitySink::new());

        let started = Arc::new(AtomicUsize::new(0));
        let gate_four = Arc::new(Notify::new());
        let release_all = Arc::new(Notify::new());
        let gate_armed = Arc::new(std::sync::atomic::AtomicBool::new(true));

        let started_c = Arc::clone(&started);
        let gate_c = Arc::clone(&gate_four);
        let release_c = Arc::clone(&release_all);
        let armed_c = Arc::clone(&gate_armed);

        // GitLab check_state 每个 PR 只打 1 次 MR 详情，便于精准验证 10 条请求与并发度 4。
        let transport = MockHttpTransport::async_handler(move |request, cancel| {
            let started = Arc::clone(&started_c);
            let gate = Arc::clone(&gate_c);
            let release = Arc::clone(&release_c);
            let armed = Arc::clone(&armed_c);

            Box::pin(async move {
                let number = request
                    .url
                    .rsplit('/')
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(1);

                if armed.load(Ordering::SeqCst) {
                    let c = started.fetch_add(1, Ordering::SeqCst) + 1;

                    if c == 4 {
                        gate.notify_waiters();
                    }

                    loop {
                        let released = release.notified();

                        if !armed.load(Ordering::SeqCst) {
                            break;
                        }

                        tokio::select! {
                            biased;

                            () = cancel.cancelled() => return Err(HostingError::Cancelled),
                            () = released => {}
                        }
                    }
                }

                // #1 保持 running（活跃态），其余均为 success。
                let status = if number == 1 { "running" } else { "success" };
                let body = gitlab_mr_detail_json(number, 100, status, 9);
                Ok(json_response(&body, vec![]))
            })
        });

        let client = make_client(HostingService::GitLab, Arc::clone(&transport));
        let requests: Vec<PullRequest> = (1..=10)
            .map(|n| {
                sample_pr(
                    HostingService::GitLab,
                    n,
                    &format!("b{n}"),
                    &fake_sha(n as u8),
                    &fake_sha(100),
                    PullRequestConflictStatus::Clean,
                )
            })
            .collect();

        let eng_c = Arc::clone(&checks_engine);
        let reqs_c = requests.clone();
        let cli_c = Arc::clone(&client);
        let sink_c = Arc::clone(&sink);

        let task = tokio::spawn(async move {
            eng_c
                .execute_load_states(
                    &reqs_c,
                    true,
                    cli_c,
                    None,
                    Some(sink_c as Arc<dyn PrActivitySink>),
                    &CancelToken::new(),
                )
                .await;
        });

        loop {
            let notified = gate_four.notified();

            if started.load(Ordering::SeqCst) >= 4 {
                break;
            }

            notified.await;
        }
        assert_eq!(transport.peak_concurrency(), 4);
        gate_armed.store(false, Ordering::SeqCst);
        release_all.notify_waiters();
        task.await.expect("load states should finish");

        assert!(transport.peak_concurrency() <= 4);
        assert_eq!(transport.urls().len(), 10);
        assert_eq!(sink.records().len(), 1);
        assert_eq!(
            sink.records()[0].operation,
            OperationDescriptor::Hosting(HostingOperationKind::LoadChecks)
        );
        assert_eq!(
            checks_engine.state_for(&requests[0].id),
            Some(PullRequestCheckState::Running)
        );
        assert_eq!(
            checks_engine.state_for(&requests[1].id),
            Some(PullRequestCheckState::Success)
        );

        // 推进 59 秒：仅活跃项 #1 重读，其余 9 条非活跃且 SHA 未变全部跳过。
        clock.advance(59.0);
        checks_engine
            .execute_load_states(
                &requests,
                false,
                Arc::clone(&client),
                None,
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await;
        assert_eq!(transport.urls().len(), 11);

        // 推进 1 秒（满 60 秒）：全部 10 条到期重读。
        clock.advance(1.0);
        checks_engine
            .execute_load_states(
                &requests,
                false,
                Arc::clone(&client),
                None,
                None,
                &CancelToken::new(),
            )
            .await;
        assert_eq!(transport.urls().len(), 21);

        // 修改 #2 的 SHA（未满 60 秒）：#1（活跃）与 #2（SHA 变）共重读 2 条。
        let mut updated = requests.clone();
        updated[1].source.sha = fake_sha(222);
        checks_engine
            .execute_load_states(&updated, false, client, None, None, &CancelToken::new())
            .await;
        assert_eq!(transport.urls().len(), 23);
    });
}

#[test]
fn checks_watch_polling_steps_to_log_transition_skipped_collapse_and_cancel() {
    runtime().block_on(async {
        let clock = Arc::new(ManualPrClock::new(3_000.0));
        let sleeper = Arc::new(ManualPollSleeper::new());
        let engine = Arc::new(PullRequestChecksStateEngine::with_dependencies(
            Arc::clone(&clock) as Arc<dyn PrClock>,
            Arc::clone(&sleeper) as Arc<dyn PrPollSleeper>,
            None,
        ));
        let sink = Arc::new(RecordingActivitySink::new());

        // 构造 250 行带时间戳的 GitHub Actions 日志，验证清洗后按 100 行分成 3 块。
        let raw_log: String = (1..=250)
            .map(|line| format!("2026-06-01T10:00:00.000Z log line {line}"))
            .collect::<Vec<_>>()
            .join("\n");

        // 3 轮 check-runs 响应：
        // 第 1 轮：job 10 in_progress，job 20 queued；
        // 第 2 轮：job 10 in_progress（步骤推进），job 20 skipped（应自动收起！）；
        // 第 3 轮：job 10 completed/success（应保持展开、自动切读完整日志并清步骤，轮询停止）。
        let round = Arc::new(AtomicUsize::new(0));
        let round_c = Arc::clone(&round);
        let steps_call = Arc::new(AtomicUsize::new(0));
        let steps_call_c = Arc::clone(&steps_call);
        let raw_log_c = raw_log.clone();

        let transport = MockHttpTransport::sync(move |request| {
            if request.url.contains("/check-runs") {
                let r = round_c.fetch_add(1, Ordering::SeqCst);

                let body = match r {
                    0 => r#"{"check_runs": [
                        {"id": 10, "name": "build", "status": "in_progress", "conclusion": null, "app": {"name": "GitHub Actions", "slug": "github-actions"}},
                        {"id": 20, "name": "deploy", "status": "queued", "conclusion": null, "app": {"name": "GitHub Actions", "slug": "github-actions"}}
                    ]}"#,

                    1 => r#"{"check_runs": [
                        {"id": 10, "name": "build", "status": "in_progress", "conclusion": null, "app": {"name": "GitHub Actions", "slug": "github-actions"}},
                        {"id": 20, "name": "deploy", "status": "completed", "conclusion": "skipped", "app": {"name": "GitHub Actions", "slug": "github-actions"}}
                    ]}"#,

                    _ => r#"{"check_runs": [
                        {"id": 10, "name": "build", "status": "completed", "conclusion": "success", "app": {"name": "GitHub Actions", "slug": "github-actions"}},
                        {"id": 20, "name": "deploy", "status": "completed", "conclusion": "skipped", "app": {"name": "GitHub Actions", "slug": "github-actions"}}
                    ]}"#,
                };

                return Ok(json_response(body, vec![]));
            }

            if request.url.contains("/status") {
                return Ok(json_response(r#"{"statuses": []}"#, vec![]));
            }

            if request.url.ends_with("/actions/jobs/10/logs") {
                return Ok(HttpResponse::new(
                    200,
                    vec![],
                    raw_log_c.as_bytes().to_vec(),
                ));
            }

            if request.url.ends_with("/actions/jobs/10") {
                let n = steps_call_c.fetch_add(1, Ordering::SeqCst);
                let step_status = if n == 0 { "in_progress" } else { "completed" };
                let body = format!(
                    r#"{{"steps": [{{"number": 1, "name": "Checkout", "status": "{step_status}", "conclusion": null}}]}}"#
                );
                return Ok(json_response(&body, vec![]));
            }

            if request.url.ends_with("/actions/jobs/20") {
                return Ok(json_response(
                    r#"{"steps": [{"number": 1, "name": "Wait", "status": "queued", "conclusion": null}]}"#,
                    vec![],
                ));
            }

            Ok(HttpResponse::new(404, vec![], Vec::new()))
        });

        let client = make_client(HostingService::GitHub, transport);
        let pr = sample_pr(
            HostingService::GitHub,
            101,
            "feat",
            &fake_sha(101),
            &fake_sha(1),
            PullRequestConflictStatus::Clean,
        );

        let watch_engine = Arc::clone(&engine);
        let watch_client = Arc::clone(&client);
        let watch_sink = Arc::clone(&sink);
        let watch_pr = pr.clone();

        let watch_task = tokio::spawn(async move {
            watch_engine
                .execute_watch_checks(
                    watch_pr,
                    watch_client,
                    None,
                    Some(watch_sink as Arc<dyn PrActivitySink>),
                    &CancelToken::new(),
                )
                .await;
        });

        // 等第 1 轮读完并进入第 1 次 15 秒睡眠（此时尚未放行）。
        loop {
            if sleeper.requested().len() == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(sleeper.requested(), vec![15]);
        assert_eq!(sink.records().len(), 1);
        assert_eq!(
            sink.records()[0].operation,
            OperationDescriptor::Hosting(HostingOperationKind::LoadChecks)
        );

        // 用户展开 run-10 与 run-20：各自记 1 条 LoadCheckSteps。
        engine
            .execute_set_expanded(
                "run-10",
                true,
                Arc::clone(&client),
                None,
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await;
        engine
            .execute_set_expanded(
                "run-20",
                true,
                Arc::clone(&client),
                None,
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await;
        assert_eq!(engine.steps_for("run-10").unwrap().len(), 1);
        assert!(engine.expanded_checks().contains("run-20"));
        assert_eq!(sink.records().len(), 3);
        assert_eq!(
            sink.records()[1].operation,
            OperationDescriptor::Hosting(HostingOperationKind::LoadCheckSteps)
        );

        // 放行第 1 次睡眠 → 执行第 2 轮：run-20 变 skipped 自动收起，run-10 静默刷新步骤（不记 Activity）。
        sleeper.wait_and_release(1).await;
        loop {
            if sleeper.requested().len() == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
        engine.drain_expanded_tasks().await;

        assert!(!engine.expanded_checks().contains("run-20"));
        assert!(engine.steps_for("run-20").is_none());
        assert!(engine.expanded_checks().contains("run-10"));
        assert_eq!(
            engine.steps_for("run-10").unwrap()[0].state,
            PullRequestCheckState::Neutral
        );
        // 轮询与自动刷新步骤绝不新增 Activity 记录。
        assert_eq!(sink.records().len(), 3);

        // 放行第 2 次睡眠 → 执行第 3 轮：run-10 结束并自动切换读取完整日志、清空步骤，且轮询自然停止。
        sleeper.wait_and_release(2).await;
        watch_task.await.expect("watch should stop once all checks complete");
        engine.drain_expanded_tasks().await;

        assert_eq!(sleeper.requested(), vec![15, 15]);
        assert!(engine.expanded_checks().contains("run-10"));
        assert!(engine.steps_for("run-10").is_none());

        let log_chunks = engine.logs_for("run-10").expect("full log should be loaded");
        assert_eq!(log_chunks.len(), 3);
        assert_eq!(log_chunks[0].lines().count(), 100);
        assert_eq!(log_chunks[1].lines().count(), 100);
        assert_eq!(log_chunks[2].lines().count(), 50);
        assert_eq!(sink.records().len(), 3);

        // GitLab 作业展开读取日志（用户展开记 1 条 LoadCheckLog），且收起时取消在途加载并丢弃迟到响应。
        let gl_entered = Arc::new(Notify::new());
        let gl_release = Arc::new(Notify::new());
        let gl_entered_c = Arc::clone(&gl_entered);
        let gl_release_c = Arc::clone(&gl_release);
        let gl_mode = Arc::new(AtomicUsize::new(0));
        let gl_mode_c = Arc::clone(&gl_mode);

        let gl_transport = MockHttpTransport::async_handler(move |request, _cancel| {
            let entered = Arc::clone(&gl_entered_c);
            let release = Arc::clone(&gl_release_c);
            let mode = Arc::clone(&gl_mode_c);

            Box::pin(async move {
                if request.url.contains("/merge_requests/") {
                    let body = gitlab_mr_detail_json(7, 50, "success", 9);
                    return Ok(json_response(&body, vec![]));
                }

                if request.url.contains("/pipelines/50/jobs") {
                    return Ok(json_response(
                        r#"[{"id": 501, "name": "test", "stage": "test", "status": "success"}]"#,
                        vec![],
                    ));
                }

                if request.url.ends_with("/jobs/501/trace") {
                    if mode.load(Ordering::SeqCst) == 1 {
                        entered.notify_waiters();
                        release.notified().await;
                    }

                    return Ok(HttpResponse::new(200, vec![], b"gitlab line 1\ngitlab line 2".to_vec()));
                }

                Ok(HttpResponse::new(404, vec![], Vec::new()))
            })
        });

        let gl_client = make_client(HostingService::GitLab, gl_transport);
        let gl_pr = sample_pr(
            HostingService::GitLab,
            7,
            "gl",
            &fake_sha(7),
            &fake_sha(1),
            PullRequestConflictStatus::Clean,
        );
        let gl_engine = Arc::new(PullRequestChecksStateEngine::new());
        let gl_sink = Arc::new(RecordingActivitySink::new());

        gl_engine
            .execute_watch_checks(
                gl_pr,
                Arc::clone(&gl_client),
                None,
                Some(Arc::clone(&gl_sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await;

        gl_engine
            .execute_set_expanded(
                "job-501",
                true,
                Arc::clone(&gl_client),
                None,
                Some(Arc::clone(&gl_sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await;

        assert_eq!(gl_engine.logs_for("job-501"), Some(vec!["gitlab line 1\ngitlab line 2".to_owned()]));
        assert_eq!(
            gl_sink.records().last().unwrap().operation,
            OperationDescriptor::Hosting(HostingOperationKind::LoadCheckLog)
        );

        // 收起清空缓存，随后挂起展开期间立刻收起，验证迟到结果不回写。
        gl_engine.collapse("job-501");
        assert!(gl_engine.logs_for("job-501").is_none());

        gl_mode.store(1, Ordering::SeqCst);
        let gl_engine_c = Arc::clone(&gl_engine);
        let gl_client_c = Arc::clone(&gl_client);
        let late_expand = tokio::spawn(async move {
            gl_engine_c
                .execute_set_expanded("job-501", true, gl_client_c, None, None, &CancelToken::new())
                .await;
        });

        gl_entered.notified().await;
        gl_engine.clear_selected();
        gl_release.notify_waiters();
        late_expand.await.expect("late expand should end");

        assert!(gl_engine.logs_for("job-501").is_none());
        assert!(gl_engine.expanded_checks().is_empty());
    });
}

#[test]
fn conversation_timeline_anchoring_snippet_and_mention_rules() {
    let alice = HostingUser {
        username: "Alice".to_owned(),
        name: Some("Alice Dev".to_owned()),
        avatar_url: None,
    };
    let alice_lower = HostingUser {
        username: "alice".to_owned(),
        name: Some("Alice Dev".to_owned()),
        avatar_url: None,
    };
    let bob = HostingUser {
        username: "bob".to_owned(),
        name: Some("Bob Reviewer".to_owned()),
        avatar_url: None,
    };

    // 1. 连续标签变更 5 秒内同人（忽略大小写）聚合去重，超 5 秒或换人拆组。
    let events = vec![
        PullRequestEvent {
            id: "e1".to_owned(),
            actor: Some(alice.clone()),
            created_at_epoch_secs: 100.0,
            kind: PullRequestEventKind::Labeled(PullRequestLabel::new("bug", None, "")),
        },
        PullRequestEvent {
            id: "e2".to_owned(),
            actor: Some(alice_lower.clone()),
            created_at_epoch_secs: 103.0,
            kind: PullRequestEventKind::Labeled(PullRequestLabel::new("bug", None, "")),
        },
        PullRequestEvent {
            id: "e3".to_owned(),
            actor: Some(alice_lower.clone()),
            created_at_epoch_secs: 105.0,
            kind: PullRequestEventKind::Unlabeled(PullRequestLabel::new("wip", None, "")),
        },
        // 超过 5 秒：拆新组。
        PullRequestEvent {
            id: "e4".to_owned(),
            actor: Some(alice.clone()),
            created_at_epoch_secs: 105.1,
            kind: PullRequestEventKind::Labeled(PullRequestLabel::new("urgent", None, "")),
        },
        // 换人：拆新组。
        PullRequestEvent {
            id: "e5".to_owned(),
            actor: Some(bob.clone()),
            created_at_epoch_secs: 106.0,
            kind: PullRequestEventKind::Labeled(PullRequestLabel::new("docs", None, "")),
        },
    ];

    let grouped = group_timeline_events(&events);
    assert_eq!(grouped.len(), 3);
    assert_eq!(grouped[0].events.len(), 3);
    assert_eq!(grouped[0].added_labels.len(), 1);
    assert_eq!(grouped[0].added_labels[0].name, "bug");
    assert_eq!(grouped[0].removed_labels.len(), 1);
    assert_eq!(grouped[0].removed_labels[0].name, "wip");
    assert_eq!(grouped[1].id, "e4");
    assert_eq!(grouped[2].id, "e5");

    // 2. 提交按日分组（-2s 偏移、同秒逆原拓扑序）与时间线稳定归并。
    let make_commit = |id: &str, ts: i64| HistoryCommit {
        id: id.to_owned(),
        tree: String::new(),
        parents: Vec::new(),
        author: "Alice".to_owned(),
        author_email: "a@example.com".to_owned(),
        author_timestamp: ts,
        committer: "Alice".to_owned(),
        committer_email: "a@example.com".to_owned(),
        commit_timestamp: ts,
        message: format!("Commit {id}"),
    };

    // 输入按拓扑序从新到旧：c2(child) 在 c1(parent) 之前且同秒，分组后应父提交 c1 在前。
    let commits = vec![make_commit("c2", 86_500), make_commit("c1", 86_500)];
    let commit_groups = group_commits_by_day_with_tz_offset(&commits, 0);
    assert_eq!(commit_groups.len(), 1);
    assert_eq!(commit_groups[0].day_epoch_secs, 86_400.0);
    assert_eq!(commit_groups[0].date_epoch_secs, 86_498.0);
    assert_eq!(commit_groups[0].commits[0].id, "c1");
    assert_eq!(commit_groups[0].commits[1].id, "c2");

    let comment = PullRequestComment {
        id: 1,
        author: alice.clone(),
        body: "At commit time".to_owned(),
        created_at_epoch_secs: 86_500.0,
        updated_at_epoch_secs: None,
        is_review_comment: false,
        discussion_id: None,
    };
    let timeline = build_timeline(&[comment], &[], &[], &commits, &[86_400.0, 86_400.0]);
    assert!(matches!(
        timeline[0],
        PullRequestTimelineEntry::CommitGroup(_)
    ));
    assert!(matches!(timeline[1], PullRequestTimelineEntry::Comment(_)));

    // 3. 评审线程文件匹配（含重命名前路径）、单栏 hunk 锚定 vs 双栏顶部汇总、计数与 Diff 片段 14 行裁剪。
    let thread_inline = PullRequestReviewThread {
        id: "t-inline".to_owned(),
        location: PullRequestCodeLocation {
            path: "src/new.rs".to_owned(),
            original_path: Some("src/old.rs".to_owned()),
            start_line: None,
            end_line: Some(12),
            side: PullRequestDiffSide::Right,
            start_side: None,
            diff_hunk: String::new(),
            is_outdated: false,
            is_file_level: false,
        },
        is_resolved: false,
        comments: vec![
            PullRequestComment {
                id: 10,
                author: bob.clone(),
                body: "Nit".to_owned(),
                created_at_epoch_secs: 1.0,
                updated_at_epoch_secs: None,
                is_review_comment: true,
                discussion_id: None,
            },
            PullRequestComment {
                id: 11,
                author: alice.clone(),
                body: "Fixed".to_owned(),
                created_at_epoch_secs: 2.0,
                updated_at_epoch_secs: None,
                is_review_comment: true,
                discussion_id: None,
            },
        ],
    };
    let thread_outdated = PullRequestReviewThread {
        id: "t-outdated".to_owned(),
        location: PullRequestCodeLocation {
            path: "src/old.rs".to_owned(),
            original_path: None,
            start_line: None,
            end_line: Some(12),
            side: PullRequestDiffSide::Right,
            start_side: None,
            diff_hunk: String::new(),
            is_outdated: true,
            is_file_level: false,
        },
        is_resolved: false,
        comments: vec![thread_inline.comments[0].clone()],
    };
    let thread_file_level = PullRequestReviewThread {
        id: "t-file".to_owned(),
        location: PullRequestCodeLocation {
            path: "src/new.rs".to_owned(),
            original_path: None,
            start_line: None,
            end_line: None,
            side: PullRequestDiffSide::Right,
            start_side: None,
            diff_hunk: String::new(),
            is_outdated: false,
            is_file_level: true,
        },
        is_resolved: false,
        comments: vec![thread_inline.comments[0].clone()],
    };

    let all_threads = vec![
        thread_inline.clone(),
        thread_outdated.clone(),
        thread_file_level.clone(),
    ];

    let matched_file = matching_threads_for_file("src/new.rs", Some("src/old.rs"), &all_threads);
    assert_eq!(matched_file.len(), 3);

    let counts = file_review_comment_counts(
        &[ReviewFileRef {
            path: "src/new.rs".to_owned(),
            original_path: Some("src/old.rs".to_owned()),
        }],
        &all_threads,
    );
    // 2 + 1 + 1 = 4（单条线程同时匹配 path 与 original_path 时不重复计数）。
    assert_eq!(counts.get("src/new.rs"), Some(&4));

    let hunks = vec![DiffHunkAnchorInput {
        hunk_id: 0,
        lines: vec![
            DiffHunkLineNumber {
                old_number: Some(10),
                new_number: Some(11),
            },
            DiffHunkLineNumber {
                old_number: None,
                new_number: Some(12),
            },
        ],
    }];

    let unified = anchor_threads_to_hunks(&hunks, &matched_file, true);
    assert_eq!(unified.hunk_threads[0].threads.len(), 1);
    assert_eq!(unified.hunk_threads[0].threads[0].id, "t-inline");
    assert_eq!(unified.header_threads.len(), 2);

    let split = anchor_threads_to_hunks(&hunks, &matched_file, false);
    assert!(split.hunk_threads.is_empty());
    assert_eq!(split.header_threads.len(), 3);

    // Diff 片段超过 14 行时围绕目标行上下保留 4 行上下文。
    let mut long_hunk = String::from("@@ -1,20 +1,20 @@\n");

    for line in 1..=20 {
        if line == 10 {
            long_hunk.push_str("+target line\n");
        } else {
            long_hunk.push_str(&format!(" context {line}\n"));
        }
    }

    let snippet_rows = parse_diff_snippet(&PullRequestCodeLocation {
        path: "a.rs".to_owned(),
        original_path: None,
        start_line: None,
        end_line: Some(10),
        side: PullRequestDiffSide::Right,
        start_side: None,
        diff_hunk: long_hunk,
        is_outdated: false,
        is_file_level: false,
    });
    // 目标行在第 10 行（0-based index 9），上下留 4 行即 [5..=13] 共 9 行。
    assert_eq!(snippet_rows.len(), 9);
    assert_eq!(snippet_rows[4].kind, DiffSnippetRowKind::Added);
    assert!(snippet_rows[4].is_target);

    // 4. `@` 提及检测（UTF-16 含中文与 Emoji、词首、符号后、排除邮箱）。
    let text_emoji = "你好 🚀 (@ali";
    let caret = text_emoji.encode_utf16().count();
    let trigger = detect_mention(text_emoji, caret).expect("should detect mention after '('");
    assert_eq!(trigger.query, "ali");
    assert_eq!(trigger.utf16_location, "你好 🚀 (".encode_utf16().count());
    assert_eq!(trigger.utf16_length, "@ali".encode_utf16().count());

    assert!(detect_mention("user@example.com", "user@example".encode_utf16().count()).is_none());
    assert!(detect_mention("foo_@bar", "foo_@bar".encode_utf16().count()).is_none());
    assert!(detect_mention("@root", 5).is_some());

    // 5. 提及候选排序（作者 → 评论者 → 指派人 → 成员）、去重与过滤 [bot]。
    let mut pr = sample_pr(
        HostingService::GitHub,
        1,
        "feat",
        &fake_sha(1),
        &fake_sha(2),
        PullRequestConflictStatus::Clean,
    );
    pr.assignees = vec![HostingUser {
        username: "charlie".to_owned(),
        name: Some("Charlie".to_owned()),
        avatar_url: None,
    }];
    let comments = vec![PullRequestComment {
        id: 1,
        author: bob.clone(),
        body: "hi".to_owned(),
        created_at_epoch_secs: 1.0,
        updated_at_epoch_secs: None,
        is_review_comment: false,
        discussion_id: None,
    }];
    let members = vec![
        HostingUser {
            username: "dependabot[bot]".to_owned(),
            name: None,
            avatar_url: None,
        },
        HostingUser {
            username: String::new(),
            name: None,
            avatar_url: None,
        },
        alice_lower,
        HostingUser {
            username: "dave".to_owned(),
            name: Some("David Wang".to_owned()),
            avatar_url: None,
        },
    ];

    let candidates = mention_candidates(&pr, &comments, &members);
    let usernames: Vec<&str> = candidates.iter().map(|u| u.username.as_str()).collect();
    assert_eq!(usernames, vec!["alice", "bob", "charlie", "dave"]);
    assert_eq!(match_mentions("", &candidates).len(), 4);
    assert_eq!(match_mentions("DAVID", &candidates).len(), 1);
    assert_eq!(match_mentions("DAVID", &candidates)[0].username, "dave");
}

#[test]
fn member_cache_single_flight_ttl_and_failure_not_cached() {
    runtime().block_on(async {
        let persistence = Arc::new(InMemoryPersistence::default());
        let clock = Arc::new(ManualPrClock::new(5_000.0));
        let engine = Arc::new(RepositoryPullRequestStateEngine::with_dependencies(
            persistence,
            Arc::clone(&clock) as Arc<dyn PrClock>,
            Arc::new(ManualPollSleeper::new()),
            None,
            None,
            None,
        ));
        let sink = Arc::new(RecordingActivitySink::new());

        let call_count = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let should_fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let block_first = Arc::new(std::sync::atomic::AtomicBool::new(true));

        let call_c = Arc::clone(&call_count);
        let entered_c = Arc::clone(&entered);
        let release_c = Arc::clone(&release);
        let fail_c = Arc::clone(&should_fail);
        let block_c = Arc::clone(&block_first);

        let transport = MockHttpTransport::async_handler(move |_request, _cancel| {
            let calls = Arc::clone(&call_c);
            let entered = Arc::clone(&entered_c);
            let release = Arc::clone(&release_c);
            let fail = Arc::clone(&fail_c);
            let block = Arc::clone(&block_c);

            Box::pin(async move {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;

                if n == 1 && block.load(Ordering::SeqCst) {
                    entered.notify_waiters();
                    release.notified().await;
                }

                if fail.load(Ordering::SeqCst) {
                    return Ok(HttpResponse::new(500, vec![], b"error".to_vec()));
                }

                Ok(json_response(
                    r#"[{"login": "member1"}, {"login": "member2"}]"#,
                    vec![],
                ))
            })
        });

        let client = make_client(HostingService::GitHub, transport);

        // 1. 两个并发请求命中同一项目：单飞复用仅发 1 次 HTTP 与 1 条 Activity。
        let e1 = Arc::clone(&engine);
        let c1 = Arc::clone(&client);
        let s1 = Arc::clone(&sink);
        let t1 = tokio::spawn(async move {
            e1.execute_load_members(
                "owner/repo",
                c1,
                Some(s1 as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await
        });

        entered.notified().await;

        let e2 = Arc::clone(&engine);
        let c2 = Arc::clone(&client);
        let s2 = Arc::clone(&sink);
        let t2 = tokio::spawn(async move {
            e2.execute_load_members(
                "owner/repo",
                c2,
                Some(s2 as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await
        });

        // 让第二个任务先进入 watch 等待，再放行第一个请求。
        tokio::task::yield_now().await;
        release.notify_waiters();

        let (r1, r2) = tokio::join!(t1, t2);
        assert_eq!(r1.unwrap().len(), 2);
        assert_eq!(r2.unwrap().len(), 2);
        assert_eq!(call_count.load(Ordering::SeqCst), 1);
        assert_eq!(sink.records().len(), 1);
        assert_eq!(
            sink.records()[0].operation,
            OperationDescriptor::Hosting(HostingOperationKind::LoadMembers)
        );

        // 2. 推进 59 秒命中缓存，推进到 60 秒后过期重查。
        clock.advance(59.0);
        let cached = engine
            .execute_load_members("owner/repo", Arc::clone(&client), None, &CancelToken::new())
            .await;
        assert_eq!(cached.len(), 2);
        assert_eq!(call_count.load(Ordering::SeqCst), 1);

        clock.advance(1.0);
        should_fail.store(true, Ordering::SeqCst);

        // 3. 失败时返回空列表（调用方降级为仅列参与者），且绝不缓存失败！
        let failed_members = engine
            .execute_load_members("owner/repo", Arc::clone(&client), None, &CancelToken::new())
            .await;
        assert!(failed_members.is_empty());
        assert_eq!(call_count.load(Ordering::SeqCst), 2);

        // 紧接着（0 秒后）恢复服务端，必须立即重新发起请求并成功取回成员。
        should_fail.store(false, Ordering::SeqCst);
        let recovered = engine
            .execute_load_members("owner/repo", client, None, &CancelToken::new())
            .await;
        assert_eq!(recovered.len(), 2);
        assert_eq!(call_count.load(Ordering::SeqCst), 3);
    });
}

#[test]
fn command_plan_activity_targets_and_handle_integration() {
    // 1. 验证 RepositoryCommandPlan 全部 8 种远程传输规则。
    assert_eq!(
        RepositoryCommandPlan::Fetch {
            remote: Some("origin".to_owned()),
        }
        .activity_target(),
        Some(ActivityTarget::new(
            ActivityTransfer::Fetch,
            Some("origin".to_owned()),
            None,
        ))
    );
    assert!(
        RepositoryCommandPlan::Pull {
            remote: Some("origin".to_owned()),
            branch: Some("refs/heads/main".to_owned()),
        }
        .execution_meta()
        .touches_working_copy
    );
    assert_eq!(
        RepositoryCommandPlan::Push {
            remote: "origin".to_owned(),
            branch: "feat".to_owned(),
            destination: "main".to_owned(),
        }
        .activity_target(),
        Some(ActivityTarget::new(
            ActivityTransfer::Push,
            Some("origin".to_owned()),
            Some("refs/heads/feat:refs/heads/main".to_owned()),
        ))
    );
    assert_eq!(
        RepositoryCommandPlan::PublishBranch {
            remote: "origin".to_owned(),
            branch: "feat".to_owned(),
            destination: "feat".to_owned(),
        }
        .activity_target(),
        Some(ActivityTarget::new(
            ActivityTransfer::Push,
            Some("origin".to_owned()),
            Some("refs/heads/feat:refs/heads/feat".to_owned()),
        ))
    );
    assert_eq!(
        RepositoryCommandPlan::PushRevision {
            remote: "origin".to_owned(),
        }
        .activity_target(),
        Some(ActivityTarget::push(Some("origin".to_owned()), None))
    );
    assert_eq!(
        RepositoryCommandPlan::PublishTag {
            remote: "origin".to_owned(),
        }
        .activity_target(),
        Some(ActivityTarget::push(Some("origin".to_owned()), None))
    );
    assert_eq!(
        RepositoryCommandPlan::DeleteTags { remote: None }.activity_target(),
        None
    );
    assert_eq!(
        RepositoryCommandPlan::DeleteTags {
            remote: Some("origin".to_owned()),
        }
        .activity_target(),
        Some(ActivityTarget::push(Some("origin".to_owned()), None))
    );
    assert_eq!(
        RepositoryCommandPlan::RenameRemoteBranch {
            remote: "origin".to_owned(),
        }
        .activity_target(),
        Some(ActivityTarget::push(Some("origin".to_owned()), None))
    );

    // 2. RepositoryEngineHandle 挂载、3 类增量事件发射与 close() 清理。
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    let events = Arc::new(Mutex::new(VecDeque::<RepositoryEngineEvent>::new()));
    let events_c = Arc::clone(&events);

    handle.subscribe(Arc::new(move |event| {
        events_c
            .lock()
            .expect("events lock poisoned")
            .push_back(event);
    }));

    handle.pull_requests.set_page(PullRequestDetailPage::Checks);
    handle.pull_requests.checks.clear_selected();

    // 验证 conversation.close() 保留选区与折叠状态但清 commits。
    let pr_id = PullRequestId {
        instance: HostingInstance::github(),
        project: "owner/repo".to_owned(),
        number: 1,
    };
    handle.pull_requests.conversation.set_selection(
        pr_id.clone(),
        HashSet::from([ConversationItemKey::Description]),
    );
    assert!(
        handle
            .pull_requests
            .conversation
            .toggle_collapsed_group(&pr_id, 86_400)
    );
    handle.pull_requests.conversation.close();

    assert!(
        handle
            .pull_requests
            .conversation
            .selection(&pr_id)
            .contains(&ConversationItemKey::Description)
    );
    assert!(
        handle
            .pull_requests
            .conversation
            .collapsed_groups(&pr_id)
            .contains(&86_400)
    );

    let captured: Vec<RepositoryEngineEvent> = events.lock().unwrap().iter().cloned().collect();
    assert!(
        captured
            .iter()
            .any(|ev| matches!(ev, RepositoryEngineEvent::PullRequestsUpdated { .. }))
    );
    assert!(
        captured
            .iter()
            .any(|ev| matches!(ev, RepositoryEngineEvent::PullRequestChecksUpdated { .. }))
    );
    assert!(captured.iter().any(|ev| matches!(
        ev,
        RepositoryEngineEvent::PullRequestConversationUpdated { .. }
    )));

    // 触发 handle.close() 验证联动清理。
    handle.pull_requests.begin_label_edit();
    handle.close();
    assert!(!handle.pull_requests.snapshot().is_editing_labels);
}

#[test]
fn detail_parallel_load_branch_requests_and_issues_cache() {
    runtime().block_on(async {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        repo.write_file("a.txt", b"base\n");
        repo.commit_all("Base commit");
        let base_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        git_output(&runner, &["checkout", "-b", "feat-detail"]).await;
        repo.write_file("b.txt", b"feat\n");
        repo.commit_all("Feature commit");
        let head_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let persistence = Arc::new(InMemoryPersistence::default());
        let clock = Arc::new(ManualPrClock::new(10_000.0));
        let engine = RepositoryPullRequestStateEngine::with_dependencies(
            persistence,
            Arc::clone(&clock) as Arc<dyn PrClock>,
            Arc::new(ManualPollSleeper::new()),
            None,
            None,
            None,
        );
        let sink = Arc::new(RecordingActivitySink::new());

        let base_c = base_oid.clone();
        let head_c = head_oid.clone();
        let issues_calls = Arc::new(AtomicUsize::new(0));
        let issues_calls_c = Arc::clone(&issues_calls);
        let branch_pages = Arc::new(Mutex::new(Vec::<i64>::new()));
        let branch_pages_c = Arc::clone(&branch_pages);

        let transport = MockHttpTransport::sync(move |request| {
            if request.url.contains("/pulls/12") && !request.url.contains("/comments") && !request.url.contains("/reviews") {
                let body = github_pr_json(
                    12,
                    "feat-detail",
                    &head_c,
                    &base_c,
                    Some(false),
                    Some("dirty"),
                );
                return Ok(json_response(&body, vec![]));
            }

            if request.url.contains("/issues/12/comments") {
                return Ok(json_response(
                    r#"[{"id": 501, "user": {"login": "bob"}, "body": "Hi", "created_at": "2026-06-01T12:00:00Z"}]"#,
                    vec![],
                ));
            }

            if request.url.contains("/issues/12/timeline") {
                return Ok(json_response("[]", vec![]));
            }

            if request.url.contains("/pulls/12/comments") {
                return Ok(json_response("[]", vec![]));
            }

            if request.url.contains("/issues?") {
                issues_calls_c.fetch_add(1, Ordering::SeqCst);
                return Ok(json_response(
                    r#"[{"number": 3, "title": "Fix crash"}]"#,
                    vec![],
                ));
            }

            if request.url.contains("/pulls?") {
                let page = url::Url::parse(&request.url)
                    .ok()
                    .and_then(|u| {
                        u.query_pairs()
                            .find(|(k, _)| k == "page")
                            .and_then(|(_, v)| v.parse::<i64>().ok())
                    })
                    .unwrap_or(1);
                branch_pages_c.lock().unwrap().push(page);

                let link = if page < 4 {
                    vec![(
                        "Link",
                        match page {
                            1 => r#"<https://api.github.com/repos/owner/repo/pulls?page=2>; rel="next""#,
                            2 => r#"<https://api.github.com/repos/owner/repo/pulls?page=3>; rel="next""#,
                            _ => r#"<https://api.github.com/repos/owner/repo/pulls?page=4>; rel="next""#,
                        },
                    )]
                } else {
                    vec![]
                };

                let body = format!(
                    "[{}]",
                    github_pr_json(
                        page,
                        &format!("br-{page}"),
                        &fake_sha(page as u8),
                        &base_c,
                        None,
                        None
                    )
                );
                return Ok(json_response(&body, link));
            }

            Ok(json_response("[]", vec![]))
        });

        let client = make_client(HostingService::GitHub, transport);
        let id = PullRequestId {
            instance: HostingInstance::github(),
            project: "owner/repo".to_owned(),
            number: 12,
        };

        // 1. 并行读取详情与讨论：合并记 1 条 LoadDetail Activity，打开比较并加载讨论提交，同步回写冲突状态。
        engine
            .execute_load_detail(
                id.clone(),
                Arc::clone(&client),
                Some(&runner),
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await
            .expect("detail load should succeed");

        let snap = engine.snapshot();
        assert_eq!(snap.detail_revision, 1);
        assert_eq!(snap.comments.len(), 1);
        assert!(!snap.needs_fetch);
        assert_eq!(
            snap.conflict_statuses.get(&id),
            Some(&PullRequestConflictStatus::Conflicts)
        );
        assert!(engine.comparison.is_active());
        assert_eq!(engine.conversation.commits().unwrap().len(), 1);
        assert_eq!(sink.records().len(), 1);

        // 2. 分支整理 PR 最多拉 3 页、合并 1 条 Activity、60 秒内缓存命中。
        engine
            .execute_load_branch_requests(
                "owner/repo",
                Arc::clone(&client),
                None,
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await;
        assert_eq!(*branch_pages.lock().unwrap(), vec![1, 2, 3]);
        assert_eq!(engine.snapshot().branch_requests.unwrap().len(), 3);
        assert_eq!(sink.records().len(), 2);

        clock.advance(59.0);
        engine
            .execute_load_branch_requests("owner/repo", Arc::clone(&client), None, None, &CancelToken::new())
            .await;
        assert_eq!(*branch_pages.lock().unwrap(), vec![1, 2, 3]);

        // 3. Issue 60 秒缓存：59s 命中、60s 过期重查。
        let issues1 = engine
            .execute_load_open_issues(
                "owner/repo",
                Arc::clone(&client),
                None,
                Some(Arc::clone(&sink) as Arc<dyn PrActivitySink>),
                &CancelToken::new(),
            )
            .await;
        assert_eq!(issues1.len(), 1);
        assert_eq!(issues_calls.load(Ordering::SeqCst), 1);

        clock.advance(59.0);
        let issues2 = engine
            .execute_load_open_issues("owner/repo", Arc::clone(&client), None, None, &CancelToken::new())
            .await;
        assert_eq!(issues2.len(), 1);
        assert_eq!(issues_calls.load(Ordering::SeqCst), 1);

        clock.advance(1.0);
        let _issues3 = engine
            .execute_load_open_issues("owner/repo", client, None, None, &CancelToken::new())
            .await;
        assert_eq!(issues_calls.load(Ordering::SeqCst), 2);
    });
}

/// 辅助函数：将测试事件列表编码为 `group_timeline_events_packed` / `build_timeline_packed` 事件段二进制。
fn encode_test_events_packed(out: &mut Vec<u8>, events: &[PullRequestEvent]) {
    out.extend_from_slice(&(events.len() as u32).to_le_bytes());

    for event in events {
        out.extend_from_slice(&event.created_at_epoch_secs.to_le_bytes());

        let (kind_tag, label_name) = match &event.kind {
            PullRequestEventKind::Labeled(label) => (1_u8, Some(label.name.as_bytes())),
            PullRequestEventKind::Unlabeled(label) => (2_u8, Some(label.name.as_bytes())),
            _ => (0_u8, None),
        };

        out.push(kind_tag);

        if kind_tag != 0 {
            match &event.actor {
                Some(actor) => {
                    let bytes = actor.username.as_bytes();
                    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                    out.extend_from_slice(bytes);
                }

                None => {
                    out.extend_from_slice(&u32::MAX.to_le_bytes());
                }
            }

            let name_bytes = label_name.unwrap_or(&[]);
            out.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(name_bytes);
        }
    }
}

/// 辅助函数：从小端字节切片按游标读取单个 `u32`。
fn test_read_u32(bytes: &[u8], offset: &mut usize) -> u32 {
    let value = u32::from_le_bytes(bytes[*offset..*offset + 4].try_into().unwrap());
    *offset += 4;
    value
}

/// 辅助函数：从小端字节切片按游标读取单个 `f64`。
fn test_read_f64(bytes: &[u8], offset: &mut usize) -> f64 {
    let value = f64::from_le_bytes(bytes[*offset..*offset + 8].try_into().unwrap());
    *offset += 8;
    value
}

/// 辅助函数：按 `group_timeline_events_packed` 协议解码单个事件组并回拼为完整结构体。
fn decode_test_event_group(
    bytes: &[u8],
    offset: &mut usize,
    events: &[PullRequestEvent],
) -> super::pull_requests::PullRequestTimelineEventGroup {
    let first_idx = test_read_u32(bytes, offset) as usize;
    let event_count = test_read_u32(bytes, offset) as usize;
    let mut group_events = Vec::with_capacity(event_count);

    for _ in 0..event_count {
        let idx = test_read_u32(bytes, offset) as usize;
        group_events.push(events[idx].clone());
    }

    let added_count = test_read_u32(bytes, offset) as usize;
    let mut added_labels = Vec::with_capacity(added_count);

    for _ in 0..added_count {
        let idx = test_read_u32(bytes, offset) as usize;

        if let PullRequestEventKind::Labeled(label) = &events[idx].kind {
            added_labels.push(label.clone());
        }
    }

    let removed_count = test_read_u32(bytes, offset) as usize;
    let mut removed_labels = Vec::with_capacity(removed_count);

    for _ in 0..removed_count {
        let idx = test_read_u32(bytes, offset) as usize;

        if let PullRequestEventKind::Unlabeled(label) = &events[idx].kind {
            removed_labels.push(label.clone());
        }
    }

    let first = &events[first_idx];

    super::pull_requests::PullRequestTimelineEventGroup {
        id: first.id.clone(),
        actor: first.actor.clone(),
        created_at_epoch_secs: first.created_at_epoch_secs,
        events: group_events,
        added_labels,
        removed_labels,
    }
}

/// 辅助函数：向紧凑缓冲区写入 UTF-8 长度前缀字符串。
fn test_write_str(out: &mut Vec<u8>, value: &str) {
    let bytes = value.as_bytes();
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// 辅助函数：向紧凑缓冲区写入可选 UTF-8 长度前缀字符串（`u32::MAX` 表示 `None`）。
fn test_write_opt_str(out: &mut Vec<u8>, value: Option<&str>) {
    match value {
        Some(text) => test_write_str(out, text),
        None => out.extend_from_slice(&u32::MAX.to_le_bytes()),
    }
}

#[test]
fn packed_timeline_events_and_build_timeline_match_object_apis_exactly() {
    let alice = HostingUser {
        username: "Alice".to_owned(),
        name: Some("Alice".to_owned()),
        avatar_url: None,
    };
    let alice_lower = HostingUser {
        username: "alice".to_owned(),
        name: Some("alice".to_owned()),
        avatar_url: None,
    };
    let empty_user = HostingUser {
        username: String::new(),
        name: None,
        avatar_url: None,
    };
    let bug = PullRequestLabel {
        name: "bug".to_owned(),
        color: Some("d73a4a".to_owned()),
        description: String::new(),
    };
    let utf8_label = PullRequestLabel {
        name: "文档 🚀".to_owned(),
        color: Some("0075ca".to_owned()),
        description: "文档标签".to_owned(),
    };

    // 覆盖空输入、乱序输入、5.0 秒精确边界、大小写不敏感同操作者、None vs Some("")、UTF-8 标签去重与非标签隔断。
    let mut empty_events_buf = Vec::new();
    encode_test_events_packed(&mut empty_events_buf, &[]);
    let empty_out = group_timeline_events_packed(&empty_events_buf);
    assert_eq!(u32::from_le_bytes(empty_out[0..4].try_into().unwrap()), 0);
    assert!(group_timeline_events_packed(&[0xff, 0xff]).is_empty());

    let events = vec![
        PullRequestEvent {
            id: "e5".to_owned(),
            actor: Some(alice.clone()),
            created_at_epoch_secs: 105.001,
            kind: PullRequestEventKind::Labeled(bug.clone()),
        },
        PullRequestEvent {
            id: "e1".to_owned(),
            actor: Some(alice.clone()),
            created_at_epoch_secs: 100.0,
            kind: PullRequestEventKind::Labeled(utf8_label.clone()),
        },
        PullRequestEvent {
            id: "e2".to_owned(),
            actor: Some(alice_lower.clone()),
            created_at_epoch_secs: 103.0,
            kind: PullRequestEventKind::Labeled(utf8_label.clone()),
        },
        PullRequestEvent {
            id: "e3".to_owned(),
            actor: Some(alice_lower),
            created_at_epoch_secs: 105.0,
            kind: PullRequestEventKind::Unlabeled(bug.clone()),
        },
        PullRequestEvent {
            id: "e4".to_owned(),
            actor: Some(alice.clone()),
            created_at_epoch_secs: 105.0,
            kind: PullRequestEventKind::Closed,
        },
        PullRequestEvent {
            id: "e6".to_owned(),
            actor: None,
            created_at_epoch_secs: 200.0,
            kind: PullRequestEventKind::Labeled(bug.clone()),
        },
        PullRequestEvent {
            id: "e7".to_owned(),
            actor: None,
            created_at_epoch_secs: 202.0,
            kind: PullRequestEventKind::Unlabeled(utf8_label.clone()),
        },
        PullRequestEvent {
            id: "e8".to_owned(),
            actor: Some(empty_user),
            created_at_epoch_secs: 203.0,
            kind: PullRequestEventKind::Labeled(bug),
        },
    ];

    let expected_groups = group_timeline_events(&events);
    let mut packed_events_in = Vec::new();
    encode_test_events_packed(&mut packed_events_in, &events);
    let packed_events_out = group_timeline_events_packed(&packed_events_in);

    let mut offset = 0;
    let group_count = test_read_u32(&packed_events_out, &mut offset) as usize;
    let mut actual_groups = Vec::with_capacity(group_count);

    for _ in 0..group_count {
        actual_groups.push(decode_test_event_group(
            &packed_events_out,
            &mut offset,
            &events,
        ));
    }

    assert_eq!(offset, packed_events_out.len());
    assert_eq!(actual_groups, expected_groups);

    // 验证 build_timeline_packed 与 build_timeline（含同秒逆拓扑提交、空线程与精确并列时间戳）。
    let comments = vec![
        PullRequestComment {
            id: 1,
            author: alice.clone(),
            body: "first".to_owned(),
            created_at_epoch_secs: 98.0,
            updated_at_epoch_secs: None,
            is_review_comment: false,
            discussion_id: None,
        },
        PullRequestComment {
            id: 2,
            author: alice.clone(),
            body: "tie".to_owned(),
            created_at_epoch_secs: 100.0,
            updated_at_epoch_secs: None,
            is_review_comment: false,
            discussion_id: None,
        },
    ];

    let review_threads = vec![
        PullRequestReviewThread {
            id: "empty-thread".to_owned(),
            location: PullRequestCodeLocation {
                path: "a.rs".to_owned(),
                original_path: None,
                start_line: None,
                end_line: None,
                side: PullRequestDiffSide::Right,
                start_side: None,
                diff_hunk: String::new(),
                is_outdated: false,
                is_file_level: true,
            },
            is_resolved: false,
            comments: Vec::new(),
        },
        PullRequestReviewThread {
            id: "normal-thread".to_owned(),
            location: PullRequestCodeLocation {
                path: "b.rs".to_owned(),
                original_path: None,
                start_line: None,
                end_line: Some(12),
                side: PullRequestDiffSide::Right,
                start_side: None,
                diff_hunk: String::new(),
                is_outdated: false,
                is_file_level: false,
            },
            is_resolved: false,
            comments: vec![comments[1].clone()],
        },
    ];

    let make_commit = |id: &str, ts: i64| HistoryCommit {
        id: id.to_owned(),
        tree: fake_sha(9),
        parents: Vec::new(),
        author: "Alice".to_owned(),
        author_email: "alice@example.com".to_owned(),
        author_timestamp: ts,
        committer: "Alice".to_owned(),
        committer_email: "alice@example.com".to_owned(),
        commit_timestamp: ts,
        message: format!("commit {id}"),
    };

    // 输入按拓扑序从新到旧，c2 与 c1 同秒，归并后父提交 c1 必须排在 c2 前面。
    let commits = vec![
        make_commit("c3", 86_500),
        make_commit("c2", 100),
        make_commit("c1", 100),
    ];
    let day_starts = vec![86_400.0, 0.0, 0.0];

    let expected_timeline =
        build_timeline(&comments, &events, &review_threads, &commits, &day_starts);

    let mut timeline_in = Vec::new();
    timeline_in.extend_from_slice(&(comments.len() as u32).to_le_bytes());

    for comment in &comments {
        timeline_in.extend_from_slice(&comment.created_at_epoch_secs.to_le_bytes());
    }

    encode_test_events_packed(&mut timeline_in, &events);
    timeline_in.extend_from_slice(&(review_threads.len() as u32).to_le_bytes());

    for thread in &review_threads {
        let ts = thread
            .comments
            .first()
            .map_or(f64::NEG_INFINITY, |c| c.created_at_epoch_secs);
        timeline_in.extend_from_slice(&ts.to_le_bytes());
    }

    timeline_in.extend_from_slice(&(commits.len() as u32).to_le_bytes());

    for (commit, &day_start) in commits.iter().zip(day_starts.iter()) {
        timeline_in.extend_from_slice(&(commit.commit_timestamp as f64).to_le_bytes());
        timeline_in.extend_from_slice(&day_start.to_le_bytes());
    }

    let timeline_out = build_timeline_packed(&timeline_in);
    let mut t_off = 0;
    let item_count = test_read_u32(&timeline_out, &mut t_off) as usize;
    let mut actual_timeline = Vec::with_capacity(item_count);

    for _ in 0..item_count {
        let tag = timeline_out[t_off];
        t_off += 1;

        match tag {
            0 => {
                let idx = test_read_u32(&timeline_out, &mut t_off) as usize;
                actual_timeline.push(PullRequestTimelineEntry::Comment(comments[idx].clone()));
            }

            1 => {
                let group = decode_test_event_group(&timeline_out, &mut t_off, &events);
                actual_timeline.push(PullRequestTimelineEntry::Event(group));
            }

            2 => {
                let idx = test_read_u32(&timeline_out, &mut t_off) as usize;
                actual_timeline.push(PullRequestTimelineEntry::ReviewThread(
                    review_threads[idx].clone(),
                ));
            }

            3 => {
                let day_secs = test_read_f64(&timeline_out, &mut t_off);
                let date_secs = test_read_f64(&timeline_out, &mut t_off);
                let count = test_read_u32(&timeline_out, &mut t_off) as usize;
                let mut group_commits = Vec::with_capacity(count);

                for _ in 0..count {
                    let idx = test_read_u32(&timeline_out, &mut t_off) as usize;
                    group_commits.push(commits[idx].clone());
                }

                actual_timeline.push(PullRequestTimelineEntry::CommitGroup(
                    super::pull_requests::PullRequestCommitGroup {
                        day_epoch_secs: day_secs,
                        date_epoch_secs: date_secs,
                        commits: group_commits,
                    },
                ));
            }

            other => panic!("unexpected timeline tag: {other}"),
        }
    }

    assert_eq!(t_off, timeline_out.len());
    assert_eq!(actual_timeline, expected_timeline);
}

#[test]
fn packed_review_counts_matching_and_hunk_anchoring_match_object_apis_exactly() {
    let author = HostingUser {
        username: "bob".to_owned(),
        name: None,
        avatar_url: None,
    };
    let make_comment = |id: i64| PullRequestComment {
        id,
        author: author.clone(),
        body: "nit".to_owned(),
        created_at_epoch_secs: id as f64,
        updated_at_epoch_secs: None,
        is_review_comment: true,
        discussion_id: None,
    };
    let make_thread = |id: &str,
                       path: &str,
                       original_path: Option<&str>,
                       start_line: Option<i64>,
                       end_line: Option<i64>,
                       side: PullRequestDiffSide,
                       is_file_level: bool,
                       is_outdated: bool,
                       comment_count: usize| {
        PullRequestReviewThread {
            id: id.to_owned(),
            location: PullRequestCodeLocation {
                path: path.to_owned(),
                original_path: original_path.map(str::to_owned),
                start_line,
                end_line,
                side,
                start_side: None,
                diff_hunk: String::new(),
                is_outdated,
                is_file_level,
            },
            is_resolved: false,
            comments: (0..comment_count).map(|i| make_comment(i as i64)).collect(),
        }
    };

    let files = vec![
        ReviewFileRef {
            path: "文档/新名字.swift".to_owned(),
            original_path: Some("文档/旧名字.swift".to_owned()),
        },
        ReviewFileRef {
            path: "Sources/Clean.swift".to_owned(),
            original_path: None,
        },
        ReviewFileRef {
            path: "Sources/App.swift".to_owned(),
            original_path: None,
        },
    ];

    let threads = vec![
        // 同时匹配新路径和旧路径（必须只计数一次）。
        make_thread(
            "t-both",
            "文档/新名字.swift",
            Some("文档/旧名字.swift"),
            Some(10),
            Some(12),
            PullRequestDiffSide::Right,
            false,
            false,
            2,
        ),
        // 线程路径落在文件重命名前的旧路径。
        make_thread(
            "t-old",
            "文档/旧名字.swift",
            None,
            None,
            Some(5),
            PullRequestDiffSide::Left,
            false,
            false,
            3,
        ),
        // 文件级线程。
        make_thread(
            "t-file",
            "文档/新名字.swift",
            None,
            None,
            None,
            PullRequestDiffSide::Right,
            true,
            false,
            1,
        ),
        // 过时线程。
        make_thread(
            "t-outdated",
            "文档/新名字.swift",
            None,
            None,
            Some(11),
            PullRequestDiffSide::Right,
            false,
            true,
            1,
        ),
        // 反向起止多行线程且跨多个 hunk。
        make_thread(
            "t-multi",
            "文档/新名字.swift",
            None,
            Some(42),
            Some(11),
            PullRequestDiffSide::Right,
            false,
            false,
            1,
        ),
        // 另一文件的线程。
        make_thread(
            "t-app",
            "Sources/App.swift",
            None,
            None,
            Some(8),
            PullRequestDiffSide::Right,
            false,
            false,
            4,
        ),
    ];

    // 1. 验证 file_review_comment_counts_packed 与 file_review_comment_counts 等价。
    let expected_counts = file_review_comment_counts(&files, &threads);
    let mut counts_in = Vec::new();
    counts_in.extend_from_slice(&(files.len() as u32).to_le_bytes());

    for file in &files {
        test_write_str(&mut counts_in, &file.path);
        test_write_opt_str(&mut counts_in, file.original_path.as_deref());
    }

    counts_in.extend_from_slice(&(threads.len() as u32).to_le_bytes());

    for thread in &threads {
        test_write_str(&mut counts_in, &thread.location.path);
        test_write_opt_str(&mut counts_in, thread.location.original_path.as_deref());
        counts_in.extend_from_slice(&(thread.comments.len() as u32).to_le_bytes());
    }

    let packed_counts = file_review_comment_counts_packed(&counts_in);
    assert_eq!(packed_counts.len(), files.len());

    let mut actual_counts = HashMap::new();

    for (file, &count) in files.iter().zip(packed_counts.iter()) {
        if count > 0 {
            actual_counts.insert(file.path.clone(), count as usize);
        }
    }

    assert_eq!(actual_counts, expected_counts);

    // 2. 验证 matching_thread_indices_packed 与 matching_threads_for_file 等价。
    for file in &files {
        let expected =
            matching_threads_for_file(&file.path, file.original_path.as_deref(), &threads);
        let mut match_in = Vec::new();
        test_write_str(&mut match_in, &file.path);
        test_write_opt_str(&mut match_in, file.original_path.as_deref());
        match_in.extend_from_slice(&(threads.len() as u32).to_le_bytes());

        for thread in &threads {
            test_write_str(&mut match_in, &thread.location.path);
            test_write_opt_str(&mut match_in, thread.location.original_path.as_deref());
        }

        let indices = matching_thread_indices_packed(&match_in);
        let actual: Vec<PullRequestReviewThread> = indices
            .into_iter()
            .map(|idx| threads[idx as usize].clone())
            .collect();
        assert_eq!(actual, expected);
    }

    // 3. 验证 anchor_thread_indices_packed 与 anchor_threads_to_hunks 在单栏 / 双栏 / 空块下完全等价。
    let hunks = vec![
        DiffHunkAnchorInput {
            hunk_id: 10,
            lines: vec![
                DiffHunkLineNumber {
                    old_number: Some(5),
                    new_number: None,
                },
                DiffHunkLineNumber {
                    old_number: Some(6),
                    new_number: Some(11),
                },
            ],
        },
        DiffHunkAnchorInput {
            hunk_id: 20,
            lines: vec![DiffHunkLineNumber {
                old_number: Some(39),
                new_number: Some(40),
            }],
        },
    ];

    let file_threads =
        matching_threads_for_file(&files[0].path, files[0].original_path.as_deref(), &threads);

    for &(is_unified, use_empty_hunks, use_empty_threads) in &[
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let test_hunks: &[DiffHunkAnchorInput] = if use_empty_hunks { &[] } else { &hunks };
        let test_threads: &[PullRequestReviewThread] = if use_empty_threads {
            &[]
        } else {
            &file_threads
        };
        let expected = anchor_threads_to_hunks(test_hunks, test_threads, is_unified);

        let mut anchor_in = Vec::new();
        anchor_in.push(u8::from(is_unified));
        anchor_in.extend_from_slice(&(test_threads.len() as u32).to_le_bytes());

        for thread in test_threads {
            let loc = &thread.location;
            let start = loc.start_line.unwrap_or(0) as i32;
            let end = loc.end_line.unwrap_or(0) as i32;
            let mut flags = 0_u8;

            if loc.start_line.is_some() {
                flags |= 1 << 0;
            }
            if loc.end_line.is_some() {
                flags |= 1 << 1;
            }
            if loc.side == PullRequestDiffSide::Right {
                flags |= 1 << 2;
            }
            if loc.is_file_level {
                flags |= 1 << 3;
            }
            if loc.is_outdated {
                flags |= 1 << 4;
            }

            anchor_in.extend_from_slice(&start.to_le_bytes());
            anchor_in.extend_from_slice(&end.to_le_bytes());
            anchor_in.push(flags);
        }

        anchor_in.extend_from_slice(&(test_hunks.len() as u32).to_le_bytes());

        for hunk in test_hunks {
            let old_nums: Vec<i32> = hunk
                .lines
                .iter()
                .filter_map(|line| line.old_number.map(|n| n as i32))
                .collect();
            let new_nums: Vec<i32> = hunk
                .lines
                .iter()
                .filter_map(|line| line.new_number.map(|n| n as i32))
                .collect();

            anchor_in.extend_from_slice(&(old_nums.len() as u32).to_le_bytes());

            for n in old_nums {
                anchor_in.extend_from_slice(&n.to_le_bytes());
            }

            anchor_in.extend_from_slice(&(new_nums.len() as u32).to_le_bytes());

            for n in new_nums {
                anchor_in.extend_from_slice(&n.to_le_bytes());
            }
        }

        let anchor_out = anchor_thread_indices_packed(&anchor_in);
        let mut a_off = 0;
        let header_count = test_read_u32(&anchor_out, &mut a_off) as usize;
        let mut header_threads = Vec::with_capacity(header_count);

        for _ in 0..header_count {
            let idx = test_read_u32(&anchor_out, &mut a_off) as usize;
            header_threads.push(test_threads[idx].clone());
        }

        let out_hunk_count = test_read_u32(&anchor_out, &mut a_off) as usize;
        let mut hunk_threads = Vec::with_capacity(out_hunk_count);

        for hunk in test_hunks.iter().take(out_hunk_count) {
            let matched_count = test_read_u32(&anchor_out, &mut a_off) as usize;
            let mut matched = Vec::with_capacity(matched_count);

            for _ in 0..matched_count {
                let idx = test_read_u32(&anchor_out, &mut a_off) as usize;
                matched.push(test_threads[idx].clone());
            }

            hunk_threads.push(super::pull_requests::HunkAnchoredThreads {
                hunk_id: hunk.hunk_id,
                threads: matched,
            });
        }

        assert_eq!(a_off, anchor_out.len());
        assert_eq!(header_threads, expected.header_threads);
        assert_eq!(hunk_threads, expected.hunk_threads);
    }
}
