//! `spooky-callback` 原生交互式变基编辑器子命令边界测试与端到端交互式变基集成测试。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use spooky_core::files::strip_windows_verbatim_prefix;
use spooky_core::git::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, GitRunner, GitRuntime, LocalGitSettings,
    global_git_options,
};
use spooky_core::process::platform::{null_device_path, resolve_executable};
use spooky_core::process::{EnvOverride, ProcessEnvironment};
use spooky_core::rewrite::{
    MovePosition, RebaseInstructionCommand, RewriteAction, RewriteError, RewritePlan,
    SEQUENCE_CHANGED_MARKER, commits as rewrite_commits, perform, plan, resolve, rewritten_commit,
};
use spooky_core::runtime::{CancelToken, runtime};
use spooky_core::stash::{list as stash_list, stashing_local_changes};
use spooky_core::working_copy::{
    OperationStepKind, RepositoryOperationState, context as working_copy_context,
    finish as finish_operation, load_status,
};

/// 编译期注入的 `spooky-callback` 原生可执行文件路径。
const CALLBACK_BIN: &str = env!("CARGO_BIN_EXE_spooky-callback");

/// 生成唯一临时目录的递增序号。
static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// 原生子命令单元测试专用临时目录守卫，退出作用域时自动清理。
struct TempDirGuard {
    /// 临时目录路径。
    path: PathBuf,
}

impl TempDirGuard {
    /// 创建带 `0700` 权限（Unix）的隔离临时目录。
    fn new(label: &str) -> Self {
        let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();

        let base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);

        let path = base.join(format!("spooky-cb-rewrite-{label}-{pid}-{seq}"));
        fs::create_dir_all(&path).expect("create temp dir");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("set 0700 temp dir permissions");
        }

        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 查找本机可用的 `git` 可执行文件路径。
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

/// 构造隔离宿主系统与用户全局配置的跨平台 Git 环境变量。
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

/// 隔离全局配置与固定身份的临时 Git 仓库，配置 `callback_executable` 为当前二进制。
struct TempGitRepo {
    /// 临时根目录守卫，销毁时删除整个目录树。
    _guard: TempDirGuard,

    /// 仓库工作区目录路径。
    repo_path: PathBuf,

    /// 解析到的本机 `git` 可执行文件路径。
    git_executable: String,

    /// 隔离的基础子进程环境变量。
    isolated_env: ProcessEnvironment,

    /// 共享 `GitRuntime` 实例。
    runtime: Arc<GitRuntime>,
}

impl TempGitRepo {
    /// 按指定对象哈希格式（`sha1` 或 `sha256`）创建并初始化隔离临时仓库。
    fn initialize_with_object_format(object_format: &str) -> Self {
        let guard = TempDirGuard::new("repo");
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
            repo_path,
            git_executable,
            isolated_env,
            runtime: Arc::new(GitRuntime::new()),
        };

