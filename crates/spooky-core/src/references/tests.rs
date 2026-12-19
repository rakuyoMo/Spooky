//! 引用与分支的结构化输出以及跨平台 Git 操作回归测试。

use std::collections::HashMap;

use crate::git::test_support::TempGitRepo;
use crate::git::{GitErrorKind, GitRunner};
use crate::runtime::CancelToken;

use super::branches::{self, BranchCreation};
use super::comparison::{self, MergePreview, ReferenceDivergence};
use super::metadata::{self, BranchFlag};
use super::names::{self, ReferenceNameProblem};
use super::remotes;
use super::snapshot::{self, parse_references};
use super::{ReferenceError, args};

/// 复用真实 Git 引用夹具，验证符号引用、剥离对象和中英文标签说明，以及截断输出。
#[test]
fn reference_output_fixture() {
    let data = include_bytes!("../../../../Tests/SpookyKitTests/Fixtures/refs.bin");
    let references = parse_references(data).unwrap();
    let by_id: HashMap<_, _> = references
        .iter()
        .map(|reference| (reference.id.as_str(), reference))
        .collect();
    assert_eq!(references.len(), 7);

    let main = by_id["refs/heads/main"];
    assert_eq!(main.upstream.as_deref(), Some("refs/remotes/origin/main"));
    assert_eq!(main.upstream_remote.as_deref(), Some("origin"));
    assert_eq!(main.upstream_branch.as_deref(), Some("refs/heads/main"));
    assert_eq!(main.timestamp, Some(1_775_369_228.0));
    assert_eq!(main.message, None);

    let annotated = by_id["refs/tags/v1.0"];
    assert_eq!(annotated.object_type, "commit");
    assert_eq!(
        annotated.object_id,
        by_id["refs/remotes/origin/main"].object_id
    );
    assert_eq!(annotated.timestamp, Some(1_778_051_289.0));
    assert_eq!(
        annotated.message.as_deref(),
        Some("Release “1.0”\n\n第一行说明\nsecond line")
    );
    assert_eq!(by_id["refs/tags/light"].message, None);
    assert_eq!(
        by_id["refs/remotes/origin/HEAD"].symbolic_target.as_deref(),
        Some("refs/remotes/origin/main")
    );

    assert!(parse_references(b"").unwrap().is_empty());
    assert!(matches!(
        parse_references(&data[..data.len() - 1]),
        Err(ReferenceError::MalformedOutput(context)) if context == "for-each-ref"
    ));
}

/// Git 配置的布尔形式、带点和斜杠的分支名及损坏记录。
#[test]
fn branch_metadata_output() {
    let data = concat!(
        "branch.with.dot/sp ace.spooky-pinned\0",
        "branch.with.dot/sp ace.spooky-archived\nYeS\0",
        "branch.with.dot/sp ace.spooky-parent\nrefs/heads/基准\0",
        "branch.with.dot/sp ace.spooky-skip-auto-archive\non\0",
        "branch.with.dot/sp ace.spooky-archive-review\nfalse\0",
        "branch.side.spooky-archived\n\0",
    );

    let parsed = metadata::parse(data.as_bytes()).unwrap();
    let values = &parsed["refs/heads/with.dot/sp ace"];
    assert!(values.is_pinned && values.is_archived && values.skips_auto_archive);
    assert!(!values.needs_archive_review);
    assert_eq!(values.parent.as_deref(), Some("refs/heads/基准"));
    assert!(parsed["refs/heads/side"].is_archived);
    assert!(matches!(
        metadata::parse(b"branch.spooky-pinned\ntrue\0"),
        Err(ReferenceError::MalformedOutput(context)) if context == "branch config"
    ));
}

