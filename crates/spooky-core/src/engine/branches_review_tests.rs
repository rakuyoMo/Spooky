//! 分支整理无头状态机单元测试：基准选择、筛选排序、归档建议、搜索联动、批量比较、分叉点与句柄集成（零墙钟等待）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::git::GitRunner;
use crate::git::test_support::TempGitRepo;
use crate::hosting::{
    HostingInstance, HostingService, HostingUser, PullRequest, PullRequestBranch,
    PullRequestConflictStatus, PullRequestId, PullRequestState,
};
use crate::references::comparison::{BranchComparison, MergePreview, ReferenceDivergence};
use crate::references::metadata::BranchMetadata;
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};
use crate::runtime::{CancelToken, runtime};

use super::CoreEngine;
use super::branches_review::{
    BranchesReviewComparePlan, BranchesReviewDetailTab, BranchesReviewFilter,
    BranchesReviewSearchScope, BranchesReviewSort, BranchesReviewStateEngine,
    is_case_insensitive_subsequence, local_branches, origin_remote_branches, remote_branch_name,
    resolve_base,
};
use super::history_suggestions::{HistoryFileSearchKind, HistorySearchConditionKind};
use super::ports::InMemoryPersistence;
use super::repository_handle::RepositoryEngineEvent;
use super::wire::EngineRepositoryLocation;

/// 固定参考时刻（2026-06-15 00:00:00 UTC），用于确定性陈旧阈值验证。
const NOW_SECS: f64 = 1_781_481_600.0;

/// 构造测试用 Git 引用记录。
fn make_ref(id: &str, oid: &str, timestamp: Option<f64>) -> RepositoryReference {
    RepositoryReference {
        id: id.to_owned(),
        object_id: oid.to_owned(),
        object_type: "commit".to_owned(),
        upstream: None,
        upstream_remote: None,
        upstream_branch: None,
        symbolic_target: None,
        timestamp,
        message: None,
    }
}

/// 构造带上游的本地分支引用。
fn make_local_with_upstream(
    name: &str,
    oid: &str,
    upstream: &str,
    timestamp: Option<f64>,
) -> RepositoryReference {
    let mut reference = make_ref(&format!("refs/heads/{name}"), oid, timestamp);
    reference.upstream = Some(upstream.to_owned());
    reference
}

/// 构造测试用托管服务 PR。
fn make_pr(branch: &str, sha: &str, state: PullRequestState) -> PullRequest {
    PullRequest {
        id: PullRequestId {
            instance: HostingInstance {
                service: HostingService::GitHub,
                web_url: "https://github.com".to_owned(),
            },
            project: "owner/repo".to_owned(),
            number: 42,
        },
        title: format!("PR for {branch}"),
        body: String::new(),
        state,
        is_draft: false,
        author: HostingUser {
            username: "octocat".to_owned(),
            name: Some("Octocat".to_owned()),
            avatar_url: None,
        },
        created_at_epoch_secs: NOW_SECS - 3_600.0,
        updated_at_epoch_secs: NOW_SECS - 600.0,
        source: PullRequestBranch {
            project: Some("owner/repo".to_owned()),
            branch: branch.to_owned(),
            sha: sha.to_owned(),
        },
        target: PullRequestBranch {
            project: Some("owner/repo".to_owned()),
            branch: "main".to_owned(),
            sha: "0000000000000000000000000000000000000001".to_owned(),
        },
        assignees: Vec::new(),
        labels: Vec::new(),
        web_url: None,
        merge_base: None,
        conflict_status: PullRequestConflictStatus::Clean,
    }
}

/// 构造测试用快照。
fn make_snapshot(
    references: Vec<RepositoryReference>,
    remotes: Vec<&str>,
    metadata: HashMap<String, BranchMetadata>,
) -> ReferenceSnapshot {
    ReferenceSnapshot {
        references,
        remotes: remotes.into_iter().map(str::to_owned).collect(),
        metadata,
        remote_settings_digests: HashMap::new(),
    }
}

/// 生成合法的 40 位十六进制提交哈希。
fn fake_oid(seed: u8) -> String {
    format!("{seed:040x}")
}

/// 在异步测试上下文中执行简短 Git 命令并返回标准输出文本。
async fn git_output(runner: &GitRunner, args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let bytes = runner
        .run(&owned, None, CancelToken::new())
        .await
        .expect("git command should succeed");

    String::from_utf8_lossy(&bytes).trim().to_owned()
}

#[test]
fn base_selection_priority_local_remote_and_explicit_fallback() {
    // 1. 空快照无基准。
    assert!(resolve_base(None, None, None).is_none());

    // 2. 本地默认基准优先级：next > develop > dev > main > master。
    let all_defaults = make_snapshot(
        vec![
            make_ref("refs/heads/master", &fake_oid(1), None),
            make_ref("refs/heads/main", &fake_oid(2), None),
            make_ref("refs/heads/dev", &fake_oid(3), None),
            make_ref("refs/heads/develop", &fake_oid(4), None),
            make_ref("refs/heads/next", &fake_oid(5), None),
        ],
        vec!["origin"],
        HashMap::new(),
    );

    assert_eq!(
        resolve_base(Some(&all_defaults), None, Some("master"))
            .unwrap()
            .id,
        "refs/heads/next"
    );

    // 去掉 next 后依次命中 develop → dev → main → master。
    let without_next = make_snapshot(
        all_defaults
            .references
            .iter()
            .filter(|r| r.id != "refs/heads/next")
            .cloned()
            .collect(),
        vec!["origin"],
        HashMap::new(),
    );

    assert_eq!(
        resolve_base(Some(&without_next), None, None).unwrap().id,
        "refs/heads/develop"
    );

    // 3. 无默认名本地分支时优先匹配 head，否则取首个本地分支。
    let custom_locals = make_snapshot(
        vec![
            make_ref("refs/heads/alpha", &fake_oid(1), None),
            make_ref("refs/heads/beta", &fake_oid(2), None),
            make_ref("refs/remotes/origin/main", &fake_oid(3), None),
        ],
        vec!["origin"],
        HashMap::new(),
    );

    assert_eq!(
        resolve_base(Some(&custom_locals), None, Some("beta"))
            .unwrap()
            .id,
        "refs/heads/beta"
    );

    assert_eq!(
        resolve_base(Some(&custom_locals), None, Some("detached"))
            .unwrap()
            .id,
        "refs/heads/alpha"
    );

    // 4. 无本地分支时回退到 origin 远端默认顺序 → 首个 origin 远端分支。
    let remote_only = make_snapshot(
        vec![
            make_ref("refs/remotes/upstream/next", &fake_oid(1), None),
            make_ref("refs/remotes/origin/master", &fake_oid(2), None),
            make_ref("refs/remotes/origin/dev", &fake_oid(3), None),
        ],
        vec!["origin", "upstream"],
        HashMap::new(),
    );

    assert_eq!(
        resolve_base(Some(&remote_only), None, None).unwrap().id,
        "refs/remotes/origin/dev"
    );

    let remote_custom = make_snapshot(
        vec![
            make_ref("refs/remotes/origin/release-2", &fake_oid(1), None),
            make_ref("refs/remotes/origin/release-1", &fake_oid(2), None),
        ],
        vec!["origin"],
        HashMap::new(),
    );

    assert_eq!(
        resolve_base(Some(&remote_custom), None, None).unwrap().id,
        "refs/remotes/origin/release-2"
    );

    // 5. 显式选择的基准存在时优先保留（包含远端基准），消失后自动回退。
    assert_eq!(
        resolve_base(
            Some(&custom_locals),
            Some("refs/remotes/origin/main"),
            Some("beta")
        )
        .unwrap()
        .id,
        "refs/remotes/origin/main"
    );

    assert_eq!(
        resolve_base(
            Some(&custom_locals),
            Some("refs/heads/deleted"),
            Some("beta")
        )
        .unwrap()
        .id,
        "refs/heads/beta"
    );
}

