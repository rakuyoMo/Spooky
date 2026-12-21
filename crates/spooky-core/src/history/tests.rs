//! 提交历史、查询正则、提交图、详情补丁、引用日志与签名校验单元测试。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use crate::git::test_support::TempGitRepo;
use crate::git::test_support::{
    build_isolated_git_environment, find_git_executable, strip_windows_verbatim_prefix,
};
use crate::git::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, GitCommandResult, GitExecutionOptions,
    GitRunner, GitRuntime, LocalGitSettings, global_git_options,
};
use crate::process::{ProcessEnvironment, ProcessTerminationStatus};
use crate::runtime::{CancelToken, runtime};
use crate::ssh::SshErrorKind;

use super::{
    CommitGraph, CommitSignature, DEFAULT_WARNING_KILOBYTES, DiffOptions, ENTIRE_FILE_CONTEXT,
    HISTORY_RECORD_STRIDE, HistoryError, HistoryOrder, HistoryPatternType, HistoryQuerySpec,
    MergeDiffMode, REFLOG_RECORD_STRIDE, ReflogCategory, RepositoryHistory, RepositoryReflog,
    RevisionComparison, SignatureStatus, accepts_posix_regex, build_commit_diff,
    encode_history_records, encode_reflog_records, has_signature_header, parse_commit_file_changes,
    parse_commit_objects, parse_commit_signatures, parse_history_commits,
    parse_history_commits_indexed, parse_reflog_entries, parse_reflog_entries_indexed,
    parse_tag_verification, verify_commit_signatures, verify_tag_signature,
};

/// 独立 SHA-256 临时仓库自增计数器。
static SHA256_REPO_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 读取 `Tests/SpookyKitTests/Fixtures/` 中的固定二进制夹具。
fn read_fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Tests/SpookyKitTests/Fixtures")
        .join(name);

    std::fs::read(&path).unwrap_or_else(|err| panic!("failed to read fixture {name}: {err}"))
}

/// 在异步测试中使用共享运行时执行 Future。
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    runtime().block_on(future)
}

/// 隔离的临时 Git 仓库封装，支持指定 `sha1` 或 `sha256` 对象格式与自定义提交身份 / 时间。
struct IsolatedRepo {
    /// 隔离测试根目录。
    root: PathBuf,

    /// 仓库工作区路径。
    repo_path: PathBuf,

    /// 仓库路径字符串。
    repo_path_str: String,

    /// 解析到的本机 `git` 路径。
    git_executable: String,

    /// 隔离环境变量。
    isolated_env: ProcessEnvironment,

    /// 共享 Git 运行时。
    runtime: Arc<GitRuntime>,
}

impl IsolatedRepo {
    /// 按指定对象格式初始化新的隔离仓库。
    fn new(object_format: &str) -> Self {
        let seq = SHA256_REPO_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw_root =
            std::env::temp_dir().join(format!("spooky-history-test-{}-{seq}", std::process::id()));

        std::fs::create_dir_all(&raw_root).expect("failed to create temp history root");
        let canonical = std::fs::canonicalize(&raw_root).unwrap_or(raw_root);
        let root = strip_windows_verbatim_prefix(&canonical);

        let home_dir = root.join("home");
        let repo_path = root.join("repo");
        std::fs::create_dir_all(&home_dir).expect("failed to create home dir");
        std::fs::create_dir_all(&repo_path).expect("failed to create repo dir");

        let git_executable = find_git_executable();
        let isolated_env = build_isolated_git_environment(&home_dir);
        let repo_path_str = repo_path.to_string_lossy().into_owned();

        let repo = Self {
            root,
            repo_path,
            repo_path_str,
            git_executable,
            isolated_env,
            runtime: Arc::new(GitRuntime::new()),
        };

        repo.run_git(
            &[
                "init",
                "-b",
                "main",
                &format!("--object-format={object_format}"),
            ],
            &[],
        );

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
            repo.run_git(&["config", key, value], &[]);
        }

        repo
    }

    /// 返回绑定隔离环境的 `GitRunner`。
    fn runner(&self) -> GitRunner {
        GitRunner::new_local(&self.repo_path_str, Arc::clone(&self.runtime))
            .with_base_environment(self.isolated_env.clone())
            .with_fixed_settings(LocalGitSettings {
                git_executable: self.git_executable.clone(),
                ..LocalGitSettings::default()
            })
    }

    /// 在工作区写入文件。
    fn write_file(&self, rel: &str, bytes: &[u8]) {
        let target = self.repo_path.join(rel);

        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("failed to create parent directory");
        }

        std::fs::write(target, bytes).expect("failed to write repo file");
    }

    /// 同步执行隔离环境中的 Git 命令并断言成功。
    fn run_git(&self, arguments: &[&str], extra_env: &[(&str, &str)]) -> Vec<u8> {
        self.run_git_with_stdin(arguments, None, extra_env)
    }

    /// 同步执行隔离环境中的 Git 命令（可选标准输入）并断言成功。
    fn run_git_with_stdin(
        &self,
        arguments: &[&str],
        stdin_bytes: Option<&[u8]>,
        extra_env: &[(&str, &str)],
    ) -> Vec<u8> {
        use std::io::Write as _;
        use std::process::Stdio;

        let mut command = Command::new(&self.git_executable);
        command.arg("-C").arg(&self.repo_path);
        command.args(global_git_options());
        command.args(arguments);
        command.env_clear();
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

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

        for &(key, value) in extra_env {
            command.env(key, value);
        }

        let output = if let Some(bytes) = stdin_bytes {
            command.stdin(Stdio::piped());
            let mut child = command.spawn().expect("failed to spawn git");

            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(bytes).expect("failed to write git stdin");
            }

            child.wait_with_output().expect("failed to wait git")
        } else {
            command.stdin(Stdio::null());
            command.output().expect("failed to execute git")
        };

        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        output.stdout
    }

    /// 写入文件并以自定义作者、提交人与时间戳提交，返回新提交哈希。
    fn commit_with_meta(
        &self,
        rel: &str,
        content: &[u8],
        message: &str,
        author: Option<&str>,
        committer: Option<(&str, &str)>,
        timestamp: i64,
    ) -> String {
        self.commit_with_dates(
            rel, content, message, author, committer, timestamp, timestamp,
        )
    }

    /// 写入文件并以分离的作者日期与提交人日期提交，返回新提交哈希。
    #[expect(
        clippy::too_many_arguments,
        reason = "测试辅助函数需同时指定作者与提交人元信息及双时间戳"
    )]
    fn commit_with_dates(
        &self,
        rel: &str,
        content: &[u8],
        message: &str,
        author: Option<&str>,
        committer: Option<(&str, &str)>,
        author_timestamp: i64,
        commit_timestamp: i64,
    ) -> String {
        self.write_file(rel, content);
        self.run_git(&["add", "--", rel], &[]);

        let author_date = format!("{author_timestamp} +0000");
        let commit_date = format!("{commit_timestamp} +0000");

        let mut env_pairs = vec![
            ("GIT_AUTHOR_DATE", author_date.as_str()),
            ("GIT_COMMITTER_DATE", commit_date.as_str()),
        ];

        if let Some((cname, cemail)) = committer {
            env_pairs.push(("GIT_COMMITTER_NAME", cname));
            env_pairs.push(("GIT_COMMITTER_EMAIL", cemail));
        }

        let mut args = vec!["commit", "-q", "-m", message];

        if let Some(author_str) = author {
            args.push("--author");
            args.push(author_str);
        }

        self.run_git(&args, &env_pairs);

        let head = self.run_git(&["rev-parse", "HEAD"], &[]);
        String::from_utf8_lossy(&head).trim().to_owned()
    }

    /// 使用 `--cleanup=verbatim -F -` 原样写入精确提交信息（保留 CRLF、控制符与尾随空行）。
    fn commit_verbatim(
        &self,
        rel: &str,
        content: &[u8],
        message: &str,
        author: Option<&str>,
        timestamp: i64,
    ) -> String {
        self.write_file(rel, content);
        self.run_git(&["add", "--", rel], &[]);

        let date_str = format!("{timestamp} +0000");
        let env_pairs = [
            ("GIT_AUTHOR_DATE", date_str.as_str()),
            ("GIT_COMMITTER_DATE", date_str.as_str()),
        ];

        let mut args = vec!["commit", "-q", "--cleanup=verbatim", "-F", "-"];

        if let Some(author_str) = author {
            args.push("--author");
            args.push(author_str);
        }

        self.run_git_with_stdin(&args, Some(message.as_bytes()), &env_pairs);

        let head = self.run_git(&["rev-parse", "HEAD"], &[]);
        String::from_utf8_lossy(&head).trim().to_owned()
    }
}

impl Drop for IsolatedRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 读取小端序 `u32` 字段，用于核对平面索引表布局。
fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
}

/// 读取小端序 `i64` 字段，用于核对平面索引表布局。
fn read_i64_le(bytes: &[u8], offset: usize) -> i64 {
    i64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8 bytes"))
}

/// 读取小端序 `u64` 字段，用于核对平面索引表布局。
fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8 bytes"))
}

#[test]
fn diff_options_and_error_conversions() {
    let defaults = DiffOptions::default();

    assert_eq!(defaults.arguments(), vec!["--unified=7"]);

    let clamped = DiffOptions {
        context_lines: -5,
        shows_entire_file: false,
        ignores_whitespace: true,
    };

    assert_eq!(
        clamped.arguments(),
        vec!["--unified=1", "--ignore-all-space"]
    );

    let full = DiffOptions {
        context_lines: 3,
        shows_entire_file: true,
        ignores_whitespace: true,
    };

    assert_eq!(
        full.arguments(),
        vec![
            format!("--unified={ENTIRE_FILE_CONTEXT}"),
            "--ignore-all-space".to_owned(),
        ]
    );

    assert_eq!(HistoryError::InvalidQuery.to_string(), "invalid query");
    assert_eq!(
        HistoryError::MalformedOutput("log".to_owned()).to_string(),
        "malformed output (log)"
    );

    let ssh = crate::ssh::SshError::new(SshErrorKind::Deployment);
    assert_eq!(
        HistoryError::from(crate::file_views::FileViewsError::Ssh(ssh.clone())),
        HistoryError::Ssh(ssh)
    );
    assert_eq!(
        HistoryError::from(crate::working_copy::WorkingCopyError::MalformedDiff),
        HistoryError::WorkingCopy(crate::working_copy::WorkingCopyError::MalformedDiff)
    );
}

#[test]
fn fixture_logs_and_commit_graph_sha1_and_sha256() {
    for (name, hash_len, expected_count) in [
        ("log-sha1.bin", 40usize, 5usize),
        ("log-sha256.bin", 64usize, 4usize),
    ] {
        let data = read_fixture(name);
        let indices = parse_history_commits_indexed(&data).expect("indexed log parse");
        let records = encode_history_records(&indices);
        let commits = parse_history_commits(&data).expect("commit log parse");

        assert_eq!(commits.len(), expected_count, "{name}");
        assert_eq!(
            records.len(),
            expected_count * HISTORY_RECORD_STRIDE,
            "{name}"
        );

        for commit in &commits {
            assert_eq!(commit.id.len(), hash_len, "{name}");
            assert_eq!(commit.tree.len(), hash_len, "{name}");
            assert_eq!(commit.author, "Zoë Ünicode", "{name}");
            assert_eq!(commit.committer, "Spooky Test", "{name}");
            assert_eq!(commit.short_id().len(), 8, "{name}");
        }

        // 校验首条记录的 80 字节小端序描述符表与原始切片一致。
        let first_id_off = read_u32_le(&records, 0) as usize;
        let first_id_len = read_u32_le(&records, 4) as usize;
        let first_author_ts = read_i64_le(&records, 40);
        let first_commit_ts = read_i64_le(&records, 64);

        assert_eq!(
            std::str::from_utf8(&data[first_id_off..first_id_off + first_id_len]).unwrap(),
            commits[0].id
        );
        assert_eq!(first_author_ts, commits[0].author_timestamp);
        assert_eq!(first_commit_ts, commits[0].commit_timestamp);

        // 至少包含一个双父合并提交，根提交没有父提交。
        assert_eq!(commits.iter().filter(|c| c.parents.len() == 2).count(), 1);
        assert!(commits.last().unwrap().parents.is_empty());

        // 提交图：合并提交在第一父之后从圆点分叉出第二条线。
        let mut graph = CommitGraph::new();

        let rows: Vec<_> = commits
            .iter()
            .map(|c| graph.append(&c.id, &c.parents, false))
            .collect();

        let merge_idx = commits
            .iter()
            .position(|c| c.parents.len() == 2)
            .expect("merge commit");

        assert!(
            rows[merge_idx]
                .segments
                .iter()
                .any(|seg| seg.starts_at_commit && seg.end != rows[merge_idx].column)
        );
        assert!(rows[merge_idx].column_count() >= 2);

        // 仅第一父模式不为合并提交分出第二条线。
        let mut first_parent_graph = CommitGraph::new();
        let fp_row =
            first_parent_graph.append(&commits[merge_idx].id, &commits[merge_idx].parents, true);

        assert!(
            fp_row
                .segments
                .iter()
                .all(|seg| !seg.starts_at_commit || seg.end == fp_row.column || seg.end == 0)
        );

        if name == "log-sha1.bin" {
            let root = commits.last().unwrap();

            assert_eq!(root.commit_timestamp, 1_790_812_860);
            assert_eq!(
                root.message,
                "Root commit\n\nBody with\ttab and 中文\n\u{1f} control\n"
            );
            assert_eq!(root.subject(), "Root commit");
            assert_eq!(
                root.body().as_deref(),
                Some("Body with\ttab and 中文\n\u{1f} control")
            );

            // 允许最后一条正文为空，但截断正文所属的 NUL 字段必须报错。
            let truncated = &data[..data.len() - root.message.len() - 1];
            let mut empty_msg = truncated.to_vec();
            empty_msg.push(0);

            let parsed_empty = parse_history_commits(&empty_msg).expect("empty body valid");
            assert!(parsed_empty.last().unwrap().message.is_empty());
            assert_eq!(parsed_empty.last().unwrap().body(), None);

            assert_eq!(
                parse_history_commits(truncated),
                Err(HistoryError::MalformedOutput("log".to_owned()))
            );
        }
    }

    assert!(parse_history_commits(&[]).unwrap().is_empty());
}

