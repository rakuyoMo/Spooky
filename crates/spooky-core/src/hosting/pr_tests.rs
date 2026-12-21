//! Pull Request / Merge Request、标签、分支删除、CI/CD 检查与仓库 Git 操作单元测试。

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

use crate::git::command::{COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, global_git_options};
use crate::git::test_support::{
    TempGitRepo, build_isolated_git_environment, find_git_executable, strip_windows_verbatim_prefix,
};
use crate::git::{GitErrorKind, GitExecutionError, GitRunner, GitRuntime, LocalGitSettings};
use crate::runtime::CancelToken;

use super::client::HostingClient;
use super::error::HostingError;
use super::http::{HttpResponse, HttpTransport};
use super::iso8601::parse_iso8601_epoch_secs;
use super::pull_request_types::{
    PullRequest, PullRequestBranch, PullRequestCheck, PullRequestCheckState, PullRequestDraft,
    PullRequestId, PullRequestLabel, PullRequestMergeBlock, PullRequestMergeMethod,
    PullRequestMergeResult, PullRequestState, normalize_label_color,
};
use super::repo_pull_requests::{
    PullRequestRepositoryError, checkout, comparison_base, fetch_head, has_commit, head_reference,
};
use super::runtime::HostingRuntime;
use super::tests::{MockHttpTransport, json_response};
use super::types::{HostingInstance, HostingService, HostingUser};

/// 生成独立裸远端测试目录的自增计数器。
static PR_FIXTURE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 构造托管客户端与内存传输替身。
fn make_client(instance: HostingInstance, transport: Arc<MockHttpTransport>) -> HostingClient {
    let runtime = Arc::new(HostingRuntime::with_transport(
        transport as Arc<dyn HttpTransport>,
    ));

    HostingClient::with_static_token(instance, "secret-token", runtime)
}

/// 解析测试用 JSON 请求体为 `serde_json::Value`。
fn body_json(req: &super::http::HttpRequest) -> serde_json::Value {
    serde_json::from_slice(req.body.as_deref().unwrap_or_default()).expect("valid json body")
}

/// 构造测试用的通用 `PullRequest`。
fn sample_pr(instance: HostingInstance, project: &str, fork: bool) -> PullRequest {
    let ts = parse_iso8601_epoch_secs("2026-10-01T00:00:00Z").expect("ts");

    PullRequest {
        id: PullRequestId {
            instance,
            project: project.to_owned(),
            number: 7,
        },
        title: "t".to_owned(),
        body: String::new(),
        state: PullRequestState::Open,
        is_draft: false,
        author: HostingUser {
            username: "alice".to_owned(),
            name: None,
            avatar_url: None,
        },
        created_at_epoch_secs: ts,
        updated_at_epoch_secs: ts,
        source: PullRequestBranch {
            project: Some(if fork {
                "alice/r".to_owned()
            } else {
                project.to_owned()
            }),
            branch: "feature/x".to_owned(),
            sha: "aaa".to_owned(),
        },
        target: PullRequestBranch {
            project: Some(project.to_owned()),
            branch: "main".to_owned(),
            sha: "bbb".to_owned(),
        },
        assignees: Vec::new(),
        labels: Vec::new(),
        web_url: None,
        merge_base: None,
    }
}

/// 构造 GitHub PR 详情 JSON。
fn github_detail_json(mergeable: serde_json::Value, state: &str) -> String {
    json!({
        "number": 7,
        "title": "t",
        "body": "",
        "state": "open",
        "draft": false,
        "user": { "login": "alice" },
        "created_at": "2026-10-01T00:00:00Z",
        "updated_at": "2026-10-02T00:00:00Z",
        "merged_at": null,
        "head": { "ref": "feature/x", "sha": "aaa", "repo": { "full_name": "o/r" } },
        "base": { "ref": "main", "sha": "bbb", "repo": { "full_name": "o/r" } },
        "mergeable": mergeable,
        "mergeable_state": state
    })
    .to_string()
}

/// 构造旧版 GitLab MR JSON，支持按字段覆盖或删除。
fn legacy_gitlab_mr(
    overrides: serde_json::Map<String, serde_json::Value>,
    removing: &[&str],
) -> serde_json::Value {
    let mut map = json!({
        "iid": 3,
        "title": "t",
        "description": "d",
        "state": "opened",
        "work_in_progress": false,
        "author": { "username": "alice" },
        "created_at": "2026-10-01T00:00:00.000Z",
        "updated_at": "2026-10-02T00:00:00.000Z",
        "source_branch": "feature",
        "target_branch": "main",
        "source_project_id": 1,
        "target_project_id": 1,
        "sha": "aaa",
        "merge_status": "can_be_merged",
        "user": { "can_merge": true },
        "squash": false,
        "assignees": []
    });

    let obj = map.as_object_mut().expect("object");

    for (key, value) in overrides {
        obj.insert(key, value);
    }

    for key in removing {
        obj.remove(*key);
    }

    map
}

/// 按给定 GitLab MR、项目设置与审批响应执行 `merge_options`。
async fn run_gitlab_merge_options(
    mr_json: serde_json::Value,
    project_json: serde_json::Value,
    approvals_reply: (u16, &str),
) -> (
    super::pull_request_types::PullRequestMergeOptions,
    Vec<String>,
) {
    let mr_str = mr_json.to_string();
    let project_str = project_json.to_string();
    let approvals_status = approvals_reply.0;
    let approvals_body = approvals_reply.1.to_owned();

    let transport = MockHttpTransport::with_handler(move |req| {
        if req.url.contains("/approvals") {
            Ok(json_response(approvals_status, Vec::new(), &approvals_body))
        } else if req.url.ends_with("/projects") || req.url.contains("/projects?") {
            Ok(json_response(200, Vec::new(), "[]"))
        } else if req.url.contains("/merge_requests/3") {
            Ok(json_response(200, Vec::new(), &mr_str))
        } else {
            Ok(json_response(200, Vec::new(), &project_str))
        }
    });

    let client = make_client(HostingInstance::gitlab_com(), Arc::clone(&transport));
    let mut pr = sample_pr(HostingInstance::gitlab_com(), "group/project", false);
    pr.id.number = 3;

    let options = client
        .merge_options(&pr, CancelToken::new())
        .await
        .expect("gitlab merge options");

    let urls = transport
        .sent_requests()
        .into_iter()
        .map(|req| req.url)
        .collect();

    (options, urls)
}

#[test]
fn label_color_normalization_and_check_state_priority() {
    assert_eq!(normalize_label_color("#F00").as_deref(), Some("ff0000"));
    assert_eq!(normalize_label_color("D73A4A").as_deref(), Some("d73a4a"));
    assert_eq!(normalize_label_color("red"), None);
    assert_eq!(normalize_label_color("#12345"), None);

    assert_eq!(
        PullRequestLabel::new("bug", Some("#ABC"), "desc"),
        PullRequestLabel {
            name: "bug".to_owned(),
            color: Some("aabbcc".to_owned()),
            description: "desc".to_owned(),
        }
    );

    assert_eq!(
        PullRequestCheckState::overall([
            PullRequestCheckState::Success,
            PullRequestCheckState::Running,
            PullRequestCheckState::Cancelled,
        ]),
        Some(PullRequestCheckState::Cancelled)
    );
    assert_eq!(
        PullRequestCheckState::overall([
            PullRequestCheckState::Skipped,
            PullRequestCheckState::Success,
            PullRequestCheckState::Neutral,
        ]),
        Some(PullRequestCheckState::Success)
    );
    assert_eq!(
        PullRequestCheckState::overall([
            PullRequestCheckState::Pending,
            PullRequestCheckState::Running,
        ]),
        Some(PullRequestCheckState::Running)
    );
    assert_eq!(PullRequestCheckState::overall([]), None);

    assert_eq!(
        PullRequestCheckState::from_gitlab_status("canceling"),
        PullRequestCheckState::Cancelled
    );
    assert_eq!(
        PullRequestCheckState::from_gitlab_status("waiting_for_resource"),
        PullRequestCheckState::Pending
    );
    assert_eq!(
        PullRequestCheckState::from_github_run("completed", Some("timed_out")),
        PullRequestCheckState::Failure
    );
    assert_eq!(
        PullRequestCheckState::from_github_run("completed", Some("stale")),
        PullRequestCheckState::Neutral
    );
}

