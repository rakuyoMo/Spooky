//! 历史改写核心服务、计划校验、纯逻辑与远端 Perl 编辑器脚本测试。

use std::collections::HashSet;
use std::path::Path;

use crate::git::test_support::TempGitRepo;
use crate::git::{GitErrorKind, GitExecutionError, GitRunner};
use crate::history::HistoryCommit;
use crate::runtime::{CancelToken, runtime};
use crate::working_copy::{
    RepositoryOperationState, StatusEntryKind, context as working_copy_context,
    finish as finish_operation, has_staged_changes, load_status,
};

use super::{
    CheckoutTarget, ContainingReference, PickOptions, RebaseInstructionCommand, ResetMode,
    RewriteAction, RewriteError, autosquash_commit_count, autosquash_reference, autosquash_targets,
    checkout, checkout_target, cherry_pick, cherry_pick_file, commits_leaving,
    oldest_autosquash_target, parse_containing_references, plan, rebase, rebase_preview, reset,
    resolve, revert,
};

/// 跨平台安全测试文件名，覆盖空格、中文、单引号与方括号。
fn safe_file(index: usize) -> String {
    format!("文件 {index} 'q' [x].txt")
}

/// 在主分支按顺序创建提交并写入指定前缀的文件，返回从旧到新的提交哈希列表。
async fn make_repo_with_prefix(
    subjects: &[&str],
    name_fn: fn(usize) -> String,
) -> (TempGitRepo, Vec<String>) {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();
    let mut commits = Vec::with_capacity(subjects.len());

    for (index, subject) in subjects.iter().enumerate() {
        let name = name_fn(index);
        repo.write_file(&name, format!("{subject}\n").as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", subject], &cancel).await;
        commits.push(head_oid(&runner, &cancel).await);
    }

    (repo, commits)
}

/// 在指定基点上创建 `side` 分支并依次提交，完成后切回 `main`，返回新增提交列表。
async fn side_branch(
    repo: &TempGitRepo,
    runner: &GitRunner,
    start: &str,
    subjects: &[&str],
    fixed_file: Option<&str>,
    cancel: &CancelToken,
) -> Vec<String> {
    run_ok(runner, &["switch", "-q", "-c", "side", start], cancel).await;
    let mut commits = Vec::with_capacity(subjects.len());

    for (index, subject) in subjects.iter().enumerate() {
        let fallback = format!("side {}.txt", index + 1);
        let path = fixed_file.unwrap_or(&fallback);
        repo.write_file(path, format!("{subject}\n").as_bytes());
        run_ok(runner, &["add", "--all"], cancel).await;
        run_ok(runner, &["commit", "-q", "-m", subject], cancel).await;
        commits.push(head_oid(runner, cancel).await);
    }

    run_ok(runner, &["switch", "-q", "main"], cancel).await;
    commits
}

/// 在隔离环境中执行预期必然成功的 Git 命令并返回标准输出。
async fn run_ok(runner: &GitRunner, arguments: &[&str], cancel: &CancelToken) -> Vec<u8> {
    let owned: Vec<String> = arguments.iter().map(|item| (*item).to_owned()).collect();

    runner
        .run(&owned, None, cancel.clone())
        .await
        .unwrap_or_else(|err| panic!("git {arguments:?} failed: {err}"))
}

/// 解析当前 `HEAD` 指向的完整提交哈希。
async fn head_oid(runner: &GitRunner, cancel: &CancelToken) -> String {
    resolve(runner, "HEAD", cancel.clone())
        .await
        .expect("resolve HEAD")
}

/// 读取当前分支从新到旧排列的提交标题列表。
async fn head_subjects(runner: &GitRunner, cancel: &CancelToken) -> Vec<String> {
    let output = run_ok(runner, &["log", "-z", "--format=%s"], cancel).await;

    String::from_utf8_lossy(&output)
        .split('\0')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 读取仓库内相对路径文件的文本内容。
fn read_repo_text(repo: &TempGitRepo, rel: &str) -> String {
    std::fs::read_to_string(repo.path().join(rel)).expect("read repo file")
}

/// 判断仓库内相对路径文件是否存在。
fn repo_file_exists(repo: &TempGitRepo, rel: &str) -> bool {
    repo.path().join(rel).exists()
}

/// 跨平台写入 Git hook 脚本文件，在 Unix 平台显式授予可执行权限。
fn write_hook_script(hook_path: &Path, content: &str) {
    if let Some(parent) = hook_path.parent() {
        std::fs::create_dir_all(parent).expect("create hooks dir");
    }

    std::fs::write(hook_path, content.as_bytes()).expect("write hook script");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let permissions = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(hook_path, permissions).expect("set hook executable");
    }
}

/// 构造用于测试纯函数的 `HistoryCommit` 样例。
fn dummy_commit(id: &str, parents: &[&str], message: &str) -> HistoryCommit {
    HistoryCommit {
        id: id.to_owned(),
        tree: "f".repeat(40),
        parents: parents.iter().map(|parent| (*parent).to_owned()).collect(),
        author: "A".to_owned(),
        author_email: "a@example.invalid".to_owned(),
        author_timestamp: 1_700_000_000,
        committer: "A".to_owned(),
        committer_email: "a@example.invalid".to_owned(),
        commit_timestamp: 1_700_000_000,
        message: message.to_owned(),
    }
}

/// 验证反转与摘取的本地改动拦截、特殊字符路径、提交标题、主线合并及冲突中止 / 继续。
#[test]
fn revert_and_cherry_pick_cover_local_changes_options_merge_and_conflicts() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, commits) = make_repo_with_prefix(&["一", "二", "三"], safe_file).await;
        let runner = repo.runner();

        // 本地改动会被反转覆盖时返回 `LocalChanges`。
        repo.write_file(&safe_file(2), "本地\n".as_bytes());

        let blocked = revert(
            &runner,
            std::slice::from_ref(&commits[2]),
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect_err("dirty file should block revert");

        assert!(matches!(
            blocked,
            RewriteError::Execution(GitExecutionError::Git(ref err))
                if err.kind == GitErrorKind::LocalChanges
        ));

        run_ok(&runner, &["checkout", "--", &safe_file(2)], &cancel).await;

        // 反转新增抵消原提交的提交，再摘取原提交把改动带回工作区与历史。
        revert(
            &runner,
            std::slice::from_ref(&commits[2]),
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect("revert commit");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["Revert \"三\"", "三", "二", "一"]
        );
        assert!(!repo_file_exists(&repo, &safe_file(2)));

        cherry_pick(
            &runner,
            std::slice::from_ref(&commits[2]),
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect("cherry-pick commit back");

        assert!(repo_file_exists(&repo, &safe_file(2)));

        // 多个提交（含单引号与 `$HOME` 标题）按给定顺序摘取到当前分支。
        let picked = side_branch(
            &repo,
            &runner,
            &commits[0],
            &["甲 'quote'", "乙 $HOME"],
            None,
            &cancel,
        )
        .await;

        cherry_pick(
            &runner,
            &picked,
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect("cherry-pick multiple commits");

        let recent = head_subjects(&runner, &cancel).await;
        assert_eq!(&recent[..2], ["乙 $HOME", "甲 'quote'"]);

        // `commit = false` 时多个提交的反转仅留在暂存区且 `HEAD` 不移动。
        let before = head_oid(&runner, &cancel).await;
        let no_commit = PickOptions {
            commit: false,
            ..PickOptions::default()
        };

        revert(
            &runner,
            &[commits[2].clone(), commits[1].clone()],
            no_commit,
            None,
            cancel.clone(),
        )
        .await
        .expect("revert without commit");

        let status = load_status(&runner, false, cancel.clone())
            .await
            .expect("load status");
        assert_eq!(status.branch.oid.as_deref(), Some(before.as_str()));

        let staged_paths: HashSet<String> = status
            .entries
            .iter()
            .filter(|entry| has_staged_changes(entry))
            .map(|entry| entry.path.clone())
            .collect();

        assert_eq!(staged_paths, HashSet::from([safe_file(1), safe_file(2)]));

        // 合并提交摘取未指定 `mainline` 时报错，指定 `mainline = Some(1)` 后成功应用。
        let (merge_repo, merge_base) = make_repo_with_prefix(&["基础"], safe_file).await;
        let merge_runner = merge_repo.runner();
        let _ = side_branch(
            &merge_repo,
            &merge_runner,
            &merge_base[0],
            &["支线"],
            None,
            &cancel,
        )
        .await;

        run_ok(
            &merge_runner,
            &["switch", "-q", "-c", "合并", &merge_base[0]],
            &cancel,
        )
        .await;
        run_ok(
            &merge_runner,
            &["merge", "-q", "--no-ff", "--no-edit", "side"],
            &cancel,
        )
        .await;

        let merge_oid = head_oid(&merge_runner, &cancel).await;
        run_ok(&merge_runner, &["switch", "-q", "main"], &cancel).await;

        cherry_pick(
            &merge_runner,
            std::slice::from_ref(&merge_oid),
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect_err("cherry-pick merge without mainline should fail");

        cherry_pick(
            &merge_runner,
            std::slice::from_ref(&merge_oid),
            PickOptions {
                mainline: Some(1),
                ..PickOptions::default()
            },
            None,
            cancel.clone(),
        )
        .await
        .expect("cherry-pick merge with mainline 1");

        assert!(repo_file_exists(&merge_repo, "side 1.txt"));

        // 摘取冲突时停在 `CherryPick` 操作中；`abort` 完全回退，解决后 `continue` 完成提交。
        let (conflict_repo, conflict_base) = make_repo_with_prefix(&["基础"], safe_file).await;
        let conflict_runner = conflict_repo.runner();
        let conflict_file = safe_file(0);

        let conflicting = side_branch(
            &conflict_repo,
            &conflict_runner,
            &conflict_base[0],
            &["改同一行"],
            Some(&conflict_file),
            &cancel,
        )
        .await;

        conflict_repo.write_file(&conflict_file, "本地\n".as_bytes());
        run_ok(
            &conflict_runner,
            &["commit", "-q", "-am", "本地改动"],
            &cancel,
        )
        .await;
        let pre_conflict = head_oid(&conflict_runner, &cancel).await;

        cherry_pick(
            &conflict_runner,
            &conflicting,
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect_err("conflicting cherry-pick should fail");

        let ctx = working_copy_context(&conflict_runner, Some(&pre_conflict), cancel.clone())
            .await
            .expect("context during conflict");
        assert_eq!(ctx.operation, Some(RepositoryOperationState::CherryPick));

        finish_operation(
            &conflict_runner,
            RepositoryOperationState::CherryPick,
            "abort",
            cancel.clone(),
        )
        .await
        .expect("abort cherry-pick");

        assert_eq!(head_oid(&conflict_runner, &cancel).await, pre_conflict);
        assert!(
            load_status(&conflict_runner, false, cancel.clone())
                .await
                .expect("status after abort")
                .entries
                .is_empty()
        );

        cherry_pick(
            &conflict_runner,
            &conflicting,
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect_err("second conflicting cherry-pick should fail");

        conflict_repo.write_file(&conflict_file, "解决\n".as_bytes());
        run_ok(&conflict_runner, &["add", "--", &conflict_file], &cancel).await;

        finish_operation(
            &conflict_runner,
            RepositoryOperationState::CherryPick,
            "continue",
            cancel.clone(),
        )
        .await
        .expect("continue cherry-pick");

        assert_eq!(
            head_subjects(&conflict_runner, &cancel)
                .await
                .first()
                .map(String::as_str),
            Some("改同一行")
        );

        let after_head = head_oid(&conflict_runner, &cancel).await;
        let finished_ctx = working_copy_context(&conflict_runner, Some(&after_head), cancel)
            .await
            .expect("ctx");
        assert_eq!(finished_ctx.operation, None);
    });
}

/// 在 Unix 平台上额外验证含双引号 `"` 与通配符 `*` 文件名的反转与摘取路径处理。
#[cfg(unix)]
#[test]
fn unix_revert_and_cherry_pick_handle_quotes_and_wildcards_in_paths() {
    fn unix_special_file(index: usize) -> String {
        format!("文件 {index} \"q\" *.txt")
    }

    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, commits) = make_repo_with_prefix(&["一", "二", "三"], unix_special_file).await;
        let runner = repo.runner();

        revert(
            &runner,
            std::slice::from_ref(&commits[2]),
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect("revert unix special file");

        assert!(!repo_file_exists(&repo, &unix_special_file(2)));

        cherry_pick(
            &runner,
            std::slice::from_ref(&commits[2]),
            PickOptions::default(),
            None,
            cancel.clone(),
        )
        .await
        .expect("cherry-pick unix special file");

        assert!(repo_file_exists(&repo, &unix_special_file(2)));
    });
}

/// 验证三档 `reset`、`commits_leaving`、`checkout_target` 与 `checkout`（分支及分离 HEAD）。
#[test]
fn reset_and_checkout_cover_all_modes_and_targets() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, commits) = make_repo_with_prefix(&["一", "二"], safe_file).await;
        let runner = repo.runner();

        let leaving = commits_leaving(&runner, &commits[0], 100, cancel.clone())
            .await
            .expect("commits leaving");
        assert_eq!(
            leaving
                .iter()
                .map(|commit| commit.id.as_str())
                .collect::<Vec<_>>(),
            vec![commits[1].as_str()]
        );

        for mode in [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard] {
            run_ok(&runner, &["reset", "-q", "--hard", &commits[1]], &cancel).await;
            repo.write_file(&safe_file(0), "本地改动\n".as_bytes());

            reset(&runner, &commits[0], mode, cancel.clone())
                .await
                .expect("reset mode");

            let status = load_status(&runner, false, cancel.clone())
                .await
                .expect("status after reset");
            let removed = status
                .entries
                .iter()
                .find(|entry| entry.path == safe_file(1));

            assert_eq!(status.branch.oid.as_deref(), Some(commits[0].as_str()));

            match mode {
                ResetMode::Soft => {
                    assert!(removed.is_some_and(has_staged_changes));
                    assert_eq!(read_repo_text(&repo, &safe_file(0)), "本地改动\n");
                }

                ResetMode::Mixed => {
                    assert_eq!(
                        removed.map(|entry| entry.kind),
                        Some(StatusEntryKind::Untracked)
                    );
                    assert_eq!(read_repo_text(&repo, &safe_file(0)), "本地改动\n");
                }

                ResetMode::Hard => {
                    assert!(status.entries.is_empty());
                    assert_eq!(read_repo_text(&repo, &safe_file(0)), "一\n");
                }
            }
        }

        // 创建 `side` 分支并校验 `checkout_target` 与 `checkout` 在本地分支和分离 HEAD 上的行为。
        let side = side_branch(&repo, &runner, &commits[0], &["侧支"], None, &cancel).await;

        assert_eq!(
            checkout_target(&runner, "side", cancel.clone())
                .await
                .expect("checkout target short branch"),
            CheckoutTarget::Branch("refs/heads/side".to_owned())
        );

        assert_eq!(
            checkout_target(&runner, "refs/heads/side", cancel.clone())
                .await
                .expect("checkout target full branch"),
            CheckoutTarget::Branch("refs/heads/side".to_owned())
        );

        assert_eq!(
            checkout_target(&runner, &commits[0], cancel.clone())
                .await
                .expect("checkout target detached"),
            CheckoutTarget::Detached(commits[0].clone())
        );

        checkout(&runner, "side", cancel.clone())
            .await
            .expect("checkout branch");

        let on_side = load_status(&runner, false, cancel.clone())
            .await
            .expect("status on side");
        assert_eq!(on_side.branch.head.as_deref(), Some("side"));
        assert_eq!(on_side.branch.oid.as_deref(), Some(side[0].as_str()));

        checkout(&runner, &commits[0], cancel.clone())
            .await
            .expect("checkout detached commit");

        let detached = load_status(&runner, false, cancel)
            .await
            .expect("status detached");
        assert_eq!(detached.branch.head, None);
        assert_eq!(detached.branch.oid.as_deref(), Some(commits[0].as_str()));
    });
}