/// 双向计数与批量合并的结构化输出拒绝错位，冲突路径中的 NUL 以外字符保持原样。
#[test]
fn comparison_output() {
    assert_eq!(
        comparison::parse_divergence(b"3\t27\n").unwrap(),
        ReferenceDivergence {
            ahead: 3,
            behind: 27
        }
    );

    for data in [b"3 -1".as_slice(), b"1", b"1 2 3", b"a 2"] {
        assert!(matches!(
            comparison::parse_divergence(data),
            Err(ReferenceError::MalformedOutput(context)) if context == "rev-list"
        ));
    }

    let tree1 = "a".repeat(40);
    let tree256 = "b".repeat(64);
    let path = "dir/it's \"引号\" *?\n换行.txt";
    let data = format!("1\0{tree1}\0\x000\0{tree256}\0{path}\0other\0\0");
    assert_eq!(
        comparison::parse_merge_batch(data.as_bytes(), 2).unwrap(),
        vec![
            MergePreview::Clean,
            MergePreview::Conflicts(vec![path.to_owned(), "other".to_owned()])
        ]
    );
    assert!(comparison::parse_merge_batch(b"", 0).unwrap().is_empty());

    for (data, count) in [
        (format!("1\0{tree1}\0\0"), 2),
        (format!("2\0{tree1}\0\0"), 1),
        ("1\0not-a-tree\0\0".to_owned(), 1),
        (format!("1\0{tree1}\0"), 1),
        (format!("0\0{tree1}\0a.txt"), 1),
    ] {
        assert!(matches!(
            comparison::parse_merge_batch(data.as_bytes(), count),
            Err(ReferenceError::MalformedOutput(context)) if context == "merge-tree"
        ));
    }
}