#[test]
fn github_pull_requests_crud_comments_merge_and_labels() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    rt.block_on(async {
        let list_body = json!([{
            "number": 7,
            "title": "修复",
            "body": null,
            "state": "open",
            "draft": true,
            "user": { "login": "alice", "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4" },
            "created_at": "2026-10-01T00:00:00Z",
            "updated_at": "2026-10-02T00:00:00Z",
            "merged_at": null,
            "html_url": "https://github.com/o/r/pull/7",
            "assignees": [{ "login": "bob" }],
            "labels": [
                { "name": "bug", "color": "D73A4A", "description": "出错了" },
                { "name": "help wanted", "color": "008672", "description": null }
            ],
            "head": { "ref": "fix/登录", "sha": "aaa", "repo": { "full_name": "alice/r" } },
            "base": { "ref": "main", "sha": "bbb", "repo": { "full_name": "o/r" } }
        }])
        .to_string();

        let link = r#"<https://api.github.com/repos/o/r/pulls?page=1>; rel="prev", <https://api.github.com/repos/o/r/pulls?per_page=50&page=3>; rel="next""#;
        let transport = MockHttpTransport::with_handler(move |_| {
            Ok(json_response(200, vec![("Link", link)], &list_body))
        });
        let client = make_client(HostingInstance::github(), Arc::clone(&transport));

        // 1. 列表与分页。
        let page = client
            .pull_requests("o/r", 1, false, CancelToken::new())
            .await
            .expect("gh list");
        assert_eq!(page.next_page, Some(3));
        assert_eq!(page.items.len(), 1);
        let first = &page.items[0];
        assert!(first.is_draft && first.is_from_fork());
        assert_eq!(first.state, PullRequestState::Open);
        assert_eq!(first.body, "");
        assert_eq!(
            first.labels,
            vec![
                PullRequestLabel::new("bug", Some("d73a4a"), "出错了"),
                PullRequestLabel::new("help wanted", Some("008672"), ""),
            ]
        );
        assert_eq!(
            transport.sent_requests()[0].url,
            "https://api.github.com/repos/o/r/pulls?state=open&per_page=50&page=1"
        );

        // 2. 详情（含 merged 状态识别）与创建（同仓 vs Fork）。
        let merged_detail = json!({
            "number": 7,
            "title": "t",
            "body": "b",
            "state": "closed",
            "draft": false,
            "user": null,
            "created_at": "2026-10-01T00:00:00Z",
            "updated_at": "2026-10-02T00:00:00Z",
            "merged_at": "2026-10-03T00:00:00Z",
            "head": { "ref": "f", "sha": "aaa", "repo": null },
            "base": { "ref": "main", "sha": "bbb", "repo": { "full_name": "o/r" } }
        })
        .to_string();
        transport.reset(move |_| Ok(json_response(200, Vec::new(), &merged_detail)));

        let pr_id = PullRequestId {
            instance: HostingInstance::github(),
            project: "o/r".to_owned(),
            number: 7,
        };
        let detail = client
            .pull_request(&pr_id, CancelToken::new())
            .await
            .expect("gh detail");
        assert_eq!(detail.state, PullRequestState::Merged);
        assert!(detail.is_from_fork());
        assert_eq!(detail.author.username, "");

        let created_json = github_detail_json(serde_json::Value::Null, "unknown");
        transport.reset(move |_| Ok(json_response(201, Vec::new(), &created_json)));

        let fork_draft = PullRequestDraft {
            source_project: "alice/r".to_owned(),
            source_branch: "feature/x".to_owned(),
            target_project: "o/r".to_owned(),
            target_branch: "main".to_owned(),
            title: "标题".to_owned(),
            body: "描述".to_owned(),
        };
        client
            .create_pull_request(&fork_draft, CancelToken::new())
            .await
            .expect("create fork pr");
        assert_eq!(
            body_json(&transport.sent_requests()[0]),
            json!({ "title": "标题", "body": "描述", "head": "alice:feature/x", "base": "main" })
        );

        let same_draft = PullRequestDraft {
            source_project: "o/r".to_owned(),
            ..fork_draft
        };
        transport.reset(move |_| Ok(json_response(201, Vec::new(), &github_detail_json(json!(true), "clean"))));
        client
            .create_pull_request(&same_draft, CancelToken::new())
            .await
            .expect("create same-repo pr");
        assert_eq!(
            body_json(&transport.sent_requests()[0]),
            json!({ "title": "标题", "body": "描述", "head": "feature/x", "base": "main" })
        );

        // 3. 更新、单项更新、关闭、评论 CRUD 与不支持回复。
        transport.reset(|req| {
            let status = if req.method == "DELETE" { 204 } else { 200 };
            Ok(json_response(status, Vec::new(), "{}"))
        });

        client
            .update_pull_request(&pr_id, "新标题", "新描述", "dev", CancelToken::new())
            .await
            .expect("update pr");
        client
            .update_title("仅标题", &pr_id, CancelToken::new())
            .await
            .expect("update title");
        client
            .update_description("仅描述", &pr_id, CancelToken::new())
            .await
            .expect("update desc");
        client
            .close_pull_request(&pr_id, CancelToken::new())
            .await
            .expect("close pr");
        client
            .add_comment("评论", &pr_id, CancelToken::new())
            .await
            .expect("add comment");
        client
            .edit_comment(5, "改过", &pr_id, CancelToken::new())
            .await
            .expect("edit comment");
        client
            .delete_comment(5, &pr_id, CancelToken::new())
            .await
            .expect("delete comment");

        let sent = transport.sent_requests();
        assert_eq!(sent.len(), 7);
        assert_eq!(body_json(&sent[0]), json!({ "title": "新标题", "body": "新描述", "base": "dev" }));
        assert_eq!(body_json(&sent[1]), json!({ "title": "仅标题" }));
        assert_eq!(body_json(&sent[2]), json!({ "body": "仅描述" }));
        assert_eq!(body_json(&sent[3]), json!({ "state": "closed" }));
        assert_eq!(body_json(&sent[4]), json!({ "body": "评论" }));
        assert_eq!(
            sent[5].url,
            "https://api.github.com/repos/o/r/issues/comments/5"
        );
        assert_eq!(sent[6].method, "DELETE");

        transport.reset(|_| Ok(json_response(200, Vec::new(), "{}")));
        let reply_err = client
            .reply_to_comment(5, "回复", &pr_id, CancelToken::new())
            .await
            .expect_err("github does not support replies");
        assert!(matches!(reply_err, HostingError::Incompatible(_)));
        assert_eq!(transport.request_count(), 0);

        // 4. 评论读取（null body / null user）。
        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"[{"id":1,"body":"ok","user":{"login":"bob","avatar_url":"https://a/b.png"},"created_at":"2026-10-03T00:00:00Z","updated_at":"2026-10-04T00:00:00Z"},{"id":2,"body":null,"user":null,"created_at":"2026-10-05T00:00:00Z"}]"#,
            ))
        });
        let comments = client
            .comments(&pr_id, CancelToken::new())
            .await
            .expect("gh comments");
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].author.username, "bob");
        assert_eq!(comments[1].author.username, "");
        assert_eq!(comments[1].body, "");

        // 5. 合并选项、合并与同仓库删分支、分支删除检查。
        let pr = sample_pr(HostingInstance::github(), "o/r", false);
        transport.reset(|req| {
            if req.url.ends_with("/repos/o/r") {
                Ok(json_response(
                    200,
                    Vec::new(),
                    r#"{"allow_rebase_merge":false,"delete_branch_on_merge":true,"permissions":{"push":true}}"#,
                ))
            } else {
                Ok(json_response(
                    200,
                    Vec::new(),
                    &github_detail_json(json!(false), "dirty"),
                ))
            }
        });
        let options = client
            .merge_options(&pr, CancelToken::new())
            .await
            .expect("gh merge options");
        assert_eq!(
            options.methods,
            vec![PullRequestMergeMethod::Merge, PullRequestMergeMethod::Squash]
        );
        assert!(options.deletes_source_branch_by_default && options.can_delete_source_branch);
        assert_eq!(options.block, Some(PullRequestMergeBlock::Conflicts));

        transport.reset(|req| {
            if req.method == "PUT" {
                Ok(json_response(
                    200,
                    Vec::new(),
                    r#"{"sha":"ccc","merged":true,"message":"Pull Request successfully merged"}"#,
                ))
            } else {
                Ok(json_response(204, Vec::new(), ""))
            }
        });
        let merged = client
            .merge(&pr, PullRequestMergeMethod::Squash, true, CancelToken::new())
            .await
            .expect("gh merge");
        assert_eq!(
            merged,
            PullRequestMergeResult {
                sha: Some("ccc".to_owned()),
                message: "Pull Request successfully merged".to_owned(),
            }
        );
        let merge_reqs = transport.sent_requests();
        assert_eq!(merge_reqs.len(), 2);
        assert_eq!(
            body_json(&merge_reqs[0]),
            json!({ "merge_method": "squash", "sha": "aaa" })
        );
        assert_eq!(
            merge_reqs[1].url,
            "https://api.github.com/repos/o/r/git/refs/heads/feature/x"
        );

        // 分支删除权限规则。
        for (branch, push, protected, expected) in [
            ("feature/one", true, false, true),
            ("feature/one", false, false, false),
            ("feature/one", true, true, false),
            ("main", true, false, false),
        ] {
            let mut target_pr = sample_pr(HostingInstance::github(), "o/r", false);
            target_pr.source.branch = branch.to_owned();

            transport.reset(move |req| {
                let body = if req.url.contains("/branches/") {
                    format!(r#"{{"protected":{protected}}}"#)
                } else {
                    format!(r#"{{"default_branch":"main","permissions":{{"push":{push}}}}}"#)
                };

                Ok(json_response(200, Vec::new(), &body))
            });

            assert_eq!(
                client
                    .can_delete_source_branch(&target_pr, CancelToken::new())
                    .await
                    .expect("can delete"),
                expected
            );
        }

        // 6. 标签 CRUD。
        let label_link = r#"<https://api.github.com/repos/o/r/labels?per_page=100&page=2>; rel="next""#;
        transport.reset(move |req| {
            if req.url.ends_with("page=1") {
                Ok(json_response(
                    200,
                    vec![("Link", label_link)],
                    r#"[{"name":"bug","color":"d73a4a","description":"Broken"}]"#,
                ))
            } else {
                Ok(json_response(
                    200,
                    Vec::new(),
                    r#"[{"name":"help","color":"008672","description":null}]"#,
                ))
            }
        });
        let labels = client.labels("o/r", CancelToken::new()).await.expect("gh labels");
        assert_eq!(labels.len(), 2);

        transport.reset(|_| Ok(json_response(200, Vec::new(), "[]")));
        client
            .create_label("needs review", "fbca04", "o/r", CancelToken::new())
            .await
            .expect("create label");
        client
            .add_label("needs review", &pr_id, CancelToken::new())
            .await
            .expect("add label");
        client
            .remove_label("needs review/2", &pr_id, CancelToken::new())
            .await
            .expect("remove label");
        let label_reqs = transport.sent_requests();
        assert_eq!(
            body_json(&label_reqs[0]),
            json!({ "name": "needs review", "color": "fbca04" })
        );
        assert_eq!(
            body_json(&label_reqs[1]),
            json!({ "labels": ["needs review"] })
        );
        assert_eq!(
            label_reqs[2].url,
            "https://api.github.com/repos/o/r/issues/7/labels/needs%20review%2F2"
        );
    });
}