/// 验证 `rebase`（`--onto`、本地改动阻挡、钩子拒绝与 `skip_hooks`）与 `rebase_preview`。
#[test]
fn rebase_onto_and_preview_handle_local_changes_and_hooks() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, commits) = make_repo_with_prefix(&["基础", "旧基点"], safe_file).await;
        let runner = repo.runner();

        run_ok(&runner, &["switch", "-q", "-c", "topic"], &cancel).await;
        repo.write_file("主题 [x].txt", "主题\n".as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "主题"], &cancel).await;
        let topic_oid = head_oid(&runner, &cancel).await;

        let side_commits =
            side_branch(&repo, &runner, &commits[0], &["新基点"], None, &cancel).await;
        let new_base = side_commits.last().expect("new base").clone();
        run_ok(&runner, &["switch", "-q", "topic"], &cancel).await;

        // `rebase_preview` 应列出即将移动的提交及上游 / 其它分支包含关系。
        run_ok(&runner, &["branch", "backup", &topic_oid], &cancel).await;

        let preview = rebase_preview(&runner, &commits[1], 200, cancel.clone())
            .await
            .expect("rebase preview");
        assert_eq!(
            preview
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![topic_oid.as_str()]
        );
        assert!(preview.merged.contains(&topic_oid));
        assert!(preview.pushed.is_empty());

        // 未暂存改动会被变基覆盖时返回 `LocalChanges`。
        repo.write_file(&safe_file(1), "本地\n".as_bytes());

        let blocked = rebase(&runner, &new_base, &commits[1], false, None, cancel.clone())
            .await
            .expect_err("local changes should block rebase");

        assert!(matches!(
            blocked,
            RewriteError::Execution(GitExecutionError::Git(ref err))
                if err.kind == GitErrorKind::LocalChanges
        ));

        run_ok(&runner, &["checkout", "--", &safe_file(1)], &cancel).await;

        // `pre-rebase` 钩子拒绝时失败；开启 `skip_hooks` 后绕过钩子并重放到新基点。
        let hook_path = repo.path().join(".git/hooks/pre-rebase");
        write_hook_script(&hook_path, "#!/bin/sh\nexit 1\n");

        rebase(&runner, &new_base, &commits[1], false, None, cancel.clone())
            .await
            .expect_err("pre-rebase hook should reject rebase");

        rebase(&runner, "side", &commits[1], true, None, cancel.clone())
            .await
            .expect("skip_hooks should bypass pre-rebase");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["主题", "新基点", "基础"]
        );
    });
}

