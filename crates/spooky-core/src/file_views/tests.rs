//! 文件视图领域核心单元测试：覆盖路径规则、模型解析与 Git 错误边界。

use unicode_normalization::UnicodeNormalization;

use crate::git::test_support::{TempGitRepo, build_isolated_git_environment, find_git_executable};
use crate::git::{
    GitCommandResult, GitError, GitErrorKind, GitExecutionError, GitExecutionOptions, GitRunner,
    LOG_OPTIONS, LocalGitSettings, is_valid_object_id,
};
use crate::history::{
    DEFAULT_WARNING_KILOBYTES, DiffOptions, HISTORY_RECORD_STRIDE, HistoryError, MergeDiffMode,
    RepositoryHistory, RevisionComparison, parse_history_commits,
};
use crate::process::EnvOverride;
use crate::runtime::{CancelToken, runtime};
use crate::ssh::{SshError, SshErrorKind};
use crate::working_copy::{ParsedDiff, parse_repository_diff};

use super::{
    BlameCommit, BlameGroup, FILE_PATH_OPTIONS, FileBlame, FileContributor, FileHistoryFilter,
    FileHistoryFilterScope, FileViewsError, RepositoryContributors, RepositoryFileViews,
    STORED_PATH_OPTIONS, TreeEntry, directory_contains_path, file_pathspecs,
    needs_file_change_scope, parse_file_blame, parse_file_contributors,
    parse_repository_contributors, parse_tree_entries,
};

/// 将字符串切片转换为 `Vec<String>`。
fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// 构造一段包含全部 7 项必需字段的 blame 元信息文本。
fn blame_metadata() -> String {
    [
        "author Alice",
        "author-mail <alice@example.com>",
        "author-time 1700000000",
        "author-tz +0800",
        "committer Bob",
        "committer-mail <bob@example.com>",
        "committer-time 1700000100",
        "committer-tz +0000",
        "summary initial commit",
    ]
    .join("\n")
}

#[test]
fn git_log_options_and_object_id_validation() {
    assert_eq!(
        LOG_OPTIONS,
        &[
            "-c",
            "log.showSignature=false",
            "-c",
            "i18n.logOutputEncoding=UTF-8",
            "-c",
            "log.date=default",
            "-c",
            "log.showRoot=true",
        ]
    );

    assert!(is_valid_object_id("abcd"));
    assert!(is_valid_object_id(&"a1".repeat(20)));
    assert!(is_valid_object_id(&"0f".repeat(32)));

    assert!(!is_valid_object_id(""));
    assert!(!is_valid_object_id("abc"));
    assert!(!is_valid_object_id("ABCD"));
    assert!(!is_valid_object_id("HEAD"));
    assert!(!is_valid_object_id("--all"));
    assert!(!is_valid_object_id("123g"));
}

#[test]
fn file_views_error_display_and_conversions() {
    assert_eq!(FileViewsError::InvalidQuery.to_string(), "invalid query");
    assert_eq!(
        FileViewsError::MalformedOutput("blame".to_owned()).to_string(),
        "malformed output (blame)"
    );

    let git_error = GitError {
        result: GitCommandResult::new(strings(&["ls-tree"]), Vec::new(), Vec::new(), None, true),
        kind: GitErrorKind::Cancelled,
        diagnostic: None,
    };
    let converted_git = FileViewsError::from(GitExecutionError::Git(git_error.clone()));
    assert_eq!(converted_git, FileViewsError::Git(git_error));

    let ssh_error = SshError::new(SshErrorKind::Unavailable);
    let converted_ssh = FileViewsError::from(GitExecutionError::Ssh(ssh_error.clone()));
    assert_eq!(converted_ssh, FileViewsError::Ssh(ssh_error));
}

#[test]
fn path_options_and_directory_containment_use_raw_utf8_bytes() {
    assert_eq!(
        STORED_PATH_OPTIONS,
        &["--literal-pathspecs", "-c", "core.precomposeunicode=false"]
    );
    assert_eq!(
        FILE_PATH_OPTIONS,
        &[
            "--no-literal-pathspecs",
            "-c",
            "core.precomposeunicode=false"
        ]
    );

    // 精确匹配与斜线边界内的子项均视为目录包含，不能误伤同前缀兄弟路径。
    assert!(directory_contains_path("dir", "dir"));
    assert!(directory_contains_path("dir/file.txt", "dir"));
    assert!(directory_contains_path("dir/sub/file.txt", "dir"));
    assert!(!directory_contains_path("dir2/file.txt", "dir"));
    assert!(!directory_contains_path("dir", "dir/file.txt"));

    // NFD 与 NFC 原始 UTF-8 字节不同，不能发生规范等价折叠。
    let nfd = "cafe\u{301}";
    let nfc = "caf\u{e9}";
    assert_ne!(nfd.as_bytes(), nfc.as_bytes());
    assert!(directory_contains_path(&format!("{nfd}/a.txt"), nfd));
    assert!(!directory_contains_path(&format!("{nfd}/a.txt"), nfc));
}