        repo.run_git(&[
            "init",
            "-b",
            "main",
            &format!("--object-format={object_format}"),
        ]);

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
            repo.run_git(&["config", key, value]);
        }

        repo
    }

    /// 返回仓库工作区路径引用。
    fn path(&self) -> &Path {
        &self.repo_path
    }

    /// 返回指向本仓库且固定配置 `callback_executable` 的 `GitRunner`。
    fn runner(&self) -> GitRunner {
        GitRunner::new_local(
            self.repo_path.to_string_lossy().into_owned(),
            Arc::clone(&self.runtime),
        )
        .with_base_environment(self.isolated_env.clone())
        .with_fixed_settings(LocalGitSettings {
            git_executable: self.git_executable.clone(),
            callback_executable: Some(CALLBACK_BIN.to_owned()),
            ..LocalGitSettings::default()
        })
    }

    /// 在工作区内写入相对路径文件（自动创建缺失父目录）。
    fn write_file(&self, rel: &str, bytes: &[u8]) {
        let target = self.repo_path.join(rel);

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }

        fs::write(&target, bytes).expect("write test file");
    }

    /// 同步执行隔离环境中的初始化 Git 命令。
    fn run_git(&self, arguments: &[&str]) {
        let mut command = Command::new(&self.git_executable);
        command.arg("-C").arg(&self.repo_path);
        command.args(global_git_options());
        command.args(arguments);
        command.env_clear();
        command.stdin(Stdio::null());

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

        let output = command.output().expect("execute isolated git");
        assert!(
            output.status.success(),
            "isolated git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// 启动 `spooky-callback` 原生子命令并收集完整退出输出。
fn run_callback_subcommand(subcommand: &str, spec_path: &Path, target_path: &Path) -> Output {
    Command::new(CALLBACK_BIN)
        .arg(subcommand)
        .arg(spec_path)
        .arg(target_path)
        .output()
        .expect("run spooky-callback subcommand")
}

/// 生成跨平台安全文件名，覆盖空格、中文、单引号与方括号。
fn safe_file(index: usize) -> String {
    format!("文件 {index} 'q' [x].txt")
}

/// 执行预期必然成功的 Git 命令并返回标准输出。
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

/// 使用指定对象格式初始化临时仓库，并按顺序写入提交。
async fn make_repo(
    subjects: &[&str],
    object_format: &str,
) -> (TempGitRepo, GitRunner, Vec<String>) {
    let repo = TempGitRepo::initialize_with_object_format(object_format);
    let runner = repo.runner();
    let cancel = CancelToken::new();
    let mut commits = Vec::with_capacity(subjects.len());

    for (index, subject) in subjects.iter().enumerate() {
        repo.write_file(&safe_file(index), format!("{subject}\n").as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", subject], &cancel).await;
        commits.push(head_oid(&runner, &cancel).await);
    }

    (repo, runner, commits)
}

/// 从指定基点开出 `side` 分支并依次提交，完成后切回 `main`。
async fn side_branch(
    repo: &TempGitRepo,
    runner: &GitRunner,
    start: &str,
    subjects: &[&str],
    cancel: &CancelToken,
) -> Vec<String> {
    run_ok(runner, &["switch", "-q", "-c", "side", start], cancel).await;
    let mut commits = Vec::with_capacity(subjects.len());

    for (index, subject) in subjects.iter().enumerate() {
        repo.write_file(
            &format!("side {}.txt", index + 1),
            format!("{subject}\n").as_bytes(),
        );
        run_ok(runner, &["add", "--all"], cancel).await;
        run_ok(runner, &["commit", "-q", "-m", subject], cancel).await;
        commits.push(head_oid(runner, cancel).await);
    }

    run_ok(runner, &["switch", "-q", "main"], cancel).await;
    commits
}

/// 跨平台写入 Git hook 脚本文件，在 Unix 平台显式授予可执行权限。
fn write_hook_script(hook_path: &Path, content: &str) {
    if let Some(parent) = hook_path.parent() {
        fs::create_dir_all(parent).expect("create hooks dir");
    }

    fs::write(hook_path, content.as_bytes()).expect("write hook script");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let permissions = fs::Permissions::from_mode(0o755);
        fs::set_permissions(hook_path, permissions).expect("set hook executable");
    }
}

/// 按类型制造本地改动：暂存改第 0 个文件，未暂存改第 1 个文件，未跟踪写入新文件，`both` 同时制造前两种。
async fn make_local_changes(
    repo: &TempGitRepo,
    runner: &GitRunner,
    kind: &str,
    untracked_path: &str,
    cancel: &CancelToken,
) {
    if matches!(kind, "staged" | "both") {
        repo.write_file(&safe_file(0), "暂存\n".as_bytes());
        run_ok(runner, &["add", "--", &safe_file(0)], cancel).await;
    }

    if matches!(kind, "unstaged" | "both") {
        repo.write_file(&safe_file(1), "未暂存\n".as_bytes());
    }

    if kind == "untracked" {
        repo.write_file(untracked_path, "新文件\n".as_bytes());
    }
}

/// 直接启动原生 `spooky-callback` 二进制，验证 `rewrite-sequence` 与 `rewrite-message` 全部边界规则。
#[test]
fn native_subcommands_enforce_sequence_verification_and_exact_message_bytes() {
    let dir = TempDirGuard::new("subcmd");
    let spec_path = dir.path.join("spec.json");
    let todo_path = dir.path.join("git-rebase-todo");
    let msg_path = dir.path.join("COMMIT_EDITMSG");

    let oid_a = "0123456789abcdef0123456789abcdef01234567";
    let oid_b = "fedcba9876543210fedcba9876543210fedcba98";

    // 1. 有序模式：兼容 CRLF 与 `#` 注释，通过时覆写 todo。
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
    fs::write(&spec_path, serde_json::to_vec(&ordered_spec).unwrap()).unwrap();

    let crlf_todo = "  # 注释行\r\n\r\npick 0123456 第一条\r\npick fedcba9 第二条\r\n";
    fs::write(&todo_path, crlf_todo).unwrap();

    let ordered_out = run_callback_subcommand("rewrite-sequence", &spec_path, &todo_path);
    assert_eq!(ordered_out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(&todo_path).unwrap(),
        format!("pick {oid_a} # 第一条\ndrop {oid_b} # 第二条\n")
    );

    // 2. 集合模式与 Autosquash：支持重排、`fixup -C` / `-c`，空 `instructions` 保留原 todo 不动。
    let unordered_spec = serde_json::json!({
        "expected": [oid_a, oid_b],
        "instructions": [],
        "ordered": false,
        "marker": SEQUENCE_CHANGED_MARKER,
        "message": null,
    });
    fs::write(&spec_path, serde_json::to_vec(&unordered_spec).unwrap()).unwrap();

    let fixup_cap_c = "pick fedcba9 第二条\r\nfixup -C 0123456 第一条\r\n";
    fs::write(&todo_path, fixup_cap_c).unwrap();
    let cap_c_out = run_callback_subcommand("rewrite-sequence", &spec_path, &todo_path);
    assert_eq!(cap_c_out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&todo_path).unwrap(), fixup_cap_c);

    let fixup_low_c = "fixup -c fedcba9 第二条\npick 0123456 第一条\n";
    fs::write(&todo_path, fixup_low_c).unwrap();
    let low_c_out = run_callback_subcommand("rewrite-sequence", &spec_path, &todo_path);
    assert_eq!(low_c_out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&todo_path).unwrap(), fixup_low_c);

    // 3. 失败情形：短哈希 < 4 位、少行、多行、重复命中、有序错位，均返回 1、输出 marker 到 stderr 且不改原文件。
    fs::write(&spec_path, serde_json::to_vec(&ordered_spec).unwrap()).unwrap();

    for bad_todo in [
        "pick 012 第一条\npick fedcba9 第二条\n",
        "pick 0123456 第一条\n",
        "pick 0123456 第一条\npick fedcba9 第二条\npick 0123456 第三条\n",
        "pick 0123456 第一条\npick 0123456 重复\n",
        "pick fedcba9 第二条\npick 0123456 第一条\n",
    ] {
        fs::write(&todo_path, bad_todo).unwrap();
        let fail_out = run_callback_subcommand("rewrite-sequence", &spec_path, &todo_path);
        assert_eq!(fail_out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&fail_out.stderr).contains(SEQUENCE_CHANGED_MARKER),
            "expected marker in stderr for {bad_todo:?}"
        );
        assert_eq!(fs::read_to_string(&todo_path).unwrap(), bad_todo);
    }

    // 集合模式同样拒绝重复匹配与多行。
    fs::write(&spec_path, serde_json::to_vec(&unordered_spec).unwrap()).unwrap();

    for bad_unordered in [
        "pick 0123456 第一条\npick 0123456 重复\n",
        "pick 0123456 第一条\npick fedcba9 第二条\npick 0123456 多余\n",
    ] {
        fs::write(&todo_path, bad_unordered).unwrap();
        let fail_out = run_callback_subcommand("rewrite-sequence", &spec_path, &todo_path);
        assert_eq!(fail_out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&fail_out.stderr).contains(SEQUENCE_CHANGED_MARKER));
        assert_eq!(fs::read_to_string(&todo_path).unwrap(), bad_unordered);
    }

    // 4. `rewrite-message`：`null` 不动原文件，非空按精确 UTF-8 字节写入且不追加换行。
    fs::write(&msg_path, "原始信息\n").unwrap();
    let noop_out = run_callback_subcommand("rewrite-message", &spec_path, &msg_path);
    assert_eq!(noop_out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&msg_path).unwrap(), "原始信息\n");

    let exact_message = "新标题 'é' $HOME `x`\n\n#123 无末尾换行";
    let msg_spec = serde_json::json!({
        "expected": [],
        "instructions": [],
        "ordered": true,
        "marker": SEQUENCE_CHANGED_MARKER,
        "message": exact_message,
    });
    fs::write(&spec_path, serde_json::to_vec(&msg_spec).unwrap()).unwrap();

    let msg_out = run_callback_subcommand("rewrite-message", &spec_path, &msg_path);
    assert_eq!(msg_out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&msg_path).unwrap(), exact_message);
}