#[test]
fn branch_extraction_excludes_symref_other_remotes_and_parses_remote_names() {
    let mut origin_head = make_ref("refs/remotes/origin/HEAD", &fake_oid(1), None);
    origin_head.symbolic_target = Some("refs/remotes/origin/main".to_owned());

    let snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), None),
            make_local_with_upstream("local-a", &fake_oid(2), "refs/remotes/origin/feat/a", None),
            make_local_with_upstream(
                "local-slash-remote",
                &fake_oid(3),
                "refs/remotes/team/origin/topic/x",
                None,
            ),
            make_local_with_upstream("local-self", &fake_oid(4), "refs/heads/main", None),
            origin_head,
            make_ref("refs/remotes/origin/main", &fake_oid(1), None),
            make_ref("refs/remotes/origin/feat/remote", &fake_oid(5), None),
            make_ref("refs/remotes/upstream/main", &fake_oid(6), None),
            make_ref("refs/remotes/team/origin/slash-branch", &fake_oid(7), None),
            make_ref("refs/tags/v1.0.0", &fake_oid(1), None),
        ],
        vec!["origin", "team", "team/origin", "upstream"],
        HashMap::new(),
    );

    let locals: Vec<String> = local_branches(Some(&snapshot))
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        locals,
        vec![
            "refs/heads/main",
            "refs/heads/local-a",
            "refs/heads/local-slash-remote",
            "refs/heads/local-self",
        ]
    );

    let origin_remotes: Vec<String> = origin_remote_branches(Some(&snapshot))
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        origin_remotes,
        vec![
            "refs/remotes/origin/main",
            "refs/remotes/origin/feat/remote",
        ]
    );

    // 远端分支按最长远端名剥离（含斜杠远端名）。
    let slash_remote_ref = snapshot
        .references
        .iter()
        .find(|r| r.id == "refs/remotes/team/origin/slash-branch")
        .unwrap();
    assert_eq!(
        remote_branch_name(slash_remote_ref, Some(&snapshot)),
        "slash-branch"
    );

    // 远端配置缺失时兜底剥去首段。
    let origin_feat_ref = snapshot
        .references
        .iter()
        .find(|r| r.id == "refs/remotes/origin/feat/remote")
        .unwrap();
    assert_eq!(remote_branch_name(origin_feat_ref, None), "feat/remote");

    // 本地分支带 refs/remotes/ 上游时按同样规则剥离前缀。
    let local_a = snapshot
        .references
        .iter()
        .find(|r| r.id == "refs/heads/local-a")
        .unwrap();
    assert_eq!(remote_branch_name(local_a, Some(&snapshot)), "feat/a");

    let local_slash = snapshot
        .references
        .iter()
        .find(|r| r.id == "refs/heads/local-slash-remote")
        .unwrap();
    assert_eq!(remote_branch_name(local_slash, Some(&snapshot)), "topic/x");

    // 本地分支无远端上游（或本机上游）返回自身短名。
    let local_self = snapshot
        .references
        .iter()
        .find(|r| r.id == "refs/heads/local-self")
        .unwrap();
    assert_eq!(
        remote_branch_name(local_self, Some(&snapshot)),
        "local-self"
    );
}