#[test]
fn gitlab_merge_requests_notes_replies_and_labels() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    rt.block_on(async {
        let instance = HostingInstance {
            service: HostingService::GitLab,
            web_url: "https://git.example.com/gitlab".to_owned(),
        };

        // 1. 列表（Fork 源项目去重、旧版 assignee 与 reopened、标签详情）。
        let mr3 = json!({
            "iid": 3,
            "title": "t",
            "description": "d",
            "state": "reopened",
            "draft": false,
            "author": { "username": "alice" },
            "created_at": "2026-10-01T00:00:00.000Z",
            "updated_at": "2026-10-02T00:00:00.000Z",
            "source_branch": "feature",
            "target_branch": "main",
            "source_project_id": 42,
            "target_project_id": 1,
            "sha": "aaa",
            "assignee": { "username": "bob", "name": "Bob 王", "avatar_url": "https://git.example.com/b.png" },
            "labels": [{ "id": 1, "name": "bug", "color": "#F00", "description": "出错了" }]
        });
        let mr4 = json!({
            "iid": 4,
            "title": "t2",
            "description": null,
            "state": "opened",
            "work_in_progress": true,
            "author": null,
            "created_at": "2026-10-01T00:00:00.000Z",
            "updated_at": "2026-10-02T00:00:00.000Z",
            "source_branch": "f2",
            "target_branch": "main",
            "source_project_id": 42,
            "target_project_id": 1,
            "sha": "bbb",
            "labels": ["legacy"]
        });
        let list_payload = serde_json::Value::Array(vec![mr3, mr4]).to_string();

        let transport = MockHttpTransport::with_handler(move |req| {
            if req.url.ends_with("/projects/42") {
                Ok(json_response(
                    200,
                    Vec::new(),
                    r#"{"id":42,"path_with_namespace":"alice/项目"}"#,
                ))
            } else {
                Ok(json_response(200, Vec::new(), &list_payload))
            }
        });

        let client = make_client(instance.clone(), Arc::clone(&transport));
        let page = client
            .pull_requests("group/子组/项目", 1, false, CancelToken::new())
            .await
            .expect("gl list");

        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].state, PullRequestState::Open);
        assert_eq!(page.items[0].assignees[0].name.as_deref(), Some("Bob 王"));
        assert_eq!(
            page.items[0].labels,
            vec![PullRequestLabel::new("bug", Some("ff0000"), "出错了")]
        );
        assert_eq!(page.items[1].labels, vec![PullRequestLabel::new("legacy", None, "")]);
        assert!(page.items.iter().all(|mr| mr.source.project.as_deref() == Some("alice/项目")));
        assert_eq!(transport.request_count(), 2);

        // 2. 详情二次读取带颜色标签。
        let single_mr = legacy_gitlab_mr(
            serde_json::Map::from_iter([("labels".to_owned(), json!(["bug"]))]),
            &[],
        )
        .to_string();
        let detailed_mr = legacy_gitlab_mr(
            serde_json::Map::from_iter([(
                "labels".to_owned(),
                json!([{ "id": 1, "name": "bug", "color": "#F00", "description": "d" }]),
            )]),
            &[],
        );
        let detailed_list = serde_json::Value::Array(vec![detailed_mr]).to_string();

        transport.reset(move |req| {
            if req.url.contains("/merge_requests?") {
                Ok(json_response(200, Vec::new(), &detailed_list))
            } else {
                Ok(json_response(200, Vec::new(), &single_mr))
            }
        });

        let gl_id = PullRequestId {
            instance: instance.clone(),
            project: "group/project".to_owned(),
            number: 3,
        };
        let detail = client
            .pull_request(&gl_id, CancelToken::new())
            .await
            .expect("gl detail");
        assert_eq!(
            detail.labels,
            vec![PullRequestLabel::new("bug", Some("ff0000"), "d")]
        );
        assert_eq!(transport.request_count(), 2);

        // 3. 评论过滤 system 与跨页排序。
        let page1 = r#"[{"id":5,"body":"c","created_at":"2026-10-03T00:00:00Z"},{"id":2,"body":"a","created_at":"2026-10-01T00:00:00Z"},{"id":99,"body":"sys","created_at":"2026-10-01T00:00:00Z","system":true}]"#;
        let page2 = r#"[{"id":4,"body":"b","created_at":"2026-10-02T00:00:00Z"},{"id":3,"body":"b","created_at":"2026-10-02T00:00:00Z"}]"#;
        let notes_link = r#"<https://git.example.com/gitlab/api/v4/projects/1/merge_requests/3/notes?page=2>; rel="next""#;

        transport.reset(move |req| {
            if req.url.contains("page=2") {
                Ok(json_response(200, Vec::new(), page2))
            } else {
                Ok(json_response(200, vec![("Link", notes_link)], page1))
            }
        });

        let notes = client
            .comments(&gl_id, CancelToken::new())
            .await
            .expect("gl notes");
        assert_eq!(
            notes.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![2, 3, 4, 5]
        );

        // 4. 跨页查找讨论并回复，找不到时返回 NotFound 且不发 POST。
        let disc1 = r#"[{"id":"aaa111","notes":[{"id":1}]}]"#;
        let disc2 = r#"[{"id":"bbb222","notes":[{"id":2},{"id":3}]}]"#;
        let disc_link = r#"<https://git.example.com/gitlab/api/v4/projects/group%2Fproject/merge_requests/3/discussions?page=2>; rel="next""#;

        transport.reset(move |req| {
            if req.method == "POST" {
                Ok(json_response(201, Vec::new(), "{}"))
            } else if req.url.contains("page=2") {
                Ok(json_response(200, Vec::new(), disc2))
            } else {
                Ok(json_response(200, vec![("Link", disc_link)], disc1))
            }
        });
        client
            .reply_to_comment(3, "回复", &gl_id, CancelToken::new())
            .await
            .expect("reply ok");
        let reply_reqs = transport.sent_requests();
        assert_eq!(reply_reqs.len(), 3);
        assert!(reply_reqs[2].url.ends_with("/discussions/bbb222/notes"));

        transport.reset(move |_| Ok(json_response(200, Vec::new(), disc1)));
        let missing = client
            .reply_to_comment(42, "回复", &gl_id, CancelToken::new())
            .await
            .expect_err("missing note");
        assert!(matches!(missing, HostingError::NotFound(_)));
        assert!(transport.sent_requests().iter().all(|r| r.method == "GET"));

        // 5. Fork 新建带上 target_project_id、标签新建带 `#` 与增删。
        let created_mr = legacy_gitlab_mr(serde_json::Map::new(), &[]).to_string();
        transport.reset(move |req| {
            if req.method == "GET" {
                Ok(json_response(200, Vec::new(), r#"{"id":99}"#))
            } else {
                Ok(json_response(201, Vec::new(), &created_mr))
            }
        });
        client
            .create_pull_request(
                &PullRequestDraft {
                    source_project: "alice/p".to_owned(),
                    source_branch: "feat".to_owned(),
                    target_project: "group/p".to_owned(),
                    target_branch: "main".to_owned(),
                    title: "T".to_owned(),
                    body: "B".to_owned(),
                },
                CancelToken::new(),
            )
            .await
            .expect("create fork mr");
        assert_eq!(
            body_json(&transport.sent_requests()[1]),
            json!({
                "source_branch": "feat",
                "target_branch": "main",
                "title": "T",
                "description": "B",
                "target_project_id": 99
            })
        );

        transport.reset(|_| Ok(json_response(200, Vec::new(), "{}")));
        client
            .create_label("needs review", "fbca04", "group/p", CancelToken::new())
            .await
            .expect("gl create label");
        client
            .add_label("needs review", &gl_id, CancelToken::new())
            .await
            .expect("gl add label");
        client
            .remove_label("bug", &gl_id, CancelToken::new())
            .await
            .expect("gl remove label");
        let gl_label_reqs = transport.sent_requests();
        assert_eq!(
            body_json(&gl_label_reqs[0]),
            json!({ "name": "needs review", "color": "#fbca04" })
        );
        assert_eq!(
            body_json(&gl_label_reqs[1]),
            json!({ "add_labels": "needs review" })
        );
        assert_eq!(
            body_json(&gl_label_reqs[2]),
            json!({ "remove_labels": "bug" })
        );
    });
}