/// 端到端验证 `squash` 在 `sha1` 与 `sha256` 对象格式仓库下的结果与 `rewritten_commit`。
#[test]
fn interactive_squash_works_for_sha1_and_sha256() {
    runtime().block_on(async {
        let cancel = CancelToken::new();

        for object_format in ["sha1", "sha256"] {
            let (repo, runner, commits) = make_repo(&["一", "二", "三"], object_format).await;

            let squash_plan = plan(
                &runner,
                &RewriteAction::Squash {
                    selected: vec![commits[2].clone(), commits[1].clone()],
                    into: None,
                },
                cancel.clone(),
            )
            .await
            .expect("plan squash");

            assert_eq!(squash_plan.base.as_deref(), Some(commits[0].as_str()));
            assert_eq!(
                squash_plan
                    .instructions
                    .iter()
                    .map(|inst| inst.command)
                    .collect::<Vec<_>>(),
                vec![
                    RebaseInstructionCommand::Pick,
                    RebaseInstructionCommand::Squash,
                ]
            );

            perform(&runner, &squash_plan, false, None, cancel.clone())
                .await
                .expect("perform squash");

            let new_head = head_oid(&runner, &cancel).await;
            let rewritten = rewritten_commit(&runner, &squash_plan, cancel.clone())
                .await
                .expect("rewritten commit");
            assert_eq!(rewritten.as_deref(), Some(new_head.as_str()));

            let meta = rewrite_commits(&runner, std::slice::from_ref(&new_head), cancel.clone())
                .await
                .expect("read squashed commit");
            assert_eq!(head_subjects(&runner, &cancel).await, vec!["二", "一"]);
            assert!(meta[0].message.contains("三"));
            drop(repo);
        }
    });
}