#[test]
fn all_eight_filters_natural_sort_date_sort_and_grouping() {
    let engine = BranchesReviewStateEngine::new(Arc::new(InMemoryPersistence::default()));

    // 构造不同陈旧度、冲突状态、跟踪错误与 PR 状态的本地 + origin 远端分支。
    let stale_ts = NOW_SECS - 200.0 * 86_400.0;
    let fresh_ts = NOW_SECS - 10.0 * 86_400.0;

    let snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), Some(fresh_ts)),
            make_ref("refs/heads/v2", &fake_oid(2), Some(fresh_ts)),
            make_ref("refs/heads/v10", &fake_oid(3), Some(stale_ts)),
            make_ref("refs/heads/broken-track", &fake_oid(4), None),
            make_ref(
                "refs/remotes/origin/remote-stale",
                &fake_oid(5),
                Some(stale_ts),
            ),
            make_ref(
                "refs/remotes/origin/remote-fresh",
                &fake_oid(6),
                Some(fresh_ts),
            ),
        ],
        vec!["origin"],
        HashMap::new(),
    );

    let plan = engine.update_snapshot(Some(snapshot), Some("main".to_owned()), true);
    let BranchesReviewComparePlan::Run(ticket) = plan else {
        panic!("expected compare plan to run");
    };

    let mut comparisons = HashMap::new();
    comparisons.insert(
        "refs/heads/v2".to_owned(),
        BranchComparison {
            divergence: ReferenceDivergence {
                ahead: 1,
                behind: 0,
            },
            merge: MergePreview::Clean,
        },
    );
    comparisons.insert(
        "refs/heads/v10".to_owned(),
        BranchComparison {
            divergence: ReferenceDivergence {
                ahead: 2,
                behind: 1,
            },
            merge: MergePreview::Conflicts(vec!["a.txt".to_owned()]),
        },
    );
    comparisons.insert(
        "refs/remotes/origin/remote-fresh".to_owned(),
        BranchComparison {
            divergence: ReferenceDivergence {
                ahead: 1,
                behind: 0,
            },
            merge: MergePreview::Clean,
        },
    );

    assert!(engine.commit_compare(&ticket, comparisons));

    let mut conditions = HashMap::new();
    conditions.insert(
        "refs/heads/v2".to_owned(),
        BranchCondition {
            last_updated: Some(fresh_ts),
            missing_upstream: None,
            is_base: false,
        },
    );
    conditions.insert(
        "refs/heads/v10".to_owned(),
        BranchCondition {
            last_updated: Some(stale_ts),
            missing_upstream: None,
            is_base: false,
        },
    );
    conditions.insert(
        "refs/heads/broken-track".to_owned(),
        BranchCondition {
            last_updated: None,
            missing_upstream: Some("refs/remotes/origin/gone".to_owned()),
            is_base: false,
        },
    );

    // 即使人为给远端塞入 tracking error 条件，TrackingError 筛选也必须忽略远端分支。
    conditions.insert(
        "refs/remotes/origin/remote-fresh".to_owned(),
        BranchCondition {
            last_updated: Some(fresh_ts),
            missing_upstream: Some("refs/remotes/origin/fake".to_owned()),
            is_base: false,
        },
    );

    let mut prs = HashMap::new();
    prs.insert(
        "v2".to_owned(),
        make_pr("v2", &fake_oid(2), PullRequestState::Open),
    );
    prs.insert(
        "remote-fresh".to_owned(),
        make_pr("remote-fresh", &fake_oid(6), PullRequestState::Closed),
    );

    let ids_for = |filter: BranchesReviewFilter, pr_opt: Option<&HashMap<String, PullRequest>>| {
        engine
            .list_items(
                &conditions,
                filter,
                BranchesReviewSort::Name,
                true,
                3,
                pr_opt,
                NOW_SECS,
            )
            .items
            .into_iter()
            .map(|item| item.reference.id)
            .collect::<Vec<_>>()
    };

    // All：排除 base（main），且验证自然数字排序（v2 在 v10 之前）。
    let all_list = engine.list_items(
        &conditions,
        BranchesReviewFilter::All,
        BranchesReviewSort::Name,
        true,
        3,
        Some(&prs),
        NOW_SECS,
    );
    assert_eq!(all_list.local_count, 3);
    assert_eq!(all_list.remote_count, 2);

    let all_ids: Vec<&str> = all_list
        .items
        .iter()
        .map(|item| item.reference.id.as_str())
        .collect();
    assert_eq!(
        all_ids,
        vec![
            "refs/heads/broken-track",
            "refs/remotes/origin/remote-fresh",
            "refs/remotes/origin/remote-stale",
            "refs/heads/v2",
            "refs/heads/v10",
        ]
    );

    // 分组显示顺序：本地在前、origin 远端在后。
    assert_eq!(
        all_list.display_ordered_ids(),
        vec![
            "refs/heads/broken-track",
            "refs/heads/v2",
            "refs/heads/v10",
            "refs/remotes/origin/remote-fresh",
            "refs/remotes/origin/remote-stale",
        ]
    );

    // Stale：包含无 condition 但按 reference.timestamp 判陈旧的 origin/remote-stale。
    assert_eq!(
        ids_for(BranchesReviewFilter::Stale, Some(&prs)),
        vec!["refs/remotes/origin/remote-stale", "refs/heads/v10"]
    );

    // Active：其余 3 条（含 timestamp 缺失的 broken-track）。
    assert_eq!(
        ids_for(BranchesReviewFilter::Active, Some(&prs)),
        vec![
            "refs/heads/broken-track",
            "refs/remotes/origin/remote-fresh",
            "refs/heads/v2",
        ]
    );

    // Mergeable / MergeConflicts。
    assert_eq!(
        ids_for(BranchesReviewFilter::Mergeable, Some(&prs)),
        vec!["refs/remotes/origin/remote-fresh", "refs/heads/v2"]
    );
    assert_eq!(
        ids_for(BranchesReviewFilter::MergeConflicts, Some(&prs)),
        vec!["refs/heads/v10"]
    );

    // TrackingError 仅匹配本地分支。
    assert_eq!(
        ids_for(BranchesReviewFilter::TrackingError, Some(&prs)),
        vec!["refs/heads/broken-track"]
    );

    // WithPullRequest / WithoutPullRequest 在 pull_requests == None 时均返回空。
    assert!(ids_for(BranchesReviewFilter::WithPullRequest, None).is_empty());
    assert!(ids_for(BranchesReviewFilter::WithoutPullRequest, None).is_empty());

    // 已知 PR 状态时：WithPullRequest 仅含 Open；WithoutPullRequest 含 Closed 与无 PR。
    assert_eq!(
        ids_for(BranchesReviewFilter::WithPullRequest, Some(&prs)),
        vec!["refs/heads/v2"]
    );
    assert_eq!(
        ids_for(BranchesReviewFilter::WithoutPullRequest, Some(&prs)),
        vec![
            "refs/heads/broken-track",
            "refs/remotes/origin/remote-fresh",
            "refs/remotes/origin/remote-stale",
            "refs/heads/v10",
        ]
    );

    // Date 排序：升序 None 最前，降序最新在前且同时间按 id 升序稳定。
    let date_asc: Vec<String> = engine
        .list_items(
            &conditions,
            BranchesReviewFilter::All,
            BranchesReviewSort::Date,
            true,
            3,
            None,
            NOW_SECS,
        )
        .items
        .into_iter()
        .map(|i| i.reference.id)
        .collect();
    assert_eq!(
        date_asc,
        vec![
            "refs/heads/broken-track",
            "refs/heads/v10",
            "refs/remotes/origin/remote-stale",
            "refs/heads/v2",
            "refs/remotes/origin/remote-fresh",
        ]
    );

    let date_desc: Vec<String> = engine
        .list_items(
            &conditions,
            BranchesReviewFilter::All,
            BranchesReviewSort::Date,
            false,
            3,
            None,
            NOW_SECS,
        )
        .items
        .into_iter()
        .map(|i| i.reference.id)
        .collect();
    assert_eq!(
        date_desc,
        vec![
            "refs/heads/v2",
            "refs/remotes/origin/remote-fresh",
            "refs/heads/v10",
            "refs/remotes/origin/remote-stale",
            "refs/heads/broken-track",
        ]
    );
}