/// 输入规范化保留分支专有规则；本机先拒绝表达式，Git 拒绝时附带原始命令结果。
#[tokio::test]
async fn reference_name_rules() {
    for (input, expected) in [
        ("feature x\ty", "feature-x-y"),
        ("a~b:c?d*e[f", "a-b-c-d-e-f"),
        ("a^b\\c", "abc"),
        ("-topic", "-topic"),
        ("a..b//c", "a.b/c"),
        ("main@{1}", "main1}"),
        ("x.lock.lock", "x"),
        ("/.hidden/.b", "hidden/b"),
        ("功能/v1.2", "功能/v1.2"),
        ("cafe\u{301}", "café"),
        ("功能\u{200b}分支", "功能-分支"),
    ] {
        assert_eq!(names::normalize_name(input, true), expected);
    }

    assert_eq!(names::normalize_name("-.a~b//c.lock", false), "ab/c.lock");

    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    for (name, problem, from_git) in [
        ("-x", ReferenceNameProblem::LeadingHyphen, false),
        ("a\u{1}b", ReferenceNameProblem::Character, false),
        ("main@{1}", ReferenceNameProblem::Sequence, false),
        ("HEAD", ReferenceNameProblem::Ambiguous, false),
        (&"a".repeat(40), ReferenceNameProblem::Ambiguous, false),
        ("a/.b", ReferenceNameProblem::Component, true),
        ("a b", ReferenceNameProblem::Character, true),
        ("a..b", ReferenceNameProblem::Sequence, true),
        ("x/", ReferenceNameProblem::Boundary, true),
        ("x.lock", ReferenceNameProblem::Component, true),
    ] {
        let error = names::validate_branch(&runner, name, cancel.clone())
            .await
            .unwrap_err();
        let ReferenceError::InvalidName {
            name: rejected,
            problem: actual,
            output,
        } = error
        else {
            panic!("分支名应被判定为无效");
        };
        assert_eq!(rejected, name);
        assert_eq!(actual, Some(problem));

        if from_git {
            let output = output.expect("Git 拒绝分支名称时保留结果");
            assert_eq!(output.exit_code(), Some(128));
            assert!(String::from_utf8_lossy(&output.stderr).contains("is not a valid branch name"));
        } else {
            assert!(output.is_none());
        }
    }

    names::validate_branch(&runner, "@", cancel.clone())
        .await
        .unwrap();

    for name in [
        "feature/v1.2/功能",
        "release-1.0",
        "it's",
        "a\"b",
        &"a".repeat(39),
    ] {
        names::validate_branch(&runner, name, cancel.clone())
            .await
            .unwrap();
        names::validate_tag(&runner, name, cancel.clone())
            .await
            .unwrap();
    }

    for name in [
        "",
        "--upload-pack=touch",
        "a\nb",
        "a\u{7f}",
        "x.lock",
        "/x",
        "HEAD",
        &"0".repeat(64),
    ] {
        assert!(matches!(
            names::validate_tag(&runner, name, cancel.clone()).await,
            Err(ReferenceError::InvalidName { .. })
        ));
        assert!(matches!(
            names::validate_remote(&runner, name, cancel.clone()).await,
            Err(ReferenceError::InvalidName { .. })
        ));
    }

    for name in ["origin", "team/上游.二"] {
        names::validate_remote(&runner, name, cancel.clone())
            .await
            .unwrap();
    }

    for name in [".", "..", "a=b", "x.url=evil"] {
        assert!(matches!(
            names::validate_remote(&runner, name, cancel.clone()).await,
            Err(ReferenceError::InvalidName { .. })
        ));
    }

    // Fetch 要求两侧都有引用，push 可用空来源删除，也可省略目标。
    for (refspec, push) in [
        ("+refs/heads/*:refs/remotes/origin/*", false),
        ("refs/heads/main:refs/remotes/origin/main", false),
        ("refs/tags/*:refs/tags/*", false),
        ("HEAD:refs/for/main", true),
        (":refs/heads/old", true),
        ("refs/heads/main", true),
        ("+refs/heads/*:refs/heads/*", true),
    ] {
        names::validate_refspec(&runner, refspec, push, cancel.clone())
            .await
            .unwrap();
    }

    for (refspec, push) in [
        ("", false),
        ("+", false),
        ("refs/heads/*:refs/remotes/origin/main", false),
        ("HEAD", false),
        (":refs/heads/old", false),
        ("a:b:c", false),
        ("-x:refs/heads/x", false),
        ("refs/heads/a b:refs/heads/a", false),
        ("refs/heads/*/*:refs/remotes/o/*/*", false),
        ("refs/heads/x:refs/heads/y\n", false),
        ("refs/heads/x@{1}:refs/heads/x", false),
        ("refs/heads/x:-y", false),
        (":", true),
        ("--force:refs/heads/x", true),
        ("HEAD:refs/for/*", true),
    ] {
        assert!(matches!(
            names::validate_refspec(&runner, refspec, push, cancel.clone()).await,
            Err(ReferenceError::InvalidRefspec(value)) if value == refspec
        ));
    }

    for url in [
        "git@github.com:owner/repo.git",
        "https://example.com/a b.git",
        "../remote.git",
        "/srv/仓库.git",
    ] {
        remotes::validate_url(url).unwrap();
    }

    for url in [
        "",
        " https://example.com/x.git",
        "-oProxyCommand=touch",
        "ssh://x\n-oProxyCommand",
        "a\0b",
    ] {
        assert!(matches!(
            remotes::validate_url(url),
            Err(ReferenceError::InvalidUrl(_))
        ));
    }
}