/// 验证单文件摘取：正常套用、冲突保留原样、非法修订、空补丁、重命名与根提交文件。
#[test]
fn cherry_pick_file_covers_apply_conflict_invalid_query_rename_and_root() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, commits) = make_repo_with_prefix(&["一", "二"], safe_file).await;
        let runner = repo.runner();

        // 在侧分支上改写 `safe_file(0)` 并新增另一个无关文件。
        run_ok(
            &runner,
            &["switch", "-q", "-c", "side", &commits[0]],
            &cancel,
        )
        .await;
        repo.write_file(&safe_file(0), "一\n侧边\n".as_bytes());
        repo.write_file("其它 [x].txt", "其它\n".as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "侧边"], &cancel).await;
        let picked = head_oid(&runner, &cancel).await;
        run_ok(&runner, &["switch", "-q", "main"], &cancel).await;

        // 工作区同一处已有修改时整体套用失败，原工作区文件保持不变。
        repo.write_file(&safe_file(0), "本地\n".as_bytes());

        cherry_pick_file(&runner, &safe_file(0), None, &picked, cancel.clone())
            .await
            .expect_err("conflicting worktree file should fail apply");
        assert_eq!(read_repo_text(&repo, &safe_file(0)), "本地\n");

        // 非十六进制对象哈希（如 `HEAD`）被校验前置拒绝。
        assert_eq!(
            cherry_pick_file(&runner, &safe_file(0), None, "HEAD", cancel.clone()).await,
            Err(RewriteError::InvalidQuery)
        );

        // 选中未在该提交改动的路径产生空补丁，返回 `WorkingCopyInvalidSelection`。
        assert_eq!(
            cherry_pick_file(&runner, &safe_file(1), None, &commits[0], cancel.clone()).await,
            Err(RewriteError::WorkingCopyInvalidSelection)
        );

        // 恢复干净工作区后仅应用目标单文件补丁，同提交里的其它文件不出现且不改动暂存区与 `HEAD`。
        run_ok(&runner, &["checkout", "--", &safe_file(0)], &cancel).await;

        cherry_pick_file(&runner, &safe_file(0), None, &picked, cancel.clone())
            .await
            .expect("apply single file patch");

        assert_eq!(read_repo_text(&repo, &safe_file(0)), "一\n侧边\n");
        assert!(!repo_file_exists(&repo, "其它 [x].txt"));

        let status = load_status(&runner, false, cancel.clone())
            .await
            .expect("status after file pick");
        assert_eq!(status.branch.oid.as_deref(), Some(commits[1].as_str()));
        assert!(!status.entries.iter().any(has_staged_changes));

        // 重命名文件连同 `original_path` 套用，删除旧路径并写入新路径。
        run_ok(&runner, &["reset", "-q", "--hard"], &cancel).await;
        let target = "新 目录/名字 [1] [x].txt";

        run_ok(
            &runner,
            &["switch", "-q", "-c", "rename-side", &commits[1]],
            &cancel,
        )
        .await;
        std::fs::create_dir_all(repo.path().join("新 目录")).expect("create rename dir");
        run_ok(&runner, &["mv", "--", &safe_file(0), target], &cancel).await;
        repo.write_file(target, "一\n改名后\n".as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "改名"], &cancel).await;
        let renamed = head_oid(&runner, &cancel).await;
        run_ok(&runner, &["switch", "-q", "main"], &cancel).await;

        cherry_pick_file(
            &runner,
            target,
            Some(&safe_file(0)),
            &renamed,
            cancel.clone(),
        )
        .await
        .expect("apply renamed file patch");

        assert!(!repo_file_exists(&repo, &safe_file(0)));
        assert_eq!(read_repo_text(&repo, target), "一\n改名后\n");

        // 根提交没有父提交，单文件摘取恢复整个文件内容。
        run_ok(&runner, &["reset", "-q", "--hard"], &cancel).await;
        run_ok(&runner, &["rm", "-q", "--", &safe_file(0)], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "删除"], &cancel).await;

        cherry_pick_file(&runner, &safe_file(0), None, &commits[0], cancel)
            .await
            .expect("apply root commit single file");

        assert_eq!(read_repo_text(&repo, &safe_file(0)), "一\n");
    });
}