#[test]
fn archive_candidates_rules_and_remote_exclusion() {
    let engine = BranchesReviewStateEngine::new(Arc::new(InMemoryPersistence::default()));
    let stale_ts = NOW_SECS - 180.0 * 86_400.0;
    let fresh_ts = NOW_SECS - 5.0 * 86_400.0;

    let mut metadata = HashMap::new();
    metadata.insert(
        "refs/heads/pinned-stale".to_owned(),
        BranchMetadata {
            is_pinned: true,
            ..BranchMetadata::default()
        },
    );
    metadata.insert(
        "refs/heads/already-archived".to_owned(),
        BranchMetadata {
            is_archived: true,
            ..BranchMetadata::default()
        },
    );
    metadata.insert(
        "refs/heads/skip-auto".to_owned(),
        BranchMetadata {
            skips_auto_archive: true,
            ..BranchMetadata::default()
        },
    );

    let snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), Some(stale_ts)),
            make_ref("refs/heads/merged-same-sha", &fake_oid(2), Some(fresh_ts)),
            make_ref(
                "refs/heads/merged-with-new-commit",
                &fake_oid(3),
                Some(fresh_ts),
            ),
            make_ref("refs/heads/stale-local", &fake_oid(4), Some(stale_ts)),
            make_ref("refs/heads/pinned-stale", &fake_oid(5), Some(stale_ts)),
            make_ref("refs/heads/already-archived", &fake_oid(6), Some(stale_ts)),
            make_ref("refs/heads/skip-auto", &fake_oid(7), Some(stale_ts)),
            make_ref(
                "refs/remotes/origin/remote-merged",
                &fake_oid(8),
                Some(stale_ts),
            ),
        ],
        vec!["origin"],
        metadata,
    );

    engine.update_snapshot(Some(snapshot), Some("main".to_owned()), false);

    let mut conditions = HashMap::new();
    for (id, ts, is_base) in [
        ("refs/heads/main", stale_ts, true),
        ("refs/heads/merged-same-sha", fresh_ts, false),
        ("refs/heads/merged-with-new-commit", fresh_ts, false),
        ("refs/heads/stale-local", stale_ts, false),
        ("refs/heads/pinned-stale", stale_ts, false),
        ("refs/heads/already-archived", stale_ts, false),
        ("refs/heads/skip-auto", stale_ts, false),
        ("refs/remotes/origin/remote-merged", stale_ts, false),
    ] {
        conditions.insert(
            id.to_owned(),
            BranchCondition {
                last_updated: Some(ts),
                missing_upstream: None,
                is_base,
            },
        );
    }

    let mut prs = HashMap::new();
    prs.insert(
        "merged-same-sha".to_owned(),
        make_pr("merged-same-sha", &fake_oid(2), PullRequestState::Merged),
    );
    prs.insert(
        "merged-with-new-commit".to_owned(),
        make_pr(
            "merged-with-new-commit",
            &fake_oid(99),
            PullRequestState::Merged,
        ),
    );
    prs.insert(
        "remote-merged".to_owned(),
        make_pr("remote-merged", &fake_oid(8), PullRequestState::Merged),
    );

    // 手动归档建议：含 skip-auto，不含远端、不含合并后有新提交、不含置顶/已归档/基准。
    let manual: Vec<String> = engine
        .archive_candidates(false, &conditions, 3, Some(&prs), NOW_SECS)
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        manual,
        vec![
            "refs/heads/merged-same-sha",
            "refs/heads/skip-auto",
            "refs/heads/stale-local",
        ]
    );

    // 自动归档建议：进一步排除 skip-auto。
    let automatic: Vec<String> = engine
        .archive_candidates(true, &conditions, 3, Some(&prs), NOW_SECS)
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        automatic,
        vec!["refs/heads/merged-same-sha", "refs/heads/stale-local"]
    );

    // 最近归档横幅记录在 close() 时被清空。
    engine.set_archived_branches(Some(vec!["refs/heads/stale-local".to_owned()]));
    assert_eq!(
        engine.archived_branches(),
        Some(vec!["refs/heads/stale-local".to_owned()])
    );
    engine.close();
    assert!(engine.archived_branches().is_none());
}