#[test]
fn fixture_reflog_sha1_and_sha256_and_malformed_cases() {
    let sha1_data = read_fixture("reflog-sha1.bin");
    let entries = parse_reflog_entries(&sha1_data, 0).expect("sha1 reflog");
    let indices = parse_reflog_entries_indexed(&sha1_data, 0).expect("sha1 reflog indexed");
    let records = encode_reflog_records(&indices);

    assert_eq!(entries.len(), 7);
    assert_eq!(records.len(), 7 * REFLOG_RECORD_STRIDE);
    assert_eq!(
        entries.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4, 5, 6]
    );

    let commands: Vec<&str> = entries.iter().map(|e| e.command()).collect();
    assert_eq!(
        commands,
        vec![
            "cherry-pick",
            "reset",
            "merge",
            "checkout",
            "commit",
            "checkout",
            "commit"
        ]
    );

    let categories: Vec<ReflogCategory> = entries.iter().map(|e| e.category()).collect();
    assert_eq!(
        categories,
        vec![
            ReflogCategory::Commit,
            ReflogCategory::Move,
            ReflogCategory::Merge,
            ReflogCategory::Move,
            ReflogCategory::Commit,
            ReflogCategory::Move,
            ReflogCategory::Commit,
        ]
    );

    assert_eq!(entries.last().unwrap().date, 1_767_323_220);
    assert_eq!(entries[0].date, 1_767_323_580);
    assert_eq!(
        entries[0].message,
        "cherry-pick: subject \"quoted\" 'single' *.txt [x]"
    );
    assert_eq!(
        entries[3].message,
        "checkout: moving from 功能/分支 to main"
    );
    assert_eq!(entries[6].message, "commit (initial): 初始提交");
    assert!(entries[4].commit.message.contains("body line 1\nline 2"));
    assert_eq!(entries[1].commit.id, entries[3].commit.id);
    assert_eq!(entries[2].commit.parents.len(), 2);

    // 校验 104 字节描述符后 24 字节偏移布局。
    assert_eq!(read_u64_le(&records, 80), entries[0].id);
    assert_eq!(read_i64_le(&records, 88), entries[0].date);
    let msg_off = read_u32_le(&records, 96) as usize;
    let msg_len = read_u32_le(&records, 100) as usize;
    assert_eq!(
        std::str::from_utf8(&sha1_data[msg_off..msg_off + msg_len]).unwrap(),
        entries[0].message
    );

    // SHA-256 仓库夹具与偏移起始编号。
    let sha256_data = read_fixture("reflog-sha256.bin");
    let sha256 = parse_reflog_entries(&sha256_data, 100).expect("sha256 reflog");

    assert_eq!(
        sha256.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![100, 101, 102, 103, 104, 105, 106]
    );
    assert!(
        sha256
            .iter()
            .all(|e| e.commit.id.len() == 64 && e.commit.tree.len() == 64)
    );

    // 手工构造完整记录与各类损坏输入。
    let hash = "a".repeat(40);
    let commit_part = format!("{hash}\0{hash}\0\0A\0a@x\01\0C\0c@x\02\0message");
    let valid = format!("HEAD@{{100}}\0commit: x\0{commit_part}\0");
    let parsed_valid = parse_reflog_entries(valid.as_bytes(), 0).expect("valid synthetic");

    assert_eq!(parsed_valid[0].date, 100);
    assert!(parse_reflog_entries(&[], 0).unwrap().is_empty());

    let misplaced = commit_part.replacen(&format!("{hash}\0{hash}"), &format!("HEAD\0{hash}"), 1);

    let broken = [
        valid[..valid.len() - 1].to_owned(),
        format!("HEAD@{{100}}\0{commit_part}\0"),
        format!("HEAD@{{0}}x\0commit: x\0{commit_part}\0"),
        format!("HEAD@{{soon}}\0commit: x\0{commit_part}\0"),
        format!("HEAD\0commit: x\0{commit_part}\0"),
        format!("HEAD@{{100}}\0commit: x\0{misplaced}\0"),
    ];

    for bad in broken {
        assert!(parse_reflog_entries(bad.as_bytes(), 0).is_err());
    }
}

#[test]
fn posix_regex_validator_matches_bre_and_ere_rules_and_real_git() {
    let bre_valid = [
        "a.c",
        "fix(",
        "a\\+",
        "a\\?",
        "a\\|b",
        "*abc",
        "^*",
        "\\(*\\)",
        "中文",
        "^fix.*$",
        "a{1",
        "[]a]",
        "[^]a]",
        "[\\]",
        "[-a]",
        "[^-a]",
        "[a-]",
        "[a-c-]",
        "[--0]",
        "[[:alnum:]]",
        "[[:alpha:][:digit:][:xdigit:]]",
        "[.a.]",
        "[=a=]",
        "\\(a\\)\\1",
        "a\\{1\\}",
        "a\\{1,\\}",
        "a\\{1,2\\}",
        "a\\{0,255\\}",
        "**",
        "^**",
    ];

    let bre_invalid = [
        "x[",
        "[]",
        "[^]",
        "\\(",
        "a\\)",
        "a\\{1",
        "a\\{1,",
        "a\\{-1\\}",
        "a\\{2,1\\}",
        "a\\{0,256\\}",
        "a\\{1,2\\}*",
        "a**",
        "[z-a]",
        "[a-c-e]",
        "[[:foo:]]",
        "[[:alnum:]",
        "[[:alpha:]-z]",
        "[a-[:digit:]]",
        "a\\",
        "\\1",
        "\\(a\\1\\)",
        "\\{1,2\\}",
    ];

    let ere_valid = [
        "a.c",
        "a)b",
        ")",
        "()",
        "()*",
        "a|b",
        "中文",
        "a{,2}",
        "a{}",
        "a{x}",
        "a{1}",
        "a{1,}",
        "a{1,2}",
        "a{0,255}",
        "(a)\\1",
        "[]a]",
        "[^]a]",
        "[\\]",
        "[[:space:][:punct:][:blank:][:cntrl:][:graph:][:lower:][:print:][:upper:]]",
    ];

    let ere_invalid = [
        "x[",
        "(x",
        "a|",
        "|a",
        "a||b",
        "(|a)",
        "(a|)",
        "*abc",
        "+abc",
        "?abc",
        "^*",
        "a**",
        "a+*",
        "a?+",
        "a{1,2}*",
        "a*{1,2}",
        "a{1",
        "a{1,",
        "a{2,1}",
        "a{0,256}",
        "{1,2}",
        "^{1,2}",
        "[z-a]",
        "[a-c-e]",
        "[[:unknown:]]",
        "a\\",
    ];

    for pat in bre_valid {
        assert!(accepts_posix_regex(pat, false), "BRE should accept {pat:?}");
    }

    for pat in bre_invalid {
        assert!(
            !accepts_posix_regex(pat, false),
            "BRE should reject {pat:?}"
        );
    }

    for pat in ere_valid {
        assert!(accepts_posix_regex(pat, true), "ERE should accept {pat:?}");
    }

    for pat in ere_invalid {
        assert!(!accepts_posix_regex(pat, true), "ERE should reject {pat:?}");
    }

    // 词边界断言 `[[:<:]]` 与 `[[:>:]]` 仅作为独立 7 字符标记被接受。
    let wb_bre_valid = ["[[:<:]]fix[[:>:]]", "[[:<:]]**", "a[[:<:]]**", "[[:>:]]**"];

    let wb_bre_invalid = [
        "[[:<:]a]",
        "[^[:<:]]",
        "[[:<:]]\\{1,2\\}",
        "a[[:<:]]\\{1,2\\}",
    ];

    let wb_ere_valid = ["[[:<:]]fix[[:>:]]"];

    let wb_ere_invalid = ["[[:<:]a]", "[^[:<:]]", "[[:<:]]*", "[[:<:]]+"];

    for pat in wb_bre_valid {
        assert!(accepts_posix_regex(pat, false), "BRE should accept {pat:?}");
    }

    for pat in wb_bre_invalid {
        assert!(
            !accepts_posix_regex(pat, false),
            "BRE should reject {pat:?}"
        );
    }

    for pat in wb_ere_valid {
        assert!(accepts_posix_regex(pat, true), "ERE should accept {pat:?}");
    }

    for pat in wb_ere_invalid {
        assert!(!accepts_posix_regex(pat, true), "ERE should reject {pat:?}");
    }

    // 与真实 Git 编译结果逐一对照（`git log --grep` 编译参数时返回 0 或 128）。
    // 仅在 Unix 下对照：Windows 版 Git 使用 GNU `compat/regex`（`RE_DUP_MAX = 32767` 等规则与 POSIX / macOS / Linux 不同）。
    #[cfg(unix)]
    {
        let repo = TempGitRepo::new();
        repo.write_file("a.txt", b"hello\n");
        repo.commit_all("init");
        let runner = repo.runner();

        block_on(async {
            // BSD 词边界 `[[:<:]]` 与 `[[:>:]]` 仅在 macOS Git 上对照真实编译结果。
            #[cfg(target_os = "macos")]
            let bre_patterns: Vec<&str> = bre_valid
                .iter()
                .chain(bre_invalid.iter())
                .chain(wb_bre_valid.iter())
                .chain(wb_bre_invalid.iter())
                .copied()
                .collect();

            #[cfg(not(target_os = "macos"))]
            let bre_patterns: Vec<&str> = bre_valid
                .iter()
                .chain(bre_invalid.iter())
                .copied()
                .collect();

            #[cfg(target_os = "macos")]
            let ere_patterns: Vec<&str> = ere_valid
                .iter()
                .chain(ere_invalid.iter())
                .chain(wb_ere_valid.iter())
                .chain(wb_ere_invalid.iter())
                .copied()
                .collect();

            #[cfg(not(target_os = "macos"))]
            let ere_patterns: Vec<&str> = ere_valid
                .iter()
                .chain(ere_invalid.iter())
                .copied()
                .collect();

            for (extended, patterns) in [(false, bre_patterns), (true, ere_patterns)] {
                let flag = if extended {
                    "--extended-regexp"
                } else {
                    "--basic-regexp"
                };

                for pat in patterns {
                    let args = vec![
                        "log".to_owned(),
                        "--format=%H".to_owned(),
                        flag.to_owned(),
                        format!("--grep={pat}"),
                    ];

                    let options = GitExecutionOptions {
                        accepted_exit_codes: vec![0, 128],
                        ..GitExecutionOptions::default()
                    };

                    let result = runner
                        .execute(&args, None, &options, None, CancelToken::new())
                        .await
                        .expect("git grep check");

                    let git_accepts = result.exit_code() == Some(0);

                    assert_eq!(
                        accepts_posix_regex(pat, extended),
                        git_accepts,
                        "mismatch with git for extended={extended} pat={pat:?}"
                    );
                }
            }
        });
    }
}