/// 验证真实仓库中 `plan` 的影响范围计算（`pushed` / `merged`）及全部前置条件错误分支。
#[test]
fn plan_validation_checks_pushed_merged_and_precondition_errors() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, commits) = make_repo_with_prefix(&["一", "二", "三", "四"], safe_file).await;
        let runner = repo.runner();

        // 上游分支停在第 2 个提交，另一本地分支停在第 3 个提交。
        run_ok(
            &runner,
            &["update-ref", "refs/remotes/origin/main", &commits[1]],
            &cancel,
        )
        .await;
        run_ok(
            &runner,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
            &cancel,
        )
        .await;
        run_ok(
            &runner,
            &["config", "remote.origin.url", "/nonexistent"],
            &cancel,
        )
        .await;
        run_ok(
            &runner,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
            &cancel,
        )
        .await;
        run_ok(
            &runner,
            &["config", "branch.main.remote", "origin"],
            &cancel,
        )
        .await;
        run_ok(
            &runner,
            &["config", "branch.main.merge", "refs/heads/main"],
            &cancel,
        )
        .await;
        run_ok(&runner, &["branch", "其它", &commits[2]], &cancel).await;

        let drop_plan = plan(
            &runner,
            &RewriteAction::Drop(vec![commits[3].clone(), commits[1].clone()]),
            cancel.clone(),
        )
        .await
        .expect("plan drop");

        assert_eq!(drop_plan.pushed, HashSet::from([commits[1].clone()]));
        assert_eq!(
            drop_plan.merged,
            HashSet::from([commits[1].clone(), commits[2].clone()])
        );

        // 根提交不能撤回到工作区编辑。
        assert_eq!(
            plan(
                &runner,
                &RewriteAction::Edit(commits[0].clone()),
                cancel.clone()
            )
            .await,
            Err(RewriteError::RootCommit)
        );

        // 没有标记提交时 `Autosquash` 计划抛出 `NothingToAutosquash`。
        assert_eq!(
            plan(&runner, &RewriteAction::Autosquash, cancel.clone()).await,
            Err(RewriteError::NothingToAutosquash)
        );

        // 含标记提交时 `Autosquash` 计划能定位最旧目标且 `instructions` 保持为空。
        repo.write_file("补丁.txt", "fix\n".as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "fixup! 二"], &cancel).await;

        let auto_plan = plan(&runner, &RewriteAction::Autosquash, cancel.clone())
            .await
            .expect("autosquash plan");
        assert_eq!(auto_plan.base.as_deref(), Some(commits[0].as_str()));
        assert!(auto_plan.instructions.is_empty());

        // 不在当前 `HEAD` 历史里的侧分支提交抛出 `NotInHead`。
        let side = side_branch(&repo, &runner, &commits[0], &["支线"], None, &cancel).await;
        assert_eq!(
            plan(&runner, &RewriteAction::Drop(side), cancel.clone()).await,
            Err(RewriteError::NotInHead)
        );

        // 合并之后，跨越合并提交的改写范围抛出 `MergeCommitsInRange`。
        run_ok(
            &runner,
            &["merge", "-q", "--no-ff", "--no-edit", "side"],
            &cancel,
        )
        .await;

        assert_eq!(
            plan(
                &runner,
                &RewriteAction::Drop(vec![commits[1].clone()]),
                cancel
            )
            .await,
            Err(RewriteError::MergeCommitsInRange)
        );
    });
}