#[test]
fn search_scope_state_machine_and_subsequence_filtering() {
    let engine = BranchesReviewStateEngine::new(Arc::new(InMemoryPersistence::default()));

    // 初始状态：默认分支名搜索范围、详情默认显示变更集、搜索框可用。
    assert!(engine.searches_branch_names());
    assert_eq!(
        engine.active_search_scope(),
        BranchesReviewSearchScope::BranchName
    );
    assert!(engine.comparison.shows_changeset());
    assert!(engine.is_search_enabled());

    // ASCII 与 Unicode 子序列匹配。
    assert!(is_case_insensitive_subsequence("fB", "feature/Beta"));
    assert!(!is_case_insensitive_subsequence("bf", "feature/Beta"));
    assert!(is_case_insensitive_subsequence("中文Ä", "feat/中文路径ä1"));

    let snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), None),
            make_ref("refs/heads/feature/Beta", &fake_oid(2), None),
            make_ref("refs/heads/feat/中文路径ä1", &fake_oid(3), None),
            make_ref("refs/remotes/origin/fix/BetaRemote", &fake_oid(4), None),
        ],
        vec!["origin"],
        HashMap::new(),
    );

    engine.update_snapshot(Some(snapshot), Some("main".to_owned()), true);

    // 输入分支名搜索：ASCII 子序列同时过滤本地与 origin 远端分支。
    let outcome = engine.update_search_text("fB");
    assert!(outcome.accepted);
    assert_eq!(outcome.scope, BranchesReviewSearchScope::BranchName);
    assert_eq!(outcome.active_text, "fB");
    assert_eq!(outcome.switched_tab, None);

    let matched_ids: Vec<String> = engine
        .list_items(
            &HashMap::new(),
            BranchesReviewFilter::All,
            BranchesReviewSort::Name,
            true,
            3,
            None,
            NOW_SECS,
        )
        .items
        .into_iter()
        .map(|i| i.reference.id)
        .collect();
    assert_eq!(
        matched_ids,
        vec![
            "refs/heads/feature/Beta",
            "refs/remotes/origin/fix/BetaRemote",
        ]
    );

    // 空选时尝试切换 Commit / Changeset 范围被拒绝，保持 BranchName。
    let rejected_empty = engine.select_search_scope(BranchesReviewSearchScope::Commit(
        HistorySearchConditionKind::Author,
    ));
    assert!(!rejected_empty.accepted);
    assert!(engine.searches_branch_names());
    assert_eq!(
        engine.comparison.search_scope(),
        HistorySearchConditionKind::Message
    );

    // 多选时同样拒绝切换 Commit / Changeset 范围，且保留 branch_search_text。
    let multi: HashSet<String> = [
        "refs/heads/feature/Beta".to_owned(),
        "refs/heads/feat/中文路径ä1".to_owned(),
    ]
    .into_iter()
    .collect();
    assert!(engine.set_selected_ids(multi, true).is_none());
    assert_eq!(engine.branch_search_text(), "fB");

    let rejected_multi = engine.select_search_scope(BranchesReviewSearchScope::Changeset(
        HistoryFileSearchKind::FileName,
    ));
    assert!(!rejected_multi.accepted);
    assert!(engine.searches_branch_names());

    // 单选分支：不清空 branch_search_text；在详情比较尚未激活时切到提交范围，is_search_enabled 为 false。
    let single: HashSet<String> = ["refs/heads/feature/Beta".to_owned()].into_iter().collect();
    let detail_ticket = engine
        .set_selected_ids(single, true)
        .expect("single selection should yield detail ticket");
    assert_eq!(engine.branch_search_text(), "fB");

    let to_commit = engine.select_search_scope(BranchesReviewSearchScope::Commit(
        HistorySearchConditionKind::Message,
    ));
    assert!(to_commit.accepted);
    assert_eq!(to_commit.switched_tab, None);
    assert!(to_commit.active_text.is_empty());
    assert_eq!(engine.branch_search_text(), "fB");
    assert!(engine.comparison.shows_changeset());
    assert!(!engine.is_search_enabled());

    // 提交分叉点打开 comparison 后，is_search_enabled 变为 true。
    assert!(
        engine
            .commit_detail(&detail_ticket, Some(fake_oid(1)))
            .is_some()
    );
    assert!(engine.is_search_enabled());

    // 在 Commit 范围输入非空文本：自动切到 Commits 页，branch_search_text 不受影响。
    let typed_commit = engine.update_search_text("alpha");
    assert_eq!(
        typed_commit.switched_tab,
        Some(BranchesReviewDetailTab::Commits)
    );
    assert!(!engine.comparison.shows_changeset());
    assert_eq!(engine.active_search_text(), "alpha");
    assert_eq!(engine.branch_search_text(), "fB");

    // 清空提交搜索文本后，手动切到 Changeset 页：sync_default_scope_for_tab 切到 FileName。
    let cleared_commit = engine.update_search_text("");
    assert_eq!(cleared_commit.switched_tab, None);
    engine.sync_default_scope_for_tab(true);
    assert_eq!(
        engine.active_search_scope(),
        BranchesReviewSearchScope::Changeset(HistoryFileSearchKind::FileName)
    );

    // 切到 Commits 页：空文件搜索自动回到 Commit 范围。
    engine.sync_default_scope_for_tab(false);
    assert_eq!(
        engine.active_search_scope(),
        BranchesReviewSearchScope::Commit(HistorySearchConditionKind::Message)
    );

    // 主动选 Changeset(Path) 不切页；随后输入非空自动切回 Changeset 页。
    let to_path = engine.select_search_scope(BranchesReviewSearchScope::Changeset(
        HistoryFileSearchKind::Path,
    ));
    assert!(to_path.accepted);
    assert_eq!(to_path.switched_tab, None);
    assert!(!engine.comparison.shows_changeset());

    let typed_file = engine.update_search_text("src/");
    assert_eq!(
        typed_file.switched_tab,
        Some(BranchesReviewDetailTab::Changeset)
    );
    assert!(engine.comparison.shows_changeset());

    // 切回 BranchName：不切页，展示保留的 branch_search_text。
    let back_to_branch = engine.select_search_scope(BranchesReviewSearchScope::BranchName);
    assert!(back_to_branch.accepted);
    assert_eq!(back_to_branch.active_text, "fB");
    assert_eq!(back_to_branch.switched_tab, None);

    // 在 BranchName 模式下调用 sync_default_scope_for_tab 不应改写范围。
    engine.sync_default_scope_for_tab(false);
    assert!(engine.searches_branch_names());

    // 切到 Commit 后再把选区变成空选或多选：自动退回 BranchName，保留 branch_search_text。
    assert!(
        engine
            .select_search_scope(BranchesReviewSearchScope::Commit(
                HistorySearchConditionKind::Author
            ))
            .accepted
    );
    assert!(!engine.searches_branch_names());
    assert!(engine.set_selected_ids(HashSet::new(), true).is_none());
    assert!(engine.searches_branch_names());
    assert_eq!(engine.branch_search_text(), "fB");
    assert!(engine.is_search_enabled());

    // clear_search 清空分支名文本与 comparison 全部搜索并回到 BranchName。
    engine.clear_search();
    assert!(engine.searches_branch_names());
    assert!(engine.branch_search_text().is_empty());
    assert!(engine.comparison.search_text().is_empty());
    assert!(engine.comparison.file_search_kind().is_none());
    assert!(engine.comparison.file_search_text().is_empty());
}