/// 端到端验证 `fixup`（将更旧提交并入更新提交）与根提交 `reword`（保留特殊字符与 `#123` 行）及 `rewritten_commit`。
#[test]
fn interactive_fixup_and_reword_root_preserve_special_characters() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, runner, commits) = make_repo(&["一", "二", "三", "四"], "sha1").await;

        // 1. 将更旧提交 `commits[1]` fixup 到更新目标 `commits[2]`。
        let fixup_plan = plan(
            &runner,
            &RewriteAction::Fixup {
                selected: vec![commits[1].clone()],
                into: Some(commits[2].clone()),
            },
            cancel.clone(),
        )
        .await
        .expect("plan fixup");

        assert_eq!(
            fixup_plan
                .instructions
                .iter()
                .map(|inst| inst.commit.as_str())
                .collect::<Vec<_>>(),
            vec![
                commits[2].as_str(),
                commits[1].as_str(),
                commits[3].as_str(),
            ]
        );

        perform(&runner, &fixup_plan, false, None, cancel.clone())
            .await
            .expect("perform fixup");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["四", "三", "一"]
        );
        assert!(repo.path().join(safe_file(1)).exists());

        // 2. 改写根提交信息：Unicode、单引号、`$HOME`、反引号及 `#123` 在 `commit.cleanup=whitespace` 下保留。
        let message = "新标题 'é' $HOME `x`\n\n#123 正文\n";
        let reword_plan = plan(
            &runner,
            &RewriteAction::Reword {
                commit: commits[0].clone(),
                message: message.to_owned(),
            },
            cancel.clone(),
        )
        .await
        .expect("plan reword root");

        perform(&runner, &reword_plan, false, None, cancel.clone())
            .await
            .expect("perform reword root");

        let expected_root = resolve(&runner, "HEAD~2", cancel.clone())
            .await
            .expect("resolve HEAD~2");
        let rewritten = rewritten_commit(&runner, &reword_plan, cancel.clone())
            .await
            .expect("rewritten commit");
        assert_eq!(rewritten.as_deref(), Some(expected_root.as_str()));

        let stored = rewrite_commits(&runner, &[expected_root], cancel.clone())
            .await
            .expect("read reworded root");
        assert_eq!(
            stored[0].message.trim_end_matches('\n'),
            message.trim_end_matches('\n')
        );
        assert_eq!(
            head_subjects(&runner, &cancel)
                .await
                .first()
                .map(String::as_str),
            Some("四")
        );
    });
}

/// 端到端验证 `drop` 与 `move`（`.above` 与 `.below`）。
#[test]
fn interactive_drop_and_move_reorder_history() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (_repo, runner, commits) = make_repo(&["一", "二", "三", "四"], "sha1").await;

        let drop_plan = plan(
            &runner,
            &RewriteAction::Drop(vec![commits[2].clone()]),
            cancel.clone(),
        )
        .await
        .expect("plan drop");
        perform(&runner, &drop_plan, false, None, cancel.clone())
            .await
            .expect("perform drop");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["四", "二", "一"]
        );

        // 把第二新的提交移到最上方（`Above`）。
        let top = head_oid(&runner, &cancel).await;
        let current = rewrite_commits(&runner, std::slice::from_ref(&top), cancel.clone())
            .await
            .expect("read top");
        let second = current[0].parents[0].clone();

        let above_plan = plan(
            &runner,
            &RewriteAction::Move {
                selected: vec![second],
                target: top,
                position: MovePosition::Above,
            },
            cancel.clone(),
        )
        .await
        .expect("plan move above");
        perform(&runner, &above_plan, false, None, cancel.clone())
            .await
            .expect("perform move above");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["二", "四", "一"]
        );

        // 把最上面的提交移到最下方（`Below`）。
        let new_top = head_oid(&runner, &cancel).await;
        let bottom = resolve(&runner, "HEAD~2", cancel.clone())
            .await
            .expect("resolve HEAD~2");

        let below_plan = plan(
            &runner,
            &RewriteAction::Move {
                selected: vec![new_top],
                target: bottom,
                position: MovePosition::Below,
            },
            cancel.clone(),
        )
        .await
        .expect("plan move below");
        perform(&runner, &below_plan, false, None, cancel.clone())
            .await
            .expect("perform move below");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["四", "一", "二"]
        );
    });
}