#[test]
fn gitlab_merge_options_legacy_blocks_squash_clearing_failure_mapping_and_404_cache() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    rt.block_on(async {
        let discussions = json!({ "id": 1, "only_allow_merge_if_all_discussions_are_resolved": true });
        let pipelines = json!({ "id": 1, "only_allow_merge_if_pipeline_succeeds": true });
        let success = json!({ "status": "success" });
        let failed = json!({ "status": "failed" });
        let default_project = json!({ "id": 1 });

        let cases = [
            (json!({}), default_project.clone(), None),
            (
                json!({ "work_in_progress": true }),
                default_project.clone(),
                Some(PullRequestMergeBlock::Draft),
            ),
            (
                json!({ "merge_status": "unchecked" }),
                default_project.clone(),
                Some(PullRequestMergeBlock::Checking),
            ),
            (
                json!({ "merge_status": "cannot_be_merged_recheck" }),
                default_project.clone(),
                Some(PullRequestMergeBlock::Checking),
            ),
            (
                json!({ "has_conflicts": true }),
                default_project.clone(),
                Some(PullRequestMergeBlock::Conflicts),
            ),
            (
                json!({ "merge_status": "cannot_be_merged" }),
                default_project.clone(),
                Some(PullRequestMergeBlock::Conflicts),
            ),
            (
                json!({ "blocking_discussions_resolved": false }),
                discussions.clone(),
                Some(PullRequestMergeBlock::Policy("discussions_not_resolved".to_owned())),
            ),
            (
                json!({ "blocking_discussions_resolved": true }),
                discussions.clone(),
                None,
            ),
            (json!({}), discussions, None),
            (
                json!({ "head_pipeline": success, "pipeline": failed }),
                pipelines.clone(),
                None,
            ),
            (
                json!({ "head_pipeline": null, "pipeline": success }),
                pipelines.clone(),
                Some(PullRequestMergeBlock::Policy("ci_must_pass".to_owned())),
            ),
            (
                json!({ "pipeline": failed }),
                pipelines.clone(),
                Some(PullRequestMergeBlock::Policy("ci_must_pass".to_owned())),
            ),
            (
                json!({ "pipeline": null }),
                pipelines.clone(),
                Some(PullRequestMergeBlock::Policy("ci_must_pass".to_owned())),
            ),
            (json!({}), pipelines, None),
            (json!({ "pipeline": failed }), default_project.clone(), None),
            (
                json!({ "user": { "can_merge": false } }),
                default_project.clone(),
                Some(PullRequestMergeBlock::Permission),
            ),
            (json!({ "user": {} }), default_project.clone(), None),
        ];

        for (overrides, project, expected) in cases {
            let mr = legacy_gitlab_mr(overrides.as_object().cloned().unwrap_or_default(), &[]);
            let (options, _) =
                run_gitlab_merge_options(mr, project, (404, r#"{"error":"404 Not Found"}"#)).await;
            assert_eq!(options.block, expected);
        }

        // EE 审批与 CE `approved` 区分。
        for (approvals_body, expected) in [
            (
                r#"{"approvals_required":2,"approvals_left":1}"#,
                Some(PullRequestMergeBlock::Policy("not_approved".to_owned())),
            ),
            (r#"{"approvals_required":2,"approvals_left":0}"#, None),
            (r#"{"approved":false,"approved_by":[]}"#, None),
        ] {
            let (options, _) = run_gitlab_merge_options(
                legacy_gitlab_mr(serde_json::Map::new(), &[]),
                default_project.clone(),
                (200, approvals_body),
            )
            .await;
            assert_eq!(options.block, expected);
        }

        // `detailed_merge_status` = `broken_status` 判为冲突且不调用审批接口。
        let broken = legacy_gitlab_mr(
            serde_json::Map::from_iter([
                ("detailed_merge_status".to_owned(), json!("broken_status")),
                ("has_conflicts".to_owned(), json!(false)),
            ]),
            &[],
        );
        let (broken_opts, broken_urls) =
            run_gitlab_merge_options(broken, default_project, (404, "")).await;
        assert_eq!(broken_opts.block, Some(PullRequestMergeBlock::Conflicts));
        assert!(broken_urls.iter().all(|u| !u.ends_with("/approvals")));

        // `squash_option`: always / never / default_on / default_off / 缺失。
        let (always_opts, _) = run_gitlab_merge_options(
            legacy_gitlab_mr(
                serde_json::Map::from_iter([(
                    "detailed_merge_status".to_owned(),
                    json!("ci_must_pass"),
                )]),
                &[],
            ),
            json!({
                "id": 1,
                "merge_method": "ff",
                "squash_option": "always",
                "remove_source_branch_after_merge": true
            }),
            (404, ""),
        )
        .await;
        assert_eq!(always_opts.methods, vec![PullRequestMergeMethod::Squash]);
        assert!(always_opts.requires_squash && always_opts.squashes_by_default);
        assert_eq!(always_opts.project_merge_method.as_deref(), Some("ff"));
        assert!(always_opts.deletes_source_branch_by_default);

        let (old_opts, _) = run_gitlab_merge_options(
            legacy_gitlab_mr(serde_json::Map::new(), &["squash"]),
            json!({ "id": 1 }),
            (404, ""),
        )
        .await;
        assert!(!old_opts.allows_squash_option && !old_opts.squashes_by_default);
        assert_eq!(old_opts.project_merge_method.as_deref(), Some("merge"));

        let (default_on_opts, _) = run_gitlab_merge_options(
            legacy_gitlab_mr(serde_json::Map::new(), &[]),
            json!({ "id": 1, "squash_option": "default_on" }),
            (404, ""),
        )
        .await;
        assert!(default_on_opts.allows_squash_option && default_on_opts.squashes_by_default);

        // 合并：先清除已勾选的 squash、200 未合并、405/406/422 冲突、409 拒绝、401 探测用户区分。
        let squashed_mr = legacy_gitlab_mr(
            serde_json::Map::from_iter([("squash".to_owned(), json!(true))]),
            &[],
        )
        .to_string();
        let merged_mr = legacy_gitlab_mr(
            serde_json::Map::from_iter([
                ("state".to_owned(), json!("merged")),
                ("merge_commit_sha".to_owned(), json!("ccc")),
            ]),
            &[],
        )
        .to_string();

        let transport = MockHttpTransport::with_handler(move |req| {
            if req.url.ends_with("/merge") {
                Ok(json_response(200, Vec::new(), &merged_mr))
            } else {
                Ok(json_response(200, Vec::new(), &squashed_mr))
            }
        });
        let client = make_client(HostingInstance::gitlab_com(), Arc::clone(&transport));
        let mut pr = sample_pr(HostingInstance::gitlab_com(), "group/project", false);
        pr.id.number = 3;

        let merged = client
            .merge(&pr, PullRequestMergeMethod::Merge, true, CancelToken::new())
            .await
            .expect("gl merge without squash");
        assert_eq!(merged.sha.as_deref(), Some("ccc"));
        let sent = transport.sent_requests();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].method, "GET");
        assert_eq!(sent[1].method, "PUT");
        assert_eq!(body_json(&sent[1]), json!({ "squash": false }));
        assert_eq!(
            body_json(&sent[2]),
            json!({ "squash": false, "should_remove_source_branch": true, "sha": "aaa" })
        );

        let unmerged = legacy_gitlab_mr(
            serde_json::Map::from_iter([("merge_error".to_owned(), json!("Something went wrong"))]),
            &[],
        )
        .to_string();
        transport.reset(move |_| Ok(json_response(200, Vec::new(), &unmerged)));
        let err = client
            .merge(&pr, PullRequestMergeMethod::Squash, false, CancelToken::new())
            .await
            .expect_err("200 not merged");
        assert_eq!(
            err,
            HostingError::MergeFailed("Something went wrong".to_owned())
        );

        for status in [405_u16, 406, 422] {
            transport.reset(move |_| {
                Ok(json_response(
                    status,
                    Vec::new(),
                    r#"{"message":"Branch cannot be merged"}"#,
                ))
            });
            let err = client
                .merge(&pr, PullRequestMergeMethod::Squash, false, CancelToken::new())
                .await
                .expect_err("conflict");
            assert_eq!(
                err,
                HostingError::MergeConflict("Branch cannot be merged".to_owned())
            );
        }

        transport.reset(|_| Ok(json_response(409, Vec::new(), r#"{"message":"SHA mismatch"}"#)));
        let err_409 = client
            .merge(&pr, PullRequestMergeMethod::Squash, false, CancelToken::new())
            .await
            .expect_err("409 rejected");
        assert_eq!(
            err_409,
            HostingError::Rejected {
                status: 409,
                message: "SHA mismatch".to_owned(),
            }
        );

        transport.reset(|req| {
            if req.url.ends_with("/user") {
                Ok(json_response(200, Vec::new(), r#"{"username":"rakuyo"}"#))
            } else {
                Ok(json_response(401, Vec::new(), r#"{"message":"401 Unauthorized"}"#))
            }
        });
        let err_401_forbidden = client
            .merge(&pr, PullRequestMergeMethod::Squash, false, CancelToken::new())
            .await
            .expect_err("401 with valid token -> Forbidden");
        assert_eq!(
            err_401_forbidden,
            HostingError::Forbidden("401 Unauthorized".to_owned())
        );

        transport.reset(|_| Ok(json_response(401, Vec::new(), r#"{"message":"401 Unauthorized"}"#)));
        let err_401_unauth = client
            .merge(&pr, PullRequestMergeMethod::Squash, false, CancelToken::new())
            .await
            .expect_err("401 invalid token -> Unauthorized");
        assert_eq!(
            err_401_unauth,
            HostingError::Unauthorized("401 Unauthorized".to_owned())
        );

        // `%2F` 404 按编号重试与缓存。
        let proxy = HostingInstance {
            service: HostingService::GitLab,
            web_url: "https://proxy.example.com/gitlab".to_owned(),
        };
        let detail_body = legacy_gitlab_mr(serde_json::Map::new(), &[]).to_string();
        let search_body =
            r#"[{"id":7,"path_with_namespace":"other/project"},{"id":42,"path_with_namespace":"Group/Sub/Project"}]"#;

        let proxy_transport = MockHttpTransport::with_handler(move |req| {
            if req.url.contains("%2F") {
                Ok(json_response(404, Vec::new(), r#"{"error":"404 Not Found"}"#))
            } else if req.url.contains("/projects?") {
                Ok(json_response(200, Vec::new(), search_body))
            } else {
                Ok(json_response(200, Vec::new(), &detail_body))
            }
        });
        let proxy_client = make_client(proxy.clone(), Arc::clone(&proxy_transport));
        let nested_id = PullRequestId {
            instance: proxy,
            project: "group/sub/project".to_owned(),
            number: 3,
        };

        proxy_client
            .pull_request(&nested_id, CancelToken::new())
            .await
            .expect("retry via id");
        assert_eq!(proxy_transport.request_count(), 3);

        proxy_client
            .pull_request(&nested_id, CancelToken::new())
            .await
            .expect("cached project id");
        assert_eq!(proxy_transport.request_count(), 4);
    });
}

#[test]
fn checks_steps_and_logs_for_github_and_gitlab() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    rt.block_on(async {
        let first_runs = json!({
            "total_count": 5,
            "check_runs": [
                {
                    "id": 15,
                    "name": "docs",
                    "status": "completed",
                    "conclusion": "neutral",
                    "app": null,
                    "html_url": "https://example.com/bad url"
                },
                {
                    "id": 14,
                    "name": "release",
                    "status": "completed",
                    "conclusion": "skipped",
                    "app": { "name": "GitHub Actions", "slug": "github-actions" }
                },
                {
                    "id": 13,
                    "name": "lint",
                    "status": "in_progress",
                    "conclusion": null,
                    "app": { "name": "GitHub Actions", "slug": "github-actions" },
                    "html_url": "https://github.com/o/r/actions/jobs/13",
                    "details_url": "https://example.com/fallback"
                }
            ]
        })
        .to_string();
        let second_runs = json!({
            "total_count": 5,
            "check_runs": [
                {
                    "id": 12,
                    "name": "test",
                    "status": "completed",
                    "conclusion": "timed_out",
                    "app": { "name": "GitHub Actions", "slug": "github-actions" }
                }
            ]
        })
        .to_string();
        let statuses = json!({
            "state": "failure",
            "statuses": [
                { "id": 1, "state": "error", "context": "ci/external", "target_url": "http://example.com/build" },
                { "id": 2, "state": "pending", "context": "coverage", "target_url": "file:///tmp/report" }
            ]
        })
        .to_string();
        let link = r#"<https://api.github.com/repos/o/r/commits/aaa/check-runs?per_page=100&page=2>; rel="next""#;

        let transport = MockHttpTransport::with_handler(move |req| {
            if !req.url.contains("/check-runs") {
                Ok(json_response(200, Vec::new(), &statuses))
            } else if req.url.ends_with("page=1") {
                Ok(json_response(200, vec![("Link", link)], &first_runs))
            } else {
                Ok(json_response(200, Vec::new(), &second_runs))
            }
        });

        let client = make_client(HostingInstance::github(), Arc::clone(&transport));
        let pr = sample_pr(HostingInstance::github(), "o/r", true);
        let checks = client
            .checks(&pr, CancelToken::new())
            .await
            .expect("gh checks");

        assert_eq!(checks.state, Some(PullRequestCheckState::Failure));
        assert!(checks.is_active());
        assert_eq!(
            checks.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["run-12", "run-13", "run-14", "run-15", "status-1", "status-2"]
        );
        assert_eq!(
            checks.items[0].log_path.as_deref(),
            Some("repos/o/r/actions/jobs/12/logs")
        );
        assert_eq!(
            checks.items[1].steps_path.as_deref(),
            Some("repos/o/r/actions/jobs/13")
        );
        assert_eq!(
            checks.items[1].web_url.as_deref(),
            Some("https://github.com/o/r/actions/jobs/13")
        );
        assert_eq!(checks.items[2].log_path, None);
        assert_eq!(checks.items[3].web_url, None);
        assert_eq!(
            checks.items[4].web_url.as_deref(),
            Some("http://example.com/build")
        );
        assert_eq!(checks.items[5].web_url, None);

        // Actions 作业步骤：按 number 排序、缺失/空数组、错误状态分类。
        let steps_body = json!({
            "steps": [
                { "number": 4, "name": "test", "status": "completed", "conclusion": "failure" },
                { "number": 2, "name": "build", "status": "in_progress", "started_at": "2026-11-01T12:00:00Z" },
                { "number": 1, "name": "setup", "status": "completed", "conclusion": "success", "started_at": "2026-11-01T12:00:00Z", "completed_at": "2026-11-01T12:00:03.000Z" }
            ]
        })
        .to_string();
        transport.reset(move |_| Ok(json_response(200, Vec::new(), &steps_body)));
        let steps = client
            .steps(&checks.items[1], CancelToken::new())
            .await
            .expect("steps ok")
            .expect("some steps");
        assert_eq!(steps.iter().map(|s| s.number).collect::<Vec<_>>(), vec![1, 2, 4]);
        assert_eq!(
            steps[0].completed_at_epoch_secs.expect("end") - steps[0].started_at_epoch_secs.expect("start"),
            3.0
        );

        assert_eq!(
            client
                .steps(&checks.items[4], CancelToken::new())
                .await
                .expect("no steps_path"),
            None
        );

        for empty_payload in ["{}", r#"{"steps":[]}"#] {
            transport.reset(move |_| Ok(json_response(200, Vec::new(), empty_payload)));
            assert!(
                client
                    .steps(&checks.items[1], CancelToken::new())
                    .await
                    .expect("empty steps")
                    .expect("some vec")
                    .is_empty()
            );
        }

        for (status, expected) in [
            (403_u16, HostingError::Forbidden("denied".to_owned())),
            (404, HostingError::NotFound("denied".to_owned())),
            (
                429,
                HostingError::RateLimited {
                    reset_epoch_secs: None,
                    message: "denied".to_owned(),
                },
            ),
        ] {
            transport.reset(move |_| Ok(json_response(status, Vec::new(), r#"{"message":"denied"}"#)));
            assert_eq!(
                client
                    .steps(&checks.items[1], CancelToken::new())
                    .await
                    .expect_err("step err"),
                expected
            );
        }

        transport.reset(|_| Ok(json_response(200, Vec::new(), r#"{"steps":[{"number":"bad"}]}"#)));
        assert!(matches!(
            client.steps(&checks.items[1], CancelToken::new()).await,
            Err(HostingError::Incompatible(_))
        ));

        // 日志 302 跳转剥离令牌与 403 分类，无 log_path 返回 None 且不发请求。
        let blob_url = "https://storage.example.com/logs/12?sig=abc";
        transport.reset_sequence(vec![
            Ok(HttpResponse::new(
                302,
                vec![("Location".to_owned(), blob_url.to_owned())],
                Vec::new(),
            )),
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                b"\xEF\xBB\xBF2026-11-24T05:12:03.1Z ##[group]Build\n2026-11-24T05:12:04.1Z ##[endgroup]\n2026-11-24T05:12:05.1Z ok\n".to_vec(),
            )),
        ]);
        let log = client
            .log(&checks.items[0], CancelToken::new())
            .await
            .expect("log ok")
            .expect("some log");
        assert_eq!(log.lines, vec!["Build", "ok"]);
        let log_reqs = transport.sent_requests();
        assert!(log_reqs[0].header("authorization").is_some());
        assert!(log_reqs[1].headers.is_empty());

        transport.reset_sequence(vec![
            Ok(HttpResponse::new(
                302,
                vec![("Location".to_owned(), blob_url.to_owned())],
                Vec::new(),
            )),
            Ok(HttpResponse::new(403, Vec::new(), b"expired".to_vec())),
        ]);
        assert_eq!(
            client
                .log(&checks.items[0], CancelToken::new())
                .await
                .expect_err("redirect 403"),
            HostingError::Forbidden("expired".to_owned())
        );

        transport.reset(|_| Ok(json_response(500, Vec::new(), "")));
        assert_eq!(
            client
                .log(&checks.items[2], CancelToken::new())
                .await
                .expect("skipped has no log"),
            None
        );
        assert_eq!(transport.request_count(), 0);

        // GitLab checks：`head_pipeline` 优先、Fork `project_id`、`check_state` 不读 jobs。
        let gl_mr = legacy_gitlab_mr(
            serde_json::Map::from_iter([
                (
                    "head_pipeline".to_owned(),
                    json!({ "id": 77, "project_id": 42, "status": "running" }),
                ),
                (
                    "pipeline".to_owned(),
                    json!({ "id": 70, "status": "failed" }),
                ),
            ]),
            &[],
        )
        .to_string();
        let gl_jobs = json!([
            { "id": 34, "name": "deploy", "stage": "deploy", "status": "manual" },
            { "id": 31, "name": "compile", "stage": "build", "status": "success", "web_url": "https://gitlab.com/g/p/-/jobs/31" }
        ])
        .to_string();

        transport.reset(move |req| {
            if req.url.contains("/jobs") {
                Ok(json_response(200, Vec::new(), &gl_jobs))
            } else {
                Ok(json_response(200, Vec::new(), &gl_mr))
            }
        });
        let gl_client = make_client(HostingInstance::gitlab_com(), Arc::clone(&transport));
        let mut gl_pr = sample_pr(HostingInstance::gitlab_com(), "group/project", false);
        gl_pr.id.number = 3;

        let gl_checks = gl_client
            .checks(&gl_pr, CancelToken::new())
            .await
            .expect("gl checks");
        assert_eq!(gl_checks.state, Some(PullRequestCheckState::Running));
        assert_eq!(
            gl_checks.items,
            vec![
                PullRequestCheck {
                    id: "job-31".to_owned(),
                    name: "compile".to_owned(),
                    group: Some("build".to_owned()),
                    state: PullRequestCheckState::Success,
                    log_path: Some("projects/42/jobs/31/trace".to_owned()),
                    steps_path: None,
                    web_url: Some("https://gitlab.com/g/p/-/jobs/31".to_owned()),
                },
                PullRequestCheck {
                    id: "job-34".to_owned(),
                    name: "deploy".to_owned(),
                    group: Some("deploy".to_owned()),
                    state: PullRequestCheckState::Manual,
                    log_path: Some("projects/42/jobs/34/trace".to_owned()),
                    steps_path: None,
                    web_url: None,
                },
            ]
        );

        let before = transport.request_count();
        assert_eq!(
            gl_client
                .check_state(&gl_pr, CancelToken::new())
                .await
                .expect("gl check_state"),
            Some(PullRequestCheckState::Running)
        );
        assert_eq!(transport.request_count(), before + 1);
    });
}

/// 裸仓库远端 + 仅留 `main` 的克隆夹具，用于 `repo_pull_requests` 真实 Git 集成测试。
struct PullRequestGitFixture {
    /// 隔离根临时目录（Drop 时清理）。
    root: PathBuf,

    /// 克隆目录路径。
    clone_path: PathBuf,

    /// 克隆上的 `GitRunner`。
    clone: GitRunner,

    /// `main` 提交（merge-base）。
    base: String,

    /// `feature` 提交。
    feature: String,
}

impl PullRequestGitFixture {
    /// 搭建裸远端（含 `refs/pull/1/head`）与裁剪过 `feature` 的克隆。
    fn setup() -> Self {
        let seq = PR_FIXTURE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw_root =
            std::env::temp_dir().join(format!("spooky-pr-git-test-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&raw_root).expect("create fixture root");
        let canonical = std::fs::canonicalize(&raw_root).unwrap_or(raw_root);
        let root = strip_windows_verbatim_prefix(&canonical);

        let home = root.join("home");
        let remote = root.join("remote.git");
        let clone_path = root.join("clone");
        std::fs::create_dir_all(&home).expect("create home");

        let work = TempGitRepo::new();
        let git = find_git_executable();
        let env = build_isolated_git_environment(&home);

        let run_git = |cwd: &PathBuf, args: &[&str]| -> String {
            let mut cmd = Command::new(&git);
            cmd.arg("-C").arg(cwd);
            cmd.args(global_git_options());
            cmd.args(args);
            cmd.env_clear();

            for entry in &env.overrides {
                match &entry.value {
                    Some(v) => {
                        cmd.env(&entry.key, v);
                    }
                    None => {
                        cmd.env_remove(&entry.key);
                    }
                }
            }

            for key in COMMON_REMOVED_GIT_ENV_VARS {
                cmd.env_remove(key);
            }

            for (key, value) in FIXED_GIT_ENV_VARS {
                cmd.env(key, value);
            }

            let out = cmd.output().expect("exec git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout)
                .trim_matches(['\r', '\n'])
                .to_owned()
        };

        run_git(
            &root,
            &[
                "-c",
                "init.templateDir=",
                "init",
                "--bare",
                "-b",
                "main",
                "--",
                &remote.to_string_lossy(),
            ],
        );

        let work_path = work.path().to_path_buf();
        run_git(&work_path, &["commit", "--allow-empty", "-m", "基准"]);
        run_git(&work_path, &["switch", "-c", "feature"]);
        run_git(&work_path, &["commit", "--allow-empty", "-m", "功能"]);
        run_git(
            &work_path,
            &["push", &remote.to_string_lossy(), "main", "feature"],
        );

        let base = run_git(&work_path, &["rev-parse", "main"]);
        let feature = run_git(&work_path, &["rev-parse", "feature"]);

        run_git(&remote, &["update-ref", "refs/pull/1/head", &feature]);
        run_git(
            &root,
            &[
                "clone",
                "--",
                &remote.to_string_lossy(),
                &clone_path.to_string_lossy(),
            ],
        );

        run_git(
            &clone_path,
            &["config", "--local", "user.name", "Spooky Test"],
        );
        run_git(
            &clone_path,
            &["config", "--local", "user.email", "spooky@example.invalid"],
        );
        run_git(
            &clone_path,
            &["update-ref", "-d", "refs/remotes/origin/feature"],
        );
        run_git(&clone_path, &["reflog", "expire", "--expire=now", "--all"]);
        run_git(&clone_path, &["gc", "--prune=now"]);

        let runtime = Arc::new(GitRuntime::new());
        let clone = GitRunner::new_local(clone_path.to_string_lossy(), runtime)
            .with_base_environment(env)
            .with_fixed_settings(LocalGitSettings {
                git_executable: git,
                ..LocalGitSettings::default()
            });

        Self {
            root,
            clone_path,
            clone,
            base,
            feature,
        }
    }

    /// 在克隆目录执行只读 Git 命令并裁剪尾部换行。
    async fn text(&self, args: &[&str]) -> String {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let out = self
            .clone
            .run(&owned, None, CancelToken::new())
            .await
            .expect("git text");
        String::from_utf8_lossy(&out)
            .trim_matches(['\r', '\n'])
            .to_owned()
    }
}

impl Drop for PullRequestGitFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn repo_pull_requests_fetch_comparison_base_checkout_and_unavailable_head() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    rt.block_on(async {
        assert_eq!(
            head_reference(HostingService::GitHub, 12),
            "refs/pull/12/head"
        );
        assert_eq!(
            head_reference(HostingService::GitLab, 12),
            "refs/merge-requests/12/head"
        );

        let fixture = PullRequestGitFixture::setup();

        // 1. 取回前克隆里没有 `feature` 提交，也就没有比较基准。
        assert!(
            !has_commit(&fixture.clone, &fixture.feature, CancelToken::new())
                .await
                .expect("has_commit")
        );
        assert!(
            !has_commit(&fixture.clone, "not-a-hash", CancelToken::new())
                .await
                .expect("invalid hash")
        );
        assert_eq!(
            comparison_base(
                &fixture.clone,
                None,
                "main",
                &fixture.base,
                &fixture.feature,
                Some("origin"),
                CancelToken::new(),
            )
            .await
            .expect("no base before fetch"),
            None
        );

        // 2. `fetch_head` 后提交存在，比较基准有/无目标 sha 与无远端跟踪分支时表现正确。
        fetch_head(
            &fixture.clone,
            HostingService::GitHub,
            1,
            "origin",
            None,
            CancelToken::new(),
        )
        .await
        .expect("fetch pr 1");

        assert!(
            has_commit(&fixture.clone, &fixture.feature, CancelToken::new())
                .await
                .expect("has feature")
        );
        assert_eq!(
            comparison_base(
                &fixture.clone,
                None,
                "main",
                &fixture.base,
                &fixture.feature,
                Some("origin"),
                CancelToken::new(),
            )
            .await
            .expect("base with sha"),
            Some(fixture.base.clone())
        );
        assert_eq!(
            comparison_base(
                &fixture.clone,
                None,
                "main",
                "",
                &fixture.feature,
                Some("origin"),
                CancelToken::new(),
            )
            .await
            .expect("base via tracking"),
            Some(fixture.base.clone())
        );
        assert_eq!(
            comparison_base(
                &fixture.clone,
                None,
                "main",
                "",
                &fixture.feature,
                None,
                CancelToken::new(),
            )
            .await
            .expect("no remote"),
            None
        );
        assert_eq!(
            comparison_base(
                &fixture.clone,
                None,
                "release",
                "",
                &fixture.feature,
                Some("origin"),
                CancelToken::new(),
            )
            .await
            .expect("missing tracking"),
            None
        );

        // 3. Fork 检出、同名匹配检出、同名冲突与同仓跟踪检出。
        checkout(
            &fixture.clone,
            HostingService::GitHub,
            1,
            "feature",
            &fixture.feature,
            true,
            "origin",
            "pr-1",
            None,
            CancelToken::new(),
        )
        .await
        .expect("fork checkout");
        assert_eq!(fixture.text(&["rev-parse", "HEAD"]).await, fixture.feature);
        assert_eq!(
            fixture.text(&["symbolic-ref", "--short", "HEAD"]).await,
            "pr-1"
        );

        let _ = fixture.text(&["switch", "-q", "main"]).await;
        checkout(
            &fixture.clone,
            HostingService::GitHub,
            1,
            "feature",
            &fixture.feature,
            true,
            "origin",
            "pr-1",
            None,
            CancelToken::new(),
        )
        .await
        .expect("re-checkout matching branch");
        assert_eq!(
            fixture.text(&["symbolic-ref", "--short", "HEAD"]).await,
            "pr-1"
        );

        let mismatch = checkout(
            &fixture.clone,
            HostingService::GitHub,
            1,
            "feature",
            &fixture.feature,
            true,
            "origin",
            "main",
            None,
            CancelToken::new(),
        )
        .await
        .expect_err("branch mismatch");
        assert_eq!(
            mismatch,
            PullRequestRepositoryError::BranchMismatch("main".to_owned())
        );

        let _ = fixture.text(&["fetch", "-q", "origin"]).await;
        checkout(
            &fixture.clone,
            HostingService::GitHub,
            1,
            "feature",
            &fixture.feature,
            false,
            "origin",
            "功能",
            None,
            CancelToken::new(),
        )
        .await
        .expect("same-repo tracking checkout");
        assert_eq!(
            fixture
                .text(&["rev-parse", "--abbrev-ref", "功能@{upstream}"])
                .await,
            "origin/feature"
        );

        // 4. `HeadUnavailable` 分类、已存在提交兜底检出与缺失远端 128 透传。
        let missing_head = fetch_head(
            &fixture.clone,
            HostingService::GitHub,
            2,
            "origin",
            None,
            CancelToken::new(),
        )
        .await
        .expect_err("head unavailable");
        assert_eq!(
            missing_head,
            PullRequestRepositoryError::HeadUnavailable("refs/pull/2/head".to_owned())
        );

        let checkout_missing = checkout(
            &fixture.clone,
            HostingService::GitHub,
            2,
            "feature",
            "0000000000000000000000000000000000000000",
            true,
            "origin",
            "pr-2",
            None,
            CancelToken::new(),
        )
        .await
        .expect_err("checkout unavailable");
        assert_eq!(
            checkout_missing,
            PullRequestRepositoryError::HeadUnavailable("refs/pull/2/head".to_owned())
        );

        checkout(
            &fixture.clone,
            HostingService::GitHub,
            2,
            "feature",
            &fixture.base,
            true,
            "origin",
            "pr-2",
            None,
            CancelToken::new(),
        )
        .await
        .expect("checkout succeeds when commit already present");
        assert_eq!(fixture.text(&["rev-parse", "HEAD"]).await, fixture.base);

        let nowhere_err = fetch_head(
            &fixture.clone,
            HostingService::GitHub,
            2,
            "nowhere",
            None,
            CancelToken::new(),
        )
        .await
        .expect_err("missing remote");

        match nowhere_err {
            PullRequestRepositoryError::Execution(GitExecutionError::Git(git_err)) => {
                assert_eq!(git_err.exit_code(), Some(128));
                assert_eq!(git_err.kind, GitErrorKind::RemoteNotFound);
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let _ = &fixture.clone_path;
    });
}