#[test]
fn batch_compare_skip_unchanged_generation_isolation_cancel_and_debounce_cancel() {
    let engine = BranchesReviewStateEngine::new(Arc::new(InMemoryPersistence::default()));

    let mut non_commit_ref = make_ref("refs/heads/weird-blob", &fake_oid(9), None);
    non_commit_ref.object_type = "blob".to_owned();

    let snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), None),
            make_ref("refs/heads/feat", &fake_oid(2), None),
            non_commit_ref,
        ],
        vec!["origin"],
        HashMap::new(),
    );

    // 无 runner 时返回 Cleared。
    assert!(matches!(
        engine.update_snapshot(Some(snapshot.clone()), Some("main".to_owned()), false),
        BranchesReviewComparePlan::Cleared
    ));

    // 有 runner 时返回 Run，且 tips 仅含非 base 且 object_type == "commit" 的分支。
    let BranchesReviewComparePlan::Run(ticket1) =
        engine.update_snapshot(Some(snapshot.clone()), Some("main".to_owned()), true)
    else {
        panic!("expected Run");
    };
    assert_eq!(ticket1.tips.len(), 1);
    assert_eq!(ticket1.tips.get("refs/heads/feat"), Some(&fake_oid(2)));
    assert!(engine.is_comparing());

    // 提交结果后，相同快照再次 update_snapshot 跳过重算。
    let mut results = HashMap::new();
    results.insert(
        "refs/heads/feat".to_owned(),
        BranchComparison {
            divergence: ReferenceDivergence {
                ahead: 1,
                behind: 0,
            },
            merge: MergePreview::Clean,
        },
    );
    assert!(engine.commit_compare(&ticket1, results.clone()));
    assert!(!engine.is_comparing());
    assert!(matches!(
        engine.update_snapshot(Some(snapshot.clone()), Some("main".to_owned()), true),
        BranchesReviewComparePlan::Unchanged
    ));

    // 触发新一轮比较并验证旧票据被代次丢弃。
    let updated_snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), None),
            make_ref("refs/heads/feat", &fake_oid(3), None),
        ],
        vec!["origin"],
        HashMap::new(),
    );
    let BranchesReviewComparePlan::Run(ticket2) = engine.update_snapshot(
        Some(updated_snapshot.clone()),
        Some("main".to_owned()),
        true,
    ) else {
        panic!("expected Run for updated tip");
    };

    assert!(!engine.commit_compare(&ticket1, results.clone()));
    assert!(!engine.fail_compare(&ticket1, Some("stale error".to_owned()), false));
    assert!(engine.is_comparing());

    // 取消不写入 failure 且清除 is_comparing。
    assert!(!engine.fail_compare(&ticket2, Some("cancelled".to_owned()), true));
    assert!(!engine.is_comparing());
    assert!(engine.failure().is_none());

    // 真实失败记录 failure，并允许下一次 update_snapshot 重新规划比较。
    let BranchesReviewComparePlan::Run(ticket3) = engine.update_snapshot(
        Some(updated_snapshot.clone()),
        Some("main".to_owned()),
        true,
    ) else {
        panic!("expected retry Run after cancel");
    };
    assert!(engine.fail_compare(&ticket3, Some("git error".to_owned()), false));
    assert_eq!(engine.failure().as_deref(), Some("git error"));

    let BranchesReviewComparePlan::Run(ticket4) =
        engine.update_snapshot(Some(updated_snapshot), Some("main".to_owned()), true)
    else {
        panic!("expected retry Run after failure");
    };

    // select_base：将当前单选分支设为新基准时，不返回新详情票据且关闭旧详情。
    let sel_feat: HashSet<String> = ["refs/heads/feat".to_owned()].into_iter().collect();
    let detail_ticket = engine
        .set_selected_ids(sel_feat, true)
        .expect("expected detail ticket");
    assert!(
        engine
            .commit_detail(&detail_ticket, Some(fake_oid(1)))
            .is_some()
    );
    assert!(engine.comparison.is_active());

    let select_outcome = engine.select_base("refs/heads/feat".to_owned(), true);
    assert!(matches!(
        select_outcome.compare_plan,
        BranchesReviewComparePlan::Run(_)
    ));
    assert!(select_outcome.detail_ticket.is_none());
    assert!(!engine.comparison.is_active());
    assert!(ticket4.cancel.is_cancelled());

    // 去抖期间取消零延时中断，不等待 60 秒。
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let BranchesReviewComparePlan::Run(debounce_ticket) = select_outcome.compare_plan else {
        panic!("expected Run");
    };
    let outer_cancel = CancelToken::new();
    outer_cancel.cancel();

    let err = runtime()
        .block_on(engine.prepare_compare(&runner, &debounce_ticket, &outer_cancel, 60_000))
        .expect_err("cancelled debounce should return error immediately");
    assert!(matches!(
        err,
        crate::references::ReferenceError::Git(ref git_err) if git_err.is_cancelled()
    ));
}