/// 快照、上游计数与分支整理读自同一组引用，分支改名时子分支的设置随之更新。
#[tokio::test]
async fn snapshot_tracks_upstreams_and_parent_metadata() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();
    let empty = snapshot::snapshot(&runner, cancel.clone()).await.unwrap();
    assert!(empty.references.is_empty() && empty.remotes.is_empty());

    run(&runner, ["commit", "--allow-empty", "-m", "root"]).await;
    branches::create(
        &runner,
        BranchCreation {
            name: "team/基准",
            start: "refs/heads/main",
            track: false,
            checkout: false,
            pinned: true,
            parent: None,
        },
        cancel.clone(),
    )
    .await
    .unwrap();
    branches::create(
        &runner,
        BranchCreation {
            name: "topic",
            start: "refs/heads/team/基准",
            track: true,
            checkout: false,
            pinned: false,
            parent: Some("refs/heads/team/基准"),
        },
        cancel.clone(),
    )
    .await
    .unwrap();

    run(&runner, ["switch", "topic"]).await;
    run(&runner, ["commit", "--allow-empty", "-m", "topic"]).await;
    run(&runner, ["switch", "main"]).await;
    run(
        &runner,
        ["config", "remote.example.team.url", "placeholder.git"],
    )
    .await;
    run(&runner, ["config", "remote.pushDefault", "example.team"]).await;

    let snapshot = snapshot::snapshot(&runner, cancel.clone()).await.unwrap();

    // 没有跟踪引用的远端仍出现在快照中；全局远端选项不提供额外名字。
    assert_eq!(snapshot.remotes, vec!["example.team"]);
    assert_eq!(snapshot.remote_settings_digests.len(), 1);
    assert_eq!(
        snapshot::base_branches(&snapshot.references, &snapshot.metadata),
        vec!["refs/heads/main", "refs/heads/team/基准"]
    );
    assert!(snapshot.metadata["refs/heads/team/基准"].is_pinned);
    let expected = ReferenceDivergence {
        ahead: 1,
        behind: 0,
    };

    let upstream = comparison::divergences(&runner, &snapshot.references, None, cancel.clone())
        .await
        .unwrap();
    assert_eq!(upstream["refs/heads/topic"], expected);
    let parent = comparison::divergences(
        &runner,
        &snapshot.references,
        Some(snapshot.metadata),
        cancel.clone(),
    )
    .await
    .unwrap();
    assert_eq!(parent["refs/heads/topic"], expected);

    branches::rename(&runner, "refs/heads/team/基准", "renamed", cancel.clone())
        .await
        .unwrap();
    let renamed = metadata::read(&runner, cancel.clone()).await.unwrap();
    assert!(renamed["refs/heads/renamed"].is_pinned);
    assert_eq!(
        renamed["refs/heads/topic"].parent.as_deref(),
        Some("refs/heads/renamed")
    );

    // 各归档标记独立存储，审阅只清除待审阅，取消归档时仍保留跳过自动归档。
    let topic = ["refs/heads/topic".to_owned()];
    metadata::set_flag(
        &runner,
        &topic,
        BranchFlag::SkipsAutoArchive(true),
        cancel.clone(),
    )
    .await
    .unwrap();
    metadata::set_flag(
        &runner,
        &topic,
        BranchFlag::Archived {
            value: true,
            review: true,
        },
        cancel.clone(),
    )
    .await
    .unwrap();
    assert!(
        metadata::read(&runner, cancel.clone()).await.unwrap()["refs/heads/topic"]
            .needs_archive_review
    );
    metadata::set_flag(&runner, &topic, BranchFlag::ArchiveReviewed, cancel.clone())
        .await
        .unwrap();
    let reviewed = metadata::read(&runner, cancel.clone()).await.unwrap();
    assert!(
        reviewed["refs/heads/topic"].is_archived
            && !reviewed["refs/heads/topic"].needs_archive_review
    );

    metadata::set_flag(
        &runner,
        &topic,
        BranchFlag::Archived {
            value: false,
            review: false,
        },
        cancel.clone(),
    )
    .await
    .unwrap();

    // Git 保留跟踪配置中的原上游名称，整理状态提示缺失，双向计数跳过该上游。
    branches::delete(
        &runner,
        &["refs/heads/renamed".to_owned()],
        true,
        cancel.clone(),
    )
    .await
    .unwrap();
    let deleted = snapshot::snapshot(&runner, cancel.clone()).await.unwrap();
    let conditions = snapshot::conditions(&deleted.references, &deleted.metadata, None);
    assert_eq!(
        conditions["refs/heads/topic"].missing_upstream.as_deref(),
        Some("refs/heads/team/基准")
    );
    assert!(conditions["refs/heads/main"].is_base);
    assert!(!conditions["refs/heads/topic"].is_base);
    assert!(!deleted.metadata["refs/heads/topic"].needs_archive_review);
    assert!(deleted.metadata["refs/heads/topic"].skips_auto_archive);
    assert!(
        comparison::divergences(&runner, &deleted.references, None, cancel)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 工作树占用必须在写上游前被发现，保留原有上游与当前 HEAD。
#[tokio::test]
async fn tracking_checkout_does_not_change_occupied_branch() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    run(&runner, ["commit", "--allow-empty", "-m", "root"]).await;
    run(&runner, ["branch", "topic"]).await;
    run(&runner, ["branch", "next"]).await;
    branches::set_upstream(
        &runner,
        "refs/heads/topic",
        "refs/heads/main",
        cancel.clone(),
    )
    .await
    .unwrap();

    let linked = repo.path().join("linked");
    run(
        &runner,
        ["worktree", "add", "--", &linked.to_string_lossy(), "topic"],
    )
    .await;
    let error = branches::checkout_tracking(&runner, "refs/heads/topic", "refs/heads/next", cancel)
        .await
        .unwrap_err();
    let ReferenceError::CheckedOutInWorktree { name, path } = error else {
        panic!("应返回占用分支的工作树");
    };

    assert_eq!(name, "topic");
    assert_eq!(
        std::fs::canonicalize(path).unwrap(),
        std::fs::canonicalize(linked).unwrap()
    );
    assert_eq!(
        run(
            &runner,
            ["rev-parse", "--symbolic-full-name", "topic@{upstream}"]
        )
        .await
        .trim(),
        "refs/heads/main"
    );
    assert_eq!(
        run(&runner, ["symbolic-ref", "HEAD"]).await.trim(),
        "refs/heads/main"
    );
}