/// 端到端验证 `edit`（撤回工作区、`OperationProgress` 停顿与继续）及 `autosquash`。
#[test]
fn interactive_edit_and_autosquash_work_end_to_end() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, runner, commits) = make_repo(&["一", "二", "三"], "sha1").await;

        let edit_plan = plan(
            &runner,
            &RewriteAction::Edit(commits[1].clone()),
            cancel.clone(),
        )
        .await
        .expect("plan edit");
        perform(&runner, &edit_plan, false, None, cancel.clone())
            .await
            .expect("perform edit");

        let paused_head = head_oid(&runner, &cancel).await;
        assert_eq!(paused_head, commits[0]);

        let ctx = working_copy_context(&runner, Some(&paused_head), cancel.clone())
            .await
            .expect("context at edit");
        let progress = ctx.progress.expect("edit progress");
        assert!(progress.stops_for_edit());
        assert_eq!(progress.step_kind, Some(OperationStepKind::Editing));

        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "二（拆分后）"], &cancel).await;

        finish_operation(
            &runner,
            RepositoryOperationState::Rebase,
            "continue",
            cancel.clone(),
        )
        .await
        .expect("continue after edit");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["三", "二（拆分后）", "一"]
        );

        // 根提交不能撤回工作区编辑。
        assert_eq!(
            plan(
                &runner,
                &RewriteAction::Edit(commits[0].clone()),
                cancel.clone()
            )
            .await,
            Err(RewriteError::RootCommit)
        );

        // 标记提交按 Git 规则并入根提交，完成后再次 `plan(Autosquash)` 抛出 `NothingToAutosquash`。
        repo.write_file("修补.txt", "修补\n".as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "fixup! 一"], &cancel).await;

        let auto_plan = plan(&runner, &RewriteAction::Autosquash, cancel.clone())
            .await
            .expect("plan autosquash");
        assert_eq!(auto_plan.base, None);
        assert!(auto_plan.instructions.is_empty());

        perform(&runner, &auto_plan, false, None, cancel.clone())
            .await
            .expect("perform autosquash");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["三", "二（拆分后）", "一"]
        );
        assert_eq!(
            plan(&runner, &RewriteAction::Autosquash, cancel).await,
            Err(RewriteError::NothingToAutosquash)
        );
    });
}