#[test]
fn detail_fork_point_fallback_and_real_git_compare() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();

    runtime().block_on(async {
        repo.write_file("shared.txt", b"base\n");
        git_output(&runner, &["add", "shared.txt"]).await;
        git_output(&runner, &["commit", "-m", "initial"]).await;
        git_output(&runner, &["branch", "-M", "main"]).await;
        let base_commit = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 分支 clean：相对 main 干净可合并。
        git_output(&runner, &["checkout", "-b", "clean"]).await;
        repo.write_file("clean.txt", b"hello\n");
        git_output(&runner, &["add", "clean.txt"]).await;
        git_output(&runner, &["commit", "-m", "add clean"]).await;
        let clean_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // 分支 conflict：修改 shared.txt，与 main 后续提交冲突。
        git_output(&runner, &["checkout", "main"]).await;
        git_output(&runner, &["checkout", "-b", "conflict"]).await;
        repo.write_file("shared.txt", b"conflict branch\n");
        git_output(&runner, &["add", "shared.txt"]).await;
        git_output(&runner, &["commit", "-m", "conflict change"]).await;
        let conflict_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // main 推进一个冲突提交。
        git_output(&runner, &["checkout", "main"]).await;
        repo.write_file("shared.txt", b"main branch\n");
        git_output(&runner, &["add", "shared.txt"]).await;
        git_output(&runner, &["commit", "-m", "main change"]).await;
        let main_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        // orphan 分支：无共同历史，分叉点应回退至 base_oid。
        git_output(&runner, &["checkout", "--orphan", "orphan"]).await;
        git_output(&runner, &["rm", "-rf", "."]).await;
        repo.write_file("orphan.txt", b"independent\n");
        git_output(&runner, &["add", "orphan.txt"]).await;
        git_output(&runner, &["commit", "-m", "orphan root"]).await;
        let orphan_oid = git_output(&runner, &["rev-parse", "HEAD"]).await;

        let snapshot = make_snapshot(
            vec![
                make_ref("refs/heads/main", &main_oid, None),
                make_ref("refs/heads/clean", &clean_oid, None),
                make_ref("refs/heads/conflict", &conflict_oid, None),
                make_ref("refs/heads/orphan", &orphan_oid, None),
            ],
            Vec::new(),
            HashMap::new(),
        );

        let engine = BranchesReviewStateEngine::new(Arc::new(InMemoryPersistence::default()));
        let BranchesReviewComparePlan::Run(compare_ticket) =
            engine.update_snapshot(Some(snapshot), Some("main".to_owned()), true)
        else {
            panic!("expected Run");
        };

        let compared = engine
            .prepare_compare(&runner, &compare_ticket, &CancelToken::new(), 0)
            .await
            .expect("real git compare should succeed");
        assert!(engine.commit_compare(&compare_ticket, compared));

        let map = engine.comparisons();
        assert_eq!(map["refs/heads/clean"].merge, MergePreview::Clean);
        assert!(matches!(
            map["refs/heads/conflict"].merge,
            MergePreview::Conflicts(ref paths) if paths == &vec!["shared.txt".to_owned()]
        ));

        // 1. select_first_if_needed：空选时选中首项，已选仍在可见列表中不动，已选消失后改选新首项。
        let visible = vec![
            "refs/heads/clean".to_owned(),
            "refs/heads/conflict".to_owned(),
            "refs/heads/orphan".to_owned(),
        ];
        let ticket_clean = engine
            .select_first_if_needed(&visible, true)
            .expect("should auto-select first visible branch");
        assert_eq!(ticket_clean.branch_id, "refs/heads/clean");
        assert!(engine.select_first_if_needed(&visible, true).is_none());

        let fork_clean = engine
            .prepare_detail(&runner, &ticket_clean, &CancelToken::new())
            .await
            .expect("fork point for clean should succeed");
        assert_eq!(fork_clean, base_commit);

        let opened = engine
            .commit_detail(&ticket_clean, Some(fork_clean.clone()))
            .expect("commit_detail should open comparison");
        assert_eq!(opened.base_oid, base_commit);
        assert_eq!(opened.target_oid, clean_oid);
        assert_eq!(engine.comparison.base().unwrap().id, base_commit);
        assert_eq!(engine.comparison.target().unwrap().id, clean_oid);

        // 已选分支不在新可见列表中时改选新首项（orphan），同时使旧票据失效。
        let only_orphan = vec!["refs/heads/orphan".to_owned()];
        let ticket_orphan = engine
            .select_first_if_needed(&only_orphan, true)
            .expect("should select orphan when previous selection disappeared");
        assert!(
            engine
                .commit_detail(&ticket_clean, Some(base_commit))
                .is_none()
        );

        // orphan 无共同历史：prepare_detail 自动回退至 base_oid（main_oid）。
        let fork_orphan = engine
            .prepare_detail(&runner, &ticket_orphan, &CancelToken::new())
            .await
            .expect("fork point for orphan should fallback to base_oid");
        assert_eq!(fork_orphan, main_oid);

        let opened_orphan = engine
            .commit_detail(&ticket_orphan, Some(fork_orphan))
            .expect("commit_detail for orphan should succeed");
        assert_eq!(opened_orphan.base_oid, main_oid);
        assert_eq!(opened_orphan.target_oid, orphan_oid);
    });
}

#[test]
fn repository_handle_integration_events_and_close_cleanup() {
    let core = CoreEngine::in_memory();
    let handle = core.open_repository_handle();
    handle.open(EngineRepositoryLocation::local("/tmp/branches-review-repo"));

    let events: Arc<Mutex<Vec<(u64, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let events_for_sink = Arc::clone(&events);
    let handle_weak = Arc::downgrade(&handle);

    let sub_id = handle.subscribe(Arc::new(move |event| {
        if let RepositoryEngineEvent::BranchesReviewUpdated {
            revision,
            item_count,
        } = event
        {
            // 在事件回调内直接重入读取 snapshot，验证回调绝不在持锁期间调用。
            if let Some(strong) = handle_weak.upgrade() {
                let snap = strong.branches_review.snapshot();
                assert!(snap.revision >= revision);
            }

            events_for_sink.lock().unwrap().push((revision, item_count));
        }
    }));

    let snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), None),
            make_ref("refs/heads/feat-1", &fake_oid(2), None),
            make_ref("refs/remotes/origin/feat-2", &fake_oid(3), None),
        ],
        vec!["origin"],
        HashMap::new(),
    );

    let plan =
        handle
            .branches_review
            .update_snapshot(Some(snapshot), Some("main".to_owned()), true);
    assert!(matches!(plan, BranchesReviewComparePlan::Run(_)));

    handle.branches_review.update_search_text("feat");
    assert_eq!(handle.branches_review.branch_search_text(), "feat");

    {
        let recorded = events.lock().unwrap();
        assert!(recorded.len() >= 2);
        assert_eq!(recorded.last().unwrap().1, 2);
    }

    // detach_repository 会调用 branches_review.close() 彻底清理状态并广播 item_count == 0。
    handle.detach_repository();
    assert!(handle.branches_review.resolved_base().is_none());
    assert!(handle.branches_review.branch_search_text().is_empty());
    assert!(handle.branches_review.searches_branch_names());
    assert!(!handle.branches_review.is_comparing());

    {
        let recorded = events.lock().unwrap();
        assert_eq!(recorded.last().unwrap().1, 0);
    }

    handle.unsubscribe(sub_id);
    handle.close();
}