#[test]
fn pathspecs_escape_wildcards_deduplicate_by_bytes_and_handle_ancestor_renames() {
    // 含通配字符的路径 `d[1]` 转为 glob 排除时必须逐个转义 `\`, `*`, `?`, `[`。
    let wildcard_specs = file_pathspecs(&strings(&["d[1]", "sub", "a\\b*?"]), &[]);
    assert_eq!(
        wildcard_specs,
        vec![
            ":(top,literal)d[1]",
            ":(top,literal)sub",
            ":(top,literal)a\\b*?",
            ":(top,exclude,glob)d\\[1]/**",
            ":(top,exclude,glob)sub/**",
            ":(top,exclude,glob)a\\\\b\\*\\?/**",
        ]
    );

    // 同一文件名在 NFD 与 NFC 下分别视为两条独立路径，按首次出现顺序去重。
    let nfd = "cafe\u{301}.txt";
    let nfc = "caf\u{e9}.txt";
    let unicode_specs = file_pathspecs(&strings(&[nfd, nfc, nfd]), &[]);
    assert_eq!(
        unicode_specs,
        vec![
            format!(":(top,literal){nfd}"),
            format!(":(top,literal){nfc}"),
            format!(":(top,exclude,glob){nfd}/**"),
            format!(":(top,exclude,glob){nfc}/**"),
        ]
    );

    // 互为祖先的重命名：只排除其它旁支到公共前缀后的下一段，并最小化重复包含的排除项。
    let paths = strings(&["dir", "dir/sub/target.txt"]);
    assert!(needs_file_change_scope(&paths));
    assert!(!needs_file_change_scope(&strings(&["dir/a", "dir/b"])));

    let changed = strings(&[
        "dir",
        "dir/sub/target.txt",
        "dir/sub/sibling/one.txt",
        "dir/sub/sibling/two.txt",
        "dir/other/deep/file.txt",
        "dir/sub",
    ]);
    let scoped_specs = file_pathspecs(&paths, &changed);
    assert_eq!(
        scoped_specs,
        vec![
            ":(top,literal)dir",
            ":(top,literal)dir/sub/target.txt",
            ":(top,exclude,literal)dir/sub/sibling",
            ":(top,exclude,literal)dir/other",
            ":(top,exclude,glob)dir/sub/target.txt/**",
        ]
    );

    // 祖先路径与后代路径在排除表中同时出现时，移除被更短前缀覆盖的子排除项。
    let overlapping = file_pathspecs(
        &strings(&["root", "root/a/b/c"]),
        &strings(&["root/a/b", "root/a/b/d/e", "root/a/x/y"]),
    );
    assert_eq!(
        overlapping,
        vec![
            ":(top,literal)root",
            ":(top,literal)root/a/b/c",
            ":(top,exclude,literal)root/a/b/d",
            ":(top,exclude,literal)root/a/x",
            ":(top,exclude,glob)root/a/b/c/**",
        ]
    );
}

#[test]
fn parse_tree_entries_supports_blobs_trees_submodules_and_special_paths() {
    assert!(parse_tree_entries(b"").expect("empty output").is_empty());

    let sha1 = "a".repeat(40);
    let sha256 = "b".repeat(64);
    let input = format!(
        "100644 blob {sha1}\t目录 [*]/你好 \t\n'\\.txt\0\
         160000 commit {sha256}\tsub/module\0\
         040000 tree {sha1}\tdir\0"
    );

    let entries = parse_tree_entries(input.as_bytes()).expect("valid ls-tree");
    assert_eq!(
        entries,
        vec![
            TreeEntry {
                mode: "100644".to_owned(),
                entry_type: "blob".to_owned(),
                object_id: sha1.clone(),
                path: "目录 [*]/你好 \t\n'\\.txt".to_owned(),
            },
            TreeEntry {
                mode: "160000".to_owned(),
                entry_type: "commit".to_owned(),
                object_id: sha256,
                path: "sub/module".to_owned(),
            },
            TreeEntry {
                mode: "040000".to_owned(),
                entry_type: "tree".to_owned(),
                object_id: sha1.clone(),
                path: "dir".to_owned(),
            },
        ]
    );

    assert!(!entries[0].is_submodule());
    assert!(!entries[0].is_directory());
    assert!(entries[1].is_submodule());
    assert!(!entries[1].is_directory());
    assert!(!entries[2].is_submodule());
    assert!(entries[2].is_directory());

    let invalid_cases = vec![
        format!("100644 blob {sha1}\tpath"),
        "\0".to_owned(),
        format!("100644 blob {sha1}\tpath\0\0"),
        format!("10064 blob {sha1}\tpath\0"),
        format!("100648 blob {sha1}\tpath\0"),
        format!("100644 tree {sha1}\tpath\0"),
        format!("040000 blob {sha1}\tpath\0"),
        format!("160000 blob {sha1}\tpath\0"),
        format!("100644 commit {sha1}\tpath\0"),
        format!("100644 tag {sha1}\tpath\0"),
        format!("100644 blob {sha1} path\0"),
        "100644 blob bad\tpath\0".to_owned(),
        format!("100644 blob {sha1}\t\0"),
    ];

    for raw in invalid_cases {
        assert_eq!(
            parse_tree_entries(raw.as_bytes()),
            Err(FileViewsError::MalformedOutput("ls-tree".to_owned())),
            "expected ls-tree error for {raw:?}"
        );
    }
}

#[test]
fn file_history_filter_trims_whitespace_and_builds_arguments() {
    let empty = FileHistoryFilter::new(FileHistoryFilterScope::Message, " \t\n ");
    assert_eq!(empty.trimmed_text(), "");
    assert!(empty.arguments().is_empty());

    let hash = FileHistoryFilter::new(FileHistoryFilterScope::Hash, " abcd1234 ");
    assert_eq!(hash.trimmed_text(), "abcd1234");
    assert!(hash.arguments().is_empty());

    let message = FileHistoryFilter::new(FileHistoryFilterScope::Message, "  fix [bug] \n");
    assert_eq!(message.arguments(), vec!["-i", "-F", "--grep=fix [bug]"]);

    let author = FileHistoryFilter::new(FileHistoryFilterScope::Author, " Alice ");
    assert_eq!(author.arguments(), vec!["-i", "-F", "--author=Alice"]);

    let committer = FileHistoryFilter::new(FileHistoryFilterScope::Committer, "\tBob\r\n");
    assert_eq!(committer.arguments(), vec!["-i", "-F", "--committer=Bob"]);
}