/// 端到端验证 `amend`（脏工作区被拒、仅未跟踪文件直接停在目标以及储藏后 `amend` 再继续）。
#[test]
fn interactive_amend_stops_at_target_and_supports_stash_flow() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let untracked_path = "未跟踪 [x].txt";
        let (repo, runner, commits) = make_repo(&["一", "二", "三"], "sha1").await;

        let amend_plan = plan(
            &runner,
            &RewriteAction::Amend(commits[1].clone()),
            cancel.clone(),
        )
        .await
        .expect("plan amend");

        assert_eq!(
            amend_plan
                .instructions
                .iter()
                .map(|inst| inst.command)
                .collect::<Vec<_>>(),
            vec![
                RebaseInstructionCommand::Edit,
                RebaseInstructionCommand::Pick,
            ]
        );

        // 暂存与未暂存改动分别阻挡 `amend`，仓库与储藏列表保持原样。
        for kind in ["staged", "unstaged"] {
            make_local_changes(&repo, &runner, kind, untracked_path, &cancel).await;
            let before_status = load_status(&runner, false, cancel.clone())
                .await
                .expect("status before");

            perform(&runner, &amend_plan, false, None, cancel.clone())
                .await
                .expect_err("dirty worktree should block amend");

            assert_eq!(head_oid(&runner, &cancel).await, commits[2]);
            assert_eq!(
                load_status(&runner, false, cancel.clone())
                    .await
                    .expect("status after"),
                before_status
            );
            assert!(
                working_copy_context(&runner, Some(&commits[2]), cancel.clone())
                    .await
                    .expect("ctx")
                    .progress
                    .is_none()
            );
            assert!(
                stash_list(&runner, cancel.clone())
                    .await
                    .expect("stash list")
                    .is_empty()
            );

            run_ok(&runner, &["reset", "-q", "--hard"], &cancel).await;
        }

        // 仅含未跟踪文件时直接停在目标本身而不撤回改动，继续后保留未跟踪文件并重放后续提交。
        make_local_changes(&repo, &runner, "untracked", untracked_path, &cancel).await;
        perform(&runner, &amend_plan, false, None, cancel.clone())
            .await
            .expect("amend with untracked");

        let paused = head_oid(&runner, &cancel).await;
        assert_eq!(paused, commits[1]);

        let progress = working_copy_context(&runner, Some(&paused), cancel.clone())
            .await
            .expect("ctx at amend")
            .progress
            .expect("amend progress");
        assert_eq!(progress.edited_commit.as_deref(), Some(commits[1].as_str()));
        assert_eq!(progress.edited_parent.as_deref(), Some(commits[0].as_str()));

        let status = load_status(&runner, false, cancel.clone())
            .await
            .expect("status at amend");
        assert_eq!(
            status
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec![untracked_path]
        );

        repo.write_file(&safe_file(1), "补充\n".as_bytes());
        run_ok(&runner, &["add", "--", &safe_file(1)], &cancel).await;
        finish_operation(
            &runner,
            RepositoryOperationState::Rebase,
            "continue",
            cancel.clone(),
        )
        .await
        .expect("continue amend");

        let amended = run_ok(
            &runner,
            &["show", &format!("HEAD~1:{}", safe_file(1))],
            &cancel,
        )
        .await;
        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["三", "二", "一"]
        );
        assert_eq!(String::from_utf8_lossy(&amended), "补充\n");
        assert_eq!(
            resolve(&runner, "HEAD~2", cancel.clone())
                .await
                .expect("HEAD~2"),
            commits[0]
        );
        assert_eq!(
            fs::read_to_string(repo.path().join(untracked_path)).unwrap(),
            "新文件\n"
        );

        // 储藏全部本地改动后再停在目标 `amend`，结束编辑后储藏仍然保留。
        for kind in ["both", "untracked"] {
            let (s_repo, s_runner, s_commits) = make_repo(&["一", "二"], "sha1").await;
            let s_plan = plan(
                &s_runner,
                &RewriteAction::Amend(s_commits[0].clone()),
                cancel.clone(),
            )
            .await
            .expect("plan stashed amend");

            make_local_changes(&s_repo, &s_runner, kind, untracked_path, &cancel).await;

            let stash_runner = s_runner.clone();
            let stash_cancel = cancel.clone();
            let stash_plan = s_plan.clone();

            stashing_local_changes(
                &stash_runner,
                "修补前",
                false,
                cancel.clone(),
                move |scoped| async move {
                    perform(&scoped, &stash_plan, false, None, stash_cancel)
                        .await
                        .map_err(|err| spooky_core::stash::StashError::Internal(err.to_string()))
                },
            )
            .await
            .expect("amend after stash");

            assert_eq!(head_oid(&s_runner, &cancel).await, s_commits[0]);
            assert!(
                load_status(&s_runner, false, cancel.clone())
                    .await
                    .expect("clean status")
                    .entries
                    .is_empty()
            );

            let stashes = stash_list(&s_runner, cancel.clone())
                .await
                .expect("stashes");
            assert!(stashes.iter().any(|item| item.subject.ends_with("修补前")));

            finish_operation(
                &s_runner,
                RepositoryOperationState::Rebase,
                "continue",
                cancel.clone(),
            )
            .await
            .expect("continue stashed amend");

            assert_eq!(head_subjects(&s_runner, &cancel).await, vec!["二", "一"]);
            assert!(
                load_status(&s_runner, false, cancel.clone())
                    .await
                    .expect("clean after continue")
                    .entries
                    .is_empty()
            );
            assert_eq!(
                stash_list(&s_runner, cancel.clone())
                    .await
                    .expect("stash retained")
                    .len(),
                1
            );
            drop(s_repo);
        }
    });
}