#[test]
fn packed_list_item_indices_match_list_items_across_all_filters_and_sorts() {
    let engine = BranchesReviewStateEngine::new(Arc::new(InMemoryPersistence::default()));
    let snapshot = make_snapshot(
        vec![
            make_ref("refs/heads/main", &fake_oid(1), Some(NOW_SECS)),
            make_ref("refs/heads/feat-10", &fake_oid(2), Some(NOW_SECS - 10.0)),
            make_ref(
                "refs/heads/feat-2",
                &fake_oid(3),
                Some(NOW_SECS - 200.0 * 86_400.0),
            ),
            make_ref("refs/heads/中文分支", &fake_oid(4), None),
            make_ref(
                "refs/remotes/origin/feat-remote",
                &fake_oid(5),
                Some(NOW_SECS - 50.0),
            ),
        ],
        vec!["origin"],
        HashMap::new(),
    );

    let plan = engine.update_snapshot(Some(snapshot.clone()), Some("main".to_owned()), true);

    if let BranchesReviewComparePlan::Run(ticket) = plan {
        let mut comparisons = HashMap::new();
        comparisons.insert(
            "refs/heads/feat-10".to_owned(),
            BranchComparison {
                divergence: crate::references::comparison::ReferenceDivergence {
                    ahead: 1,
                    behind: 0,
                },
                merge: MergePreview::Clean,
            },
        );
        comparisons.insert(
            "refs/heads/feat-2".to_owned(),
            BranchComparison {
                divergence: crate::references::comparison::ReferenceDivergence {
                    ahead: 1,
                    behind: 1,
                },
                merge: MergePreview::Conflicts(vec!["a.swift".to_owned()]),
            },
        );
        engine.commit_compare(&ticket, comparisons);
    }

    let mut conditions = HashMap::new();
    conditions.insert(
        "refs/heads/feat-2".to_owned(),
        BranchCondition {
            last_updated: Some(NOW_SECS - 200.0 * 86_400.0),
            missing_upstream: Some("origin/feat-2".to_owned()),
            is_base: false,
        },
    );

    let mut prs = HashMap::new();
    prs.insert(
        "feat-10".to_owned(),
        make_pr("feat-10", &fake_oid(2), PullRequestState::Open),
    );
    prs.insert(
        "feat-remote".to_owned(),
        make_pr("feat-remote", &fake_oid(5), PullRequestState::Closed),
    );

    let filters = [
        (BranchesReviewFilter::All, 0_u8),
        (BranchesReviewFilter::Stale, 1_u8),
        (BranchesReviewFilter::Active, 2_u8),
        (BranchesReviewFilter::TrackingError, 3_u8),
        (BranchesReviewFilter::Mergeable, 4_u8),
        (BranchesReviewFilter::MergeConflicts, 5_u8),
        (BranchesReviewFilter::WithPullRequest, 6_u8),
        (BranchesReviewFilter::WithoutPullRequest, 7_u8),
    ];

    for search in ["", "ft", "中文"] {
        engine.update_search_text(search);

        for &(filter, filter_tag) in &filters {
            for &(sort, sort_tag) in &[
                (BranchesReviewSort::Name, 0_u8),
                (BranchesReviewSort::Date, 1_u8),
            ] {
                for &ascending in &[true, false] {
                    let expected = engine.list_items(
                        &conditions,
                        filter,
                        sort,
                        ascending,
                        3,
                        Some(&prs),
                        NOW_SECS,
                    );

                    let mut input = Vec::new();
                    input.push(filter_tag);
                    input.push(sort_tag);
                    input.push(u8::from(ascending));
                    input.extend_from_slice(&3_i64.to_le_bytes());
                    input.extend_from_slice(&NOW_SECS.to_le_bytes());
                    // bit 0 = knows_pull_requests, bit 1 = needs_remote_names
                    input.push(0b11_u8);

                    input.extend_from_slice(&(conditions.len() as u32).to_le_bytes());

                    for (ref_id, cond) in &conditions {
                        let id_bytes = ref_id.as_bytes();
                        input.extend_from_slice(&(id_bytes.len() as u32).to_le_bytes());
                        input.extend_from_slice(id_bytes);
                        input.push(u8::from(cond.last_updated.is_some()));
                        input.extend_from_slice(&cond.last_updated.unwrap_or(0.0).to_le_bytes());
                        let mut c_flags = 0_u8;

                        if cond.missing_upstream.is_some() {
                            c_flags |= 1 << 0;
                        }

                        if cond.is_base {
                            c_flags |= 1 << 1;
                        }

                        input.push(c_flags);
                    }

                    let open_names: Vec<&str> = prs
                        .iter()
                        .filter_map(|(k, pr)| {
                            (pr.state == PullRequestState::Open).then_some(k.as_str())
                        })
                        .collect();
                    input.extend_from_slice(&(open_names.len() as u32).to_le_bytes());

                    for name in open_names {
                        let bytes = name.as_bytes();
                        input.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                        input.extend_from_slice(bytes);
                    }

                    let out = engine.list_item_indices_packed(&input);
                    let mut off = 0_usize;
                    let count = u32::from_le_bytes(out[off..off + 4].try_into().unwrap()) as usize;
                    off += 4;

                    let mut actual_ids = Vec::with_capacity(count);
                    let mut actual_remote_names = Vec::with_capacity(count);

                    for _ in 0..count {
                        let ref_idx =
                            u32::from_le_bytes(out[off..off + 4].try_into().unwrap()) as usize;
                        off += 4;
                        let rlen = u32::from_le_bytes(out[off..off + 4].try_into().unwrap());
                        off += 4;
                        let reference = &snapshot.references[ref_idx];
                        let remote_name = if rlen == u32::MAX {
                            reference.name().to_owned()
                        } else {
                            let end = off + rlen as usize;
                            let s = std::str::from_utf8(&out[off..end]).unwrap().to_owned();
                            off = end;
                            s
                        };
                        actual_ids.push(reference.id.clone());
                        actual_remote_names.push(remote_name);
                    }

                    assert_eq!(off, out.len());

                    let expected_ids: Vec<String> = expected
                        .items
                        .iter()
                        .map(|i| i.reference.id.clone())
                        .collect();
                    let expected_remote_names: Vec<String> = expected
                        .items
                        .iter()
                        .map(|i| i.remote_branch_name.clone())
                        .collect();

                    assert_eq!(actual_ids, expected_ids);
                    assert_eq!(actual_remote_names, expected_remote_names);
                }
            }
        }
    }
}