#[test]
fn history_pagination_search_order_and_queries_sha1_and_sha256() {
    for format in ["sha1", "sha256"] {
        let repo = IsolatedRepo::new(format);

        let c1 = repo.commit_with_meta(
            "dir/空 格 [1].txt",
            b"one\n",
            "abc search target\n\nBody line",
            Some("Alice <alice@example.invalid>"),
            None,
            1_700_000_100,
        );

        let c2 = repo.commit_with_meta(
            "b.txt",
            b"two\n",
            "axc other",
            Some("Bob <bob@example.invalid>"),
            Some(("Bob", "bob@example.invalid")),
            1_700_000_200,
        );

        repo.run_git(&["switch", "-q", "-c", "side"], &[]);

        let c_side = repo.commit_with_meta(
            "side.txt",
            b"side\n",
            "a.c literal target",
            Some("Carol <carol@example.invalid>"),
            None,
            1_700_000_300,
        );

        repo.run_git(&["switch", "-q", "main"], &[]);

        let c_main = repo.commit_with_meta(
            "main.txt",
            b"main\n",
            "call(x) done",
            Some("Alice <alice@example.invalid>"),
            None,
            1_700_000_400,
        );

        repo.run_git(
            &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
            &[
                ("GIT_AUTHOR_DATE", "1700000500 +0000"),
                ("GIT_COMMITTER_DATE", "1700000500 +0000"),
            ],
        );
        let head = String::from_utf8_lossy(&repo.run_git(&["rev-parse", "HEAD"], &[]))
            .trim()
            .to_owned();

        let history = RepositoryHistory::new(repo.runner());
        let cancel = CancelToken::new();

        block_on(async {
            // 分页与 `page_raw` 截断。
            let raw_page = history
                .page_raw(
                    std::slice::from_ref(&head),
                    &HistoryQuerySpec::default(),
                    0,
                    2,
                    cancel.clone(),
                )
                .await
                .expect("page_raw");

            assert!(raw_page.has_more);
            assert_eq!(raw_page.records.len(), 2 * HISTORY_RECORD_STRIDE);

            let reparsed = parse_history_commits(&raw_page.raw_bytes).expect("truncated raw valid");
            assert_eq!(reparsed.len(), 2);

            let page = history
                .page(
                    std::slice::from_ref(&head),
                    &HistoryQuerySpec::default(),
                    2,
                    10,
                    cancel.clone(),
                )
                .await
                .expect("second page");

            assert!(!page.has_more);
            assert_eq!(page.commits.len(), 3);

            // `first_parent_only` 跳过 side 分支提交。
            let fp_query = HistoryQuerySpec {
                first_parent_only: true,
                ..HistoryQuerySpec::default()
            };

            let fp_count = history
                .count(std::slice::from_ref(&head), &fp_query, 10, cancel.clone())
                .await
                .expect("first-parent count");

            assert_eq!(fp_count, 4);
            assert_eq!(
                history
                    .position(
                        &c_side,
                        std::slice::from_ref(&head),
                        &fp_query,
                        10,
                        cancel.clone()
                    )
                    .await
                    .expect("position"),
                None
            );

            // 日期、路径、作者、提交人与哈希前缀查询。
            let date_query = HistoryQuerySpec {
                since: Some(1_700_000_200),
                until: Some(1_700_000_350),
                ..HistoryQuerySpec::default()
            };

            let date_page = history
                .page(
                    std::slice::from_ref(&head),
                    &date_query,
                    0,
                    10,
                    cancel.clone(),
                )
                .await
                .expect("date page");

            assert_eq!(
                date_page
                    .commits
                    .iter()
                    .map(|c| c.id.clone())
                    .collect::<Vec<_>>(),
                vec![c_side.clone(), c2.clone()]
            );

            let path_query = HistoryQuerySpec {
                paths: vec!["dir/空 格 [1].txt".to_owned()],
                ..HistoryQuerySpec::default()
            };

            let path_page = history
                .page(
                    std::slice::from_ref(&head),
                    &path_query,
                    0,
                    10,
                    cancel.clone(),
                )
                .await
                .expect("path page");

            assert_eq!(path_page.commits.len(), 1);
            assert_eq!(path_page.commits[0].id, c1);

            let hash_query = HistoryQuerySpec {
                hash_prefixes: vec![c_main[..7].to_uppercase()],
                ..HistoryQuerySpec::default()
            };

            let hash_page = history
                .page(
                    std::slice::from_ref(&head),
                    &hash_query,
                    0,
                    10,
                    cancel.clone(),
                )
                .await
                .expect("hash page");

            assert_eq!(hash_page.commits.len(), 1);
            assert_eq!(hash_page.commits[0].id, c_main);
            assert!(!hash_page.has_more);

            // `contains` 与 `position`、顺序选项、`InvalidQuery`。
            assert!(
                history
                    .contains(&c1, std::slice::from_ref(&head), cancel.clone())
                    .await
                    .unwrap()
            );
            assert!(
                !history
                    .contains(&c_main, std::slice::from_ref(&c_side), cancel.clone())
                    .await
                    .unwrap()
            );

            let pos = history
                .position(
                    &c1,
                    std::slice::from_ref(&head),
                    &HistoryQuerySpec {
                        order: HistoryOrder::Date,
                        ..HistoryQuerySpec::default()
                    },
                    10,
                    cancel.clone(),
                )
                .await
                .unwrap();

            assert_eq!(pos, Some(4));

            // 非法查询参数直接拒绝。
            assert_eq!(
                history
                    .page(
                        std::slice::from_ref(&head),
                        &HistoryQuerySpec::default(),
                        0,
                        0,
                        cancel.clone()
                    )
                    .await,
                Err(HistoryError::InvalidQuery)
            );
            assert_eq!(
                history
                    .page(
                        &["HEAD".to_owned()],
                        &HistoryQuerySpec::default(),
                        0,
                        10,
                        cancel.clone()
                    )
                    .await,
                Err(HistoryError::InvalidQuery)
            );
            assert_eq!(
                history
                    .position(
                        &c1,
                        std::slice::from_ref(&head),
                        &hash_query,
                        10,
                        cancel.clone()
                    )
                    .await,
                Err(HistoryError::InvalidQuery)
            );

            // 非法正则直接返回空页与计数 0，不调用 Git 报错。
            let invalid_regex = HistoryQuerySpec {
                messages: vec!["x[".to_owned()],
                ..HistoryQuerySpec::default()
            };

            assert!(
                history
                    .page(
                        std::slice::from_ref(&head),
                        &invalid_regex,
                        0,
                        10,
                        cancel.clone()
                    )
                    .await
                    .unwrap()
                    .commits
                    .is_empty()
            );
            assert_eq!(
                history
                    .count(&[head], &invalid_regex, 10, cancel)
                    .await
                    .unwrap(),
                0
            );
        });
    }
}

#[test]
fn configured_grep_pattern_types_and_perl_probe() {
    let repo = IsolatedRepo::new("sha1");
    let _initial = repo.commit_with_meta("1.txt", b"1\n", "abc target", None, None, 1_700_000_000);
    let _c2 = repo.commit_with_meta("2.txt", b"2\n", "a.c literal", None, None, 1_700_000_100);
    let head = String::from_utf8_lossy(&repo.run_git(&["rev-parse", "HEAD"], &[]))
        .trim()
        .to_owned();

    let history = RepositoryHistory::new(repo.runner());
    let cancel = CancelToken::new();

    block_on(async {
        let cases: &[(&[(&str, &str)], HistoryPatternType)] = &[
            (&[], HistoryPatternType::Basic),
            (
                &[("grep.patternType", "extended")],
                HistoryPatternType::Extended,
            ),
            (&[("grep.patternType", "fixed")], HistoryPatternType::Fixed),
            (
                &[
                    ("grep.patternType", "basic"),
                    ("grep.extendedRegexp", "true"),
                ],
                HistoryPatternType::Basic,
            ),
            (
                &[("grep.extendedRegexp", "true")],
                HistoryPatternType::Extended,
            ),
            (
                &[("grep.extendedRegexp", "1k")],
                HistoryPatternType::Extended,
            ),
            (
                &[
                    ("grep.patternType", "default"),
                    ("grep.extendedRegexp", "yes"),
                ],
                HistoryPatternType::Extended,
            ),
            (
                &[
                    ("grep.patternType", "extended"),
                    ("grep.patternType", "default"),
                ],
                HistoryPatternType::Basic,
            ),
        ];

        for (entries, expected) in cases {
            for key in ["grep.patternType", "grep.extendedRegexp"] {
                let args = vec![
                    "config".to_owned(),
                    "--local".to_owned(),
                    "--unset-all".to_owned(),
                    key.to_owned(),
                ];

                let options = GitExecutionOptions {
                    accepted_exit_codes: vec![0, 5],
                    ..GitExecutionOptions::default()
                };

                repo.runner()
                    .execute(&args, None, &options, None, cancel.clone())
                    .await
                    .unwrap();
            }

            for &(key, val) in *entries {
                repo.run_git(&["config", "--local", "--add", key, val], &[]);
            }

            assert_eq!(
                history.pattern_type(cancel.clone()).await.unwrap(),
                *expected
            );
        }

        // Fixed 模式下 `a.c` 按字面匹配，只命中 `a.c literal`。
        repo.run_git(
            &[
                "config",
                "--local",
                "--replace-all",
                "grep.patternType",
                "fixed",
            ],
            &[],
        );

        let fixed_page = history
            .page(
                std::slice::from_ref(&head),
                &HistoryQuerySpec {
                    messages: vec!["a.c".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                0,
                10,
                cancel.clone(),
            )
            .await
            .unwrap();

        assert_eq!(fixed_page.commits.len(), 1);
        assert_eq!(fixed_page.commits[0].subject(), "a.c literal");
    });

    let _ = head;
}

#[cfg(unix)]
#[test]
fn perl_unsupported_propagates_git_error() {
    use std::os::unix::fs::PermissionsExt;

    let repo = IsolatedRepo::new("sha1");
    let script_path = repo.root.join("no-pcre-git.sh");

    let script = r#"#!/bin/sh
case " $* " in
*" config "*)
    printf 'grep.patterntype\nperl\000'
    ;;
*" --perl-regexp "*)
    cat > /dev/null
    echo 'fatal: cannot use Perl-compatible regexes when not compiled with USE_LIBPCRE' >&2
    exit 128
    ;;
*)
    exit 1
    ;;
esac
"#;

    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

    let runner = GitRunner::new_local(&repo.repo_path_str, Arc::clone(&repo.runtime))
        .with_fixed_settings(LocalGitSettings {
            git_executable: script_path.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        });

    let history = RepositoryHistory::new(runner);
    let root = "a".repeat(40);
    let query = HistoryQuerySpec {
        messages: vec!["a.c".to_owned()],
        ..HistoryQuerySpec::default()
    };

    block_on(async {
        let err = history
            .page(
                std::slice::from_ref(&root),
                &query,
                0,
                10,
                CancelToken::new(),
            )
            .await
            .unwrap_err();

        match err {
            HistoryError::Git(git_err) => {
                assert_eq!(git_err.result.exit_code(), Some(128));
                assert!(
                    String::from_utf8_lossy(&git_err.result.stderr)
                        .contains("cannot use Perl-compatible regexes")
                );
            }

            other => panic!("unexpected error: {other:?}"),
        }

        assert!(matches!(
            history.count(&[root], &query, 10, CancelToken::new()).await,
            Err(HistoryError::Git(_))
        ));
    });
}