/// 先快进可更新的分支，并保留分叉与未合并删除的 Git 保护。
#[tokio::test]
async fn fast_forward_and_partial_branch_deletion() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    run(&runner, ["commit", "--allow-empty", "-m", "root"]).await;
    run(&runner, ["branch", "topic"]).await;
    run(&runner, ["branch", "merged"]).await;
    run(&runner, ["branch", "base"]).await;
    run(&runner, ["switch", "base"]).await;
    run(&runner, ["commit", "--allow-empty", "-m", "upstream"]).await;
    run(&runner, ["switch", "main"]).await;
    branches::set_upstream(
        &runner,
        "refs/heads/topic",
        "refs/heads/base",
        cancel.clone(),
    )
    .await
    .unwrap();
    branches::fast_forward(&runner, "refs/heads/topic", None, cancel.clone())
        .await
        .unwrap();

    let topic = branches::resolve(&runner, "refs/heads/topic", cancel.clone())
        .await
        .unwrap();
    let base = branches::resolve(&runner, "refs/heads/base", cancel.clone())
        .await
        .unwrap();
    assert_eq!(topic, base);
    branches::fast_forward(&runner, "refs/heads/topic", None, cancel.clone())
        .await
        .unwrap();

    // 当前分支与未设置上游的分支各自返回原因。
    branches::set_upstream(
        &runner,
        "refs/heads/main",
        "refs/heads/base",
        cancel.clone(),
    )
    .await
    .unwrap();
    assert!(matches!(
        branches::fast_forward(&runner, "refs/heads/main", None, cancel.clone()).await,
        Err(ReferenceError::CurrentBranch(name)) if name == "main"
    ));
    assert!(matches!(
        branches::fast_forward(&runner, "refs/heads/merged", None, cancel.clone()).await,
        Err(ReferenceError::Git(error)) if error.kind == GitErrorKind::NoUpstream
    ));

    let tracked = ["refs/heads/topic".to_owned()];
    metadata::set_flag(&runner, &tracked, BranchFlag::Pinned(true), cancel.clone())
        .await
        .unwrap();
    branches::unset_upstream(&runner, &tracked[0], cancel.clone())
        .await
        .unwrap();
    let unset = snapshot::snapshot(&runner, cancel.clone()).await.unwrap();
    assert!(
        unset
            .references
            .iter()
            .any(|reference| reference.id == tracked[0] && reference.upstream.is_none())
    );
    assert!(unset.metadata[&tracked[0]].is_pinned);
    branches::set_upstream(&runner, &tracked[0], "refs/heads/base", cancel.clone())
        .await
        .unwrap();

    run(&runner, ["switch", "topic"]).await;
    run(&runner, ["commit", "--allow-empty", "-m", "unmerged topic"]).await;
    run(&runner, ["switch", "main"]).await;

    assert!(matches!(
        branches::fast_forward(&runner, "refs/heads/topic", None, cancel.clone()).await,
        Err(ReferenceError::Diverged { branch, upstream }) if branch == "topic" && upstream == "refs/heads/base"
    ));

    let error = branches::delete(
        &runner,
        &[
            "refs/heads/topic".to_owned(),
            "refs/heads/merged".to_owned(),
        ],
        false,
        cancel.clone(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        ReferenceError::UnmergedBranches(names, git)
            if names == ["refs/heads/topic"] && git.kind == GitErrorKind::BranchNotMerged
    ));

    let remaining = snapshot::snapshot(&runner, cancel).await.unwrap();
    assert!(
        remaining
            .references
            .iter()
            .any(|reference| reference.id == "refs/heads/topic")
    );
    assert!(
        !remaining
            .references
            .iter()
            .any(|reference| reference.id == "refs/heads/merged")
    );
}