/// 端到端验证交互式 `rebase` 选中提交到目标分支（含 `pre-rebase` 钩子拒绝与 `skip_hooks: true`）。
#[test]
fn interactive_rebase_selected_commits_onto_target_respects_hooks() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, runner, commits) = make_repo(&["基础", "甲", "不要", "乙"], "sha1").await;

        let target = side_branch(&repo, &runner, &commits[0], &["新基点"], &cancel)
            .await
            .last()
            .expect("side target")
            .clone();

        let rebase_plan = plan(
            &runner,
            &RewriteAction::Rebase {
                selected: vec![commits[3].clone(), commits[1].clone()],
                onto: "side".to_owned(),
            },
            cancel.clone(),
        )
        .await
        .expect("plan interactive rebase");

        assert_eq!(rebase_plan.onto.as_deref(), Some(target.as_str()));
        assert_eq!(
            rebase_plan
                .instructions
                .iter()
                .map(|inst| inst.command)
                .collect::<Vec<_>>(),
            vec![
                RebaseInstructionCommand::Pick,
                RebaseInstructionCommand::Drop,
                RebaseInstructionCommand::Pick,
            ]
        );

        // `pre-rebase` 钩子拒绝时不改写，开启 `skip_hooks: true` 后正常执行。
        let hook_path = repo.path().join(".git/hooks/pre-rebase");
        write_hook_script(&hook_path, "#!/bin/sh\nexit 1\n");

        perform(&runner, &rebase_plan, false, None, cancel.clone())
            .await
            .expect_err("pre-rebase hook should reject perform");

        perform(&runner, &rebase_plan, true, None, cancel.clone())
            .await
            .expect("skip_hooks should allow perform");

        assert_eq!(
            head_subjects(&runner, &cancel).await,
            vec!["乙", "甲", "新基点", "基础"]
        );
        assert!(!repo.path().join(safe_file(2)).exists());
    });
}

/// 端到端验证过期计划检查与冲突后中止：篡改 todo 序列、外部移动 HEAD 及移动提交引起冲突后恢复。
#[test]
fn stale_plans_and_move_conflict_abort_protect_repository() {
    runtime().block_on(async {
        let cancel = CancelToken::new();
        let (repo, runner, commits) = make_repo(&["一", "二", "三"], "sha1").await;

        let valid_plan = plan(
            &runner,
            &RewriteAction::Drop(vec![commits[1].clone()]),
            cancel.clone(),
        )
        .await
        .expect("plan drop");

        // 1. 篡改计划少了最新提交：触发 `sequence.editor` 失败返回 `SequenceChanged(Some(result))` 且仓库保持原样。
        let stale_plan = RewritePlan {
            action: valid_plan.action.clone(),
            head: valid_plan.head.clone(),
            base: valid_plan.base.clone(),
            onto: None,
            commits: valid_plan.commits[..valid_plan.commits.len() - 1].to_vec(),
            instructions: valid_plan.instructions[..valid_plan.instructions.len() - 1].to_vec(),
            pushed: valid_plan.pushed.clone(),
            merged: valid_plan.merged.clone(),
        };

        let seq_err = perform(&runner, &stale_plan, false, None, cancel.clone())
            .await
            .expect_err("stale plan should trigger SequenceChanged");

        match seq_err {
            RewriteError::SequenceChanged(Some(result)) => {
                assert!(String::from_utf8_lossy(&result.stderr).contains(SEQUENCE_CHANGED_MARKER));
            }

            other => panic!("expected SequenceChanged(Some(_)), got {other:?}"),
        }

        assert_eq!(head_oid(&runner, &cancel).await, commits[2]);
        assert_eq!(
            working_copy_context(&runner, Some(&commits[2]), cancel.clone())
                .await
                .expect("ctx")
                .operation,
            None
        );

        // 2. 外部新增提交移动 `HEAD` 后执行原计划：直接拦截并返回 `SequenceChanged(None)`。
        repo.write_file("终端.txt", "终端\n".as_bytes());
        run_ok(&runner, &["add", "--all"], &cancel).await;
        run_ok(&runner, &["commit", "-q", "-m", "终端里的提交"], &cancel).await;
        let moved_head = head_oid(&runner, &cancel).await;

        let head_err = perform(&runner, &valid_plan, false, None, cancel.clone())
            .await
            .expect_err("moved HEAD should trigger SequenceChanged(None)");
        assert_eq!(head_err, RewriteError::SequenceChanged(None));
        assert_eq!(head_oid(&runner, &cancel).await, moved_head);

        // 3. 移动提交引发冲突时停在变基状态且非 edit 停顿；中止后回到开始之前。
        let (c_repo, c_runner, _) = make_repo(&["一"], "sha1").await;
        let mut changed = Vec::new();

        for content in ["甲", "乙"] {
            c_repo.write_file(&safe_file(0), format!("{content}\n").as_bytes());
            run_ok(&c_runner, &["commit", "-q", "-am", content], &cancel).await;
            changed.push(head_oid(&c_runner, &cancel).await);
        }

        let conflict_plan = plan(
            &c_runner,
            &RewriteAction::Move {
                selected: vec![changed[1].clone()],
                target: changed[0].clone(),
                position: MovePosition::Below,
            },
            cancel.clone(),
        )
        .await
        .expect("plan conflicting move");

        perform(&c_runner, &conflict_plan, false, None, cancel.clone())
            .await
            .expect_err("conflicting move should pause on conflict");

        let conflict_head = head_oid(&c_runner, &cancel).await;
        let ctx = working_copy_context(&c_runner, Some(&conflict_head), cancel.clone())
            .await
            .expect("ctx on conflict");

        assert_eq!(ctx.operation, Some(RepositoryOperationState::Rebase));
        assert!(
            !ctx.progress
                .is_some_and(|progress| progress.stops_for_edit())
        );

        finish_operation(
            &c_runner,
            RepositoryOperationState::Rebase,
            "abort",
            cancel.clone(),
        )
        .await
        .expect("abort conflicting rebase");

        assert_eq!(head_oid(&c_runner, &cancel).await, changed[1]);
    });
}