#[test]
fn merge_diff_modes_octopus_and_build_commit_diff() {
    let repo = IsolatedRepo::new("sha1");
    #[cfg(unix)]
    let path = "合并 [*]'\".txt";

    #[cfg(windows)]
    let path = "合并 [x]'.txt";

    repo.commit_with_meta(path, b"a\nb\nc\n", "root", None, None, 1_700_000_000);
    repo.commit_with_meta("g.txt", b"x\n", "g", None, None, 1_700_000_050);

    repo.run_git(&["switch", "-q", "-c", "side"], &[]);
    repo.commit_with_meta(path, b"a\nB\nc\n", "side1", None, None, 1_700_000_100);
    repo.commit_with_meta("h.txt", b"side\n", "side2", None, None, 1_700_000_150);

    repo.run_git(&["switch", "-q", "main"], &[]);
    repo.commit_with_meta(path, b"a\nb\nC\n", "main1", None, None, 1_700_000_200);
    repo.commit_with_meta("g.txt", b"y\n", "main2", None, None, 1_700_000_250);

    // 冲突解决合并。
    let merge_output = Command::new(&repo.git_executable)
        .arg("-C")
        .arg(&repo.repo_path)
        .args(global_git_options())
        .args(["merge", "--no-edit", "side"])
        .env_clear()
        .envs(
            repo.isolated_env
                .overrides
                .iter()
                .filter_map(|e| e.value.as_ref().map(|v| (e.key.as_str(), v.as_str()))),
        )
        .output()
        .unwrap();

    assert!(matches!(merge_output.status.code(), Some(0 | 1)));

    let merge_id = repo.commit_with_meta(
        path,
        b"a\nB\nC\nresolved\n",
        "merge",
        None,
        None,
        1_700_000_300,
    );

    let history = RepositoryHistory::new(repo.runner());
    let cancel = CancelToken::new();

    block_on(async {
        let first = history
            .changes(&merge_id, MergeDiffMode::FirstParent, cancel.clone())
            .await
            .unwrap();

        assert_eq!(first.len(), 2);
        assert_eq!(
            first.iter().find(|f| f.path == path).unwrap().additions,
            Some(2)
        );

        assert!(
            history
                .changes(&merge_id, MergeDiffMode::Off, cancel.clone())
                .await
                .unwrap()
                .is_empty()
        );

        let combined = history
            .changes(&merge_id, MergeDiffMode::MergedFilePaths, cancel.clone())
            .await
            .unwrap();

        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].path, path);
        assert_eq!(combined[0].status, "M");
        assert_eq!(combined[0].additions, None);

        let diff_raw = history
            .diff(
                &merge_id,
                &combined[0],
                MergeDiffMode::MergedFilePaths,
                &DiffOptions::default(),
                DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .unwrap();

        let parsed = diff_raw.parsed_diff.expect("parsed combined diff");
        let lines = &parsed.files[0].hunks[0].lines;
        let prefixes: Vec<u8> = lines.iter().map(|line| line.prefix).collect();
        assert_eq!(prefixes, vec![b' ', b'-', b'+', b'-', b'+', b'+']);

        // 八爪鱼合并：3 个父提交无冲突，组合 Diff 为空。
        for branch in ["one", "two"] {
            repo.run_git(&["switch", "-q", "-c", branch, "main"], &[]);
            repo.commit_with_meta(
                &format!("{branch}.txt"),
                b"branch\n",
                branch,
                None,
                None,
                1_700_000_400,
            );
        }

        repo.run_git(&["switch", "-q", "main"], &[]);
        repo.commit_with_meta("main.txt", b"main\n", "main3", None, None, 1_700_000_500);
        repo.run_git(&["merge", "-q", "-m", "octopus", "one", "two"], &[]);
        let octopus = String::from_utf8_lossy(&repo.run_git(&["rev-parse", "HEAD"], &[]))
            .trim()
            .to_owned();

        let oct_first = history
            .changes(&octopus, MergeDiffMode::FirstParent, cancel.clone())
            .await
            .unwrap();

        assert_eq!(oct_first.len(), 2);
        assert!(
            history
                .changes(&octopus, MergeDiffMode::MergedFilePaths, cancel.clone())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            history
                .changes(&octopus, MergeDiffMode::Off, cancel.clone())
                .await
                .unwrap()
                .is_empty()
        );
    });

    // 测试 `build_commit_diff` 大 Diff 阈值截断、放行、二进制豁免与纯空白标记。
    let text_patch = b"diff --git a/a.txt b/a.txt\nindex 1111111..2222222 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n".to_vec();
    let byte_count = text_patch.len();

    let hidden = build_commit_diff(text_patch.clone(), &DiffOptions::default(), 0, false).unwrap();
    assert_eq!(hidden.byte_count, byte_count);
    assert!(hidden.patch.is_empty());
    assert!(hidden.parsed_diff.is_none());

    let shown = build_commit_diff(text_patch, &DiffOptions::default(), 0, true).unwrap();
    assert_eq!(shown.byte_count, byte_count);
    assert!(!shown.patch.is_empty());
    assert!(shown.parsed_diff.is_some());

    let binary_patch =
        b"diff --git a/a.bin b/a.bin\nBinary files a/a.bin and b/a.bin differ\n".to_vec();
    let binary_raw = build_commit_diff(binary_patch, &DiffOptions::default(), 0, false).unwrap();
    assert!(binary_raw.parsed_diff.is_some());
    assert!(binary_raw.parsed_diff.unwrap().files[0].is_binary);

    let ws_empty = build_commit_diff(
        Vec::new(),
        &DiffOptions {
            ignores_whitespace: true,
            ..DiffOptions::default()
        },
        DEFAULT_WARNING_KILOBYTES,
        false,
    )
    .unwrap();
    assert!(ws_empty.only_whitespace_changes);
}

#[test]
fn changeset_and_rev_list_position_parsing_boundaries() {
    let hash_a = "a".repeat(40);
    let hash_b = "b".repeat(64);

    // `parse_rev_list_position` 正常查找、空输出与夹杂警告报错。
    let rev_output = format!("{hash_a}\n{hash_b}\n");
    assert_eq!(
        RepositoryHistory::parse_rev_list_position(&hash_b, rev_output.as_bytes()).unwrap(),
        Some(1)
    );
    assert_eq!(
        RepositoryHistory::parse_rev_list_position(&"c".repeat(40), rev_output.as_bytes()).unwrap(),
        None
    );
    assert_eq!(
        RepositoryHistory::parse_rev_list_position(&hash_a, &[]).unwrap(),
        None
    );
    assert_eq!(
        RepositoryHistory::parse_rev_list_position(
            &hash_a,
            format!("{hash_a}\nwarning: refname is ambiguous\n").as_bytes()
        ),
        Err(HistoryError::MalformedOutput("rev-list".to_owned()))
    );

    // 正常变更集（含重命名与二进制）与各类损坏变更集。
    assert!(parse_commit_file_changes(&[], false).unwrap().is_empty());

    let raw_rename = format!(
        ":100644 100644 {hash_a} {hash_a} R100\0old name.txt\0new name.txt\0\
         :100644 100644 {hash_a} {hash_a} M\0img.bin\0\
         3\t1\t\0old name.txt\0new name.txt\0\
         -\t-\timg.bin\0"
    );
    let parsed = parse_commit_file_changes(raw_rename.as_bytes(), false).unwrap();

    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].status, "R");
    assert_eq!(parsed[0].original_path.as_deref(), Some("old name.txt"));
    assert_eq!(parsed[0].additions, Some(3));
    assert_eq!(parsed[0].deletions, Some(1));
    assert_eq!(parsed[1].additions, None);
    assert_eq!(parsed[1].deletions, None);

    // 缺少结尾 NUL、numstat 缺失、重复路径均应拒绝。
    assert_eq!(
        parse_commit_file_changes(&raw_rename.as_bytes()[..raw_rename.len() - 1], false),
        Err(HistoryError::MalformedOutput("changeset".to_owned()))
    );
    let missing_stat = format!(":100644 100644 {hash_a} {hash_a} M\0a.txt\0");
    assert_eq!(
        parse_commit_file_changes(missing_stat.as_bytes(), false),
        Err(HistoryError::MalformedOutput("numstat".to_owned()))
    );
    let duplicate_path = format!(
        ":100644 100644 {hash_a} {hash_a} M\0a.txt\0\
         :100644 100644 {hash_a} {hash_a} M\0a.txt\0\
         1\t0\ta.txt\0"
    );
    assert_eq!(
        parse_commit_file_changes(duplicate_path.as_bytes(), false),
        Err(HistoryError::MalformedOutput("changeset".to_owned()))
    );
    assert_eq!(
        parse_commit_file_changes(b"1\t2\tfile\0", false),
        Err(HistoryError::MalformedOutput("numstat".to_owned()))
    );
}