#[test]
fn parse_contributors_for_shortlog_and_repository_log() {
    assert!(
        parse_file_contributors(b"")
            .expect("empty shortlog")
            .is_empty()
    );

    let shortlog = "     2\tLi <x> Lei <l@e>\n     1\tBob <>\n";
    assert_eq!(
        parse_file_contributors(shortlog.as_bytes()).expect("valid shortlog"),
        vec![
            FileContributor {
                name: "Li <x> Lei".to_owned(),
                email: "l@e".to_owned(),
                commit_count: 2,
            },
            FileContributor {
                name: "Bob".to_owned(),
                email: String::new(),
                commit_count: 1,
            },
        ]
    );

    for raw in [
        "two\tName <e>\n",
        "-1\tName <e>\n",
        "     2 Name <e>\n",
        "     2\tName\n",
        "     2\tName <e\n",
        "     2\tName e>\n",
    ] {
        assert_eq!(
            parse_file_contributors(raw.as_bytes()),
            Err(FileViewsError::MalformedOutput("shortlog".to_owned())),
            "expected shortlog error for {raw:?}"
        );
    }

    assert_eq!(
        parse_repository_contributors(b"").expect("empty log"),
        RepositoryContributors::default()
    );

    let log_data = "李 雷\0li@e\0Zoë\0z@e\0李 雷\0lei@e\0Zoë\0z@e\0李 雷\0li@e\0李 雷\0li@e\0";
    let repo_contributors = parse_repository_contributors(log_data.as_bytes()).expect("valid log");

    assert_eq!(
        repo_contributors.authors,
        vec![
            FileContributor {
                name: "李 雷".to_owned(),
                email: "li@e".to_owned(),
                commit_count: 2,
            },
            FileContributor {
                name: "李 雷".to_owned(),
                email: "lei@e".to_owned(),
                commit_count: 1,
            },
        ]
    );
    assert_eq!(
        repo_contributors.committers,
        vec![
            FileContributor {
                name: "Zoë".to_owned(),
                email: "z@e".to_owned(),
                commit_count: 2,
            },
            FileContributor {
                name: "李 雷".to_owned(),
                email: "li@e".to_owned(),
                commit_count: 1,
            },
        ]
    );

    for raw in [b"a\0b\0c\0".as_slice(), b"\0".as_slice()] {
        assert_eq!(
            parse_repository_contributors(raw),
            Err(FileViewsError::MalformedOutput("log".to_owned()))
        );
    }
}

#[test]
fn parse_file_blame_handles_valid_groups_crlf_non_utf8_and_errors() {
    assert_eq!(
        parse_file_blame(b"").expect("empty blame"),
        FileBlame::default()
    );

    let sha1 = "a".repeat(40);
    let sha256 = "b".repeat(64);
    let meta = blame_metadata();

    // 同一提交首次出现带 7 项元信息，第二行延续同段、第三行新开段可省略元信息；原文支持 `\r` 与非 UTF-8 字节。
    let mut raw = Vec::new();
    raw.extend_from_slice(format!("{sha1} 10 1 2\n{meta}\nboundary\n\tfirst\r\n").as_bytes());
    raw.extend_from_slice(format!("{sha1} 11 2\n\tbad").as_bytes());
    raw.push(0xff);
    raw.extend_from_slice(b"bytes\n");
    raw.extend_from_slice(format!("{sha256} 1 3 1\n{meta}\n\tthird\n").as_bytes());
    raw.extend_from_slice(format!("{sha1} 20 4 1\n\tfourth\n").as_bytes());

    let blame = parse_file_blame(&raw).expect("valid blame");
    assert_eq!(blame.commits.len(), 2);

    let first_commit = blame.commits.get(&sha1).expect("sha1 commit");
    assert_eq!(
        first_commit,
        &BlameCommit {
            id: sha1.clone(),
            author: "Alice".to_owned(),
            author_email: "alice@example.com".to_owned(),
            author_timestamp: 1_700_000_000,
            committer: "Bob".to_owned(),
            committer_email: "bob@example.com".to_owned(),
            commit_timestamp: 1_700_000_100,
            summary: "initial commit".to_owned(),
        }
    );
    assert_eq!(first_commit.short_id(), "aaaaaaaa");

    assert_eq!(
        blame.groups,
        vec![
            BlameGroup {
                commit_id: sha1.clone(),
                first_line: 1,
                line_count: 2,
                original_line: 10,
            },
            BlameGroup {
                commit_id: sha256.clone(),
                first_line: 3,
                line_count: 1,
                original_line: 1,
            },
            BlameGroup {
                commit_id: sha1.clone(),
                first_line: 4,
                line_count: 1,
                original_line: 20,
            },
        ]
    );
    assert_eq!(
        blame.lines,
        vec![
            "first\r".to_owned(),
            "bad\u{FFFD}bytes".to_owned(),
            "third".to_owned(),
            "fourth".to_owned(),
        ]
    );

    let broken_cases = [
        format!("zz 1 1 1\n{meta}\n\tline\n"),
        format!("{sha1} 1 1 1\n{meta}\n"),
        format!("{sha1} 1 1 1\nauthor A\n\tline\n"),
        format!(
            "{sha1} 1 1 1\n{}\n\tline\n",
            meta.replace("1700000000", "nan")
        ),
        format!("{sha1} 1 1 2\n{meta}\n\tline\n"),
        format!("{sha1} 1 2 1\n{meta}\n\tline\n"),
        format!("{sha1} 0 1 1\n{meta}\n\tline\n"),
        format!("{sha1} 1 1 0\n{meta}\n\tline\n"),
        format!("{sha1} 1 1 1\n{meta}\n\tline"),
        "\tline\n".to_owned(),
        format!("{sha1} 1 1 1\n{meta}\n\tline\n{sha1} 2 2\n\tline2\n"),
        format!("{sha1} 1 1 2\n{meta}\n\tline\n{sha256} 2 2\n\tline2\n"),
        format!("{sha1} 1 1 2\n{meta}\n\tline\n{sha256} 2 2 1\n{meta}\n\tline2\n"),
    ];

    for raw in broken_cases {
        assert_eq!(
            parse_file_blame(raw.as_bytes()),
            Err(FileViewsError::MalformedOutput("blame".to_owned())),
            "expected blame error for {raw:?}"
        );
    }
}

/// 在异步测试中使用共享运行时执行 Future。
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    runtime().block_on(future)
}

/// 将字节内容写入仓库对象库并返回新建的 blob 哈希。
async fn hash_blob(runner: &GitRunner, content: &[u8]) -> String {
    let args = strings(&["hash-object", "-w", "--stdin"]);
    let out = runner
        .run(&args, Some(content), CancelToken::new())
        .await
        .expect("hash-object");

    String::from_utf8(out)
        .expect("utf8 object id")
        .trim()
        .to_owned()
}