/// 验证 Autosquash 标记解析、目标匹配全部边界用例以及 `for-each-ref` 解析规则。
#[test]
fn autosquash_boundary_cases_and_containing_references_parsing() {
    // 空白与无标记返回 `None`，连续标记层层剥离。
    assert_eq!(autosquash_reference("普通提交"), None);
    assert_eq!(autosquash_reference("fixup! "), None);
    assert_eq!(autosquash_reference("squash! "), None);
    assert_eq!(autosquash_reference("amend! "), None);
    assert_eq!(autosquash_reference("fixup! squash! "), None);
    assert_eq!(
        autosquash_reference("squash! amend! 功能 一"),
        Some("功能 一")
    );

    // 构造从新到旧排列的提交，哈希按位置取重复数字字符。
    let make_history = |subjects: &[&str]| -> Vec<HistoryCommit> {
        subjects
            .iter()
            .enumerate()
            .map(|(index, subject)| {
                let id = index.to_string().repeat(40);
                dummy_commit(&id, &[], subject)
            })
            .collect()
    };

    assert_eq!(
        autosquash_commit_count(&make_history(&["fixup! 功能", "其它", "功能"])),
        1
    );
    assert_eq!(
        autosquash_commit_count(&make_history(&["squash! amend! 功能 一", "功能 一：说明"])),
        1
    );
    assert_eq!(
        autosquash_commit_count(&make_history(&["fixup! 2222222", "其它", "目标"])),
        1
    );
    assert_eq!(
        autosquash_commit_count(&make_history(&["fixup! 不存在", "功能"])),
        0
    );
    assert_eq!(
        autosquash_commit_count(&make_history(&["功能", "fixup! 功能"])),
        0
    );

    let mixed = make_history(&[
        "fixup! 功能",
        "squash! 其它",
        "fixup! 不存在",
        "其它",
        "功能",
    ]);
    assert_eq!(autosquash_targets(&mixed), vec![4, 3]);
    assert_eq!(autosquash_commit_count(&mixed), 2);
    assert_eq!(oldest_autosquash_target(&mixed), Some(4));

    // `parse_containing_references` 应兼容含空格与中文的分支名、远端 HEAD 符号引用及拒绝缺字段。
    let raw = b"refs/heads/\xE4\xB8\xBB\xE5\x88\x86\xE6\x94\xAF with space\0refs/remotes/origin/main\0\0*\n\
                refs/remotes/origin/HEAD\0\0refs/remotes/origin/main\0\n";

    let parsed = parse_containing_references(raw).expect("parse containing references");
    assert_eq!(
        parsed,
        vec![
            ContainingReference {
                name: "refs/heads/主分支 with space".to_owned(),
                upstream: "refs/remotes/origin/main".to_owned(),
                is_symbolic: false,
                is_head: true,
            },
            ContainingReference {
                name: "refs/remotes/origin/HEAD".to_owned(),
                upstream: String::new(),
                is_symbolic: true,
                is_head: false,
            },
        ]
    );

    assert_eq!(
        parse_containing_references(b"refs/heads/main\0upstream\0\n"),
        Err(RewriteError::MalformedOutput("for-each-ref".to_owned()))
    );
    assert_eq!(
        parse_containing_references(b"heads/main\0\0\0\n"),
        Err(RewriteError::MalformedOutput("for-each-ref".to_owned()))
    );

    // 验证指令命令字字符串映射。
    assert_eq!(RebaseInstructionCommand::Pick.as_str(), "pick");
}

