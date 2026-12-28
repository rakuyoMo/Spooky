//! `external_tools` 模块跨平台单元测试：私有文件缓存、外部比较、合并工具与编辑器副本。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::files::strip_windows_verbatim_prefix;
use crate::git::test_support::TempGitRepo;
use crate::git::{GitExecutionOptions, GitRunner};
use crate::runtime::CancelToken;
use crate::working_copy::{StatusEntryKind, load_status};

use super::{
    ComparedFile, ExternalToolFiles, ExternalToolServiceError, FileVersion, RepositoryFileCache,
    apply_merge_result, join_repo_path, join_repo_path_for_platform, marked_filename,
    prepare_merge, safe_filename,
};

/// 生成唯一缓存测试根目录的全局自增计数器。
static TEMP_EXT_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 自动清理的缓存根目录测试夹具。
struct TempCacheBase {
    /// 规范化后的缓存父目录绝对路径。
    root: PathBuf,
}

impl TempCacheBase {
    /// 创建独立临时缓存父目录。
    fn new(prefix: &str) -> Self {
        let seq = TEMP_EXT_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw =
            std::env::temp_dir().join(format!("spooky-{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&raw);
        std::fs::create_dir_all(&raw).expect("create temp cache base");

        let canonical = std::fs::canonicalize(&raw).unwrap_or(raw);
        let root = strip_windows_verbatim_prefix(&canonical);

        Self { root }
    }

    /// 返回目录路径副本。
    fn path_buf(&self) -> PathBuf {
        self.root.clone()
    }
}

impl Drop for TempCacheBase {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 读取文本文件的 UTF-8 内容。
fn read_text(path: &Path) -> String {
    String::from_utf8(std::fs::read(path).expect("read test file")).expect("valid utf8")
}

/// 在临时仓库提交一组文件改动（`None` 表示删除）并返回新 `HEAD` 哈希。
async fn commit_changes(
    repo: &TempGitRepo,
    changes: &[(&str, Option<&str>)],
    message: &str,
) -> String {
    for (rel, content) in changes {
        if let Some(text) = content {
            repo.write_file(rel, text.as_bytes());
        } else {
            std::fs::remove_file(repo.path().join(rel)).expect("remove file");
        }
    }

    repo.commit_all(message);

    let head = repo
        .runner()
        .run(
            &["rev-parse".to_owned(), "HEAD".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("rev-parse HEAD");

    String::from_utf8_lossy(&head).trim().to_owned()
}

/// 在两个分叉分支上写入相同初始内容与各自修改，准备三方合并冲突现场。
async fn prepare_diverged_branches(
    repo: &TempGitRepo,
    both_modified: &[&str],
    deleted_on_side: &str,
) {
    let mut base_changes: Vec<(&str, Option<&str>)> = both_modified
        .iter()
        .map(|path| (*path, Some("base\n")))
        .collect();
    base_changes.push((deleted_on_side, Some("base\n")));
    commit_changes(repo, &base_changes, "base").await;

    let runner = repo.runner();
    runner
        .run(
            &[
                "checkout".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "side".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("checkout side");

    let mut side_changes: Vec<(&str, Option<&str>)> = both_modified
        .iter()
        .map(|path| (*path, Some("theirs\n")))
        .collect();
    side_changes.push((deleted_on_side, None));
    commit_changes(repo, &side_changes, "theirs").await;

    runner
        .run(
            &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("checkout main");

    let mut main_changes: Vec<(&str, Option<&str>)> = both_modified
        .iter()
        .map(|path| (*path, Some("ours\n")))
        .collect();
    main_changes.push((deleted_on_side, Some("ours\n")));
    commit_changes(repo, &main_changes, "ours").await;
}

/// 按仓库内相对路径查找工作区状态条目。
async fn status_entry(runner: &GitRunner, path: &str) -> crate::working_copy::StatusEntry {
    let snapshot = load_status(runner, true, CancelToken::new())
        .await
        .expect("query status");

    snapshot
        .entries
        .into_iter()
        .find(|entry| entry.path == path)
        .expect("target status entry exists")
}

#[tokio::test]
async fn repository_file_cache_manages_isolation_permissions_cleanup_and_working_tree_paths() {
    assert_eq!(safe_filename("src/lib.rs"), "lib.rs");
    assert_eq!(safe_filename("dir/"), "dir");
    assert_eq!(safe_filename(""), "file");
    assert_eq!(safe_filename("/"), "file");
    assert_eq!(safe_filename("a/."), "file");
    assert_eq!(safe_filename("a/.."), "file");
    assert_eq!(
        join_repo_path("/srv/repo", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );
    assert_eq!(
        join_repo_path("/srv/repo/", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );

    let repo = TempGitRepo::new();
    let cache_base = TempCacheBase::new("ext-cache");
    let cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());

    assert_eq!(cache.base_directory(), cache_base.path_buf().as_path());

    let first = cache
        .store(b"one", "目录/图 片 [1].png")
        .expect("store first");
    let second = cache.store(b"two", "图 片 [1].png").expect("store second");

    assert_eq!(
        first.file_name().and_then(|name| name.to_str()),
        Some("图 片 [1].png")
    );
    assert_ne!(first, second);
    assert_eq!(std::fs::read(&first).unwrap(), b"one");
    assert_eq!(std::fs::read(&second).unwrap(), b"two");

    let slot_dir = first.parent().expect("slot dir");
    let root_dir = slot_dir.parent().expect("root dir");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        for dir in [root_dir, slot_dir] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
    }

    cache.remove_all();
    assert!(!root_dir.exists());

    // 清理后按需重建，且 `".."` 路径段安全回退为 `"file"`。
    let rebuilt = cache.store(b"three", "..").expect("rebuild store");
    assert_eq!(
        rebuilt.file_name().and_then(|name| name.to_str()),
        Some("file")
    );
    assert_eq!(std::fs::read(&rebuilt).unwrap(), b"three");
    cache.remove_all();

    // 本机仓库工作区文件直接返回原路径，不触发缓存目录创建。
    let rel = "子 目录/文件 [1].txt";
    repo.write_file(rel, b"content");

    let working_path = cache
        .working_tree_file(rel, CancelToken::new())
        .await
        .expect("local working tree file");

    let expected = std::fs::canonicalize(repo.path().join(rel)).expect("canonical worktree file");
    let actual = std::fs::canonicalize(&working_path).expect("canonical actual file");
    assert_eq!(actual, expected);
    assert!(cache_base.path_buf().read_dir().unwrap().next().is_none());
}

#[tokio::test]
async fn external_tool_files_covers_unborn_head_all_versions_missing_and_directory_comparison() {
    assert_eq!(safe_filename("src/lib.rs"), "lib.rs");
    assert_eq!(safe_filename("dir/"), "dir");
    assert_eq!(safe_filename(""), "file");
    assert_eq!(safe_filename("/"), "file");
    assert_eq!(safe_filename("a/."), "file");
    assert_eq!(safe_filename("a/.."), "file");
    assert_eq!(
        join_repo_path("/srv/repo", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );
    assert_eq!(
        join_repo_path("/srv/repo/", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );

    let repo = TempGitRepo::new();
    let cache_base = TempCacheBase::new("ext-files");

    // 1. 未出生 HEAD 时 `.Head` 与 `.Index` 均返回空文件而非失败。
    repo.write_file("a.txt", b"new\n");

    let unborn_cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());
    let unborn_tools = ExternalToolFiles::new(&unborn_cache);

    let unborn_head = unborn_tools
        .file("a.txt", &FileVersion::Head, CancelToken::new())
        .await
        .expect("unborn head file");
    let unborn_index = unborn_tools
        .file("a.txt", &FileVersion::Index, CancelToken::new())
        .await
        .expect("unborn index file");

    assert!(std::fs::read(&unborn_head).unwrap().is_empty());
    assert!(std::fs::read(&unborn_index).unwrap().is_empty());
    unborn_cache.remove_all();

    // 2. 覆盖 Commit / Head / Index / WorkingTree / Blob(Some) / Blob(None) 全部版本变体。
    let rel = "目 录/文件 '[1]'.txt";
    let first_commit = commit_changes(&repo, &[(rel, Some("first\n"))], "first").await;
    commit_changes(&repo, &[(rel, Some("second\n"))], "second").await;

    repo.write_file(rel, b"staged\n");
    repo.runner()
        .run(
            &["add".to_owned(), "--".to_owned(), rel.to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("stage file");
    repo.write_file(rel, b"working\n");

    let blob_id_bytes = repo
        .runner()
        .run(
            &["rev-parse".to_owned(), format!("{first_commit}:{rel}")],
            None,
            CancelToken::new(),
        )
        .await
        .expect("resolve blob id");
    let blob_id = String::from_utf8_lossy(&blob_id_bytes).trim().to_owned();

    let cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());
    let tools = ExternalToolFiles::new(&cache);

    assert_eq!(
        read_text(
            &tools
                .file(rel, &FileVersion::Commit(first_commit), CancelToken::new())
                .await
                .unwrap()
        ),
        "first\n"
    );
    assert_eq!(
        read_text(
            &tools
                .file(rel, &FileVersion::Head, CancelToken::new())
                .await
                .unwrap()
        ),
        "second\n"
    );
    assert_eq!(
        read_text(
            &tools
                .file(rel, &FileVersion::Index, CancelToken::new())
                .await
                .unwrap()
        ),
        "staged\n"
    );
    assert_eq!(
        read_text(
            &tools
                .file(
                    rel,
                    &FileVersion::Blob(Some(blob_id.clone())),
                    CancelToken::new()
                )
                .await
                .unwrap()
        ),
        "first\n"
    );

    let working_file = tools
        .file(rel, &FileVersion::WorkingTree, CancelToken::new())
        .await
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(&working_file).unwrap(),
        std::fs::canonicalize(repo.path().join(rel)).unwrap()
    );

    // 缺失文件与空 Blob 返回同名空文件。
    let missing = tools
        .file("新文件.txt", &FileVersion::Head, CancelToken::new())
        .await
        .unwrap();
    assert_eq!(
        missing.file_name().and_then(|name| name.to_str()),
        Some("新文件.txt")
    );
    assert!(std::fs::read(&missing).unwrap().is_empty());

    let empty_blob = tools
        .file(rel, &FileVersion::Blob(None), CancelToken::new())
        .await
        .unwrap();
    assert!(std::fs::read(&empty_blob).unwrap().is_empty());

    // 3. 目录对比：包含重命名、新增、删除与越界路径段过滤。
    let parent = commit_changes(
        &repo,
        &[("a/old.txt", Some("same\n")), ("gone.txt", Some("gone\n"))],
        "parent",
    )
    .await;

    repo.runner()
        .run(
            &[
                "mv".to_owned(),
                "a/old.txt".to_owned(),
                "a/new.txt".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("git mv");

    let child = commit_changes(
        &repo,
        &[("gone.txt", None), ("b/added.txt", Some("added\n"))],
        "child",
    )
    .await;

    let (left, right) = tools
        .directories(
            &[
                ComparedFile::new("a/new.txt", Some("a/old.txt".to_owned())),
                ComparedFile::new("gone.txt", None),
                ComparedFile::new("b/added.txt", None),
            ],
            &FileVersion::Commit(parent.clone()),
            &parent[..7],
            &FileVersion::Commit(child.clone()),
            &child[..7],
            CancelToken::new(),
        )
        .await
        .expect("directory comparison");

    assert_eq!(
        left.file_name().and_then(|name| name.to_str()),
        Some(&parent[..7])
    );
    assert_eq!(read_text(&left.join("a/old.txt")), "same\n");
    assert_eq!(read_text(&left.join("gone.txt")), "gone\n");
    assert!(!left.join("b/added.txt").exists());

    assert_eq!(read_text(&right.join("a/new.txt")), "same\n");
    assert_eq!(read_text(&right.join("b/added.txt")), "added\n");
    assert!(!right.join("gone.txt").exists());

    // 越界路径段在写入目录对比副本时被安全过滤，绝不逃出对比根目录。
    let (sanitized_left, sanitized_right) = tools
        .directories(
            &[
                ComparedFile::new("../escape/sub/a.txt", None),
                ComparedFile::new("./../..", None),
            ],
            &FileVersion::Blob(Some(blob_id)),
            "L",
            &FileVersion::Blob(None),
            "R",
            CancelToken::new(),
        )
        .await
        .expect("sanitized directory comparison");

    assert_eq!(
        read_text(&sanitized_left.join("escape/sub/a.txt")),
        "first\n"
    );
    assert!(!sanitized_left.parent().unwrap().join("escape").exists());
    assert!(sanitized_right.read_dir().unwrap().next().is_none());

    cache.remove_all();
}

#[tokio::test]
async fn merge_tool_files_and_apply_merge_result_handle_conflicts_backups_and_overwrites() {
    assert_eq!(marked_filename("dir/a.tar.gz", "LOCAL"), "a.tar.LOCAL.gz");
    assert_eq!(marked_filename("Makefile", "BASE"), "Makefile.BASE");
    assert_eq!(marked_filename(".gitignore", "REMOTE"), ".gitignore.REMOTE");
    assert_eq!(marked_filename(".env.local", "LOCAL"), ".env.LOCAL.local");

    assert_eq!(safe_filename("src/lib.rs"), "lib.rs");
    assert_eq!(safe_filename("dir/"), "dir");
    assert_eq!(safe_filename(""), "file");
    assert_eq!(safe_filename("/"), "file");
    assert_eq!(safe_filename("a/."), "file");
    assert_eq!(safe_filename("a/.."), "file");
    assert_eq!(
        join_repo_path("/srv/repo", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );
    assert_eq!(
        join_repo_path("/srv/repo/", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );

    let repo = TempGitRepo::new();
    let cache_base = TempCacheBase::new("ext-merge");

    prepare_diverged_branches(
        &repo,
        &["src/冲突 [1].swift", "file.txt", "other.txt"],
        "gone.txt",
    )
    .await;

    let merge_options = GitExecutionOptions {
        accepted_exit_codes: vec![1],
        ..GitExecutionOptions::default()
    };
    repo.runner()
        .execute(
            &[
                "merge".to_owned(),
                "--no-edit".to_owned(),
                "side".to_owned(),
            ],
            None,
            &merge_options,
            None,
            CancelToken::new(),
        )
        .await
        .expect("run conflicting merge");

    let cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());

    // 1. 验证四文件与结果判定（未改返回 `None`，仅改 mtime 返回 `Some`，改内容返回 `Some`）。
    let conflict_entry = status_entry(&repo.runner(), "src/冲突 [1].swift").await;
    let prepared = prepare_merge(
        &cache,
        &conflict_entry.path,
        conflict_entry.conflict.as_ref(),
        CancelToken::new(),
    )
    .await
    .expect("prepare merge files");

    assert!(prepared.has_base);
    assert_eq!(
        prepared.base.file_name().and_then(|name| name.to_str()),
        Some("冲突 [1].BASE.swift")
    );
    assert_eq!(
        prepared.local.file_name().and_then(|name| name.to_str()),
        Some("冲突 [1].LOCAL.swift")
    );
    assert_eq!(
        prepared.remote.file_name().and_then(|name| name.to_str()),
        Some("冲突 [1].REMOTE.swift")
    );
    assert_eq!(
        prepared.merged.file_name().and_then(|name| name.to_str()),
        Some("冲突 [1].swift")
    );
    assert_eq!(read_text(&prepared.base), "base\n");
    assert_eq!(read_text(&prepared.local), "ours\n");
    assert_eq!(read_text(&prepared.remote), "theirs\n");
    assert!(read_text(&prepared.merged).contains("<<<<<<<"));
    assert_eq!(prepared.result().expect("unchanged result"), None);

    // 仅将 mtime 推后 5 秒（零 sleep），即使内容相同也判定产生了结果（Windows 需写权限才允许改 mtime）。
    let merged_file = std::fs::OpenOptions::new()
        .write(true)
        .open(&prepared.merged)
        .expect("open merged");
    merged_file
        .set_modified(SystemTime::now() + Duration::from_secs(5))
        .expect("set future mtime");
    drop(merged_file);
    assert_eq!(
        prepared.result().expect("mtime result"),
        Some(std::fs::read(&prepared.merged).unwrap())
    );

    std::fs::write(&prepared.merged, b"merged\n").expect("write resolved content");
    assert_eq!(
        prepared.result().expect("content result"),
        Some(b"merged\n".to_vec())
    );

    // 2. 写回前校验外部修改触发 `FileChanged`，恢复后写回并生成 `.orig` 备份且解除冲突。
    let file_entry = status_entry(&repo.runner(), "file.txt").await;
    let file_merge = prepare_merge(
        &cache,
        &file_entry.path,
        file_entry.conflict.as_ref(),
        CancelToken::new(),
    )
    .await
    .expect("prepare file.txt merge");
    let marked_bytes = std::fs::read(repo.path().join("file.txt")).expect("read marked file.txt");

    repo.write_file("file.txt", b"edited elsewhere\n");

    let changed_err = apply_merge_result(
        &repo.runner(),
        b"merged\n",
        &file_merge,
        true,
        false,
        CancelToken::new(),
    )
    .await
    .expect_err("external edit must be rejected");
    assert_eq!(changed_err, ExternalToolServiceError::FileChanged);
    assert_eq!(
        read_text(&repo.path().join("file.txt")),
        "edited elsewhere\n"
    );
    assert_eq!(
        status_entry(&repo.runner(), "file.txt").await.kind,
        StatusEntryKind::Conflicted
    );

    repo.write_file("file.txt", &marked_bytes);
    apply_merge_result(
        &repo.runner(),
        b"merged\n",
        &file_merge,
        true,
        false,
        CancelToken::new(),
    )
    .await
    .expect("apply merge result with backup");

    assert_eq!(read_text(&repo.path().join("file.txt")), "merged\n");
    assert_eq!(
        std::fs::read(repo.path().join("file.txt.orig")).unwrap(),
        marked_bytes
    );

    let resolved_entry = status_entry(&repo.runner(), "file.txt").await;
    assert_ne!(resolved_entry.kind, StatusEntryKind::Conflicted);

    // 3. `overwrite: true` 允许覆盖外部改动，且 `keep_backup: false` 不留 `.orig`。
    let other_entry = status_entry(&repo.runner(), "other.txt").await;
    let other_merge = prepare_merge(
        &cache,
        &other_entry.path,
        other_entry.conflict.as_ref(),
        CancelToken::new(),
    )
    .await
    .expect("prepare other.txt merge");

    repo.write_file("other.txt", b"edited elsewhere\n");
    apply_merge_result(
        &repo.runner(),
        b"merged\n",
        &other_merge,
        false,
        true,
        CancelToken::new(),
    )
    .await
    .expect("force overwrite merge result");

    assert_eq!(read_text(&repo.path().join("other.txt")), "merged\n");
    assert!(!repo.path().join("other.txt.orig").exists());

    // 4. 删除与修改的冲突不可合并，报 `VersionUnavailable`。
    let gone_entry = status_entry(&repo.runner(), "gone.txt").await;
    let unavailable = prepare_merge(
        &cache,
        &gone_entry.path,
        gone_entry.conflict.as_ref(),
        CancelToken::new(),
    )
    .await
    .expect_err("delete/modify conflict must fail");
    assert_eq!(unavailable, ExternalToolServiceError::VersionUnavailable);

    cache.remove_all();
}

#[tokio::test]
async fn editing_copy_handles_write_back_external_changes_overwrite_missing_and_cleanup() {
    assert_eq!(safe_filename("src/lib.rs"), "lib.rs");
    assert_eq!(safe_filename("dir/"), "dir");
    assert_eq!(safe_filename(""), "file");
    assert_eq!(safe_filename("/"), "file");
    assert_eq!(safe_filename("a/."), "file");
    assert_eq!(safe_filename("a/.."), "file");
    assert_eq!(
        join_repo_path("/srv/repo", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );
    assert_eq!(
        join_repo_path("/srv/repo/", "src/main.rs", true).expect("join_repo_path"),
        "/srv/repo/src/main.rs"
    );

    let repo = TempGitRepo::new();
    let cache_base = TempCacheBase::new("ext-editing");
    let cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());

    repo.write_file(".gitignore", b"*.o\n");

    let copy = cache
        .editing_copy(".gitignore", CancelToken::new())
        .await
        .expect("create editing copy");

    assert_eq!(
        copy.file.file_name().and_then(|name| name.to_str()),
        Some(".gitignore")
    );
    assert_eq!(Path::new(&copy.path), repo.path().join(".gitignore"));

    // 未改动时不写回原文件。
    assert!(
        !cache
            .write_back(&copy, false, CancelToken::new())
            .await
            .expect("unchanged write_back")
    );

    // 改动副本且原文件未动时写回成功。
    std::fs::write(&copy.file, b"*.o\n*.a\n").expect("edit copy");
    assert!(
        cache
            .write_back(&copy, false, CancelToken::new())
            .await
            .expect("changed write_back")
    );
    assert_eq!(read_text(&repo.path().join(".gitignore")), "*.o\n*.a\n");

    // 原文件在别处被改：拒绝覆盖并保留外部修改。
    repo.write_file(".gitignore", b"changed elsewhere\n");
    std::fs::write(&copy.file, b"*.o\n*.a\n*.so\n").expect("edit copy again");

    let err = cache
        .write_back(&copy, false, CancelToken::new())
        .await
        .expect_err("external edit must return FileChanged");
    assert_eq!(err, ExternalToolServiceError::FileChanged);
    assert_eq!(
        read_text(&repo.path().join(".gitignore")),
        "changed elsewhere\n"
    );

    // 确认覆盖后写回并更新内部基准内容；紧接着再次写回未再修改副本时返回 `false`。
    assert!(
        cache
            .write_back(&copy, true, CancelToken::new())
            .await
            .expect("force overwrite write_back")
    );
    assert_eq!(
        read_text(&repo.path().join(".gitignore")),
        "*.o\n*.a\n*.so\n"
    );
    assert!(
        !cache
            .write_back(&copy, false, CancelToken::new())
            .await
            .expect("post-overwrite unchanged write_back")
    );

    // 缺失文件打开副本时报错 `FileNotFound`。
    let missing_err = cache
        .editing_copy("does-not-exist.txt", CancelToken::new())
        .await
        .expect_err("missing file must fail");
    assert!(matches!(
        missing_err,
        ExternalToolServiceError::FileNotFound { .. }
    ));

    // `remove_all` 删掉副本。
    cache.remove_all();
    assert!(!copy.file.exists());
}

#[tokio::test]
async fn external_tools_rejects_parent_traversal_escaping_repository_root() {
    let repo = TempGitRepo::new();
    let outside_secret = repo
        .path()
        .parent()
        .expect("repo temp dir has parent")
        .join(format!("spooky-outside-secret-{}.txt", std::process::id()));
    std::fs::write(&outside_secret, b"TOP_SECRET").expect("write outside sentinel");

    let relative_escape = format!(
        "../{}",
        outside_secret
            .file_name()
            .expect("outside file name")
            .to_string_lossy()
    );

    let cache_base = TempCacheBase::new("ext-traversal-cache");
    let cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());
    let tools = ExternalToolFiles::new(&cache);

    let wt_res = cache
        .working_tree_file(&relative_escape, CancelToken::new())
        .await;
    let edit_res = cache
        .editing_copy(&relative_escape, CancelToken::new())
        .await;
    let file_res = tools
        .file(
            &relative_escape,
            &FileVersion::WorkingTree,
            CancelToken::new(),
        )
        .await;

    let _ = std::fs::remove_file(&outside_secret);
    cache.remove_all();

    assert!(
        wt_res.is_err(),
        "working_tree_file must reject '../' path escaping repository root, got: {wt_res:?}"
    );
    assert!(
        edit_res.is_err(),
        "editing_copy must reject '../' path escaping repository root, got: {edit_res:?}"
    );
    assert!(
        file_res.is_err(),
        "ExternalToolFiles::file must reject '../' path escaping repository root, got: {file_res:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn apply_merge_result_preserves_literal_backslash_path_without_touching_slash_sibling() {
    let repo = TempGitRepo::new();
    let cache_base = TempCacheBase::new("ext-merge-backslash");

    let backslash_path = r"src\note.txt";
    let slash_path = "src/note.txt";
    let slash_original = "untouched-slash\n";

    // 在初始提交同时跟踪含字面反斜线的文件与同名子目录文件。
    commit_changes(
        &repo,
        &[
            (backslash_path, Some("base-backslash\n")),
            (slash_path, Some(slash_original)),
        ],
        "base",
    )
    .await;

    // 在 `side` 分支仅修改含反斜线文件，保持 `src/note.txt` 原样。
    repo.runner()
        .run(
            &[
                "checkout".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "side".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("checkout side");
    commit_changes(
        &repo,
        &[(backslash_path, Some("theirs-backslash\n"))],
        "theirs",
    )
    .await;

    // 切回 `main` 分支对同一反斜线文件写入冲突改动。
    repo.runner()
        .run(
            &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("checkout main");
    commit_changes(&repo, &[(backslash_path, Some("ours-backslash\n"))], "ours").await;

    // 触发三方合并冲突，仅 `src\note.txt` 停在冲突态。
    let merge_options = GitExecutionOptions {
        accepted_exit_codes: vec![1],
        ..GitExecutionOptions::default()
    };
    repo.runner()
        .execute(
            &[
                "merge".to_owned(),
                "--no-edit".to_owned(),
                "side".to_owned(),
            ],
            None,
            &merge_options,
            None,
            CancelToken::new(),
        )
        .await
        .expect("run conflicting merge");

    let cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());
    let conflict_entry = status_entry(&repo.runner(), backslash_path).await;
    assert_eq!(conflict_entry.kind, StatusEntryKind::Conflicted);

    let prepared = prepare_merge(
        &cache,
        &conflict_entry.path,
        conflict_entry.conflict.as_ref(),
        CancelToken::new(),
    )
    .await
    .expect("prepare merge for literal backslash path");

    let resolved_bytes = b"resolved backslash\n";
    apply_merge_result(
        &repo.runner(),
        resolved_bytes,
        &prepared,
        false,
        false,
        CancelToken::new(),
    )
    .await
    .expect("apply merge result for literal backslash path");

    // `src/note.txt` 的工作区内容与 Git 索引 stage 0 必须保持原样。
    assert_eq!(
        std::fs::read(repo.path().join(slash_path)).expect("read slash worktree file"),
        slash_original.as_bytes(),
        "sibling src/note.txt in working tree must remain untouched"
    );

    let slash_index_blob = repo
        .runner()
        .run(
            &[
                "cat-file".to_owned(),
                "blob".to_owned(),
                format!(":0:{slash_path}"),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("read slash index blob");
    assert_eq!(
        slash_index_blob,
        slash_original.as_bytes(),
        "sibling src/note.txt in git index must remain untouched"
    );

    let slash_ls_files = repo
        .runner()
        .run(
            &[
                "ls-files".to_owned(),
                "-s".to_owned(),
                "--".to_owned(),
                slash_path.to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("ls-files slash path");
    let slash_ls_text = String::from_utf8_lossy(&slash_ls_files);
    assert!(
        slash_ls_text.contains(" 0\t"),
        "sibling src/note.txt must stay at stage 0, got: {slash_ls_text}"
    );

    // `src\note.txt` 的工作区内容与索引 stage 0 必须逐字节等于合并结果且不含冲突标记。
    let backslash_worktree =
        std::fs::read(repo.path().join(backslash_path)).expect("read backslash worktree file");
    assert!(
        !String::from_utf8_lossy(&backslash_worktree).contains("<<<<<<<"),
        "resolved backslash file must not retain conflict markers"
    );
    assert_eq!(
        backslash_worktree, resolved_bytes,
        "literal backslash file in working tree must equal resolved merge bytes"
    );

    let backslash_index_blob = repo
        .runner()
        .run(
            &[
                "cat-file".to_owned(),
                "blob".to_owned(),
                format!(":0:{backslash_path}"),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("read backslash index stage 0 blob");
    assert_eq!(
        backslash_index_blob, resolved_bytes,
        "literal backslash file in git index stage 0 must equal resolved merge bytes"
    );

    cache.remove_all();
}

#[test]
fn join_repo_path_for_platform_enforces_posix_and_windows_boundaries() {
    // POSIX 本机与远端（含 Windows 客户端连接 POSIX 远端）保留字面反斜线与冒号，仅按 `/` 分段。
    for (root, is_remote, local_is_windows) in [
        ("/srv/repo", false, false),
        ("/srv/repo/", false, false),
        ("/srv/repo", true, false),
        ("/srv/repo", true, true),
    ] {
        assert_eq!(
            join_repo_path_for_platform(root, r"src\note.txt", is_remote, local_is_windows)
                .expect("posix literal backslash"),
            r"/srv/repo/src\note.txt"
        );
        assert_eq!(
            join_repo_path_for_platform(root, r"\note.txt", is_remote, local_is_windows)
                .expect("posix leading backslash"),
            r"/srv/repo/\note.txt"
        );
        assert_eq!(
            join_repo_path_for_platform(root, "dir/a:b.txt", is_remote, local_is_windows)
                .expect("posix colon filename"),
            "/srv/repo/dir/a:b.txt"
        );
        assert_eq!(
            join_repo_path_for_platform(root, "C:note.txt", is_remote, local_is_windows)
                .expect("posix drive-like filename"),
            "/srv/repo/C:note.txt"
        );
        assert_eq!(
            join_repo_path_for_platform(root, r"..\literal", is_remote, local_is_windows)
                .expect("posix backslash dotdot literal"),
            r"/srv/repo/..\literal"
        );

        // 拒绝空路径、NUL、绝对路径、独立 `..` 以及归一化后无有效分量的路径。
        for invalid in ["", ".", "./.", "/etc/passwd", "../secret", "a/../b", "a\0b"] {
            assert_eq!(
                join_repo_path_for_platform(root, invalid, is_remote, local_is_windows),
                Err(ExternalToolServiceError::InvalidQuery),
                "posix must reject invalid path: {invalid:?}"
            );
        }
    }

    // Windows 本机按 `/` 与 `\` 双分隔符切分，并拒绝根前缀、盘符前缀与任一分隔符切出的 `..`。
    assert_eq!(
        join_repo_path_for_platform(r"C:\repo", "src/sub/note.txt", false, true)
            .expect("windows forward slash"),
        r"C:\repo\src\sub\note.txt"
    );
    assert_eq!(
        join_repo_path_for_platform(r"C:\repo\", r"src\sub\note.txt", false, true)
            .expect("windows backslash"),
        r"C:\repo\src\sub\note.txt"
    );

    for invalid in [
        "",
        ".",
        "./.",
        "/abs",
        r"\abs",
        "C:note.txt",
        r"C:\abs",
        "../secret",
        r"..\secret",
        r"a\..\b",
        "a\0b",
    ] {
        assert_eq!(
            join_repo_path_for_platform(r"C:\repo", invalid, false, true),
            Err(ExternalToolServiceError::InvalidQuery),
            "windows local must reject invalid path: {invalid:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn external_tools_backup_file_changed_and_swapped_conflict_keep_backslash_and_slash_isolated()
{
    let repo = TempGitRepo::new();
    let cache_base = TempCacheBase::new("ext-merge-swap-backup");

    let backslash_path = r"src\note.txt";
    let slash_path = "src/note.txt";
    let backslash_original = "untouched-backslash\n";

    // 同时跟踪 `src\note.txt` 与 `src/note.txt`，先核对外部工具各入口指向各自的真实路径。
    commit_changes(
        &repo,
        &[
            (backslash_path, Some(backslash_original)),
            (slash_path, Some("base-slash\n")),
        ],
        "base",
    )
    .await;

    let cache = RepositoryFileCache::new(repo.runner(), cache_base.path_buf());
    let tools = ExternalToolFiles::new(&cache);

    let wt_backslash = cache
        .working_tree_file(backslash_path, CancelToken::new())
        .await
        .expect("working tree file for literal backslash");
    assert_eq!(wt_backslash, repo.path().join(backslash_path));

    let tool_backslash = tools
        .file(
            backslash_path,
            &FileVersion::WorkingTree,
            CancelToken::new(),
        )
        .await
        .expect("external tool working tree file for literal backslash");
    assert_eq!(tool_backslash, repo.path().join(backslash_path));

    let editing_copy = cache
        .editing_copy(backslash_path, CancelToken::new())
        .await
        .expect("editing copy for literal backslash");
    assert_eq!(
        PathBuf::from(&editing_copy.path),
        repo.path().join(backslash_path)
    );
    assert_eq!(editing_copy.base_content(), backslash_original.as_bytes());

    // 交换冲突目标：仅让 `src/note.txt` 发生冲突，`src\note.txt` 保持原样。
    repo.runner()
        .run(
            &[
                "checkout".to_owned(),
                "-q".to_owned(),
                "-b".to_owned(),
                "side".to_owned(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("checkout side");
    commit_changes(&repo, &[(slash_path, Some("theirs-slash\n"))], "theirs").await;

    repo.runner()
        .run(
            &["checkout".to_owned(), "-q".to_owned(), "main".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("checkout main");
    commit_changes(&repo, &[(slash_path, Some("ours-slash\n"))], "ours").await;

    let merge_options = GitExecutionOptions {
        accepted_exit_codes: vec![1],
        ..GitExecutionOptions::default()
    };
    repo.runner()
        .execute(
            &[
                "merge".to_owned(),
                "--no-edit".to_owned(),
                "side".to_owned(),
            ],
            None,
            &merge_options,
            None,
            CancelToken::new(),
        )
        .await
        .expect("run conflicting merge on slash path");

    let conflict_entry = status_entry(&repo.runner(), slash_path).await;
    assert_eq!(conflict_entry.kind, StatusEntryKind::Conflicted);

    let prepared = prepare_merge(
        &cache,
        &conflict_entry.path,
        conflict_entry.conflict.as_ref(),
        CancelToken::new(),
    )
    .await
    .expect("prepare merge for slash path");
    let conflict_worktree_before =
        std::fs::read(repo.path().join(slash_path)).expect("read conflict worktree");

    // 准备后在外部修改原工作区文件且 `overwrite = false`：必须报 `FileChanged` 且不覆盖、不暂存。
    let external_edit = b"edited-externally\n";
    std::fs::write(repo.path().join(slash_path), external_edit).expect("external edit");

    let changed_err = apply_merge_result(
        &repo.runner(),
        b"should-not-write\n",
        &prepared,
        true,
        false,
        CancelToken::new(),
    )
    .await
    .expect_err("external edit must be rejected when overwrite is false");
    assert_eq!(changed_err, ExternalToolServiceError::FileChanged);
    assert_eq!(
        std::fs::read(repo.path().join(slash_path)).expect("read after FileChanged"),
        external_edit
    );
    assert_eq!(
        status_entry(&repo.runner(), slash_path).await.kind,
        StatusEntryKind::Conflicted
    );
    assert!(!repo.path().join(format!("{slash_path}.orig")).exists());

    // 恢复冲突原内容后开启 `keep_backup = true` 应用合并结果，核对 `.orig` 精确派生自冲突路径。
    std::fs::write(repo.path().join(slash_path), &conflict_worktree_before)
        .expect("restore conflict worktree");

    let resolved_bytes = b"resolved slash\n";
    apply_merge_result(
        &repo.runner(),
        resolved_bytes,
        &prepared,
        true,
        false,
        CancelToken::new(),
    )
    .await
    .expect("apply merge result with backup");

    assert_eq!(
        std::fs::read(repo.path().join(slash_path)).expect("read resolved slash"),
        resolved_bytes
    );
    assert_eq!(
        std::fs::read(repo.path().join(format!("{slash_path}.orig"))).expect("read slash backup"),
        conflict_worktree_before
    );
    assert!(
        !repo.path().join(format!("{backslash_path}.orig")).exists(),
        "backslash sibling must not receive backup file"
    );
    assert_eq!(
        std::fs::read(repo.path().join(backslash_path)).expect("read untouched backslash"),
        backslash_original.as_bytes()
    );

    cache.remove_all();
}