/// 按 `--index-info` 格式直接修改索引，并在 Git 静默忽略非法路径时立刻报错。
async fn update_index(runner: &GitRunner, info: &[u8]) {
    let args = strings(&["update-index", "--add", "-z", "--index-info"]);

    let result = runner
        .execute(
            &args,
            Some(info),
            &GitExecutionOptions::default(),
            None,
            CancelToken::new(),
        )
        .await
        .expect("update-index");

    assert!(
        result.stderr.is_empty(),
        "update-index rejected path: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// 构造指定作者与提交人身份的本地环境变量覆盖。
fn identity_env(author: (&str, &str), committer: (&str, &str)) -> [EnvOverride; 4] {
    [
        EnvOverride {
            key: "GIT_AUTHOR_NAME".to_owned(),
            value: Some(author.0.to_owned()),
        },
        EnvOverride {
            key: "GIT_AUTHOR_EMAIL".to_owned(),
            value: Some(author.1.to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_NAME".to_owned(),
            value: Some(committer.0.to_owned()),
        },
        EnvOverride {
            key: "GIT_COMMITTER_EMAIL".to_owned(),
            value: Some(committer.1.to_owned()),
        },
    ]
}

/// 通过 `mktree -z` 直接写入树对象，避开 Windows 索引校验对合法对象库路径的限制。
async fn make_tree(runner: &GitRunner, entries: &[u8]) -> String {
    let args = strings(&["mktree", "-z"]);

    let out = runner
        .run(&args, Some(entries), CancelToken::new())
        .await
        .expect("mktree");

    String::from_utf8(out)
        .expect("utf8 tree id")
        .trim()
        .to_owned()
}

/// 基于指定树与父提交直接生成提交对象并推进 `HEAD`，供测试跨平台写入特殊树路径。
async fn commit_tree_with_identity(
    runner: &GitRunner,
    tree_id: &str,
    parent_id: &str,
    message: &str,
    author: (&str, &str),
    committer: (&str, &str),
) -> String {
    let extra_env = identity_env(author, committer);

    let args = vec![
        "commit-tree".to_owned(),
        tree_id.to_owned(),
        "-p".to_owned(),
        parent_id.to_owned(),
        "-m".to_owned(),
        message.to_owned(),
    ];

    let result = runner
        .execute_with_local_env(
            &args,
            None,
            &GitExecutionOptions::default(),
            &extra_env,
            None,
            CancelToken::new(),
        )
        .await
        .expect("commit-tree with custom identity");

    let commit_id = String::from_utf8(result.stdout)
        .expect("utf8 commit id")
        .trim()
        .to_owned();

    let update_args = vec![
        "update-ref".to_owned(),
        "HEAD".to_owned(),
        commit_id.clone(),
    ];

    runner
        .run(&update_args, None, CancelToken::new())
        .await
        .expect("update-ref HEAD");

    commit_id
}

/// 使用指定作者与提交人身份提交当前索引，返回新建提交的完整哈希。
async fn commit_index_with_identity(
    runner: &GitRunner,
    message: &str,
    author: (&str, &str),
    committer: (&str, &str),
) -> String {
    let extra_env = identity_env(author, committer);

    let args = vec![
        "commit".to_owned(),
        "-q".to_owned(),
        "-m".to_owned(),
        message.to_owned(),
    ];

    runner
        .execute_with_local_env(
            &args,
            None,
            &GitExecutionOptions::default(),
            &extra_env,
            None,
            CancelToken::new(),
        )
        .await
        .expect("commit index with custom identity");

    resolve_head(runner).await
}

/// 解析仓库当前 `HEAD` 指向的完整提交哈希。
async fn resolve_head(runner: &GitRunner) -> String {
    let args = strings(&["rev-parse", "--verify", "HEAD"]);
    let out = runner
        .run(&args, None, CancelToken::new())
        .await
        .expect("rev-parse HEAD");

    String::from_utf8(out)
        .expect("utf8 head id")
        .trim()
        .to_owned()
}

/// 从已解析的补丁中提取全部增删行（带 `+` 或 `-` 前缀），供单文件补丁范围核对。
fn changed_lines(patch: &[u8], diff: &ParsedDiff) -> Vec<String> {
    diff.files
        .iter()
        .flat_map(|file| file.hunks.iter())
        .flat_map(|hunk| hunk.lines.iter())
        .filter(|line| line.prefix == b'+' || line.prefix == b'-')
        .map(|line| {
            let start = line.content_start as usize;
            let end = start + line.content_len as usize;
            let mut text = String::with_capacity(1 + end - start);
            text.push(line.prefix as char);
            text.push_str(&String::from_utf8_lossy(&patch[start..end]));
            text
        })
        .collect()
}

#[test]
fn repository_file_views_decomposed_paths_history_blame_entries_and_contributors() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let views = RepositoryFileViews::new(runner.clone());

    assert_eq!(views.runner().location(), runner.location());

    let decomposed = "cafe\u{0301}/n\u{0303}o.txt";
    let composed: String = decomposed.nfc().collect();
    assert_ne!(decomposed.as_bytes(), composed.as_bytes());

    let dir_decomposed = "cafe\u{0301}";
    let dir_composed: String = dir_decomposed.nfc().collect();

    let (head, head_tree) = block_on(async {
        let blob1 = hash_blob(&runner, b"one\n").await;
        let info1 = format!("100644 blob {blob1}\t{decomposed}\0");
        update_index(&runner, info1.as_bytes()).await;

        let _first = commit_index_with_identity(
            &runner,
            "first version",
            ("Alice Old", "alice@old.invalid"),
            ("Bob", "bob@example.invalid"),
        )
        .await;

        let blob2 = hash_blob(&runner, b"one\ntwo\n").await;
        let info2 = format!("100644 blob {blob2}\t{decomposed}\0");
        update_index(&runner, info2.as_bytes()).await;

        let head = commit_index_with_identity(
            &runner,
            "second version",
            ("Alice", "alice@example.invalid"),
            ("Alice", "alice@example.invalid"),
        )
        .await;

        let tree_args = vec![
            "rev-parse".to_owned(),
            "--verify".to_owned(),
            format!("{head}^{{tree}}"),
        ];
        let tree_out = runner
            .run(&tree_args, None, CancelToken::new())
            .await
            .expect("rev-parse tree");
        let head_tree = String::from_utf8(tree_out).unwrap().trim().to_owned();

        (head, head_tree)
    });

    // 写入 `.mailmap` 以验证 `blame`、`contributors_of_path` 与 `contributors_at` 会实时应用工作区映射。
    repo.write_file(
        ".mailmap",
        b"Alice <alice@example.invalid> Alice Old <alice@old.invalid>\n",
    );

    block_on(async {
        let cancel = CancelToken::new();

        // 1. 精确 `entry` 不会把 NFC 折叠成 NFD；`stored_entry` 必须找回树中原始 NFD 路径。
        assert_eq!(
            views.entry(&composed, &head, cancel.clone()).await.unwrap(),
            None
        );

        let entry = views
            .stored_entry(&composed, &head, cancel.clone())
            .await
            .unwrap()
            .expect("stored_entry should locate decomposed file via NFC");

        assert_eq!(entry.path.as_bytes(), decomposed.as_bytes());
        assert_eq!(entry.entry_type, "blob");

        // 2. 原文读取与非 blob 拒绝。
        let content = views.contents(&entry, cancel.clone()).await.unwrap();
        assert_eq!(content, b"one\ntwo\n");

        // 3. 文件历史 `page`、`page_raw`（含截断校验）与 `count`。
        let empty_filter = FileHistoryFilter::default();
        assert_eq!(
            views
                .count(&entry.path, &head, &empty_filter, cancel.clone())
                .await
                .unwrap(),
            2
        );

        let filtered = FileHistoryFilter::new(FileHistoryFilterScope::Message, "first");
        assert_eq!(
            views
                .count(&entry.path, &head, &filtered, cancel.clone())
                .await
                .unwrap(),
            1
        );

        let page1 = views
            .page(&entry.path, &head, &empty_filter, 0, 1, cancel.clone())
            .await
            .unwrap();
        assert!(page1.has_more);
        assert_eq!(page1.commits.len(), 1);
        assert_eq!(page1.commits[0].subject(), "second version");

        let raw_page1 = views
            .page_raw(&entry.path, &head, &empty_filter, 0, 1, cancel.clone())
            .await
            .unwrap();
        assert!(raw_page1.has_more);
        assert_eq!(raw_page1.records.len(), HISTORY_RECORD_STRIDE);

        let truncated_commits = parse_history_commits(&raw_page1.raw_bytes).unwrap();
        assert_eq!(truncated_commits.len(), 1);
        assert_eq!(truncated_commits[0], page1.commits[0]);

        let page_all = views
            .page(&entry.path, &head, &empty_filter, 0, 10, cancel.clone())
            .await
            .unwrap();
        assert!(!page_all.has_more);
        assert_eq!(page_all.commits.len(), 2);

        // 4. `blame` 受 `.mailmap` 合并作者并逐行追溯至两次提交。
        let blame = views
            .blame(&entry.path, &head, cancel.clone())
            .await
            .unwrap();
        assert_eq!(blame.lines, vec!["one", "two"]);
        assert_eq!(blame.commits.len(), 2);
        assert!(blame.commits.values().all(
            |commit| commit.author == "Alice" && commit.author_email == "alice@example.invalid"
        ));

        // 5. `diff` 委托构造合成变更并读出补丁。
        let diff = views
            .diff(
                &entry.path,
                &head,
                &DiffOptions::default(),
                DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .unwrap();
        let parsed = diff.parsed_diff.expect("file diff should be parsed");
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(changed_lines(&diff.patch, &parsed), vec!["+two"]);

        // 6. 目录 NFC 定位、`files` 不含目录、`entries` 逐层拼接路径。
        let dir_entry = views
            .stored_entry(&dir_composed, &head, cancel.clone())
            .await
            .unwrap()
            .expect("stored_entry should locate decomposed directory via NFC");
        assert!(dir_entry.is_directory());
        assert_eq!(dir_entry.path.as_bytes(), dir_decomposed.as_bytes());
        assert_eq!(
            views.contents(&dir_entry, cancel.clone()).await,
            Err(FileViewsError::InvalidQuery)
        );

        let all_files = views.files(&head, cancel.clone()).await.unwrap();
        assert_eq!(all_files.len(), 1);
        assert!(all_files.iter().all(|item| !item.is_directory()));
        assert_eq!(all_files[0].path.as_bytes(), decomposed.as_bytes());

        let root_entries = views.entries(&head_tree, "", cancel.clone()).await.unwrap();
        assert_eq!(root_entries, vec![dir_entry.clone()]);

        let sub_entries = views
            .entries(&dir_entry.object_id, &dir_entry.path, cancel.clone())
            .await
            .unwrap();
        assert_eq!(sub_entries, vec![entry.clone()]);

        // 7. 贡献者统计经 `.mailmap` 合并。
        let path_contributors = views
            .contributors_of_path(&entry.path, &head, cancel.clone())
            .await
            .unwrap();
        assert_eq!(
            path_contributors,
            vec![FileContributor {
                name: "Alice".to_owned(),
                email: "alice@example.invalid".to_owned(),
                commit_count: 2,
            }]
        );

        let repo_contributors = views.contributors_at(&head, cancel.clone()).await.unwrap();
        assert_eq!(
            repo_contributors.authors,
            vec![FileContributor {
                name: "Alice".to_owned(),
                email: "alice@example.invalid".to_owned(),
                commit_count: 2,
            }]
        );
        assert_eq!(
            repo_contributors.committers,
            vec![
                FileContributor {
                    name: "Alice".to_owned(),
                    email: "alice@example.invalid".to_owned(),
                    commit_count: 1,
                },
                FileContributor {
                    name: "Bob".to_owned(),
                    email: "bob@example.invalid".to_owned(),
                    commit_count: 1,
                },
            ]
        );

        // 8. 非法查询参数均返回 `InvalidQuery`。
        assert_eq!(
            views
                .page(&entry.path, &head, &empty_filter, 0, 0, cancel.clone())
                .await,
            Err(HistoryError::InvalidQuery)
        );
        assert_eq!(
            views.count("", &head, &empty_filter, cancel.clone()).await,
            Err(FileViewsError::InvalidQuery)
        );
        assert_eq!(
            views.entry("a.txt", "HEAD", cancel.clone()).await,
            Err(FileViewsError::InvalidQuery)
        );
        assert_eq!(
            views.blame(&entry.path, "HEAD", cancel.clone()).await,
            Err(FileViewsError::InvalidQuery)
        );
        assert_eq!(
            views.contributors_at("HEAD", cancel).await,
            Err(FileViewsError::InvalidQuery)
        );
    });
}

#[test]
fn file_pathspecs_integration_submodules_directory_transitions_and_special_paths() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let history = RepositoryHistory::new(runner.clone());

    let old_sub = "a".repeat(40);
    let new_sub = "b".repeat(40);
    let zero = "0".repeat(40);

    block_on(async {
        let cancel = CancelToken::new();

        // 1. 子模块 `160000` 更新与文件 `d[1]` 变为目录 `d[1]/x`。
        let blob_file = hash_blob(&runner, b"file\n").await;
        let blob_other = hash_blob(&runner, b"other\n").await;

        let base_info = format!("160000 commit {old_sub}\tsub\0100644 blob {blob_file}\td[1]\0");
        update_index(&runner, base_info.as_bytes()).await;
        let _base_commit =
            commit_index_with_identity(&runner, "base", ("Spooky", "s@e"), ("Spooky", "s@e")).await;

        let change_info = format!(
            "160000 commit {new_sub}\tsub\00 {zero}\td[1]\0100644 blob {blob_other}\td[1]/x\0"
        );
        update_index(&runner, change_info.as_bytes()).await;
        let head =
            commit_index_with_identity(&runner, "change", ("Spooky", "s@e"), ("Spooky", "s@e"))
                .await;

        let changes = history
            .changes(&head, MergeDiffMode::FirstParent, cancel.clone())
            .await
            .unwrap();
        assert_eq!(changes.len(), 3);

        let sub_change = changes.iter().find(|c| c.path == "sub").unwrap();
        let sub_diff = history
            .diff(
                &head,
                sub_change,
                MergeDiffMode::FirstParent,
                &DiffOptions::default(),
                DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .unwrap();
        let sub_parsed = sub_diff.parsed_diff.as_ref().unwrap();
        assert_eq!(sub_parsed.files.len(), 1);
        assert_eq!(sub_parsed.files[0].hunks.len(), 1);
        assert_eq!(
            changed_lines(&sub_diff.patch, sub_parsed),
            vec![
                format!("-Subproject commit {old_sub}"),
                format!("+Subproject commit {new_sub}"),
            ]
        );

        let file_change = changes.iter().find(|c| c.path == "d[1]").unwrap();
        let file_diff = history
            .diff(
                &head,
                file_change,
                MergeDiffMode::FirstParent,
                &DiffOptions::default(),
                DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            file_diff.parsed_diff.unwrap().files[0]
                .headers
                .first()
                .map(String::as_str),
            Some("diff --git a/d[1] b/d[1]")
        );

        let child_change = changes.iter().find(|c| c.path == "d[1]/x").unwrap();
        let child_diff = history
            .diff(
                &head,
                child_change,
                MergeDiffMode::FirstParent,
                &DiffOptions::default(),
                DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            child_diff.parsed_diff.unwrap().files[0]
                .headers
                .first()
                .map(String::as_str),
            Some("diff --git a/d[1]/x b/d[1]/x")
        );

        // 暂存区子模块改动按同一组 pathspec 读取。
        let staged_info = format!("160000 commit {old_sub}\tsub\0");
        update_index(&runner, staged_info.as_bytes()).await;

        let mut staged_args = strings(FILE_PATH_OPTIONS);
        staged_args.extend(strings(&["diff", "--cached", "--"]));
        staged_args.extend(file_pathspecs(&strings(&["sub"]), &[]));

        let staged_patch = runner
            .run(&staged_args, None, cancel.clone())
            .await
            .unwrap();
        let staged_parsed = parse_repository_diff(&staged_patch).unwrap();
        assert_eq!(
            changed_lines(&staged_patch, &staged_parsed),
            vec![
                format!("-Subproject commit {new_sub}"),
                format!("+Subproject commit {old_sub}"),
            ]
        );

        // 2. 祖先重命名 `node` → `node/sub/a.txt`（含同目录其它分叉子树）仍只保留单文件补丁。
        let clear_info = format!("0 {zero}\tsub\00 {zero}\td[1]/x\0");
        update_index(&runner, clear_info.as_bytes()).await;

        let blob_orig = hash_blob(&runner, b"original\n").await;
        let blob_sib = hash_blob(&runner, b"sibling\n").await;
        let blob_branch = hash_blob(&runner, b"branch\n").await;

        let node_base_info = format!("100644 blob {blob_orig}\tnode\0");
        update_index(&runner, node_base_info.as_bytes()).await;
        let rename_base =
            commit_index_with_identity(&runner, "node file", ("Spooky", "s@e"), ("Spooky", "s@e"))
                .await;

        let node_dir_info = format!(
            "0 {zero}\tnode\0\
             100644 blob {blob_orig}\tnode/sub/a.txt\0\
             100644 blob {blob_sib}\tnode/sub/b.txt\0\
             100644 blob {blob_branch}\tnode/other/c.txt\0"
        );
        update_index(&runner, node_dir_info.as_bytes()).await;
        let rename_target = commit_index_with_identity(
            &runner,
            "node directory rename",
            ("Spooky", "s@e"),
            ("Spooky", "s@e"),
        )
        .await;

        let rename_changes = history
            .changes(&rename_target, MergeDiffMode::FirstParent, cancel.clone())
            .await
            .unwrap();
        assert_eq!(rename_changes.len(), 3);

        let comparison = RevisionComparison::new(runner.clone(), &rename_base, &rename_target);

        for change in &rename_changes {
            let hist_diff = history
                .diff(
                    &rename_target,
                    change,
                    MergeDiffMode::FirstParent,
                    &DiffOptions::default(),
                    DEFAULT_WARNING_KILOBYTES,
                    false,
                    cancel.clone(),
                )
                .await
                .unwrap();
            let comp_diff = comparison
                .diff(
                    change,
                    &DiffOptions::default(),
                    DEFAULT_WARNING_KILOBYTES,
                    false,
                    cancel.clone(),
                )
                .await
                .unwrap();

            let parsed_hist = hist_diff.parsed_diff.unwrap();
            assert_eq!(parsed_hist.files.len(), 1);
            assert_eq!(comp_diff.parsed_diff.unwrap().files.len(), 1);

            if change.path == "node/sub/a.txt" {
                assert_eq!(change.original_path.as_deref(), Some("node"));
                assert!(
                    parsed_hist.files[0]
                        .headers
                        .iter()
                        .any(|header| header == "rename from node")
                );
            }
        }

        // 3. 含魔法前缀、通配符、制表符、换行符、NFD 与短横线开头的特殊路径通过树对象写入并按字面精确隔离。
        #[cfg(unix)]
        let special_path = ":(glob)目录 [*]? back\\slash\ttab\nline cafe\u{301}";

        // Windows Git 会在 pathspec 归一化阶段将 `\` 转为 `/`，其余字符通过 `mktree` 写入对象库以跨平台覆盖字面匹配。
        #[cfg(windows)]
        let special_path = ":(glob)目录 [*]? \ttab\nline cafe\u{301}";

        let mut current_head = rename_target.clone();

        for special in [special_path, "-name"] {
            let blob_old = hash_blob(&runner, b"old\n").await;
            let blob_new = hash_blob(&runner, b"child\n").await;

            let file_tree = make_tree(
                &runner,
                format!("100644 blob {blob_old}\t{special}\0").as_bytes(),
            )
            .await;

            let c1 = commit_tree_with_identity(
                &runner,
                &file_tree,
                &current_head,
                "special file",
                ("Spooky", "s@e"),
                ("Spooky", "s@e"),
            )
            .await;

            let child_tree = make_tree(
                &runner,
                format!("100644 blob {blob_new}\tchild.txt\0").as_bytes(),
            )
            .await;

            let dir_tree = make_tree(
                &runner,
                format!("040000 tree {child_tree}\t{special}\0").as_bytes(),
            )
            .await;

            let c2 = commit_tree_with_identity(
                &runner,
                &dir_tree,
                &c1,
                "special dir",
                ("Spooky", "s@e"),
                ("Spooky", "s@e"),
            )
            .await;

            current_head = c2.clone();

            let special_changes = history
                .changes(&c2, MergeDiffMode::FirstParent, cancel.clone())
                .await
                .unwrap();
            assert_eq!(special_changes.len(), 2);

            for change in &special_changes {
                let diff = history
                    .diff(
                        &c2,
                        change,
                        MergeDiffMode::FirstParent,
                        &DiffOptions::default(),
                        DEFAULT_WARNING_KILOBYTES,
                        false,
                        cancel.clone(),
                    )
                    .await
                    .unwrap();
                assert_eq!(diff.parsed_diff.unwrap().files.len(), 1);
            }
        }
    });
}

#[test]
fn file_pathspecs_isolate_polluted_pathspec_environment_variables() {
    let repo = TempGitRepo::new();
    let setup_runner = repo.runner();
    let pathspec_keys = [
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ];

    let (base, head) = block_on(async {
        let cancel = CancelToken::new();

        let base_args = strings(&["commit", "--allow-empty", "-qm", "empty base"]);
        setup_runner
            .run(&base_args, None, cancel.clone())
            .await
            .unwrap();
        let base = resolve_head(&setup_runner).await;

        let blob = hash_blob(&setup_runner, b"same\n").await;
        let info = format!("100644 blob {blob}\tcase\0100644 blob {blob}\tCASE\0");
        update_index(&setup_runner, info.as_bytes()).await;

        let head = commit_index_with_identity(
            &setup_runner,
            "case-sensitive tree",
            ("Spooky", "s@e"),
            ("Spooky", "s@e"),
        )
        .await;

        (base, head)
    });

    let git_executable = find_git_executable();
    let home_dir = repo.path().join("env-home");
    std::fs::create_dir_all(&home_dir).expect("create env home");

    for custom in [false, true] {
        let mut base_env = build_isolated_git_environment(&home_dir);

        if !custom {
            for key in pathspec_keys {
                base_env.overrides.push(EnvOverride {
                    key: key.to_owned(),
                    value: Some("1".to_owned()),
                });
            }
        }

        let settings = LocalGitSettings {
            git_executable: git_executable.clone(),
            environment_variables: if custom {
                pathspec_keys
                    .iter()
                    .map(|key| ((*key).to_owned(), "1".to_owned()))
                    .collect()
            } else {
                Vec::new()
            },
            ..LocalGitSettings::default()
        };

        let polluted_runner =
            GitRunner::new_local(repo.path_str(), std::sync::Arc::clone(repo.runtime()))
                .with_base_environment(base_env)
                .with_fixed_settings(settings);

        let history = RepositoryHistory::new(polluted_runner.clone());
        let comparison = RevisionComparison::new(polluted_runner, &base, &head);

        block_on(async {
            let cancel = CancelToken::new();

            let changes = history
                .changes(&head, MergeDiffMode::FirstParent, cancel.clone())
                .await
                .unwrap();
            let case_change = changes.iter().find(|c| c.path == "case").unwrap();

            let diff = history
                .diff(
                    &head,
                    case_change,
                    MergeDiffMode::FirstParent,
                    &DiffOptions::default(),
                    DEFAULT_WARNING_KILOBYTES,
                    false,
                    cancel.clone(),
                )
                .await
                .unwrap();
            let parsed = diff.parsed_diff.unwrap();
            assert_eq!(parsed.files.len(), 1);
            assert_eq!(
                parsed.files[0].headers.first().map(String::as_str),
                Some("diff --git a/case b/case")
            );

            let comp_changes = comparison.changes(cancel.clone()).await.unwrap();
            let comp_case = comp_changes.iter().find(|c| c.path == "case").unwrap();
            let comp_diff = comparison
                .diff(
                    comp_case,
                    &DiffOptions::default(),
                    DEFAULT_WARNING_KILOBYTES,
                    false,
                    cancel,
                )
                .await
                .unwrap();
            let comp_parsed = comp_diff.parsed_diff.unwrap();
            assert_eq!(comp_parsed.files.len(), 1);
            assert_eq!(
                comp_parsed.files[0].headers.first().map(String::as_str),
                Some("diff --git a/case b/case")
            );
        });
    }
}

#[test]
fn file_pathspecs_collapse_dir_to_file_and_replace_file_with_symlink() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let history = RepositoryHistory::new(runner.clone());
    let zero = "0".repeat(40);

    block_on(async {
        let cancel = CancelToken::new();

        // 1. 目录 `node/{a.txt, b.txt}` 收缩为普通文件 `node`，各自单文件补丁均为单段补丁。
        let blob_a = hash_blob(&runner, b"alpha\n").await;
        let blob_b = hash_blob(&runner, b"beta\n").await;
        let blob_node = hash_blob(&runner, b"collapsed\n").await;

        let dir_info =
            format!("100644 blob {blob_a}\tnode/a.txt\0100644 blob {blob_b}\tnode/b.txt\0");
        update_index(&runner, dir_info.as_bytes()).await;

        let before_collapse = commit_index_with_identity(
            &runner,
            "directory entries",
            ("Spooky", "s@e"),
            ("Spooky", "s@e"),
        )
        .await;

        let collapse_info = format!(
            "0 {zero}\tnode/a.txt\0\
             0 {zero}\tnode/b.txt\0\
             100644 blob {blob_node}\tnode\0"
        );
        update_index(&runner, collapse_info.as_bytes()).await;

        let after_collapse = commit_index_with_identity(
            &runner,
            "collapse directory to file",
            ("Spooky", "s@e"),
            ("Spooky", "s@e"),
        )
        .await;

        let changes = history
            .changes(&after_collapse, MergeDiffMode::FirstParent, cancel.clone())
            .await
            .unwrap();
        assert_eq!(changes.len(), 3);

        let comparison = RevisionComparison::new(runner.clone(), &before_collapse, &after_collapse);

        for change in &changes {
            let hist_diff = history
                .diff(
                    &after_collapse,
                    change,
                    MergeDiffMode::FirstParent,
                    &DiffOptions::default(),
                    DEFAULT_WARNING_KILOBYTES,
                    false,
                    cancel.clone(),
                )
                .await
                .unwrap();

            let comp_diff = comparison
                .diff(
                    change,
                    &DiffOptions::default(),
                    DEFAULT_WARNING_KILOBYTES,
                    false,
                    cancel.clone(),
                )
                .await
                .unwrap();

            let parsed_hist = hist_diff.parsed_diff.unwrap();
            let parsed_comp = comp_diff.parsed_diff.unwrap();

            assert_eq!(parsed_hist.files.len(), 1);
            assert_eq!(parsed_comp.files.len(), 1);
            assert_eq!(
                parsed_hist.files[0].headers.first().map(String::as_str),
                Some(format!("diff --git a/{0} b/{0}", change.path).as_str())
            );
        }

        // 2. 普通文件替换为符号链接：单文件补丁包含 `100644` 删除与 `120000` 新增两段。
        #[cfg(unix)]
        {
            let target_blob = hash_blob(&runner, b"target.txt").await;
            let symlink_info = format!("120000 blob {target_blob}\tnode\0");
            update_index(&runner, symlink_info.as_bytes()).await;

            let symlink_commit = commit_index_with_identity(
                &runner,
                "replace file with symlink",
                ("Spooky", "s@e"),
                ("Spooky", "s@e"),
            )
            .await;

            let symlink_changes = history
                .changes(&symlink_commit, MergeDiffMode::FirstParent, cancel.clone())
                .await
                .unwrap();
            assert_eq!(symlink_changes.len(), 1);
            assert_eq!(symlink_changes[0].status, "T");

            let symlink_diff = history
                .diff(
                    &symlink_commit,
                    &symlink_changes[0],
                    MergeDiffMode::FirstParent,
                    &DiffOptions::default(),
                    DEFAULT_WARNING_KILOBYTES,
                    false,
                    cancel,
                )
                .await
                .unwrap();

            let parsed = symlink_diff.parsed_diff.unwrap();
            assert_eq!(parsed.files.len(), 2);

            assert!(parsed.files[0].metadata.is_deleted);
            assert_eq!(
                parsed.files[0]
                    .metadata
                    .old_modes
                    .iter()
                    .map(|mode| mode.value.as_str())
                    .collect::<Vec<_>>(),
                vec!["100644"]
            );

            assert!(parsed.files[1].metadata.is_added);
            assert_eq!(
                parsed.files[1]
                    .metadata
                    .new_mode
                    .as_ref()
                    .map(|mode| mode.value.as_str()),
                Some("120000")
            );
        }
    });
}

#[test]
fn file_views_filter_author_committer_and_hash_queries_real_repo() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let views = RepositoryFileViews::new(runner.clone());

    block_on(async {
        let cancel = CancelToken::new();

        let blob1 = hash_blob(&runner, b"one\n").await;
        update_index(
            &runner,
            format!("100644 blob {blob1}\ttarget.txt\0").as_bytes(),
        )
        .await;

        let c1 = commit_index_with_identity(
            &runner,
            "first change",
            ("Alice [old]", "alice@old.invalid"),
            ("Bob [committer]", "bob@example.invalid"),
        )
        .await;

        let blob2 = hash_blob(&runner, b"two\n").await;
        update_index(
            &runner,
            format!("100644 blob {blob2}\ttarget.txt\0").as_bytes(),
        )
        .await;

        let c2 = commit_index_with_identity(
            &runner,
            "second change",
            ("Carol", "carol@example.invalid"),
            ("Dave", "dave@example.invalid"),
        )
        .await;

        // `Author` 按字面忽略大小写匹配，正则元字符 `[` 不被当作字符类。
        let author_filter = FileHistoryFilter::new(FileHistoryFilterScope::Author, "alice [OLD]");
        assert_eq!(
            views
                .count("target.txt", &c2, &author_filter, cancel.clone())
                .await
                .unwrap(),
            1
        );

        let author_page = views
            .page("target.txt", &c2, &author_filter, 0, 10, cancel.clone())
            .await
            .unwrap();
        assert_eq!(author_page.commits.len(), 1);
        assert_eq!(author_page.commits[0].id, c1);

        // `Committer` 同样在真实仓库下同时验证 `count` 与 `page`。
        let committer_filter =
            FileHistoryFilter::new(FileHistoryFilterScope::Committer, "bob@example");
        assert_eq!(
            views
                .count("target.txt", &c2, &committer_filter, cancel.clone())
                .await
                .unwrap(),
            1
        );

        let committer_page = views
            .page("target.txt", &c2, &committer_filter, 0, 10, cancel.clone())
            .await
            .unwrap();
        assert_eq!(committer_page.commits.len(), 1);
        assert_eq!(committer_page.commits[0].id, c1);

        // `Hash` 筛选以目标版本为起点，配合 `count` 与 `page` 限定历史起点。
        let hash_filter = FileHistoryFilter::new(FileHistoryFilterScope::Hash, &c1);
        assert_eq!(
            views
                .count("target.txt", &c1, &hash_filter, cancel.clone())
                .await
                .unwrap(),
            1
        );

        let hash_page = views
            .page("target.txt", &c1, &hash_filter, 0, 10, cancel)
            .await
            .unwrap();
        assert_eq!(hash_page.commits.len(), 1);
        assert_eq!(hash_page.commits[0].id, c1);
    });
}