/// 分支相对同一基准可落到五种结论，无共同历史的分支不影响其它预览。
#[tokio::test]
async fn branch_comparison_keeps_results_when_batch_falls_back() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();
    let conflict_path = "dir with space/冲突.txt";

    repo.write_file(conflict_path, b"root\n");
    repo.commit_all("root");
    run(&runner, ["branch", "merged"]).await;

    run(&runner, ["switch", "-c", "conflict"]).await;
    repo.write_file(conflict_path, b"conflict\n");
    repo.commit_all("conflict");

    run(&runner, ["switch", "-c", "clean", "main"]).await;
    repo.write_file("added.txt", b"clean\n");
    repo.commit_all("clean");

    run(&runner, ["switch", "main"]).await;
    repo.write_file(conflict_path, b"main\n");
    repo.commit_all("main");

    run(&runner, ["switch", "-c", "ahead"]).await;
    run(&runner, ["commit", "--allow-empty", "-m", "ahead"]).await;
    run(&runner, ["switch", "--orphan", "lone"]).await;
    run(&runner, ["commit", "--allow-empty", "-m", "lone"]).await;

    let snapshot = snapshot::snapshot(&runner, cancel.clone()).await.unwrap();
    let mut branches: HashMap<_, _> = snapshot
        .references
        .into_iter()
        .map(|reference| (reference.id, reference.object_id))
        .collect();
    let base = branches.remove("refs/heads/main").unwrap();
    let result = comparison::compare(&runner, &branches, &base, cancel.clone())
        .await
        .unwrap();

    assert_eq!(result["refs/heads/merged"].merge, MergePreview::Unchanged);
    assert_eq!(
        result["refs/heads/merged"].divergence,
        ReferenceDivergence {
            ahead: 0,
            behind: 1
        }
    );
    assert_eq!(result["refs/heads/ahead"].merge, MergePreview::Clean);
    assert_eq!(
        result["refs/heads/ahead"].divergence,
        ReferenceDivergence {
            ahead: 1,
            behind: 0
        }
    );
    assert_eq!(result["refs/heads/clean"].merge, MergePreview::Clean);
    assert_eq!(
        result["refs/heads/conflict"].merge,
        MergePreview::Conflicts(vec![conflict_path.to_owned()])
    );
    assert!(matches!(
        result["refs/heads/lone"].merge,
        MergePreview::Unavailable(_)
    ));
    assert_eq!(
        comparison::fork_point(&runner, &branches["refs/heads/lone"], &base, cancel.clone())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        comparison::fork_point(&runner, &branches["refs/heads/conflict"], &base, cancel)
            .await
            .unwrap()
            .as_ref(),
        Some(&branches["refs/heads/merged"])
    );
}