/// 在 Unix 平台上使用 `/usr/bin/perl` 直接执行 `spooky-remote.pl` 的 `rewrite-sequence` 与 `rewrite-message` 子命令。
#[cfg(unix)]
#[test]
fn remote_perl_script_handles_rewrite_sequence_and_rewrite_message() {
    use std::process::Command;

    use super::SEQUENCE_CHANGED_MARKER;

    let repo = TempGitRepo::new();
    let work_dir = repo.path().join(".git/perl-rewrite-test");
    std::fs::create_dir_all(&work_dir).expect("create perl test dir");

    let perl_script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Sources/SpookyServices/Resources/spooky-remote.pl");
    assert!(
        perl_script.is_file(),
        "spooky-remote.pl missing at {}",
        perl_script.display()
    );

    let spec_path = work_dir.join("spec.json");
    let todo_path = work_dir.join("git-rebase-todo");
    let msg_path = work_dir.join("COMMIT_EDITMSG");

    let oid_a = "0123456789abcdef0123456789abcdef01234567";
    let oid_b = "fedcba9876543210fedcba9876543210fedcba98";

    let run_perl = |subcommand: &str, target: &Path| {
        Command::new("/usr/bin/perl")
            .arg(&perl_script)
            .arg(subcommand)
            .arg(&spec_path)
            .arg(target)
            .output()
            .expect("run perl wrapper")
    };

    // 1. 有序模式：跳过空行、注释行与 CRLF，核对通过后按规格覆写 todo。
    let ordered_spec = serde_json::json!({
        "expected": [oid_a, oid_b],
        "instructions": [
            format!("pick {oid_a} # 第一条"),
            format!("drop {oid_b} # 第二条"),
        ],
        "ordered": true,
        "marker": SEQUENCE_CHANGED_MARKER,
        "message": null,
    });
    std::fs::write(&spec_path, serde_json::to_vec(&ordered_spec).unwrap()).unwrap();

    let crlf_todo = "  # comment line\r\n\r\npick 0123456 第一条\r\npick fedcba9 第二条\r\n";
    std::fs::write(&todo_path, crlf_todo).unwrap();

    let ok_out = run_perl("rewrite-sequence", &todo_path);
    assert_eq!(ok_out.status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(&todo_path).unwrap(),
        format!("pick {oid_a} # 第一条\ndrop {oid_b} # 第二条\n")
    );

    // 2. 无序集合模式：允许重排与 `fixup -C` / `-c` 选项行。
    let unordered_spec = serde_json::json!({
        "expected": [oid_a, oid_b],
        "instructions": [],
        "ordered": false,
        "marker": SEQUENCE_CHANGED_MARKER,
        "message": null,
    });
    std::fs::write(&spec_path, serde_json::to_vec(&unordered_spec).unwrap()).unwrap();

    let autosquash_todo = "pick fedcba9 第二条\nfixup -C 0123456 第一条\n";
    std::fs::write(&todo_path, autosquash_todo).unwrap();

    let auto_out = run_perl("rewrite-sequence", &todo_path);
    assert_eq!(auto_out.status.code(), Some(0));

    // Autosquash 空指令不改原文件。
    assert_eq!(
        std::fs::read_to_string(&todo_path).unwrap(),
        autosquash_todo
    );

    let fixup_c_todo = "fixup -c fedcba9 第二条\npick 0123456 第一条\n";
    std::fs::write(&todo_path, fixup_c_todo).unwrap();
    assert_eq!(
        run_perl("rewrite-sequence", &todo_path).status.code(),
        Some(0)
    );

    // 3. 有序失败（错序）、少行、短于 4 位与重复匹配时，均输出 `SEQUENCE_CHANGED_MARKER` 且原文件不变。
    std::fs::write(&spec_path, serde_json::to_vec(&ordered_spec).unwrap()).unwrap();

    for bad_todo in [
        "pick fedcba9 第二条\npick 0123456 第一条\n",
        "pick 0123456 第一条\n",
        "pick 012 第一条\npick fedcba9 第二条\n",
        "pick 0123456 第一条\npick 0123456 重复\n",
    ] {
        std::fs::write(&todo_path, bad_todo).unwrap();
        let fail_out = run_perl("rewrite-sequence", &todo_path);
        assert_eq!(fail_out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&fail_out.stderr).contains(SEQUENCE_CHANGED_MARKER),
            "missing marker for {bad_todo:?}"
        );
        assert_eq!(std::fs::read_to_string(&todo_path).unwrap(), bad_todo);
    }

    // 4. `rewrite-message`：`message: null` 时不改动原文件，提供正文时原样写入字节且不追加 `\n`。
    std::fs::write(&msg_path, "保留原信息\n").unwrap();
    let noop_msg = run_perl("rewrite-message", &msg_path);
    assert_eq!(noop_msg.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&msg_path).unwrap(), "保留原信息\n");

    let special_message = "新标题 'é' $HOME `x`\n\n#123 无末尾换行";
    let msg_spec = serde_json::json!({
        "expected": [],
        "instructions": [],
        "ordered": true,
        "marker": SEQUENCE_CHANGED_MARKER,
        "message": special_message,
    });
    std::fs::write(&spec_path, serde_json::to_vec(&msg_spec).unwrap()).unwrap();

    let replace_msg = run_perl("rewrite-message", &msg_path);
    assert_eq!(replace_msg.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&msg_path).unwrap(), special_message);
}