#[test]
fn copy_detection_ignored_and_revision_comparison_contributors() {
    let repo = IsolatedRepo::new("sha1");
    let content = b"one\ntwo\nthree\n";

    let base = repo.commit_with_meta("source.txt", content, "base", None, None, 1_700_000_000);

    repo.write_file("copy.txt", content);
    repo.run_git(&["add", "--", "copy.txt"], &[]);
    let _copy_commit = repo.commit_with_meta(
        "source.txt",
        b"changed\ntwo\nthree\n",
        "copy",
        Some("Alice Old <alice@old.invalid>"),
        Some(("Bob", "bob@example.invalid")),
        1_700_000_100,
    );

    repo.write_file("extra.txt", b"more\n");
    let target = repo.commit_with_meta(
        "extra.txt",
        b"more\n",
        "second",
        Some("Alice <alice@example.invalid>"),
        Some(("Carol", "carol@example.invalid")),
        1_700_000_200,
    );

    // 即便本地配置开启了 `diff.renames=copies`，历史与比较仍把副本视作新增。
    repo.run_git(&["config", "--local", "diff.renames", "copies"], &[]);

    // 写入 `.mailmap` 核对 `search_contributors` 保留原始身份而 `contributors` 合并身份。
    repo.write_file(
        ".mailmap",
        b"Alice <alice@example.invalid> Alice Old <alice@old.invalid>\n",
    );

    let history = RepositoryHistory::new(repo.runner());
    let comparison = RevisionComparison::new(repo.runner(), &base, &target);
    let cancel = CancelToken::new();

    block_on(async {
        let hist_changes = history
            .changes(&target, MergeDiffMode::FirstParent, cancel.clone())
            .await
            .unwrap();

        assert_eq!(hist_changes.len(), 1);

        let comp_changes = comparison.changes(cancel.clone()).await.unwrap();
        let copy_file = comp_changes.iter().find(|f| f.path == "copy.txt").unwrap();
        assert_eq!(copy_file.status, "A");
        assert_eq!(copy_file.original_path, None);

        let comp_diff = comparison
            .diff(
                copy_file,
                &DiffOptions::default(),
                DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .unwrap();

        assert!(comp_diff.parsed_diff.unwrap().files[0].metadata.is_added);

        // `commits` 与 `commits_raw` 分页与搜索。
        let page = comparison
            .commits(0, 1, &HistoryQuerySpec::default(), cancel.clone())
            .await
            .unwrap();

        assert_eq!(page.commits.len(), 1);
        assert!(page.has_more);
        assert_eq!(page.commits[0].subject(), "second");

        let raw = comparison
            .commits_raw(1, 1, &HistoryQuerySpec::default(), cancel.clone())
            .await
            .unwrap();

        assert!(!raw.has_more);
        assert_eq!(raw.records.len(), HISTORY_RECORD_STRIDE);

        // `search_contributors` 忽略 `.mailmap`；`contributors` 应用 `.mailmap`。
        let search_contrib = comparison
            .search_contributors(cancel.clone())
            .await
            .unwrap();
        assert_eq!(search_contrib.authors.len(), 2);
        assert_eq!(search_contrib.committers.len(), 2);

        let merged_contrib = comparison.contributors(cancel.clone()).await.unwrap();
        assert_eq!(merged_contrib.len(), 1);
        assert_eq!(merged_contrib[0].name, "Alice");
        assert_eq!(merged_contrib[0].commit_count, 2);

        // 反向比较无目标独有提交，非法版本拒绝。
        let reversed = RevisionComparison::new(repo.runner(), &target, &base);
        assert!(
            reversed
                .commits(0, 10, &HistoryQuerySpec::default(), cancel.clone())
                .await
                .unwrap()
                .commits
                .is_empty()
        );
        assert_eq!(
            RevisionComparison::new(repo.runner(), "HEAD", &target)
                .changes(cancel)
                .await,
            Err(HistoryError::InvalidQuery)
        );
    });
}

#[test]
fn reflog_pages_search_and_restore() {
    let repo = IsolatedRepo::new("sha1");
    let _c1 = repo.commit_with_meta("a b.txt", b"base\n", "root", None, None, 1_700_000_000);
    repo.run_git(&["checkout", "-q", "-b", "功能/分支"], &[]);
    let _c2 = repo.commit_with_meta(
        "a b.txt",
        b"feature\n",
        "功能 [x] *",
        None,
        None,
        1_700_000_100,
    );
    repo.run_git(&["checkout", "-q", "main"], &[]);

    let reflog = RepositoryReflog::new(repo.runner());
    let cancel = CancelToken::new();

    assert!(RepositoryReflog::is_valid_reference("HEAD"));
    assert!(RepositoryReflog::is_valid_reference("refs/heads/功能/分支"));
    assert!(!RepositoryReflog::is_valid_reference("main"));
    assert!(!RepositoryReflog::is_valid_reference("refs/heads/a..b"));
    assert!(!RepositoryReflog::is_valid_reference("refs/heads/x@{1}"));

    block_on(async {
        let head = reflog.page("HEAD", "", 0, 2, cancel.clone()).await.unwrap();
        assert_eq!(head.entries.len(), 2);
        assert!(head.has_more);

        let raw_head = reflog
            .page_raw("HEAD", "", 0, 2, cancel.clone())
            .await
            .unwrap();
        assert!(raw_head.has_more);
        assert_eq!(raw_head.records.len(), 2 * REFLOG_RECORD_STRIDE);

        let next = reflog.page("HEAD", "", 2, 2, cancel.clone()).await.unwrap();
        assert_eq!(
            next.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert!(!next.has_more);

        let branch = reflog
            .page("refs/heads/功能/分支", "", 0, 10, cancel.clone())
            .await
            .unwrap();
        assert_eq!(branch.entries.len(), 2);

        let literal = reflog
            .page("refs/heads/功能/分支", " [x] *", 0, 10, cancel.clone())
            .await
            .unwrap();
        assert_eq!(literal.entries.len(), 1);

        // 非法参数拒绝。
        assert_eq!(
            reflog.page("--all", "", 0, 10, cancel.clone()).await,
            Err(HistoryError::InvalidQuery)
        );
        assert_eq!(
            reflog.restore("HEAD", "abcd", "abcd", cancel.clone()).await,
            Err(HistoryError::InvalidQuery)
        );

        let tip = &branch.entries[0].commit.id;
        let start = &branch.entries[1].commit.id;

        // 预期旧值不匹配时 Git 拒绝更新。
        assert!(matches!(
            reflog
                .restore("refs/heads/功能/分支", start, start, cancel.clone())
                .await,
            Err(HistoryError::Git(_))
        ));

        reflog
            .restore("refs/heads/功能/分支", start, tip, cancel.clone())
            .await
            .unwrap();

        let after = reflog
            .page("refs/heads/功能/分支", "", 0, 10, cancel)
            .await
            .unwrap();
        assert_eq!(after.entries[0].command(), "reflog");
    });
}

#[test]
fn signature_parsing_and_validation() {
    let hash = "b".repeat(40);
    let record =
        format!("{hash}\0G\0Name <mail@example.invalid>\0KEY\0PRIMARY0FDC76241\0SUBKEY00\0");
    let parsed = parse_commit_signatures(record.as_bytes()).unwrap();
    let sig = parsed.get(&hash).unwrap();

    assert_eq!(sig.status, SignatureStatus::Good);
    assert_eq!(sig.name(), Some("Name"));
    assert_eq!(sig.email(), Some("mail@example.invalid"));
    assert!(!sig.is_ssh());
    assert_eq!(sig.short_key_id(), Some("FDC76241"));

    let ssh_sig = CommitSignature {
        status: SignatureStatus::Good,
        signer: "spooky@example.invalid".to_owned(),
        key: "SHA256:abcdef12345678".to_owned(),
        primary_fingerprint: String::new(),
        fingerprint: "SHA256:abcdef12345678".to_owned(),
    };

    assert!(ssh_sig.is_ssh());
    assert_eq!(ssh_sig.short_key_id(), Some("12345678"));
    assert_eq!(ssh_sig.name(), None);
    assert_eq!(ssh_sig.email(), None);

    assert_eq!(
        CommitSignature::with_status(SignatureStatus::CannotCheck).short_key_id(),
        None
    );

    for malformed in [
        format!("{hash}\0G\0"),
        format!("{hash}\0Z\0\0\0\0\0"),
        "HEAD\0G\0\0\0\0\0".to_owned(),
        format!("{hash}\0G\0\0\0\0"),
    ] {
        assert_eq!(
            parse_commit_signatures(malformed.as_bytes()),
            Err(HistoryError::MalformedOutput("signature".to_owned()))
        );
    }

    let obj_bytes = format!("{hash} commit 11\ngpgsig x\n\nm\n{hash} missing\n");
    let objects = parse_commit_objects(obj_bytes.as_bytes()).unwrap();
    assert_eq!(objects.len(), 1);
    assert!(has_signature_header(&objects[0].content));
    assert!(!has_signature_header(b"tree a\n\ngpgsig in message\n"));
    assert!(has_signature_header(b"gpgsig-sha256 x\n\nm\n"));

    assert_eq!(
        parse_commit_objects(format!("{hash} commit 99\nshort\n").as_bytes()),
        Err(HistoryError::MalformedOutput("cat-file".to_owned()))
    );

    let good_tag =
        "[GNUPG:] GOODSIG ABC Name <a@b.c>\n[GNUPG:] VALIDSIG F1 2 3 4 5 6 7 8 9 PRIMARY\n";
    let result_untrusted = GitCommandResult::new(
        vec!["verify-tag".to_owned()],
        Vec::new(),
        good_tag.as_bytes().to_vec(),
        Some(ProcessTerminationStatus::Exited(0)),
        false,
    );
    assert_eq!(
        parse_tag_verification(&result_untrusted).status,
        SignatureStatus::UnknownValidity
    );

    let result_trusted = GitCommandResult::new(
        vec!["verify-tag".to_owned()],
        Vec::new(),
        format!("{good_tag}[GNUPG:] TRUST_ULTIMATE 0 pgp\n").into_bytes(),
        Some(ProcessTerminationStatus::Exited(0)),
        false,
    );
    assert_eq!(
        parse_tag_verification(&result_trusted),
        CommitSignature {
            status: SignatureStatus::Good,
            signer: "Name <a@b.c>".to_owned(),
            key: "ABC".to_owned(),
            primary_fingerprint: "PRIMARY".to_owned(),
            fingerprint: "F1".to_owned(),
        }
    );

    for (stderr_text, expected) in [
        ("[GNUPG:] BADSIG ABC Name <a@b.c>\n", SignatureStatus::Bad),
        ("[GNUPG:] EXPKEYSIG ABC Name\n", SignatureStatus::ExpiredKey),
        ("[GNUPG:] REVKEYSIG ABC Name\n", SignatureStatus::RevokedKey),
        (
            "[GNUPG:] EXPSIG ABC Name\n",
            SignatureStatus::ExpiredSignature,
        ),
        (
            "[GNUPG:] ERRSIG ABC 1 2 00 0 9\n",
            SignatureStatus::CannotCheck,
        ),
        (
            "Good \"git\" signature for spooky@example.invalid with ED25519 key SHA256:xyz123456\n",
            SignatureStatus::Good,
        ),
        (
            "Good \"git\" signature with ED25519 key SHA256:xyz123456\n",
            SignatureStatus::UnknownValidity,
        ),
        ("no signature found\n", SignatureStatus::Unsigned),
        (
            "cannot verify a non-tag object\n",
            SignatureStatus::Unsigned,
        ),
        ("Signature verification failed\n", SignatureStatus::Bad),
    ] {
        let res = GitCommandResult::new(
            vec!["verify-tag".to_owned()],
            Vec::new(),
            stderr_text.as_bytes().to_vec(),
            Some(ProcessTerminationStatus::Exited(1)),
            false,
        );
        assert_eq!(parse_tag_verification(&res).status, expected);
    }

    // 缺少 `callback_executable` 返回 `SshErrorKind::Deployment`；非法标签与控制字符返回 `InvalidQuery`。
    let repo = IsolatedRepo::new("sha1");
    let runner = repo.runner();

    block_on(async {
        assert!(matches!(
            verify_commit_signatures(&runner, std::slice::from_ref(&hash), CancelToken::new()).await,
            Err(HistoryError::Ssh(err)) if err.kind == SshErrorKind::Deployment
        ));

        assert_eq!(
            verify_tag_signature(&runner, "refs/heads/main", CancelToken::new()).await,
            Err(HistoryError::InvalidQuery)
        );
        assert_eq!(
            verify_tag_signature(&runner, "refs/tags/bad\nname", CancelToken::new()).await,
            Err(HistoryError::InvalidQuery)
        );
        assert_eq!(
            verify_commit_signatures(&runner, &["HEAD".to_owned()], CancelToken::new()).await,
            Err(HistoryError::InvalidQuery)
        );
    });
}

#[cfg(unix)]
#[test]
fn local_signature_verification_injects_gpg_callback_env_and_upgrades_unsigned_headers() {
    use std::os::unix::fs::PermissionsExt;

    let repo = IsolatedRepo::new("sha1");
    let unsigned = repo.commit_with_meta("a.txt", b"a\n", "unsigned", None, None, 1_700_000_000);

    // 伪造带 `gpgsig` 头的提交，在缺少公钥校验时 Git 输出 `N`，应升级为 `CannotCheck`。
    let raw_obj = repo.run_git(&["cat-file", "commit", &unsigned], &[]);
    let obj_text = String::from_utf8(raw_obj).unwrap();
    let fake_header =
        "gpgsig -----BEGIN PGP SIGNATURE-----\n \n iQEz\n -----END PGP SIGNATURE-----\n\n";
    let signed_obj = obj_text.replacen("\n\n", &format!("\n{fake_header}"), 1);

    let mut hash_cmd = Command::new(&repo.git_executable);
    hash_cmd
        .arg("-C")
        .arg(&repo.repo_path)
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());

    let mut child = hash_cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(signed_obj.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let signed_id = String::from_utf8(output.stdout).unwrap().trim().to_owned();

    // 记录包装器收到的环境变量与参数，再以失败码退出模拟缺失公钥。
    let env_log = repo.root.join("callback-env.txt");
    let callback_script = repo.root.join("callback.sh");

    let script = format!(
        "#!/bin/sh\nprintf '%s|%s\\n' \"$SPOOKY_CALLBACK_MODE\" \"$SPOOKY_GIT_EXECUTABLE\" > '{}'\nexit 2\n",
        env_log.display()
    );

    std::fs::write(&callback_script, script).unwrap();
    std::fs::set_permissions(&callback_script, std::fs::Permissions::from_mode(0o700)).unwrap();

    let runner = GitRunner::new_local(&repo.repo_path_str, Arc::clone(&repo.runtime))
        .with_base_environment(repo.isolated_env.clone())
        .with_fixed_settings(LocalGitSettings {
            git_executable: repo.git_executable.clone(),
            callback_executable: Some(callback_script.to_string_lossy().into_owned()),
            ..LocalGitSettings::default()
        });

    block_on(async {
        let sigs = verify_commit_signatures(
            &runner,
            &[unsigned.clone(), signed_id.clone()],
            CancelToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(sigs[&unsigned].status, SignatureStatus::Unsigned);
        assert_eq!(sigs[&signed_id].status, SignatureStatus::CannotCheck);

        let recorded = std::fs::read_to_string(&env_log).unwrap();
        let (mode, git_exe) = recorded.trim().split_once('|').unwrap();
        assert_eq!(mode, "gpg");
        assert_eq!(git_exe, repo.git_executable);
    });
}

#[test]
fn history_date_filters_use_committer_date_and_count_rejects_non_integer() {
    let repo = IsolatedRepo::new("sha1");

    let base = repo.commit_with_dates(
        "base.txt",
        b"base\n",
        "base commit",
        None,
        None,
        1_700_000_000,
        1_700_000_000,
    );

    // 作者日期在区间外而提交人日期在区间内：必须命中。
    let hit = repo.commit_with_dates(
        "hit.txt",
        b"hit\n",
        "committer in range",
        None,
        None,
        1_699_000_000,
        1_700_000_300,
    );

    // 作者日期在区间内而提交人日期在区间外：必须排除。
    let miss = repo.commit_with_dates(
        "miss.txt",
        b"miss\n",
        "author only in range",
        None,
        None,
        1_700_000_300,
        1_700_000_500,
    );

    let history = RepositoryHistory::new(repo.runner());
    let cancel = CancelToken::new();

    block_on(async {
        let range_query = HistoryQuerySpec {
            since: Some(1_700_000_250),
            until: Some(1_700_000_350),
            ..HistoryQuerySpec::default()
        };

        let range_page = history
            .page(
                std::slice::from_ref(&miss),
                &range_query,
                0,
                10,
                cancel.clone(),
            )
            .await
            .expect("date range page");

        assert_eq!(range_page.commits.len(), 1);
        assert_eq!(range_page.commits[0].id, hit);
        assert_eq!(range_page.commits[0].author_timestamp, 1_699_000_000);
        assert_eq!(range_page.commits[0].commit_timestamp, 1_700_000_300);

        assert_eq!(
            history
                .count(
                    std::slice::from_ref(&miss),
                    &range_query,
                    10,
                    cancel.clone()
                )
                .await
                .expect("date range count"),
            1
        );

        let since_only = HistoryQuerySpec {
            since: Some(1_700_000_250),
            ..HistoryQuerySpec::default()
        };

        let since_page = history
            .page(
                std::slice::from_ref(&miss),
                &since_only,
                0,
                10,
                cancel.clone(),
            )
            .await
            .expect("since only page");

        assert_eq!(
            since_page
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![miss.as_str(), hit.as_str()]
        );

        let until_only = HistoryQuerySpec {
            until: Some(1_700_000_350),
            ..HistoryQuerySpec::default()
        };

        let until_page = history
            .page(
                std::slice::from_ref(&miss),
                &until_only,
                0,
                10,
                cancel.clone(),
            )
            .await
            .expect("until only page");

        assert_eq!(
            until_page
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![hit.as_str(), base.as_str()]
        );

        // 替身 Git 返回非整数 `"many\n"` 时，`count` 必须报告 `MalformedOutput("rev-list")`。
        let mock_git = write_non_integer_count_git(&repo.root);

        let mock_runner = GitRunner::new_local(&repo.repo_path_str, Arc::clone(&repo.runtime))
            .with_fixed_settings(LocalGitSettings {
                git_executable: mock_git.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            });

        let mock_history = RepositoryHistory::new(mock_runner);

        assert_eq!(
            mock_history
                .count(
                    std::slice::from_ref(&miss),
                    &HistoryQuerySpec::default(),
                    10,
                    cancel
                )
                .await,
            Err(HistoryError::MalformedOutput("rev-list".to_owned()))
        );
    });
}

#[test]
fn history_regex_queries_match_real_git_across_basic_extended_and_perl_modes() {
    // 1. 直接验证 `HistoryQuerySpec::has_invalid_pattern()` 对 `Fixed`、`Perl` 与纯空白模式的处理。
    let fixed_spec = HistoryQuerySpec {
        pattern_type: HistoryPatternType::Fixed,
        messages: vec!["x[".to_owned()],
        authors: vec!["\\(".to_owned()],
        ..HistoryQuerySpec::default()
    };
    assert!(!fixed_spec.has_invalid_pattern());

    let perl_spec = HistoryQuerySpec {
        pattern_type: HistoryPatternType::Perl,
        messages: vec!["x(".to_owned()],
        committers: vec!["a{2,1}".to_owned()],
        ..HistoryQuerySpec::default()
    };
    assert!(!perl_spec.has_invalid_pattern());

    let whitespace_spec = HistoryQuerySpec {
        pattern_type: HistoryPatternType::Basic,
        messages: vec!["  ".to_owned()],
        authors: vec!["\t\n".to_owned()],
        ..HistoryQuerySpec::default()
    };
    assert!(!whitespace_spec.has_invalid_pattern());

    let invalid_basic = HistoryQuerySpec {
        pattern_type: HistoryPatternType::Basic,
        authors: vec!["x[".to_owned()],
        ..HistoryQuerySpec::default()
    };
    assert!(invalid_basic.has_invalid_pattern());

    let invalid_extended = HistoryQuerySpec {
        pattern_type: HistoryPatternType::Extended,
        messages: vec!["l(x".to_owned()],
        ..HistoryQuerySpec::default()
    };
    assert!(invalid_extended.has_invalid_pattern());

    // 2. 在真实仓库中对照 `git log` 执行正则查询与非法正则组合测试。
    let repo = IsolatedRepo::new("sha1");

    let c_abc = repo.commit_with_meta(
        "a.txt",
        b"a\n",
        "abc search target",
        Some("Alice <alice@example.invalid>"),
        Some(("Alice", "alice@example.invalid")),
        1_700_000_100,
    );

    let c_axc = repo.commit_with_meta(
        "b.txt",
        b"b\n",
        "axc other",
        Some("Bob <bob@example.invalid>"),
        Some(("Bob", "bob@example.invalid")),
        1_700_000_200,
    );

    let c_dot = repo.commit_with_meta(
        "c.txt",
        b"c\n",
        "a.c literal target",
        Some("Carol <carol@example.invalid>"),
        Some(("Carol", "carol@example.invalid")),
        1_700_000_300,
    );

    let c_call = repo.commit_with_meta(
        "d.txt",
        b"d\n",
        "call(x) done",
        Some("Dave <dave@example.invalid>"),
        Some(("Dave", "dave@example.invalid")),
        1_700_000_400,
    );

    let head = c_call.clone();
    let history = RepositoryHistory::new(repo.runner());
    let cancel = CancelToken::new();

    let git_log_grep = |flag: &str, pattern: &str| -> Vec<String> {
        let out = repo.run_git(
            &[
                "log",
                "--topo-order",
                "--format=%H",
                "-i",
                flag,
                &format!("--grep={pattern}"),
                &head,
            ],
            &[],
        );

        String::from_utf8_lossy(&out)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    };

    block_on(async {
        // Basic 模式：`messages`、`authors`、`committers` 与 `git log --basic-regexp` 对照。
        let dot_wild = history
            .page(
                std::slice::from_ref(&head),
                &HistoryQuerySpec {
                    messages: vec!["A.C".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                0,
                10,
                cancel.clone(),
            )
            .await
            .expect("A.C query");

        assert_eq!(
            dot_wild
                .commits
                .iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>(),
            vec![c_dot.clone(), c_axc.clone(), c_abc.clone()]
        );

        let dot_escaped = history
            .page(
                std::slice::from_ref(&head),
                &HistoryQuerySpec {
                    messages: vec![r"a\.c".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                0,
                10,
                cancel.clone(),
            )
            .await
            .expect("escaped dot query");

        assert_eq!(
            dot_escaped
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c_dot.as_str()]
        );

        let author_match = history
            .page(
                std::slice::from_ref(&head),
                &HistoryQuerySpec {
                    authors: vec!["^C.ROL".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                0,
                10,
                cancel.clone(),
            )
            .await
            .expect("author regex query");

        assert_eq!(
            author_match
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c_dot.as_str()]
        );

        let committer_match = history
            .page(
                std::slice::from_ref(&head),
                &HistoryQuerySpec {
                    committers: vec!["^bob <.*>$".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                0,
                10,
                cancel.clone(),
            )
            .await
            .expect("committer regex query");

        assert_eq!(
            committer_match
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c_axc.as_str()]
        );

        for pattern in ["a.c", "abc|axc"] {
            let expected = git_log_grep("--basic-regexp", pattern);
            let query = HistoryQuerySpec {
                messages: vec![pattern.to_owned()],
                ..HistoryQuerySpec::default()
            };

            let page = history
                .page(std::slice::from_ref(&head), &query, 0, 10, cancel.clone())
                .await
                .expect("basic regex page");

            assert_eq!(
                page.commits
                    .iter()
                    .map(|c| c.id.clone())
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                history
                    .count(std::slice::from_ref(&head), &query, 10, cancel.clone())
                    .await
                    .expect("basic regex count"),
                expected.len()
            );
        }

        // 无效正则组合（authors、committers、position、hash_prefixes + 无效正则）返回空页、`0` 与 `None`。
        for invalid_query in [
            HistoryQuerySpec {
                authors: vec!["x[".to_owned()],
                ..HistoryQuerySpec::default()
            },
            HistoryQuerySpec {
                committers: vec!["\\(".to_owned()],
                ..HistoryQuerySpec::default()
            },
        ] {
            assert!(
                history
                    .page(
                        std::slice::from_ref(&head),
                        &invalid_query,
                        0,
                        10,
                        cancel.clone()
                    )
                    .await
                    .unwrap()
                    .commits
                    .is_empty()
            );
            assert_eq!(
                history
                    .count(
                        std::slice::from_ref(&head),
                        &invalid_query,
                        10,
                        cancel.clone()
                    )
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                history
                    .position(
                        &c_abc,
                        std::slice::from_ref(&head),
                        &invalid_query,
                        10,
                        cancel.clone()
                    )
                    .await
                    .unwrap(),
                None
            );
        }

        let hash_plus_invalid = HistoryQuerySpec {
            messages: vec!["x[".to_owned()],
            hash_prefixes: vec![c_abc[..7].to_owned()],
            ..HistoryQuerySpec::default()
        };

        assert!(
            history
                .page(
                    std::slice::from_ref(&head),
                    &hash_plus_invalid,
                    0,
                    10,
                    cancel.clone()
                )
                .await
                .unwrap()
                .commits
                .is_empty()
        );
        assert_eq!(
            history
                .count(
                    std::slice::from_ref(&head),
                    &hash_plus_invalid,
                    10,
                    cancel.clone()
                )
                .await
                .unwrap(),
            0
        );

        // Extended 模式：与 `git log --extended-regexp` 对照，并验证 `"l(x"` 返空页与 `0`。
        repo.run_git(&["config", "--local", "grep.patternType", "extended"], &[]);

        for pattern in ["a.c", "abc|axc"] {
            let expected = git_log_grep("--extended-regexp", pattern);
            let query = HistoryQuerySpec {
                messages: vec![pattern.to_owned()],
                ..HistoryQuerySpec::default()
            };

            let page = history
                .page(std::slice::from_ref(&head), &query, 0, 10, cancel.clone())
                .await
                .expect("extended regex page");

            assert_eq!(
                page.commits
                    .iter()
                    .map(|c| c.id.clone())
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                history
                    .count(std::slice::from_ref(&head), &query, 10, cancel.clone())
                    .await
                    .expect("extended regex count"),
                expected.len()
            );
        }

        let invalid_ere = HistoryQuerySpec {
            messages: vec!["l(x".to_owned()],
            ..HistoryQuerySpec::default()
        };

        assert!(
            history
                .page(
                    std::slice::from_ref(&head),
                    &invalid_ere,
                    0,
                    10,
                    cancel.clone()
                )
                .await
                .unwrap()
                .commits
                .is_empty()
        );
        assert_eq!(
            history
                .count(
                    std::slice::from_ref(&head),
                    &invalid_ere,
                    10,
                    cancel.clone()
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            history
                .position(
                    &c_call,
                    std::slice::from_ref(&head),
                    &invalid_ere,
                    10,
                    cancel.clone()
                )
                .await
                .unwrap(),
            None
        );

        // 3. 条件实测 Perl 正则（仅当本机 Git 编译启用 PCRE 时运行）。
        let pcre_probe = repo
            .runner()
            .execute(
                &[
                    "rev-list".to_owned(),
                    "--stdin".to_owned(),
                    "-i".to_owned(),
                    "--perl-regexp".to_owned(),
                    "--grep=.".to_owned(),
                ],
                None,
                &GitExecutionOptions {
                    accepted_exit_codes: vec![0, 128],
                    ..GitExecutionOptions::default()
                },
                None,
                cancel.clone(),
            )
            .await
            .expect("probe PCRE support");

        if pcre_probe.exit_code() == Some(0) {
            let perl_repo = IsolatedRepo::new("sha1");
            perl_repo.run_git(&["config", "--local", "grep.patternType", "perl"], &[]);

            let _c_miss =
                perl_repo.commit_with_meta("e.txt", b"e\n", "ABD miss", None, None, 1_700_000_500);
            let c_lookahead = perl_repo.commit_with_meta(
                "f.txt",
                b"f\n",
                "ABC lookahead",
                None,
                None,
                1_700_000_600,
            );

            let perl_history = RepositoryHistory::new(perl_repo.runner());

            let lookahead_query = HistoryQuerySpec {
                messages: vec!["AB(?=C)".to_owned()],
                ..HistoryQuerySpec::default()
            };

            let perl_page = perl_history
                .page(
                    std::slice::from_ref(&c_lookahead),
                    &lookahead_query,
                    0,
                    10,
                    cancel.clone(),
                )
                .await
                .expect("perl lookahead page");

            assert_eq!(
                perl_page
                    .commits
                    .iter()
                    .map(|c| c.id.as_str())
                    .collect::<Vec<_>>(),
                vec![c_lookahead.as_str()]
            );
            assert_eq!(
                perl_history
                    .count(
                        std::slice::from_ref(&c_lookahead),
                        &lookahead_query,
                        10,
                        cancel.clone()
                    )
                    .await
                    .expect("perl lookahead count"),
                1
            );
            assert_eq!(
                perl_history
                    .position(
                        &c_lookahead,
                        std::slice::from_ref(&c_lookahead),
                        &lookahead_query,
                        10,
                        cancel.clone()
                    )
                    .await
                    .expect("perl lookahead position"),
                Some(0)
            );

            for bad_perl in ["x(", "a{2,1}"] {
                let bad_query = HistoryQuerySpec {
                    messages: vec![bad_perl.to_owned()],
                    ..HistoryQuerySpec::default()
                };

                assert!(
                    perl_history
                        .page(
                            std::slice::from_ref(&c_lookahead),
                            &bad_query,
                            0,
                            10,
                            cancel.clone()
                        )
                        .await
                        .unwrap()
                        .commits
                        .is_empty()
                );
                assert_eq!(
                    perl_history
                        .count(
                            std::slice::from_ref(&c_lookahead),
                            &bad_query,
                            10,
                            cancel.clone()
                        )
                        .await
                        .unwrap(),
                    0
                );
                assert_eq!(
                    perl_history
                        .position(
                            &c_lookahead,
                            std::slice::from_ref(&c_lookahead),
                            &bad_query,
                            10,
                            cancel.clone()
                        )
                        .await
                        .unwrap(),
                    None
                );
            }
        }
    });
}

#[test]
fn history_empty_roots_unicode_long_subject_body_and_paging_stability() {
    let repo = IsolatedRepo::new("sha1");
    let history = RepositoryHistory::new(repo.runner());
    let cancel = CancelToken::new();

    // 1. 构造含仅标题、末尾 `\n` / `\r\n`、纯空白正文、多段落缩进与 `\x1f`/`\x1d`、300 字中文长标题的提交。
    let msg_only_subject = "Only subject";
    let msg_trailing_lf = "Trailing LF\n";
    let msg_trailing_crlf = "Trailing CRLF\r\n";
    let msg_ws_body = "Whitespace body\n\n   \t  \n\r\n";

    let long_subject = "星".repeat(300);
    let msg_rich =
        format!("{long_subject}\r\n\r\n  indented \x1f para\r\n\r\n    second \x1d para\r\n\r\n");

    let c1 = repo.commit_verbatim("1.txt", b"1\n", msg_only_subject, None, 1_700_000_100);
    let c2 = repo.commit_verbatim("2.txt", b"2\n", msg_trailing_lf, None, 1_700_000_200);
    let c3 = repo.commit_verbatim("3.txt", b"3\n", msg_trailing_crlf, None, 1_700_000_300);
    let c4 = repo.commit_verbatim("4.txt", b"4\n", msg_ws_body, None, 1_700_000_400);
    let c5 = repo.commit_verbatim(
        "5.txt",
        b"5\n",
        &msg_rich,
        Some("李 café 🐈 <emoji@example.invalid>"),
        1_700_000_500,
    );

    let c5_lf_only = format!("{long_subject}\n\n  body line");
    let c5_lf = repo.commit_verbatim(
        "5b.txt",
        b"5b\n",
        &c5_lf_only,
        Some("李 café 🐈 <emoji@example.invalid>"),
        1_700_000_550,
    );

    block_on(async {
        // 2. 空根集合：page / page_raw / count / position / contains 均返回空结果。
        let empty_page = history
            .page(&[], &HistoryQuerySpec::default(), 0, 10, cancel.clone())
            .await
            .unwrap();
        assert!(empty_page.commits.is_empty());
        assert!(!empty_page.has_more);

        let empty_raw = history
            .page_raw(&[], &HistoryQuerySpec::default(), 0, 10, cancel.clone())
            .await
            .unwrap();
        assert!(empty_raw.raw_bytes.is_empty());
        assert!(empty_raw.records.is_empty());
        assert!(!empty_raw.has_more);

        assert_eq!(
            history
                .count(&[], &HistoryQuerySpec::default(), 10, cancel.clone())
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            history
                .position(&c1, &[], &HistoryQuerySpec::default(), 10, cancel.clone())
                .await
                .unwrap(),
            None
        );
        assert!(!history.contains(&c1, &[], cancel.clone()).await.unwrap());

        // 3. 核对全部提交消息的无损保留、`body()` 拆分与 Unicode / 控制字符保留。
        let all = history
            .page(
                std::slice::from_ref(&c5_lf),
                &HistoryQuerySpec::default(),
                0,
                10,
                cancel.clone(),
            )
            .await
            .unwrap();

        assert_eq!(all.commits.len(), 6);
        assert!(!all.has_more);

        assert_eq!(all.commits[0].id, c5_lf);
        assert_eq!(all.commits[0].subject(), long_subject);
        assert_eq!(all.commits[0].subject().chars().count(), 300);
        assert_eq!(all.commits[0].body().as_deref(), Some("  body line"));

        assert_eq!(all.commits[1].id, c5);
        assert_eq!(all.commits[1].author, "李 café 🐈");
        assert_eq!(all.commits[1].message, msg_rich);
        assert_eq!(
            all.commits[1].body().as_deref(),
            Some("  indented \x1f para\n\n    second \x1d para")
        );

        assert_eq!(all.commits[2].id, c4);
        assert_eq!(all.commits[2].message, msg_ws_body);
        assert_eq!(all.commits[2].body(), None);

        assert_eq!(all.commits[3].id, c3);
        assert_eq!(all.commits[3].message, msg_trailing_crlf);
        assert_eq!(all.commits[3].body(), None);

        assert_eq!(all.commits[4].id, c2);
        assert_eq!(all.commits[4].message, msg_trailing_lf);
        assert_eq!(all.commits[4].body(), None);

        assert_eq!(all.commits[5].id, c1);
        assert_eq!(all.commits[5].message, msg_only_subject);
        assert_eq!(all.commits[5].subject(), msg_only_subject);
        assert_eq!(all.commits[5].body(), None);

        // 4. 翻页中途在 `main` 上新增提交，不干扰固定根 `c5` 的下一页偏移与结果。
        let page1 = history
            .page(
                std::slice::from_ref(&c5),
                &HistoryQuerySpec::default(),
                0,
                2,
                cancel.clone(),
            )
            .await
            .unwrap();
        assert!(page1.has_more);
        assert_eq!(
            page1
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c5.as_str(), c4.as_str()]
        );

        let _concurrent = repo.commit_with_meta(
            "6.txt",
            b"6\n",
            "new commit on main",
            None,
            None,
            1_700_000_600,
        );

        let page2 = history
            .page(
                std::slice::from_ref(&c5),
                &HistoryQuerySpec::default(),
                2,
                2,
                cancel.clone(),
            )
            .await
            .unwrap();
        assert!(page2.has_more);
        assert_eq!(
            page2
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c3.as_str(), c2.as_str()]
        );

        let page3 = history
            .page(
                std::slice::from_ref(&c5),
                &HistoryQuerySpec::default(),
                4,
                2,
                cancel,
            )
            .await
            .unwrap();
        assert!(!page3.has_more);
        assert_eq!(
            page3
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c1.as_str()]
        );
    });
}

#[test]
fn revision_comparison_commits_supports_query_filters_and_invalid_regex() {
    let repo = IsolatedRepo::new("sha1");

    let base = repo.commit_with_meta(
        "base.txt",
        b"base\n",
        "feat: base shared",
        Some("Alice <alice@example.invalid>"),
        None,
        1_700_000_000,
    );

    let c1 = repo.commit_with_meta(
        "alpha.txt",
        b"one\n",
        "feat: alpha item",
        Some("Alice <alice@example.invalid>"),
        None,
        1_700_000_100,
    );

    let c2 = repo.commit_with_meta(
        "beta.txt",
        b"two\n",
        "fix: beta item",
        Some("Bob <bob@example.invalid>"),
        None,
        1_700_000_200,
    );

    let c3 = repo.commit_with_meta(
        "alpha.txt",
        b"three\n",
        "docs: gamma item",
        Some("Carol <carol@example.invalid>"),
        None,
        1_700_000_300,
    );

    let comparison = RevisionComparison::new(repo.runner(), &base, &c3);
    let cancel = CancelToken::new();

    block_on(async {
        let by_message = comparison
            .commits(
                0,
                10,
                &HistoryQuerySpec {
                    messages: vec!["alpha".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            by_message
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c1.as_str()]
        );

        let by_author = comparison
            .commits(
                0,
                10,
                &HistoryQuerySpec {
                    authors: vec!["bob".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            by_author
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c2.as_str()]
        );

        let by_file = comparison
            .commits(
                0,
                10,
                &HistoryQuerySpec {
                    paths: vec!["alpha.txt".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            by_file
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c3.as_str(), c1.as_str()]
        );

        // `base` 哈希前缀即使与目标共享也不应落入目标独有提交结果中。
        let by_hash = comparison
            .commits(
                0,
                10,
                &HistoryQuerySpec {
                    hash_prefixes: vec![c2[..7].to_owned(), base[..7].to_owned()],
                    ..HistoryQuerySpec::default()
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            by_hash
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c2.as_str()]
        );

        let by_date = comparison
            .commits(
                0,
                10,
                &HistoryQuerySpec {
                    since: Some(1_700_000_150),
                    until: Some(1_700_000_250),
                    ..HistoryQuerySpec::default()
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            by_date
                .commits
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec![c2.as_str()]
        );

        let invalid = comparison
            .commits(
                0,
                10,
                &HistoryQuerySpec {
                    messages: vec!["x[".to_owned()],
                    ..HistoryQuerySpec::default()
                },
                cancel,
            )
            .await
            .unwrap();
        assert!(invalid.commits.is_empty());
        assert!(!invalid.has_more);
    });
}

/// 生成固定返回 `"many\n"` 的跨平台替身 Git 脚本，用于验证 `rev-list --count` 非整数输出报错。
fn write_non_integer_count_git(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let script_path = dir.join("many-count-git.sh");
        let script = "#!/bin/sh\ncat > /dev/null\nprintf 'many\\n'\n";
        std::fs::write(&script_path, script).expect("write mock git script");
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
            .expect("chmod mock git script");
        script_path
    }

    #[cfg(windows)]
    {
        let script_path = dir.join("many-count-git.cmd");
        let script = "@echo off\r\necho many\r\n";
        std::fs::write(&script_path, script).expect("write mock git cmd");
        script_path
    }
}

/// 在指定目录写出可执行的 Unix 替身 Git 脚本并返回路径。
#[cfg(unix)]
fn write_unix_mock_git(dir: &Path, name: &str, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script_path = dir.join(name);
    std::fs::write(&script_path, script).expect("write mock git script");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
        .expect("chmod mock git script");
    script_path
}

/// 断言三种非法正则表达式在 `page`、`count` 与 `position` 中均返回空结果。
async fn assert_invalid_regex_queries_empty(
    history: &RepositoryHistory,
    head: &str,
    target: &str,
    cancel: &CancelToken,
) {
    let roots = vec![head.to_owned()];

    for bad in ["x[", "[[:<:]a]", "[^[:<:]]"] {
        let bad_query = HistoryQuerySpec {
            messages: vec![bad.to_owned()],
            ..HistoryQuerySpec::default()
        };

        assert!(
            history
                .page(&roots, &bad_query, 0, 10, cancel.clone())
                .await
                .unwrap()
                .commits
                .is_empty()
        );
        assert_eq!(
            history
                .count(&roots, &bad_query, 10, cancel.clone())
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            history
                .position(target, &roots, &bad_query, 10, cancel.clone())
                .await
                .unwrap(),
            None
        );
    }
}

#[test]
fn word_boundary_queries_and_repo_git_validation() {
    let repo = IsolatedRepo::new("sha1");
    let c_fix = repo.commit_with_meta("fix.txt", b"1\n", "fix foo", None, None, 1_700_000_100);
    let _c_prefix = repo.commit_with_meta("pre.txt", b"2\n", "prefix", None, None, 1_700_000_200);
    let head = String::from_utf8_lossy(&repo.run_git(&["rev-parse", "HEAD"], &[]))
        .trim()
        .to_owned();

    let history = RepositoryHistory::new(repo.runner());
    let cancel = CancelToken::new();

    block_on(async {
        let probe_options = GitExecutionOptions {
            accepted_exit_codes: vec![0, 128],
            ..GitExecutionOptions::default()
        };

        let probe = repo
            .runner()
            .execute(
                &[
                    "rev-list".to_owned(),
                    "--stdin".to_owned(),
                    "-i".to_owned(),
                    "--basic-regexp".to_owned(),
                    "--grep=[[:<:]]fix[[:>:]]".to_owned(),
                ],
                None,
                &probe_options,
                None,
                cancel.clone(),
            )
            .await
            .expect("probe word boundary support");

        let supports_word_boundary = probe.exit_code() == Some(0);

        #[cfg(target_os = "macos")]
        assert!(supports_word_boundary, "macOS Git must support [[:<:]]");

        let wb_query = HistoryQuerySpec {
            messages: vec!["[[:<:]]fix[[:>:]]".to_owned()],
            ..HistoryQuerySpec::default()
        };

        for mode in ["basic", "extended"] {
            repo.run_git(&["config", "--local", "grep.patternType", mode], &[]);

            let page = history
                .page(
                    std::slice::from_ref(&head),
                    &wb_query,
                    0,
                    10,
                    cancel.clone(),
                )
                .await
                .expect("word boundary page");

            let count = history
                .count(std::slice::from_ref(&head), &wb_query, 10, cancel.clone())
                .await
                .expect("word boundary count");

            let pos = history
                .position(
                    &c_fix,
                    std::slice::from_ref(&head),
                    &wb_query,
                    10,
                    cancel.clone(),
                )
                .await
                .expect("word boundary position");

            if supports_word_boundary {
                assert_eq!(
                    page.commits
                        .iter()
                        .map(|c| c.id.as_str())
                        .collect::<Vec<_>>(),
                    vec![c_fix.as_str()]
                );
                assert_eq!(count, 1);
                assert_eq!(pos, Some(0));
            } else {
                assert!(page.commits.is_empty());
                assert_eq!(count, 0);
                assert_eq!(pos, None);
            }

            // 非法表达式在两种模式下均返回空页、`0` 与 `None`。
            assert_invalid_regex_queries_empty(&history, &head, &c_fix, &cancel).await;
        }
    });
}

#[cfg(unix)]
#[test]
fn resolve_query_validates_basic_and_extended_against_repo_git() {
    use super::resolve_query;

    let repo = IsolatedRepo::new("sha1");
    let root = "a".repeat(40);
    let cancel = CancelToken::new();

    for mode in ["basic", "extended"] {
        let script = format!(
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" config \"*)\n\
                 printf 'grep.patterntype\\n{mode}\\000'\n\
                 ;;\n\
             *\" --grep=. \"*)\n\
                 cat > /dev/null\n\
                 exit 0\n\
                 ;;\n\
             *\" rev-list \"*)\n\
                 cat > /dev/null\n\
                 echo 'fatal: invalid regex' >&2\n\
                 exit 128\n\
                 ;;\n\
             *)\n\
                 exit 1\n\
                 ;;\n\
             esac\n"
        );

        let script_path =
            write_unix_mock_git(&repo.root, &format!("reject-{mode}-git.sh"), &script);

        let runner = GitRunner::new_local(&repo.repo_path_str, Arc::clone(&repo.runtime))
            .with_fixed_settings(LocalGitSettings {
                git_executable: script_path.to_string_lossy().into_owned(),
                ..LocalGitSettings::default()
            });

        let history = RepositoryHistory::new(runner.clone());

        let query = HistoryQuerySpec {
            messages: vec!["[[:<:]]fix[[:>:]]".to_owned()],
            ..HistoryQuerySpec::default()
        };

        block_on(async {
            assert_eq!(
                resolve_query(&runner, &query, cancel.clone())
                    .await
                    .unwrap(),
                None
            );

            assert!(
                history
                    .page(std::slice::from_ref(&root), &query, 0, 10, cancel.clone())
                    .await
                    .unwrap()
                    .commits
                    .is_empty()
            );

            assert_eq!(
                history
                    .count(std::slice::from_ref(&root), &query, 10, cancel.clone())
                    .await
                    .unwrap(),
                0
            );

            assert_eq!(
                history
                    .position(
                        &root,
                        std::slice::from_ref(&root),
                        &query,
                        10,
                        cancel.clone()
                    )
                    .await
                    .unwrap(),
                None
            );
        });
    }

    // 探针本身失败时原样透传 `HistoryError::Git`。
    let broken_script = "#!/bin/sh\n\
         case \" $* \" in\n\
         *\" config \"*)\n\
             printf 'grep.patterntype\\nbasic\\000'\n\
             ;;\n\
         *\" rev-list \"*)\n\
             cat > /dev/null\n\
             echo 'fatal: probe failed' >&2\n\
             exit 128\n\
             ;;\n\
         *)\n\
             exit 1\n\
             ;;\n\
         esac\n";

    let broken_script_path = write_unix_mock_git(&repo.root, "broken-probe-git.sh", broken_script);

    let broken_runner = GitRunner::new_local(&repo.repo_path_str, Arc::clone(&repo.runtime))
        .with_fixed_settings(LocalGitSettings {
            git_executable: broken_script_path.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        });

    let query = HistoryQuerySpec {
        messages: vec!["fix".to_owned()],
        ..HistoryQuerySpec::default()
    };

    block_on(async {
        let err = resolve_query(&broken_runner, &query, cancel)
            .await
            .unwrap_err();

        match err {
            HistoryError::Git(git_err) => {
                assert_eq!(git_err.result.exit_code(), Some(128));
                assert!(String::from_utf8_lossy(&git_err.result.stderr).contains("probe failed"));
            }

            other => panic!("unexpected error: {other:?}"),
        }
    });
}

/// 校验同一提交的 `changes` 与 `diff` 在 `RepositoryHistory` 和 `RevisionComparison` 上是否按预期文本或二进制渲染。
async fn assert_note_diff_state(
    history: &RepositoryHistory,
    comparison: &RevisionComparison,
    target: &str,
    expected_binary: bool,
    cancel: &CancelToken,
) {
    let hist_changes = history
        .changes(target, MergeDiffMode::FirstParent, cancel.clone())
        .await
        .expect("history changes");

    let comp_changes = comparison
        .changes(cancel.clone())
        .await
        .expect("comp changes");

    let hist_note = hist_changes
        .iter()
        .find(|item| item.path == "note.txt")
        .expect("history note.txt");

    let comp_note = comp_changes
        .iter()
        .find(|item| item.path == "note.txt")
        .expect("comp note.txt");

    let hist_diff = history
        .diff(
            target,
            hist_note,
            MergeDiffMode::FirstParent,
            &DiffOptions::default(),
            DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("history diff");

    let comp_diff = comparison
        .diff(
            comp_note,
            &DiffOptions::default(),
            DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("comp diff");

    if expected_binary {
        assert_eq!(hist_note.additions, None);
        assert_eq!(hist_note.deletions, None);
        assert_eq!(comp_note.additions, None);
        assert_eq!(comp_note.deletions, None);
        assert!(hist_diff.parsed_diff.unwrap().files[0].is_binary);
        assert!(comp_diff.parsed_diff.unwrap().files[0].is_binary);
        assert!(!String::from_utf8_lossy(&hist_diff.patch).contains("+line1"));
        assert!(!String::from_utf8_lossy(&comp_diff.patch).contains("+line1"));
    } else {
        assert_eq!(hist_note.additions, Some(2));
        assert_eq!(hist_note.deletions, Some(0));
        assert_eq!(comp_note.additions, Some(2));
        assert_eq!(comp_note.deletions, Some(0));
        assert!(!hist_diff.parsed_diff.unwrap().files[0].is_binary);
        assert!(!comp_diff.parsed_diff.unwrap().files[0].is_binary);
        assert!(String::from_utf8_lossy(&hist_diff.patch).contains("+line1"));
        assert!(String::from_utf8_lossy(&comp_diff.patch).contains("+line1"));
    }
}

#[test]
fn gitattributes_changes_and_diff_stay_fresh_within_same_runtime() {
    let repo = IsolatedRepo::new("sha1");
    let base = repo.commit_with_meta("init.txt", b"init\n", "base", None, None, 1_700_000_100);

    let target = repo.commit_with_meta(
        "note.txt",
        b"line1\nline2\n",
        "add note",
        None,
        None,
        1_700_000_200,
    );

    let runner = repo.runner();
    let history = RepositoryHistory::new(runner.clone());
    let comparison = RevisionComparison::new(runner, &base, &target);
    let cancel = CancelToken::new();

    block_on(async {
        assert_note_diff_state(&history, &comparison, &target, false, &cancel).await;

        // 在工作区写入 `-diff` 属性规则，保持提交哈希与运行时完全不变。
        repo.write_file(".gitattributes", b"*.txt -diff\n");
        assert_note_diff_state(&history, &comparison, &target, true, &cancel).await;

        // 移除属性规则后应恢复为新增 2 行文本统计与文本补丁。
        std::fs::remove_file(repo.repo_path.join(".gitattributes")).expect("remove .gitattributes");
        assert_note_diff_state(&history, &comparison, &target, false, &cancel).await;
    });
}

/// 校验 `page`、`count`、`position`、`contains` 与 `RevisionComparison::commits` 在浅克隆与完整历史下的一致结果。
async fn assert_shallow_history_state(
    history: &RepositoryHistory,
    comparison: &RevisionComparison,
    head: &str,
    parent: &str,
    is_shallow: bool,
    cancel: &CancelToken,
) {
    let default_query = HistoryQuerySpec::default();
    let roots = vec![head.to_owned()];

    let (expected_ids, expected_position, expected_contains) = if is_shallow {
        (vec![head.to_owned()], None, false)
    } else {
        (vec![head.to_owned(), parent.to_owned()], Some(1), true)
    };

    let page = history
        .page(&roots, &default_query, 0, 10, cancel.clone())
        .await
        .expect("shallow state page");

    assert_eq!(
        page.commits
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>(),
        expected_ids
    );
    assert_eq!(
        history
            .count(&roots, &default_query, 10, cancel.clone())
            .await
            .expect("shallow state count"),
        expected_ids.len()
    );
    assert_eq!(
        history
            .position(parent, &roots, &default_query, 10, cancel.clone())
            .await
            .expect("shallow state position"),
        expected_position
    );
    assert_eq!(
        history
            .contains(parent, &roots, cancel.clone())
            .await
            .expect("shallow state contains"),
        expected_contains
    );

    let comp = comparison
        .commits(0, 10, &default_query, cancel.clone())
        .await
        .expect("shallow state comparison");

    assert_eq!(
        comp.commits
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>(),
        expected_ids
    );
}

#[test]
fn shallow_boundary_removal_refreshes_history_and_comparison_within_same_runtime() {
    let repo = IsolatedRepo::new("sha1");

    // 在孤立分支准备一条不与 `main` 共享历史的提交，供 `RevisionComparison` 对照。
    repo.run_git(&["checkout", "--orphan", "other"], &[]);
    let other_base =
        repo.commit_with_meta("other.txt", b"other\n", "other", None, None, 1_700_000_050);

    repo.run_git(&["checkout", "--orphan", "main"], &[]);
    repo.run_git(&["rm", "-rf", "-q", "."], &[]);
    let parent = repo.commit_with_meta("a.txt", b"1\n", "parent", None, None, 1_700_000_100);
    let head = repo.commit_with_meta("b.txt", b"2\n", "head", None, None, 1_700_000_200);

    let shallow_file = repo.repo_path.join(".git/shallow");
    std::fs::write(&shallow_file, format!("{head}\n")).expect("write .git/shallow");

    let runner = repo.runner();
    let history = RepositoryHistory::new(runner.clone());
    let comparison = RevisionComparison::new(runner, &other_base, &head);
    let cancel = CancelToken::new();

    block_on(async {
        // 1. 浅克隆边界生效时，`head` 被视作无父提交：仅返回 1 条提交且 `parent` 不可达。
        assert_shallow_history_state(&history, &comparison, &head, &parent, true, &cancel).await;

        // 2. 删除 `.git/shallow` 后保持 `HEAD` 与同一运行时不变，全部接口均应反映完整历史。
        std::fs::remove_file(&shallow_file).expect("remove .git/shallow");
        assert_shallow_history_state(&history, &comparison, &head, &parent, false, &cancel).await;

        // 3. 与全新运行时查询结果完全一致。
        let fresh_runner = GitRunner::new_local(&repo.repo_path_str, Arc::new(GitRuntime::new()))
            .with_base_environment(repo.isolated_env.clone())
            .with_fixed_settings(LocalGitSettings {
                git_executable: repo.git_executable.clone(),
                ..LocalGitSettings::default()
            });

        let fresh_history = RepositoryHistory::new(fresh_runner.clone());
        let fresh_comparison = RevisionComparison::new(fresh_runner, &other_base, &head);

        assert_shallow_history_state(
            &fresh_history,
            &fresh_comparison,
            &head,
            &parent,
            false,
            &cancel,
        )
        .await;
    });
}