/// 在 Unix 上使用命名管道 FIFO 握手（零 `sleep`）验证中途取消正在执行的交互式变基。
#[cfg(unix)]
#[test]
fn cancel_during_rebase_kills_hooked_git_process_without_mutating_repo() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::mpsc;

    use spooky_core::callback::quote_posix_shell_arg;
    use spooky_core::git::{GitErrorKind, GitExecutionError};
    use spooky_core::runtime::spawn;

    enum WaitEvent {
        HookArrived(String),
        PerformFinished(Result<(), RewriteError>),
    }

    fn make_fifo(path: &Path) {
        let c_path = CString::new(path.as_os_str().as_bytes()).expect("fifo path without NUL");

        // SAFETY: `c_path` 来自有效 NUL 结尾 `CString` 且在调用期间有效。
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed for {}", path.display());
    }

    let (repo, runner, commits) = runtime().block_on(make_repo(&["一", "二"], "sha1"));
    let cancel = CancelToken::new();

    let arrival_fifo = repo.path().join(".git/rebase-arrival.fifo");
    let release_fifo = repo.path().join(".git/rebase-release.fifo");
    make_fifo(&arrival_fifo);
    make_fifo(&release_fifo);

    let hook_path = repo.path().join(".git/hooks/pre-rebase");
    let script = format!(
        "#!/bin/sh\nprintf 'ready\\n' > {}\nread -r _ < {}\n",
        quote_posix_shell_arg(&arrival_fifo.to_string_lossy()),
        quote_posix_shell_arg(&release_fifo.to_string_lossy()),
    );
    write_hook_script(&hook_path, &script);

    let drop_plan = runtime()
        .block_on(plan(
            &runner,
            &RewriteAction::Drop(vec![commits[1].clone()]),
            cancel.clone(),
        ))
        .expect("plan drop");

    let (tx, rx) = mpsc::channel();
    let tx_hook = tx.clone();
    let arrival_read_path = arrival_fifo.clone();

    let reader_thread = std::thread::spawn(move || {
        let signal = fs::read_to_string(&arrival_read_path).unwrap_or_default();
        let _ = tx_hook.send(WaitEvent::HookArrived(signal));
    });

    let perform_cancel = cancel.clone();
    let perform_runner = runner.clone();
    let perform_plan = drop_plan.clone();

    let handle = spawn(async move {
        let res = perform(&perform_runner, &perform_plan, false, None, perform_cancel).await;
        let _ = tx.send(WaitEvent::PerformFinished(res));
    });

    let outcome = match rx.recv().expect("receive first event") {
        WaitEvent::HookArrived(signal) => {
            assert_eq!(signal.trim(), "ready");
            cancel.cancel();

            match rx.recv().expect("receive perform completion") {
                WaitEvent::PerformFinished(res) => res,
                WaitEvent::HookArrived(_) => unreachable!(),
            }
        }

        WaitEvent::PerformFinished(res) => {
            let _ = fs::OpenOptions::new().write(true).open(&arrival_fifo);
            let _ = reader_thread.join();
            panic!("rebase finished before pre-rebase hook arrived: {res:?}");
        }
    };

    reader_thread.join().expect("join arrival reader");
    runtime().block_on(handle).expect("join spawned perform");

    assert!(matches!(
        outcome,
        Err(RewriteError::Execution(GitExecutionError::Git(ref err)))
            if err.kind == GitErrorKind::Cancelled && err.is_cancelled()
    ));

    runtime().block_on(async {
        let verify_cancel = CancelToken::new();
        assert_eq!(head_oid(&runner, &verify_cancel).await, commits[1]);
        assert_eq!(
            working_copy_context(&runner, Some(&commits[1]), verify_cancel)
                .await
                .expect("ctx")
                .operation,
            None
        );
    });
}
