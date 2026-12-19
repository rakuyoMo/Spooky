//! 远端、标签与工作树的跨平台 Git 测试。

use crate::git::test_support::TempGitRepo;
use crate::git::{GitErrorKind, GitRunner, PushLog, PushResult};
use crate::runtime::CancelToken;

use super::{ReferenceError, remotes, tags, worktrees};

/// 远端连接失败不写配置，改名、地址、refspec 与排除项读回后保持原有语义。
#[tokio::test]
async fn remote_configuration_lifecycle() {
    let repository = TempGitRepo::new();
    let target = TempGitRepo::new();
    target.write_file("seed", b"1\n");
    target.commit_all("first");
    let runner = repository.runner();
    let cancel = CancelToken::new();
    let missing_path = repository.path().join("missing.git");

    // 地址不可达时不创建远端。
    let error = remotes::add(
        &runner,
        "missing",
        &missing_path.to_string_lossy(),
        None,
        cancel.clone(),
    )
    .await
    .expect_err("不存在的远端");
    assert!(
        matches!(error, ReferenceError::Git(error) if error.kind == GitErrorKind::RemoteNotFound && error.result.exit_code() == Some(128))
    );
    assert!(
        remotes::configurations(&runner, cancel.clone())
            .await
            .unwrap()
            .is_empty()
    );

    remotes::add(
        &runner,
        "team/上游.仓库",
        target.path_str(),
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    run_text(&runner, &["fetch", "-q", "team/上游.仓库"]).await;

    assert!(matches!(
        remotes::add(&runner, "team/上游.仓库", target.path_str(), None, cancel.clone()).await,
        Err(ReferenceError::Git(error)) if error.result.exit_code() == Some(3)
    ));
    remotes::rename(&runner, "team/上游.仓库", "fork", cancel.clone())
        .await
        .unwrap();
    remotes::rename(&runner, "fork", "Fork", cancel.clone())
        .await
        .unwrap();
    assert_eq!(
        run_text(
            &runner,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/remotes/Fork/main"
            ]
        )
        .await,
        "refs/remotes/Fork/main"
    );
    remotes::set_url(
        &runner,
        target.path_str(),
        "Fork",
        true,
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    assert!(matches!(
        remotes::set_url(&runner, &missing_path.to_string_lossy(), "Fork", false, None, cancel.clone()).await,
        Err(ReferenceError::Git(error)) if error.kind == GitErrorKind::RemoteNotFound
    ));

    // 改动含通配符的 refspec 时按字面匹配，保留 Git 初始化的分支映射。
    let original = "+refs/tags/*:refs/tags/*";
    let replacement = "+refs/heads/release/*:refs/remotes/Fork/release/*";
    remotes::add_refspec(&runner, original, "Fork", false, cancel.clone())
        .await
        .unwrap();
    remotes::replace_refspec(
        &runner,
        original,
        replacement,
        "Fork",
        false,
        cancel.clone(),
    )
    .await
    .unwrap();
    remotes::add_refspec(&runner, "HEAD:refs/for/main", "Fork", true, cancel.clone())
        .await
        .unwrap();
    remotes::set_skips_fetch_all(&runner, true, "Fork", cancel.clone())
        .await
        .unwrap();

    let configurations = remotes::configurations(&runner, cancel.clone())
        .await
        .unwrap();
    let [remote] = configurations.as_slice() else {
        panic!("应只有改名后的远端");
    };

    assert_eq!(remote.name, "Fork");
    assert_eq!(remote.urls, [target.path_str()]);
    assert_eq!(remote.push_urls, [target.path_str()]);
    assert_eq!(
        remote.fetch_refspecs,
        ["+refs/heads/*:refs/remotes/Fork/*", replacement]
    );
    assert_eq!(remote.push_refspecs, ["HEAD:refs/for/main"]);
    assert!(remote.skips_fetch_all);

    // 清除不存在的可选配置可重试。
    remotes::unset_push_url(&runner, "Fork", cancel.clone())
        .await
        .unwrap();
    remotes::unset_push_url(&runner, "Fork", cancel.clone())
        .await
        .unwrap();
    remotes::remove_refspec(&runner, "HEAD:refs/for/main", "Fork", true, cancel.clone())
        .await
        .unwrap();
    remotes::remove_refspec(&runner, "HEAD:refs/for/main", "Fork", true, cancel.clone())
        .await
        .unwrap();
    remotes::set_skips_fetch_all(&runner, false, "Fork", cancel.clone())
        .await
        .unwrap();

    let configurations = remotes::configurations(&runner, cancel.clone())
        .await
        .unwrap();
    assert!(configurations[0].push_urls.is_empty());
    assert!(configurations[0].push_refspecs.is_empty());
    assert!(!configurations[0].skips_fetch_all);

    remotes::remove(&runner, "Fork", cancel.clone())
        .await
        .unwrap();
    assert!(
        remotes::configurations(&runner, cancel)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 标签说明决定标签类型，推送日志区分新建与已是最新，删除本地及远端互不影响。
#[tokio::test]
async fn tag_lifecycle_and_push_log() {
    let repository = TempGitRepo::new();
    repository.write_file("seed", b"1\n");
    repository.commit_all("first");

    let remote = TempGitRepo::new();
    let log = PushLog::new();
    let runner = repository.runner().recording(None, Some(log.clone()));
    let cancel = CancelToken::new();
    remotes::add(&runner, "origin", remote.path_str(), None, cancel.clone())
        .await
        .unwrap();

    tags::create(&runner, "v1", "HEAD", " \n", false, None, cancel.clone())
        .await
        .unwrap();
    tags::create(
        &runner,
        "发布/v2",
        "HEAD",
        "# 第一行\n\n说明",
        false,
        None,
        cancel.clone(),
    )
    .await
    .unwrap();

    assert_eq!(
        run_text(&runner, &["cat-file", "-t", "refs/tags/v1"]).await,
        "commit"
    );
    assert_eq!(
        run_text(&runner, &["cat-file", "-t", "refs/tags/发布/v2"]).await,
        "tag"
    );
    assert_eq!(
        run_text(
            &runner,
            &["for-each-ref", "--format=%(contents)", "refs/tags/发布/v2"]
        )
        .await,
        "# 第一行\n\n说明"
    );
    assert!(matches!(
        tags::create(&runner, "-v3", "HEAD", "", false, None, cancel.clone()).await,
        Err(ReferenceError::InvalidName { .. })
    ));
    assert_eq!(
        tags::create(&runner, "v3", "HEAD", " ", true, None, cancel.clone()).await,
        Err(ReferenceError::InvalidQuery)
    );
    for (name, revision) in [("v1", "HEAD"), ("v3", "no-such-revision")] {
        assert!(matches!(
            tags::create(&runner, name, revision, "", false, None, cancel.clone()).await,
            Err(ReferenceError::Git(error)) if error.result.exit_code().is_some_and(|code| code != 0)
        ));
    }

    // 两次发布使用真实 Git，记录的状态随远端存量变化。
    tags::publish(&runner, "v1", "origin", true, None, cancel.clone())
        .await
        .unwrap();
    assert_eq!(
        log.result_of("refs/tags/v1", "origin"),
        Some(PushResult::Created)
    );

    tags::publish(&runner, "v1", "origin", false, None, cancel.clone())
        .await
        .unwrap();
    assert_eq!(
        log.result_of("refs/tags/v1", "origin"),
        Some(PushResult::UpToDate)
    );

    tags::push_all(&runner, "origin", None, cancel.clone())
        .await
        .unwrap();
    let remote_runner = remote.runner();
    let tag_names = ["for-each-ref", "--format=%(refname)", "refs/tags"];
    assert_eq!(
        run_text(&remote_runner, &tag_names).await,
        "refs/tags/v1\nrefs/tags/发布/v2"
    );

    tags::delete(&runner, vec!["v1".into(), "发布/v2".into()], cancel.clone())
        .await
        .unwrap();
    assert!(run_text(&runner, &tag_names).await.is_empty());

    tags::delete_remote(&runner, vec!["发布/v2".into()], "origin", None, cancel)
        .await
        .unwrap();
    assert_eq!(run_text(&remote_runner, &tag_names).await, "refs/tags/v1");
    assert_eq!(
        tags::delete(&runner, Vec::new(), CancelToken::new()).await,
        Err(ReferenceError::InvalidQuery)
    );
}

/// 目录带空格或非 ASCII 字符时，工作树可以列出、移动、修复与删除。
#[tokio::test]
async fn worktree_lifecycle() {
    let repository = TempGitRepo::new();
    repository.write_file("seed", b"1\n");
    repository.commit_all("first");

    let runner = repository.runner();
    let cancel = CancelToken::new();
    let original = repository.path().join("侧树 a");
    let moved_name = if cfg!(windows) { "新处" } else { "新处\nb" };
    let moved = repository.path().join(moved_name);
    let repaired = repository.path().join("修复处");

    worktrees::add(
        &runner,
        &original.to_string_lossy(),
        "HEAD",
        true,
        false,
        None,
        cancel.clone(),
    )
    .await
    .unwrap();

    let listed = worktrees::list(&runner, cancel.clone()).await.unwrap();
    let [main, linked] = listed.as_slice() else {
        panic!("应有两棵工作树");
    };
    assert!(main.is_main && main.is_current);
    assert!(!linked.is_main && !linked.is_current && linked.branch.is_none());
    assert!(linked.path.ends_with("侧树 a"));

    // 锁定与失效的空说明都是有意义的值，不能丢掉标记。
    let original_path = original.to_string_lossy();
    run_text(&runner, &["worktree", "lock", "--", &original_path]).await;
    let locked = worktrees::list(&runner, cancel.clone()).await.unwrap();
    assert_eq!(locked[1].lock_reason.as_deref(), Some(""));
    run_text(&runner, &["worktree", "unlock", "--", &original_path]).await;

    // 从找到的清单项操作，移动时保留现场，并验证普通删除保护脏工作区。
    std::fs::write(original.join("untracked"), b"keep").unwrap();
    worktrees::move_worktree(
        &runner,
        &linked.path,
        &moved.to_string_lossy(),
        cancel.clone(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(moved.join("untracked")).unwrap(), b"keep");

    // 在链接工作树上查询时，包含换行的 Git 路径仍能用来识别当前工作树。
    let linked_runner = repository.runner_at(&moved);
    let linked_view = worktrees::list(&linked_runner, cancel.clone())
        .await
        .unwrap();
    assert!(!linked_view[0].is_current);
    assert!(
        linked_view
            .iter()
            .any(|tree| tree.is_current && tree.path.ends_with(moved_name))
    );

    assert!(matches!(
        worktrees::remove(&runner, &moved.to_string_lossy(), false, cancel.clone()).await,
        Err(ReferenceError::Git(error)) if error.result.exit_code().is_some_and(|code| code != 0)
    ));

    // 盘上改名后原位置仍留在 Git 登记中，只有指向同一 Git 目录的候选可以修复。
    std::fs::rename(&moved, &repaired).unwrap();
    let listed = worktrees::list(&runner, cancel.clone()).await.unwrap();
    let invalid = listed
        .iter()
        .find(|tree| tree.path.ends_with(moved_name))
        .unwrap();
    assert!(invalid.prunable_reason.is_some());
    assert_eq!(
        worktrees::validate_repair(
            &runner,
            &invalid.path,
            &moved.to_string_lossy(),
            cancel.clone()
        )
        .await,
        Err(ReferenceError::WorktreeRepair(
            worktrees::WorktreeRepairProblem::DirectoryMissing
        ))
    );

    // 目录里的 Git 登记既可以是相对路径，也必须落在本仓库。
    let git_file = repaired.join(".git");
    let old_git_file = std::fs::read_to_string(&git_file).unwrap();
    let git_path = std::path::Path::new(old_git_file.trim().strip_prefix("gitdir: ").unwrap());
    let inside_repo = git_path.strip_prefix(repository.path()).unwrap();
    let relative_git_path = std::path::Path::new("..").join(inside_repo);
    std::fs::write(
        &git_file,
        format!("gitdir: {}\n", relative_git_path.display()),
    )
    .unwrap();

    worktrees::validate_repair(
        &runner,
        &invalid.path,
        &repaired.to_string_lossy(),
        cancel.clone(),
    )
    .await
    .unwrap();
    worktrees::repair(&runner, &repaired.to_string_lossy(), cancel.clone())
        .await
        .unwrap();

    let listed = worktrees::list(&runner, cancel.clone()).await.unwrap();
    let linked = listed
        .iter()
        .find(|tree| tree.path.ends_with("修复处"))
        .unwrap();
    assert!(linked.prunable_reason.is_none());

    worktrees::remove(&runner, &linked.path, true, cancel.clone())
        .await
        .unwrap();
    assert_eq!(
        worktrees::list(&runner, cancel.clone())
            .await
            .unwrap()
            .len(),
        1
    );

    // 已检出的分支通常拒绝第二次检出，只有用户明确要求强制时才占用同一分支。
    let occupied = repository.path().join("重复");
    let occupied_path = occupied.to_string_lossy();
    assert!(matches!(
        worktrees::add(&runner, &occupied_path, "main", false, false, None, cancel.clone()).await,
        Err(ReferenceError::Git(error)) if error.result.exit_code() == Some(128)
    ));
    worktrees::add(
        &runner,
        &occupied_path,
        "main",
        false,
        true,
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    let listed = worktrees::list(&runner, cancel).await.unwrap();
    assert!(
        listed
            .iter()
            .any(|tree| !tree.is_main && tree.branch.as_deref() == Some("refs/heads/main"))
    );
}

/// 清单读取裸仓库的标记，并拒绝截断或缺少路径的记录。
#[tokio::test]
async fn parse_worktree_list() {
    let repository = TempGitRepo::new();
    run_text(&repository.runner(), &["init", "--bare", "bare.git"]).await;
    let bare = repository.runner_at(&repository.path().join("bare.git"));
    let output = bare
        .run(
            &super::args(["worktree", "list", "--porcelain", "-z"]),
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();

    let worktrees = worktrees::parse_list(&output).unwrap();
    let [main] = worktrees.as_slice() else {
        panic!("裸仓库只有主工作树");
    };
    assert!(main.is_main && main.is_bare && main.head.is_none());

    assert!(worktrees::parse_list(b"").unwrap().is_empty());

    for output in [b"worktree /x\0".as_slice(), b"HEAD abc\0\0"] {
        assert!(matches!(
            worktrees::parse_list(output),
            Err(ReferenceError::MalformedOutput(context)) if context == "worktree"
        ));
    }
}

/// 远端配置保留带点名称、换行的值和重复地址，跳过全局于所有远端的配置键。
#[tokio::test]
async fn remote_config_records_keep_order_and_reject_other_sections() {
    let repository = TempGitRepo::new();
    let runner = repository.runner();

    for (key, value) in [
        ("remote.pushdefault", "origin"),
        ("remote.origin.fork.url", "first\nsecond"),
        ("remote.origin.fork.url", "third"),
        ("remote.origin.fork.skipfetchall", ""),
    ] {
        run_text(&runner, &["config", "--local", "--add", key, value]).await;
    }

    let entries = remotes::configurations(&runner, CancelToken::new())
        .await
        .unwrap();
    let [origin] = entries.as_slice() else {
        panic!("应只有一个远端");
    };

    assert_eq!(origin.name, "origin.fork");
    assert_eq!(origin.urls, ["first\nsecond", "third"]);
    assert!(origin.skips_fetch_all);
    assert!(matches!(
        remotes::parse_configurations(b"user.name\nTester\0"),
        Err(ReferenceError::MalformedOutput(context)) if context == "remote config"
    ));
}

/// 拒绝边缘含空白的地址时保留地址上下文，遮盖 URL 中的密码。
#[test]
fn invalid_remote_url_redacts_password() {
    assert_eq!(
        remotes::validate_url(" https://user:private@example.invalid/repo"),
        Err(ReferenceError::InvalidUrl(
            " https://user:[REDACTED]@example.invalid/repo".to_owned()
        ))
    );
}

/// 推送解析拒绝缺失目标或摘要的结果。
#[test]
fn parse_push_rejects_malformed_records() {
    for output in [b"=\trefs/tags/v1:\t[up to date]\n".as_slice(), b"+\tx:y\n"] {
        assert!(matches!(
            tags::parse_push(output, "origin"),
            Err(ReferenceError::MalformedOutput(context)) if context == "push --porcelain"
        ));
    }
}

/// 从隔离仓库取得断言所需的 Git 文本。
async fn run_text(runner: &GitRunner, arguments: &[&str]) -> String {
    let data = runner
        .run(
            &arguments
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect::<Vec<_>>(),
            None,
            CancelToken::new(),
        )
        .await
        .expect("运行 Git");

    String::from_utf8(data)
        .expect("Git 输出 UTF-8")
        .trim_end()
        .to_owned()
}