/// 远端分支重命名拒绝覆盖已知引用，允许带斜杠的名字并核对删除结果。
#[tokio::test]
async fn remote_branch_rename_and_deletion() {
    let repository = TempGitRepo::new();
    let remote = TempGitRepo::new();
    let runner = repository.runner();
    let remote_runner = remote.runner();
    let cancel = CancelToken::new();

    run(&runner, ["commit", "--allow-empty", "-m", "root"]).await;
    run(&runner, ["remote", "add", "origin", remote.path_str()]).await;
    run(
        &runner,
        [
            "push",
            "origin",
            "HEAD:refs/heads/old",
            "HEAD:refs/heads/exists",
        ],
    )
    .await;

    assert!(matches!(
        branches::rename_remote_branch(&runner, "old", "origin", "exists", None, cancel.clone()).await,
        Err(ReferenceError::RemoteBranchExists { name, remote }) if name == "exists" && remote == "origin"
    ));
    branches::rename_remote_branch(&runner, "old", "origin", "new/名", None, cancel.clone())
        .await
        .unwrap();
    let renamed = snapshot::snapshot(&remote_runner, cancel.clone())
        .await
        .unwrap();
    assert!(
        renamed
            .references
            .iter()
            .any(|reference| reference.id == "refs/heads/new/名")
    );
    assert!(
        !renamed
            .references
            .iter()
            .any(|reference| reference.id == "refs/heads/old")
    );

    // 本机不知道同名远端引用时，租约拒绝覆盖并保留原分支。
    run(&runner, ["commit", "--allow-empty", "-m", "hidden"]).await;
    run(&runner, ["push", "origin", "HEAD:refs/heads/hidden"]).await;
    run(&runner, ["update-ref", "-d", "refs/remotes/origin/hidden"]).await;
    assert!(matches!(
        branches::rename_remote_branch(&runner, "new/名", "origin", "hidden", None, cancel.clone()).await,
        Err(ReferenceError::Git(error)) if error.kind == GitErrorKind::PushRejected
    ));

    // 先删本机分支，再移除远端上游及本机的跟踪引用。
    run(&runner, ["branch", "published"]).await;
    run(&runner, ["push", "-u", "origin", "published"]).await;
    branches::delete_with_upstream(
        &runner,
        "refs/heads/published",
        false,
        true,
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    let local = snapshot::snapshot(&runner, cancel.clone()).await.unwrap();
    assert!(
        !local
            .references
            .iter()
            .any(|reference| reference.id.ends_with("/published"))
    );

    branches::delete_remote_branches(
        &runner,
        &[
            "refs/heads/new/名".to_owned(),
            "refs/heads/hidden".to_owned(),
        ],
        "origin",
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    let deleted = snapshot::snapshot(&remote_runner, cancel).await.unwrap();
    let names: Vec<_> = deleted
        .references
        .iter()
        .map(|reference| reference.id.as_str())
        .collect();
    assert_eq!(names, ["refs/heads/exists"]);
}

/// 经隔离执行器设置真实 Git 测试现场并读回文本。
async fn run<const N: usize>(runner: &GitRunner, arguments: [&str; N]) -> String {
    let data = runner
        .run(&args(arguments), None, CancelToken::new())
        .await
        .unwrap();
    String::from_utf8(data).unwrap()
}
