//! 版本导出、归档、安全 tar 解包、原子替换与补丁生成的单元测试。

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tar::{Archive, Builder, EntryType, Header};

use crate::files::strip_windows_verbatim_prefix;
use crate::git::test_support::{TempGitRepo, build_isolated_git_environment, find_git_executable};
use crate::git::{
    COMMON_REMOVED_GIT_ENV_VARS, FIXED_GIT_ENV_VARS, GitCommandResult, GitError, GitErrorKind,
    GitExecutionError, GitRunner, GitRuntime, LocalGitSettings, global_git_options,
    is_git_read_only,
};
#[cfg(unix)]
use crate::process::EnvOverride;
use crate::process::ProcessEnvironment;
use crate::runtime::CancelToken;
use crate::ssh::{SshError, SshErrorKind};

#[cfg(unix)]
use super::move_or_replace;
use super::replace::two_step_replace;
use super::{
    ArchiveFormat, COVER_LETTER_NAME, ExportError, RevisionExport, existing_items,
    extract_tar_safely, patch_name,
};

/// 导出测试专用临时根目录自增计数器。
static EXPORT_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 自动清理的导出测试输出目录，析构时放宽内部只读权限后整体移除。
struct TempExportDir {
    /// 隔离临时目录路径。
    path: PathBuf,
}

impl TempExportDir {
    /// 创建带空格与中文名称的独占临时目录，规避系统临时目录软链接差异。
    fn new(label: &str) -> Self {
        let seq = EXPORT_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let raw =
            std::env::temp_dir().join(format!("Spooky 导出 {label}-{}-{seq}", std::process::id()));

        fs::create_dir_all(&raw).expect("failed to create temp export directory");
        let canonical = fs::canonicalize(&raw).unwrap_or(raw);

        Self {
            path: strip_windows_verbatim_prefix(&canonical),
        }
    }

    /// 返回临时目录路径引用。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempExportDir {
    fn drop(&mut self) {
        relax_permissions_recursive(&self.path);
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 独立可指定对象格式（`sha1` / `sha256`）的隔离测试 Git 仓库。
struct FormatGitRepo {
    /// 临时根目录（包含隔离 `home/` 与 `repo/`，依赖 RAII `Drop` 自动清理）。
    _root: TempExportDir,

    /// 仓库工作区路径。
    repo_path: PathBuf,

    /// 本机 `git` 可执行文件路径。
    git_executable: String,

    /// 隔离后的子进程环境变量。
    isolated_env: ProcessEnvironment,

    /// 共享 Git 运行时。
    runtime: Arc<GitRuntime>,
}

impl FormatGitRepo {
    /// 使用指定对象格式（`"sha1"` 或 `"sha256"`）初始化隔离仓库。
    fn new(object_format: &str) -> Self {
        let root = TempExportDir::new(object_format);
        let home_dir = root.path().join("home");
        let repo_path = root.path().join("repo");

        fs::create_dir_all(&home_dir).expect("failed to create isolated home");
        fs::create_dir_all(&repo_path).expect("failed to create repo directory");

        let git_executable = find_git_executable();
        let isolated_env = build_isolated_git_environment(&home_dir);
        let runtime = Arc::new(GitRuntime::new());

        let repo = Self {
            _root: root,
            repo_path,
            git_executable,
            isolated_env,
            runtime,
        };

        repo.run_sync(&[
            "init",
            &format!("--object-format={object_format}"),
            "-b",
            "main",
        ]);
        repo.run_sync(&["config", "user.name", "Spooky Tester"]);
        repo.run_sync(&["config", "user.email", "tester@spooky.local"]);
        repo.run_sync(&["config", "core.autocrlf", "false"]);
        repo.run_sync(&["config", "core.eol", "lf"]);
        repo.run_sync(&["config", "commit.gpgsign", "false"]);
        repo.run_sync(&["config", "tag.gpgsign", "false"]);

        repo
    }

    /// 返回绑定隔离环境的本机 `GitRunner`。
    fn runner(&self) -> GitRunner {
        let repo_path_str = self.repo_path.to_string_lossy().into_owned();

        GitRunner::new_local(repo_path_str, Arc::clone(&self.runtime))
            .with_base_environment(self.isolated_env.clone())
            .with_fixed_settings(LocalGitSettings {
                git_executable: self.git_executable.clone(),
                ..LocalGitSettings::default()
            })
    }

    /// 写入文件并提交全部改动，返回 `HEAD` 完整提交哈希。
    fn commit_files(&self, files: &[(&str, &[u8])], message: &str) -> String {
        for (rel, content) in files {
            let target = self.repo_path.join(rel);

            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("failed to create parent directory");
            }

            fs::write(&target, content).expect("failed to write test file");
        }

        self.run_sync(&["add", "-A"]);
        self.run_sync(&["commit", "-q", "-m", message]);
        self.head_oid()
    }

    /// 解析当前 `HEAD` 完整对象哈希。
    fn head_oid(&self) -> String {
        let output = self.run_sync(&["rev-parse", "HEAD"]);
        String::from_utf8_lossy(&output).trim().to_owned()
    }

    /// 同步执行隔离环境中的 Git 命令并返回标准输出。
    fn run_sync(&self, arguments: &[&str]) -> Vec<u8> {
        let mut command = Command::new(&self.git_executable);
        command.arg("-C").arg(&self.repo_path);
        command.args(global_git_options());
        command.args(arguments);
        command.env_clear();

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

        let output = command.output().expect("failed to execute git");

        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        output.stdout
    }
}

#[test]
fn export_error_display_and_conversions() {
    assert_eq!(ExportError::InvalidQuery.to_string(), "invalid query");
    assert_eq!(
        ExportError::MalformedOutput("log".to_owned()).to_string(),
        "malformed output (log)"
    );
    assert_eq!(ExportError::Cancelled.to_string(), "export cancelled");
    assert!(ExportError::Cancelled.is_cancelled());

    let git_error = GitError {
        result: GitCommandResult::new(
            vec!["archive".to_owned()],
            Vec::new(),
            Vec::new(),
            None,
            true,
        ),
        kind: GitErrorKind::Cancelled,
        diagnostic: None,
    };

    let converted_git = ExportError::from(GitExecutionError::Git(git_error.clone()));
    assert_eq!(converted_git, ExportError::Git(git_error));
    assert!(converted_git.is_cancelled());

    let ssh_error = SshError::new(SshErrorKind::Unavailable);
    let converted_ssh = ExportError::from(GitExecutionError::Ssh(ssh_error.clone()));
    assert_eq!(converted_ssh, ExportError::Ssh(ssh_error));
    assert!(!converted_ssh.is_cancelled());
}

#[tokio::test]
async fn archive_supports_zip_tar_literal_paths_cancellation_and_validation() {
    let repo = TempGitRepo::new();

    #[cfg(unix)]
    let special = "目录 [*]/文件 '\"?.txt";

    #[cfg(windows)]
    let special = "目录/文件.txt";

    #[cfg(unix)]
    let literal_wildcard = "[*].txt";

    #[cfg(windows)]
    let literal_wildcard = "[a].txt";

    repo.write_file(special, b"one\n");
    repo.write_file("binary", &[0, 1, 2, 255]);
    repo.write_file(literal_wildcard, b"star\n");
    repo.write_file("a.txt", b"plain\n");
    repo.write_file("large.txt", &vec![b'a'; 100_000]);
    repo.commit_all("initial");

    let runner = repo.runner();
    let revision = resolve_head(&runner).await;
    let export = RevisionExport::new(runner);

    let output = TempExportDir::new("archive");

    // 整树打成 zip，校验 ZIP 文件头魔数。
    let zip_path = output.path().join("归档.zip");

    export
        .archive(
            &revision,
            &[],
            ArchiveFormat::Zip,
            &zip_path,
            CancelToken::new(),
        )
        .await
        .expect("zip archive should succeed");

    let zip_bytes = fs::read(&zip_path).expect("failed to read zip");
    assert_eq!(&zip_bytes[..2], b"PK");

    // 按字面路径归档成 tar，确保通配符不会多选 `a.txt`。
    let tar_path = output.path().join("部分.tar");

    export
        .archive(
            &revision,
            &[literal_wildcard.to_owned()],
            ArchiveFormat::Tar,
            &tar_path,
            CancelToken::new(),
        )
        .await
        .expect("literal tar archive should succeed");

    let tar_file = File::open(&tar_path).expect("failed to open tar");
    let mut tar_archive = Archive::new(tar_file);
    let mut entry_paths = Vec::new();

    for entry in tar_archive.entries().expect("failed to list tar") {
        let entry = entry.expect("invalid entry");

        if entry.header().entry_type().is_pax_global_extensions() {
            continue;
        }

        entry_paths.push(
            entry
                .path()
                .expect("valid path")
                .to_string_lossy()
                .into_owned(),
        );
    }

    assert_eq!(entry_paths, vec![literal_wildcard]);

    // 失败、预取消与非法修订写入独立空目录，结束后均不留任何残片。
    let failed_dir = output.path().join("失败");
    fs::create_dir(&failed_dir).expect("failed to create empty dir");

    let missing_path = failed_dir.join("missing.zip");

    let missing_err = export
        .archive(
            &revision,
            &["no such path".to_owned()],
            ArchiveFormat::Zip,
            &missing_path,
            CancelToken::new(),
        )
        .await
        .expect_err("missing path should return Git error");

    assert!(matches!(missing_err, ExportError::Git(_)));

    let cancelled_token = CancelToken::new();
    cancelled_token.cancel();

    let cancel_err = export
        .archive(
            &revision,
            &[],
            ArchiveFormat::Tar,
            &failed_dir.join("cancelled.tar"),
            cancelled_token,
        )
        .await
        .expect_err("cancelled archive should fail");

    assert!(cancel_err.is_cancelled());
    assert!(
        fs::read_dir(&failed_dir)
            .expect("read failed dir")
            .next()
            .is_none()
    );

    let invalid_err = export
        .archive(
            "HEAD",
            &[],
            ArchiveFormat::Zip,
            &missing_path,
            CancelToken::new(),
        )
        .await
        .expect_err("symbolic revision should be rejected");

    assert_eq!(invalid_err, ExportError::InvalidQuery);
}

#[tokio::test]
async fn export_tree_preserves_structure_special_paths_symlinks_and_replaces_existing_dir() {
    let repo = TempGitRepo::new();

    #[cfg(unix)]
    let special = "目录 [*]/文件 '\"?.txt";

    #[cfg(windows)]
    let special = "目录/文件.txt";

    repo.write_file(special, b"one\n");
    repo.write_file("binary", &[0, 1, 2, 255]);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("binary", repo.path().join("link_to_binary"))
            .expect("failed to create repo symlink");
    }

    repo.commit_all("initial tree");

    let runner = repo.runner();
    let revision = resolve_head(&runner).await;
    let export = RevisionExport::new(runner);

    let output = TempExportDir::new("tree");
    let destination = output.path().join("整个 版本");

    export
        .export_tree(&revision, &destination, CancelToken::new())
        .await
        .expect("export_tree should succeed");

    assert_eq!(
        fs::read(destination.join(special)).expect("read special file"),
        b"one\n"
    );
    assert_eq!(
        fs::read(destination.join("binary")).expect("read binary file"),
        &[0, 1, 2, 255]
    );

    #[cfg(unix)]
    {
        let link_path = destination.join("link_to_binary");
        let meta = fs::symlink_metadata(&link_path).expect("symlink metadata");
        assert!(meta.file_type().is_symlink());
        assert_eq!(
            fs::read_link(&link_path).expect("read link"),
            Path::new("binary")
        );
    }

    // 写入多余旧文件后再次整树导出，旧目录内容应被彻底替换且不留临时目录。
    fs::write(destination.join("stray.txt"), b"stray\n").expect("write stray file");

    export
        .export_tree(&revision, &destination, CancelToken::new())
        .await
        .expect("second export_tree should replace directory");

    assert!(destination.join(special).exists());
    assert!(!destination.join("stray.txt").exists());

    let top_entries: Vec<String> = fs::read_dir(output.path())
        .expect("read output dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    assert_eq!(top_entries, vec!["整个 版本"]);

    // 非法修订应在执行 Git 前直接拒绝。
    let err = export
        .export_tree("HEAD", &output.path().join("invalid"), CancelToken::new())
        .await
        .expect_err("HEAD should be rejected");

    assert_eq!(err, ExportError::InvalidQuery);
}

#[tokio::test]
async fn export_items_replaces_selected_preserves_rest_checks_dangling_and_reports_partial_failures()
 {
    let repo = TempGitRepo::new();

    #[cfg(unix)]
    let special = "深い/目录 [*]/文件 '\"?.txt";

    #[cfg(windows)]
    let special = "深い/目录/文件.txt";

    repo.write_file(special, b"special\n");
    repo.write_file("dir/a.txt", b"new a\n");
    repo.write_file("dir/sub/b.txt", b"b\n");
    repo.write_file("top.txt", b"new top\n");
    repo.write_file("locked/x.txt", b"x\n");
    repo.commit_all("items");

    let runner = repo.runner();
    let revision = resolve_head(&runner).await;
    let export = RevisionExport::new(runner);

    let output = TempExportDir::new("items");

    // 预先写入部分同名文件与需要保留的文件。
    write_rel_files(
        output.path(),
        &[
            ("dir/a.txt", "old a\n"),
            ("dir/keep.txt", "keep\n"),
            ("top.txt", "old top\n"),
        ],
    );

    #[cfg(unix)]
    {
        // 悬空符号链接也必须被 `existing_items` 识别为已存在条目。
        std::os::unix::fs::symlink("missing_target", output.path().join("dangling"))
            .expect("create dangling symlink");

        assert_eq!(
            existing_items(
                &[
                    special.to_owned(),
                    "dangling".to_owned(),
                    "top.txt".to_owned(),
                    "dir".to_owned(),
                ],
                output.path(),
            ),
            vec!["dangling", "top.txt", "dir"]
        );
    }

    #[cfg(not(unix))]
    {
        assert_eq!(
            existing_items(
                &[special.to_owned(), "top.txt".to_owned(), "dir".to_owned()],
                output.path(),
            ),
            vec!["top.txt", "dir"]
        );
    }

    // 替换选中文件与创建缺省祖先目录，同目录未选中的 `keep.txt` 保持不变。
    export
        .export_items(
            &revision,
            &[
                "dir/a.txt".to_owned(),
                "top.txt".to_owned(),
                special.to_owned(),
            ],
            output.path(),
            CancelToken::new(),
        )
        .await
        .expect("export_items should succeed");

    assert_eq!(
        fs::read_to_string(output.path().join("dir/a.txt")).expect("read dir/a.txt"),
        "new a\n"
    );
    assert_eq!(
        fs::read_to_string(output.path().join("dir/keep.txt")).expect("read dir/keep.txt"),
        "keep\n"
    );
    assert_eq!(
        fs::read_to_string(output.path().join("top.txt")).expect("read top.txt"),
        "new top\n"
    );
    assert_eq!(
        fs::read_to_string(output.path().join(special)).expect("read special"),
        "special\n"
    );

    // 父目录与子文件同时选中时应随父目录整体替换，不因重复移动报错。
    export
        .export_items(
            &revision,
            &["dir".to_owned(), "dir/a.txt".to_owned()],
            output.path(),
            CancelToken::new(),
        )
        .await
        .expect("parent dir + child file should succeed");

    let mut dir_entries: Vec<String> = fs::read_dir(output.path().join("dir"))
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    dir_entries.sort();
    assert_eq!(dir_entries, vec!["a.txt", "sub"]);

    // 悬空符号链接可被 `move_or_replace` 正常替换。
    #[cfg(unix)]
    {
        let dangling_src = output.path().join("dangling_src");
        fs::write(&dangling_src, b"replaced\n").expect("write src");
        move_or_replace(&dangling_src, &output.path().join("dangling"))
            .expect("dangling symlink should be replaced");
        assert_eq!(
            fs::read_to_string(output.path().join("dangling")).expect("read replaced dangling"),
            "replaced\n"
        );
    }

    // Unix 只读子目录写入失败时收集至 `PartialExport`，其余条目仍应成功写出。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let locked = output.path().join("locked");
        fs::create_dir(&locked).expect("create locked dir");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))
            .expect("set readonly permissions");

        write_rel_files(output.path(), &[("top.txt", "old top\n")]);

        let err = export
            .export_items(
                &revision,
                &["locked/x.txt".to_owned(), "top.txt".to_owned()],
                output.path(),
                CancelToken::new(),
            )
            .await
            .expect_err("locked dir should cause PartialExport");

        match err {
            ExportError::PartialExport(failures) => {
                assert_eq!(failures.len(), 1);
                assert_eq!(failures[0].path, "locked/x.txt");
                assert!(!failures[0].reason.is_empty());
            }

            other => panic!("expected PartialExport, got {other:?}"),
        }

        assert_eq!(
            fs::read_to_string(output.path().join("top.txt")).expect("top.txt updated"),
            "new top\n"
        );
        assert!(fs::read_dir(&locked).expect("read locked").next().is_none());

        // 目标目录本身只读时也应退回父目录暂存并收集 `PartialExport`。
        let locked_root_err = export
            .export_items(
                &revision,
                &["top.txt".to_owned()],
                &locked,
                CancelToken::new(),
            )
            .await
            .expect_err("readonly target folder itself should cause PartialExport");

        match locked_root_err {
            ExportError::PartialExport(failures) => {
                assert_eq!(failures.len(), 1);
                assert_eq!(failures[0].path, "top.txt");
                assert!(!failures[0].reason.is_empty());
            }

            other => panic!("expected PartialExport, got {other:?}"),
        }

        assert!(fs::read_dir(&locked).expect("read locked").next().is_none());
    }

    // 非 Unix 平台通过普通文件占用父目录路径构造确定性写入失败，验证 `PartialExport` 收集与继续执行。
    #[cfg(not(unix))]
    {
        write_rel_files(
            output.path(),
            &[("locked", "file-blocks-dir\n"), ("top.txt", "old top\n")],
        );

        let err = export
            .export_items(
                &revision,
                &["locked/x.txt".to_owned(), "top.txt".to_owned()],
                output.path(),
                CancelToken::new(),
            )
            .await
            .expect_err("file blocking parent dir should cause PartialExport");

        match err {
            ExportError::PartialExport(failures) => {
                assert_eq!(failures.len(), 1);
                assert_eq!(failures[0].path, "locked/x.txt");
                assert!(!failures[0].reason.is_empty());
            }

            other => panic!("expected PartialExport, got {other:?}"),
        }

        assert_eq!(
            fs::read_to_string(output.path().join("top.txt")).expect("top.txt updated"),
            "new top\n"
        );
    }

    // 空路径列表与非法修订均拒绝。
    assert_eq!(
        export
            .export_items(&revision, &[], output.path(), CancelToken::new())
            .await,
        Err(ExportError::InvalidQuery)
    );
    assert_eq!(
        export
            .export_items(
                "HEAD",
                &["top.txt".to_owned()],
                output.path(),
                CancelToken::new()
            )
            .await,
        Err(ExportError::InvalidQuery)
    );
}

#[tokio::test]
async fn save_patches_handles_merges_prefixes_auto_cover_letter_and_suffix_isolation() {
    let repo = FormatGitRepo::new("sha1");
    let long_subject =
        "Ünïcode [*] 'quoted' subject that is long enough to be truncated by git format patch";

    let first = repo.commit_files(&[("one.txt", b"one\n")], long_subject);
    let second = repo.commit_files(&[("two.bin", &[0, 1])], "second: two");

    repo.run_sync(&["switch", "-q", "-c", "side", &first]);
    let side = repo.commit_files(&[("side.txt", b"s\n")], "side");
    repo.run_sync(&["switch", "-q", "main"]);
    repo.run_sync(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let merge = repo.head_oid();

    let output = TempExportDir::new("patches");
    let reference = output.path().join("reference");
    fs::create_dir(&reference).expect("create ref dir");

    let ref_str = reference.to_string_lossy().into_owned();
    repo.run_sync(&["format-patch", "-q", "-o", &ref_str, "-2", &second]);

    let mut expected_names: Vec<String> = fs::read_dir(&reference)
        .expect("read reference dir")
        .map(|entry| {
            entry
                .expect("ref entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    expected_names.sort();

    let runner = repo.runner();
    let export = RevisionExport::new(runner.clone());
    let directory = output.path().join("补丁 目录");
    fs::create_dir(&directory).expect("create patch dir");

    let saved = export
        .save_patches(
            &[first.clone(), second.clone()],
            false,
            &directory,
            CancelToken::new(),
        )
        .await
        .expect("save_patches should succeed");

    let saved_names: Vec<String> = saved
        .iter()
        .map(|path| {
            path.file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    assert_eq!(saved_names, expected_names);

    let first_patch = fs::read_to_string(&saved[0]).expect("read first patch");
    assert!(first_patch.contains("--- /dev/null\n+++ b/one.txt\n"));

    let second_bytes = fs::read(&saved[1]).expect("read second patch");
    let stdout_second = runner
        .run(
            &[
                "format-patch".to_owned(),
                "--stdout".to_owned(),
                "-1".to_owned(),
                second.clone(),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .expect("format-patch stdout");

    assert_eq!(second_bytes, stdout_second);

    // 去掉前缀再存一次，同名文件被替换。
    let omitted = export
        .save_patches(
            std::slice::from_ref(&first),
            true,
            &directory,
            CancelToken::new(),
        )
        .await
        .expect("omits_prefixes save should succeed");

    let omitted_text = fs::read_to_string(&omitted[0]).expect("read omitted patch");
    assert!(omitted_text.contains("+++ one.txt\n"));
    assert_eq!(fs::read_dir(&directory).expect("read dir").count(), 2);

    // 存进仓库根目录，路径与 `format-patch --stdout` 逐字节一致。
    let root_str = repo.repo_path.to_string_lossy().into_owned();

    let rooted = export
        .save_patches_to_repository_root(
            &[first.clone(), second.clone()],
            false,
            CancelToken::new(),
        )
        .await
        .expect("save_patches_to_repository_root should succeed");

    let rooted_paths: Vec<PathBuf> = rooted.iter().map(PathBuf::from).collect();

    let expected_rooted: Vec<PathBuf> = expected_names
        .iter()
        .map(|name| repo.repo_path.join(name))
        .collect();

    assert_eq!(rooted_paths, expected_rooted);

    for (path, commit) in rooted.iter().zip([&first, &second]) {
        let content = runner
            .run(
                &[
                    "format-patch".to_owned(),
                    "--stdout".to_owned(),
                    "-1".to_owned(),
                    (*commit).clone(),
                ],
                None,
                CancelToken::new(),
            )
            .await
            .expect("stdout patch");

        assert_eq!(fs::read(path).expect("read rooted patch"), content);
    }

    // 去掉前缀再次写入根目录，同名文件覆盖。
    let root_omitted = export
        .save_patches_to_repository_root(std::slice::from_ref(&first), true, CancelToken::new())
        .await
        .expect("omits_prefixes root save should succeed");

    assert_eq!(root_omitted, vec![rooted[0].clone()]);
    assert!(
        fs::read_to_string(&root_omitted[0])
            .expect("read root omitted")
            .contains("+++ one.txt\n")
    );

    // `format.coverLetter = auto` 时单提交不生成封面信。
    repo.run_sync(&["config", "--local", "format.coverLetter", "auto"]);

    let auto_saved = export
        .save_patches(
            &[first.clone(), second.clone()],
            false,
            &directory,
            CancelToken::new(),
        )
        .await
        .expect("auto coverLetter save");

    assert_eq!(auto_saved, saved);
    assert_eq!(fs::read(&saved[1]).expect("read second"), second_bytes);
    assert_eq!(fs::read_dir(&directory).expect("read dir").count(), 2);

    // 合并提交不生成补丁文件，且后续提交保留原始 1-based 序号。
    let merge_filtered = export
        .save_patches(
            &[side.clone(), merge.clone()],
            false,
            &directory,
            CancelToken::new(),
        )
        .await
        .expect("merge filtering");

    assert_eq!(merge_filtered.len(), 1);

    let merge_second_rooted = export
        .save_patches_to_repository_root(&[merge, side], false, CancelToken::new())
        .await
        .expect("merge skips index 1");

    assert_eq!(
        merge_second_rooted
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>(),
        vec![repo.repo_path.join("0002-side.patch")]
    );

    // 仓库配置 `format.suffix = .diff` 不应改变写入根目录的文件后缀。
    repo.run_sync(&["config", "--local", "format.suffix", ".diff"]);

    let suffix_isolated = export
        .save_patches_to_repository_root(std::slice::from_ref(&second), false, CancelToken::new())
        .await
        .expect("suffix should stay .patch");

    assert_eq!(
        suffix_isolated
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>(),
        vec![repo.repo_path.join("0001-second-two.patch")]
    );

    // 校验 `format-patch --stdout` 与 `-o` 的读写排队分类。
    assert!(is_git_read_only(&[
        "format-patch".to_owned(),
        "--stdout".to_owned(),
        "-1".to_owned(),
        first.clone(),
    ]));
    assert!(!is_git_read_only(&[
        "format-patch".to_owned(),
        "-o".to_owned(),
        root_str,
        "-1".to_owned(),
        first,
    ]));

    // 空列表与 `patch_name` 截断规则检查。
    assert_eq!(
        export
            .save_patches(&[], false, &directory, CancelToken::new())
            .await,
        Err(ExportError::InvalidQuery)
    );
    assert_eq!(
        export
            .save_patches_to_repository_root(&[], false, CancelToken::new())
            .await,
        Err(ExportError::InvalidQuery)
    );
    assert_eq!(
        patch_name(1, &"x".repeat(80)),
        format!("0001-{}.patch", "x".repeat(52))
    );
}

#[tokio::test]
async fn save_patches_splits_cover_letter_for_sha1_and_sha256() {
    for object_format in ["sha1", "sha256"] {
        let repo = FormatGitRepo::new(object_format);
        let first = repo.commit_files(&[("one.txt", b"one\n")], "first one");
        let second = repo.commit_files(&[("two.txt", b"two\n")], "second two");

        repo.run_sync(&["config", "--local", "format.coverLetter", "true"]);

        let output = TempExportDir::new(&format!("cover-{object_format}"));
        let export = RevisionExport::new(repo.runner());
        let cover_path = output.path().join(COVER_LETTER_NAME);

        // 单提交：封面信排在最前，补丁文件本身不混入第二封邮件。
        let single = export
            .save_patches(
                std::slice::from_ref(&first),
                false,
                output.path(),
                CancelToken::new(),
            )
            .await
            .expect("single patch with cover letter");

        assert_eq!(
            single,
            vec![
                cover_path.clone(),
                output.path().join("0001-first-one.patch")
            ]
        );

        let first_letter = fs::read_to_string(&cover_path).expect("read cover letter");
        assert!(first_letter.contains("\nSubject: [PATCH 0/1] *** SUBJECT HERE ***\n"));

        let first_patch = fs::read_to_string(&single[1]).expect("read first patch");
        assert!(first_patch.starts_with(&format!("From {first} ")));
        assert_eq!(first_patch.matches(&format!("From {first} ")).count(), 1);
        assert!(first_patch.contains("\nSubject: [PATCH 1/1] first one\n"));

        // 多提交：封面信只返回一次且内容为最后一个提交生成。
        let saved = export
            .save_patches(
                &[first.clone(), second.clone()],
                false,
                output.path(),
                CancelToken::new(),
            )
            .await
            .expect("two patches with cover letter");

        assert_eq!(
            saved,
            vec![
                cover_path.clone(),
                single[1].clone(),
                output.path().join("0002-second-two.patch"),
            ]
        );

        let second_patch = fs::read_to_string(&saved[2]).expect("read second patch");
        assert!(second_patch.contains("\nSubject: [PATCH 2/2] second two\n"));

        let letter = fs::read_to_string(&cover_path).expect("read updated cover letter");
        assert!(letter.starts_with(&format!("From {second} ")));
        assert!(letter.contains("\nSubject: [PATCH 0/2] *** SUBJECT HERE ***\n"));
        assert!(letter.contains("\n  second two\n"));
        assert!(!letter.contains("first one"));

        // 仓库根目录导出与目录导出产生同名且补丁逐字节相同的文件（封面信仅 Date 行可能不同）。
        let quick = export
            .save_patches_to_repository_root(&[first, second], false, CancelToken::new())
            .await
            .expect("quick save with cover letter");

        let quick_paths: Vec<PathBuf> = quick.iter().map(PathBuf::from).collect();

        let expected_quick: Vec<PathBuf> = saved
            .iter()
            .map(|path| repo.repo_path.join(path.file_name().expect("file name")))
            .collect();

        assert_eq!(quick_paths, expected_quick);

        for (root_file, dir_file) in quick.iter().zip(saved.iter()).skip(1) {
            assert_eq!(
                fs::read(root_file).expect("read root patch"),
                fs::read(dir_file).expect("read dir patch")
            );
        }

        let quick_cover_lines: Vec<String> = fs::read_to_string(&quick[0])
            .expect("read quick cover")
            .lines()
            .filter(|line| !line.starts_with("Date: "))
            .map(str::to_owned)
            .collect();

        let dir_cover_lines: Vec<String> = fs::read_to_string(&cover_path)
            .expect("read dir cover")
            .lines()
            .filter(|line| !line.starts_with("Date: "))
            .map(str::to_owned)
            .collect();

        assert_eq!(quick_cover_lines, dir_cover_lines);
    }
}

#[test]
fn extract_tar_safely_rejects_malicious_archives_without_escaping_destination() {
    let sandbox = TempExportDir::new("tar-security");
    let outside = sandbox.path().join("outside");
    fs::create_dir(&outside).expect("create outside dir");

    // 1. 绝对路径（指向沙盒内受监控的 outside 文件与 `/tmp/evil.txt`）全部拒绝且不写入。
    let outside_evil = outside.join("evil.txt");

    let abs_tar_1 = build_raw_tar(
        sandbox.path(),
        "abs-outside.tar",
        &[RawTarEntry::file(
            outside_evil.to_string_lossy().as_bytes(),
            b"pwned",
        )],
    );

    let dest_1 = sandbox.path().join("dest-1");

    let err_1 = extract_tar_safely(&abs_tar_1, &dest_1, &CancelToken::new())
        .expect_err("absolute outside path must be rejected");

    assert!(matches!(err_1, ExportError::Archive(_)));
    assert!(!outside_evil.exists());

    let abs_tar_2 = build_raw_tar(
        sandbox.path(),
        "abs-tmp.tar",
        &[
            RawTarEntry::file(b"/tmp/evil.txt", b"pwned"),
            RawTarEntry::file(b"/etc/passwd", b"pwned"),
        ],
    );

    let dest_2 = sandbox.path().join("dest-2");

    let err_2 = extract_tar_safely(&abs_tar_2, &dest_2, &CancelToken::new())
        .expect_err("absolute paths must be rejected");

    assert!(matches!(err_2, ExportError::Archive(_)));

    // 2. 父目录穿越：`../escape`、`a/../b`、`../outside/evil.txt` 与 `sub/../../outside/evil2.txt` 全部拒绝。
    for (index, raw_path) in [
        b"../escape".as_slice(),
        b"a/../b".as_slice(),
        b"../outside/evil.txt".as_slice(),
        b"sub/../../outside/evil2.txt".as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        let traversal_tar = build_raw_tar(
            sandbox.path(),
            &format!("traversal-{index}.tar"),
            &[RawTarEntry::file(raw_path, b"pwned")],
        );

        let dest_3 = sandbox.path().join(format!("dest-3-{index}"));

        let err_3 = extract_tar_safely(&traversal_tar, &dest_3, &CancelToken::new())
            .expect_err("parent traversal must be rejected");

        assert!(matches!(err_3, ExportError::Archive(_)));
    }

    assert!(!sandbox.path().join("escape").exists());
    assert!(!outside.join("evil.txt").exists());
    assert!(!outside.join("evil2.txt").exists());

    // 3. 经符号链接写到目录外：先建 `escape -> outside`（以及 `escape -> ..`），再写普通与反斜杠文件名均拒绝。
    #[cfg(unix)]
    {
        let symlink_escape_abs = build_raw_tar(
            sandbox.path(),
            "symlink-abs.tar",
            &[
                RawTarEntry::symlink(b"escape", outside.to_string_lossy().as_bytes()),
                RawTarEntry::file(b"escape/pwned.txt", b"pwned"),
            ],
        );

        let dest_4 = sandbox.path().join("dest-4");

        let err_4 = extract_tar_safely(&symlink_escape_abs, &dest_4, &CancelToken::new())
            .expect_err("writing through symlink to outside dir must be rejected");

        assert!(matches!(err_4, ExportError::Archive(_)));
        assert!(!outside.join("pwned.txt").exists());

        let symlink_escape_backslash = build_raw_tar(
            sandbox.path(),
            "symlink-backslash.tar",
            &[
                RawTarEntry::symlink(b"escape", outside.to_string_lossy().as_bytes()),
                RawTarEntry::file(br"escape/\evil", b"pwned"),
            ],
        );

        let dest_4_backslash = sandbox.path().join("dest-4-backslash");

        let err_4_backslash = extract_tar_safely(
            &symlink_escape_backslash,
            &dest_4_backslash,
            &CancelToken::new(),
        )
        .expect_err("writing backslash filename through symlink must be rejected");

        assert!(matches!(err_4_backslash, ExportError::Archive(_)));

        let mut escaped_backslash = outside.clone();
        escaped_backslash.push(r"\evil");
        assert!(!escaped_backslash.exists());

        let symlink_escape_rel = build_raw_tar(
            sandbox.path(),
            "symlink-rel.tar",
            &[
                RawTarEntry::symlink(b"escape", b".."),
                RawTarEntry::file(b"escape/outside/pwned-rel.txt", b"pwned"),
            ],
        );

        let dest_5 = sandbox.path().join("dest-5");

        let err_5 = extract_tar_safely(&symlink_escape_rel, &dest_5, &CancelToken::new())
            .expect_err("writing through relative .. symlink must be rejected");

        assert!(matches!(err_5, ExportError::Archive(_)));
        assert!(!outside.join("pwned-rel.txt").exists());
    }

    // 4. 硬链接指向目标目录外，或经符号链接创建硬链接，全部拒绝。
    let outside_secret = outside.join("secret.txt");
    fs::write(&outside_secret, b"top secret").expect("write outside secret");

    let hardlink_outside = build_raw_tar(
        sandbox.path(),
        "hardlink-outside.tar",
        &[RawTarEntry::hard_link(
            b"stolen.txt",
            b"../outside/secret.txt",
        )],
    );

    let dest_6 = sandbox.path().join("dest-6");

    let err_6 = extract_tar_safely(&hardlink_outside, &dest_6, &CancelToken::new())
        .expect_err("hard link to outside path must be rejected");

    assert!(matches!(err_6, ExportError::Archive(_)));
    assert!(!dest_6.join("stolen.txt").exists());

    #[cfg(unix)]
    {
        let hardlink_via_symlink = build_raw_tar(
            sandbox.path(),
            "hardlink-via-symlink.tar",
            &[
                RawTarEntry::symlink(b"escape", outside.to_string_lossy().as_bytes()),
                RawTarEntry::hard_link(b"stolen2.txt", b"escape/secret.txt"),
            ],
        );

        let dest_7 = sandbox.path().join("dest-7");

        let err_7 = extract_tar_safely(&hardlink_via_symlink, &dest_7, &CancelToken::new())
            .expect_err("hard link via symlink must be rejected");

        assert!(matches!(err_7, ExportError::Archive(_)));
        assert!(!dest_7.join("stolen2.txt").exists());
    }

    // 5. 拒绝字符设备 / 命名管道等非常规类型。
    let fifo_tar = build_raw_tar(
        sandbox.path(),
        "fifo.tar",
        &[RawTarEntry::fifo(b"pipe_node")],
    );

    let dest_8 = sandbox.path().join("dest-8");

    let err_8 = extract_tar_safely(&fifo_tar, &dest_8, &CancelToken::new())
        .expect_err("fifo entry must be rejected");

    assert!(matches!(err_8, ExportError::Archive(_)));
    assert!(!dest_8.join("pipe_node").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn export_handles_backslash_prefixed_filenames_on_unix() {
    let repo = TempGitRepo::new();
    let root_name = r"\file";
    let nested_rel = r"sub/\nested";
    let nested_name = r"\nested";
    let mid_name = r"a\b";

    repo.write_file(root_name, b"root-backslash\n");
    repo.write_file(nested_rel, b"nested-backslash\n");
    repo.write_file(mid_name, b"mid-backslash\n");
    repo.commit_all("backslash filenames");

    let runner = repo.runner();
    let revision = resolve_head(&runner).await;
    let export = RevisionExport::new(runner);
    let output = TempExportDir::new("backslash");

    let join_name = |dir: &Path, name: &str| {
        let mut path = dir.to_path_buf();
        path.push(name);
        path
    };

    // 1. 整树导出应保留前导与中间反斜杠文件名及原内容。
    let tree_dest = output.path().join("tree");

    export
        .export_tree(&revision, &tree_dest, CancelToken::new())
        .await
        .expect("export_tree should succeed for backslash filenames");

    assert_eq!(
        fs::read(join_name(&tree_dest, root_name)).expect("read exported \\file"),
        b"root-backslash\n"
    );
    assert_eq!(
        fs::read(join_name(&tree_dest.join("sub"), nested_name))
            .expect("read exported sub/\\nested"),
        b"nested-backslash\n"
    );
    assert_eq!(
        fs::read(join_name(&tree_dest, mid_name)).expect("read exported a\\b"),
        b"mid-backslash\n"
    );

    let mut tree_entries: Vec<String> = fs::read_dir(&tree_dest)
        .expect("read tree dest")
        .map(|entry| {
            entry
                .expect("tree dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    tree_entries.sort();
    assert_eq!(tree_entries, vec![root_name, mid_name, "sub"]);

    let sub_entries: Vec<String> = fs::read_dir(tree_dest.join("sub"))
        .expect("read tree sub")
        .map(|entry| {
            entry
                .expect("sub dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    assert_eq!(sub_entries, vec![nested_name]);

    // 2. 同名项检测应精准识别 `\file` 与 `sub/\nested`，同时拒绝越界或空字节路径。
    let items_dest = output.path().join("items");
    fs::create_dir(&items_dest).expect("create items dest");
    fs::write(output.path().join("escape"), b"outside").expect("write outside escape");

    write_rel_files(
        &items_dest,
        &[
            (root_name, "old-root\n"),
            (nested_rel, "old-nested\n"),
            ("keep.txt", "keep\n"),
            ("sub/keep-sub.txt", "keep-sub\n"),
            ("b", "inside-b\n"),
        ],
    );

    assert_eq!(
        existing_items(
            &[
                root_name.to_owned(),
                nested_rel.to_owned(),
                mid_name.to_owned(),
                "/etc/passwd".to_owned(),
                "../escape".to_owned(),
                "a/../b".to_owned(),
                "bad\0name".to_owned(),
            ],
            &items_dest,
        ),
        vec![root_name, nested_rel]
    );

    // 3. 单项导出覆盖既有 `\file`、新建 `a\b`，随后覆盖 `sub/\nested` 且保留同目录其它文件。
    export
        .export_items(
            &revision,
            &[root_name.to_owned(), mid_name.to_owned()],
            &items_dest,
            CancelToken::new(),
        )
        .await
        .expect("export_items should overwrite \\file and create a\\b");

    assert_eq!(
        fs::read_to_string(join_name(&items_dest, root_name)).expect("read overwritten \\file"),
        "root-backslash\n"
    );
    assert_eq!(
        fs::read_to_string(join_name(&items_dest, mid_name)).expect("read created a\\b"),
        "mid-backslash\n"
    );
    assert_eq!(
        fs::read_to_string(items_dest.join("keep.txt")).expect("read kept top file"),
        "keep\n"
    );
    assert_eq!(
        fs::read_to_string(join_name(&items_dest.join("sub"), nested_name))
            .expect("read untouched sub/\\nested"),
        "old-nested\n"
    );

    export
        .export_items(
            &revision,
            &[nested_rel.to_owned()],
            &items_dest,
            CancelToken::new(),
        )
        .await
        .expect("export_items should overwrite sub/\\nested");

    assert_eq!(
        fs::read_to_string(join_name(&items_dest.join("sub"), nested_name))
            .expect("read overwritten sub/\\nested"),
        "nested-backslash\n"
    );
    assert_eq!(
        fs::read_to_string(items_dest.join("sub/keep-sub.txt")).expect("read kept sub file"),
        "keep-sub\n"
    );

    // 4. 在空目标目录中新建 `\file` 与 `sub/\nested` 时自动创建缺失父目录并保留无关文件。
    let fresh_items = output.path().join("fresh-items");
    fs::create_dir(&fresh_items).expect("create fresh items dest");
    fs::write(fresh_items.join("other.txt"), b"other\n").expect("write other file");

    export
        .export_items(
            &revision,
            &[root_name.to_owned(), nested_rel.to_owned()],
            &fresh_items,
            CancelToken::new(),
        )
        .await
        .expect("export_items should create \\file and sub/\\nested in fresh dir");

    assert_eq!(
        fs::read_to_string(join_name(&fresh_items, root_name)).expect("read fresh \\file"),
        "root-backslash\n"
    );
    assert_eq!(
        fs::read_to_string(join_name(&fresh_items.join("sub"), nested_name))
            .expect("read fresh sub/\\nested"),
        "nested-backslash\n"
    );
    assert_eq!(
        fs::read_to_string(fresh_items.join("other.txt")).expect("read preserved other file"),
        "other\n"
    );
}

#[cfg(windows)]
#[test]
fn windows_rejects_backslash_prefixed_paths_in_export_and_tar() {
    let sandbox = TempExportDir::new("win-backslash");
    let dest = sandbox.path().join("dest");
    fs::create_dir(&dest).expect("create dest");

    // 预先放入同名展开路径，确保 `existing_items` 真正因路径校验拒绝而非文件不存在返回空。
    write_rel_files(&dest, &[("file", "x"), ("sub/nested", "x"), ("a/b", "x")]);

    for (index, raw_path) in [
        br"\file".as_slice(),
        br"sub/\nested".as_slice(),
        br"a\b".as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        let tar_path = build_raw_tar(
            sandbox.path(),
            &format!("win-backslash-{index}.tar"),
            &[RawTarEntry::file(raw_path, b"payload")],
        );

        let err = extract_tar_safely(
            &tar_path,
            &dest.join(format!("out-{index}")),
            &CancelToken::new(),
        )
        .expect_err("windows must reject backslash archive path");

        assert!(matches!(err, ExportError::Archive(_)));
    }

    assert!(
        existing_items(
            &[
                r"\file".to_owned(),
                r"sub/\nested".to_owned(),
                r"a\b".to_owned(),
            ],
            &dest,
        )
        .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn extract_tar_safely_handles_readonly_directories_and_strips_suid_bits() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = TempExportDir::new("tar-perms");
    let archive_path = sandbox.path().join("perms.tar");
    let file = File::create(&archive_path).expect("create tar file");
    let mut builder = Builder::new(file);

    // 先写入只读目录 `ro_dir/`（0o555），再写入内部文件 `ro_dir/inner.txt`（带 setuid 位 0o4755）。
    let mut dir_header = Header::new_ustar();
    dir_header.set_entry_type(EntryType::Directory);
    dir_header.set_mode(0o555);
    dir_header.set_size(0);
    builder
        .append_data(&mut dir_header, "ro_dir", &[][..])
        .expect("append dir");

    let mut file_header = Header::new_ustar();
    file_header.set_entry_type(EntryType::Regular);
    file_header.set_mode(0o4755);
    file_header.set_size(5);
    builder
        .append_data(&mut file_header, "ro_dir/inner.txt", &b"hello"[..])
        .expect("append inner file");

    builder.finish().expect("finish tar");

    let dest = sandbox.path().join("dest");

    extract_tar_safely(&archive_path, &dest, &CancelToken::new())
        .expect("readonly directory with inner file should extract cleanly");

    let inner_path = dest.join("ro_dir/inner.txt");
    assert_eq!(fs::read(&inner_path).expect("read inner"), b"hello");

    let file_mode = fs::metadata(&inner_path)
        .expect("inner metadata")
        .permissions()
        .mode()
        & 0o7777;

    // 确认 setuid 位已剥离，保留常规 `0o755` 权限。
    assert_eq!(file_mode, 0o755);

    let dir_mode = fs::metadata(dest.join("ro_dir"))
        .expect("dir metadata")
        .permissions()
        .mode()
        & 0o777;

    assert_eq!(dir_mode, 0o555);
}

#[cfg(unix)]
#[tokio::test]
async fn archive_and_export_tree_mid_execution_cancellation_clean_up_without_sleep() {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt;

    let control = TempExportDir::new("cancel-ctrl");
    let output = TempExportDir::new("cancel-out");

    let script_path = control.path().join("blocking-git.sh");

    let script = concat!(
        "#!/bin/sh\n",
        "printf 'PK\\003\\004partial'\n",
        "printf 'ready\\n' > \"$SPOOKY_READY_FIFO\"\n",
        "read -r _ < \"$SPOOKY_BLOCK_FIFO\"\n",
    );

    fs::write(&script_path, script).expect("write blocking git script");
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))
        .expect("chmod blocking git script");

    let revision = "a".repeat(40);
    let runtime = Arc::new(GitRuntime::new());

    // 1. 新目标路径在流式归档中途取消后，目标文件与同级 `.spooky-export-*` 临时目录均不残留。
    let case_fresh = output.path().join("fresh");
    fs::create_dir(&case_fresh).expect("create fresh case dir");
    let fresh_dest = case_fresh.join("out.zip");

    let ready_fifo_1 = control.path().join("ready-1.fifo");
    let block_fifo_1 = control.path().join("block-1.fifo");
    create_unix_fifo(&ready_fifo_1);
    create_unix_fifo(&block_fifo_1);

    let env_1 = ProcessEnvironment {
        inherit_current: true,
        overrides: vec![
            EnvOverride {
                key: "SPOOKY_READY_FIFO".to_owned(),
                value: Some(ready_fifo_1.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_BLOCK_FIFO".to_owned(),
                value: Some(block_fifo_1.to_string_lossy().into_owned()),
            },
        ],
    };

    let runner_1 = GitRunner::new_local(
        control.path().to_string_lossy().into_owned(),
        Arc::clone(&runtime),
    )
    .with_base_environment(env_1)
    .with_fixed_settings(LocalGitSettings {
        git_executable: script_path.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let export_1 = RevisionExport::new(runner_1);
    let cancel_1 = CancelToken::new();

    let (ready_tx_1, mut ready_rx_1) = tokio::sync::oneshot::channel();
    let ready_path_1 = ready_fifo_1.clone();

    let reader_1 = std::thread::spawn(move || {
        let mut fifo = File::open(&ready_path_1).expect("open ready fifo 1");
        let mut line = String::new();
        fifo.read_to_string(&mut line).expect("read ready signal 1");
        let _ = ready_tx_1.send(line);
    });

    let archive_fut = export_1.archive(
        &revision,
        &[],
        ArchiveFormat::Zip,
        &fresh_dest,
        cancel_1.clone(),
    );
    tokio::pin!(archive_fut);

    let err_1 = tokio::select! {
        res = &mut archive_fut => {
            let _ = fs::OpenOptions::new().write(true).open(&ready_fifo_1);
            let _ = reader_1.join();
            panic!("archive finished before cancellation signal: {res:?}");
        }

        signal = &mut ready_rx_1 => {
            assert_eq!(signal.expect("ready signal 1").trim(), "ready");
            cancel_1.cancel();
            archive_fut
                .await
                .expect_err("mid-execution archive should fail with cancellation")
        }
    };

    reader_1.join().expect("join ready reader 1");
    assert!(err_1.is_cancelled());
    assert!(!fresh_dest.exists());
    assert!(
        fs::read_dir(&case_fresh)
            .expect("read fresh dir")
            .next()
            .is_none()
    );

    // 2. 已存在目标文件在流式归档中途取消后保持原内容完整，且不遗留临时目录。
    let case_existing = output.path().join("existing");
    fs::create_dir(&case_existing).expect("create existing case dir");
    let existing_dest = case_existing.join("existing.zip");
    fs::write(&existing_dest, b"keep-existing").expect("write existing target");

    let ready_fifo_2 = control.path().join("ready-2.fifo");
    let block_fifo_2 = control.path().join("block-2.fifo");
    create_unix_fifo(&ready_fifo_2);
    create_unix_fifo(&block_fifo_2);

    let env_2 = ProcessEnvironment {
        inherit_current: true,
        overrides: vec![
            EnvOverride {
                key: "SPOOKY_READY_FIFO".to_owned(),
                value: Some(ready_fifo_2.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "SPOOKY_BLOCK_FIFO".to_owned(),
                value: Some(block_fifo_2.to_string_lossy().into_owned()),
            },
        ],
    };

    let runner_2 = GitRunner::new_local(
        control.path().to_string_lossy().into_owned(),
        Arc::clone(&runtime),
    )
    .with_base_environment(env_2)
    .with_fixed_settings(LocalGitSettings {
        git_executable: script_path.to_string_lossy().into_owned(),
        ..LocalGitSettings::default()
    });

    let export_2 = RevisionExport::new(runner_2);
    let cancel_2 = CancelToken::new();

    let (ready_tx_2, mut ready_rx_2) = tokio::sync::oneshot::channel();
    let ready_path_2 = ready_fifo_2.clone();

    let reader_2 = std::thread::spawn(move || {
        let mut fifo = File::open(&ready_path_2).expect("open ready fifo 2");
        let mut line = String::new();
        fifo.read_to_string(&mut line).expect("read ready signal 2");
        let _ = ready_tx_2.send(line);
    });

    let tree_fut = export_2.export_tree(&revision, &existing_dest, cancel_2.clone());
    tokio::pin!(tree_fut);

    let err_2 = tokio::select! {
        res = &mut tree_fut => {
            let _ = fs::OpenOptions::new().write(true).open(&ready_fifo_2);
            let _ = reader_2.join();
            panic!("export_tree finished before cancellation signal: {res:?}");
        }

        signal = &mut ready_rx_2 => {
            assert_eq!(signal.expect("ready signal 2").trim(), "ready");
            cancel_2.cancel();
            tree_fut
                .await
                .expect_err("mid-execution export_tree should fail with cancellation")
        }
    };

    reader_2.join().expect("join ready reader 2");
    assert!(err_2.is_cancelled());
    assert_eq!(
        fs::read(&existing_dest).expect("read preserved existing target"),
        b"keep-existing"
    );

    let entries_2: Vec<String> = fs::read_dir(&case_existing)
        .expect("read existing dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(entries_2, vec!["existing.zip"]);
}

#[test]
fn extract_tar_safely_handles_gnu_long_paths_and_rejects_nul_and_existing_targets() {
    let sandbox = TempExportDir::new("tar-edges");
    let outside = sandbox.path().join("outside");
    fs::create_dir(&outside).expect("create outside dir");

    // 1. 合法 GNU 长路径（超过 100 字节）正常解包，恶意长路径穿越仍被拦截。
    let valid_long_path = format!("long_dir_{}/{}/payload.txt", "a".repeat(55), "b".repeat(55));
    assert!(valid_long_path.len() > 100);

    let gnu_long_tar = build_raw_tar(
        sandbox.path(),
        "gnu-long-valid.tar",
        &[RawTarEntry::file(valid_long_path.as_bytes(), b"long-ok")],
    );

    let dest_long = sandbox.path().join("dest-long");
    extract_tar_safely(&gnu_long_tar, &dest_long, &CancelToken::new())
        .expect("valid GNU long path should extract cleanly");
    assert_eq!(
        fs::read(dest_long.join(&valid_long_path)).expect("read long path file"),
        b"long-ok"
    );

    let malicious_long_path = format!("../outside/{}/escape.txt", "c".repeat(100));
    assert!(malicious_long_path.len() > 100);

    let gnu_long_evil_tar = build_raw_tar(
        sandbox.path(),
        "gnu-long-evil.tar",
        &[RawTarEntry::file(malicious_long_path.as_bytes(), b"pwned")],
    );

    let dest_long_evil = sandbox.path().join("dest-long-evil");
    let long_evil_err =
        extract_tar_safely(&gnu_long_evil_tar, &dest_long_evil, &CancelToken::new())
            .expect_err("malicious GNU long traversal path must be rejected");
    assert!(matches!(long_evil_err, ExportError::Archive(_)));
    assert!(!outside.join("c".repeat(100)).exists());

    // 2. 路径或链接目标包含 NUL 字节时（经 PAX 扩展头注入）必须拒绝。
    let nul_path_tar = build_pax_tar(
        sandbox.path(),
        "pax-nul-path.tar",
        &[("path", b"dir/bad\0name.txt")],
        EntryType::Regular,
        b"dir/fallback.txt",
        b"bad",
    );

    let dest_nul_path = sandbox.path().join("dest-nul-path");
    let nul_path_err = extract_tar_safely(&nul_path_tar, &dest_nul_path, &CancelToken::new())
        .expect_err("tar entry path containing NUL byte must be rejected");
    assert!(matches!(nul_path_err, ExportError::Archive(_)));

    let nul_link_tar = build_pax_tar(
        sandbox.path(),
        "pax-nul-link.tar",
        &[("linkpath", b"tar\0get")],
        EntryType::Symlink,
        b"bad_link",
        &[],
    );

    let dest_nul_link = sandbox.path().join("dest-nul-link");
    let nul_link_err = extract_tar_safely(&nul_link_tar, &dest_nul_link, &CancelToken::new())
        .expect_err("tar symlink target containing NUL byte must be rejected");
    assert!(matches!(nul_link_err, ExportError::Archive(_)));

    // 3. 目标路径已存在普通文件或符号链接（含悬空符号链接）时拒绝覆盖。
    let dest_existing = sandbox.path().join("dest-existing");
    fs::create_dir(&dest_existing).expect("create dest existing");
    let existing_file = dest_existing.join("existing.txt");
    fs::write(&existing_file, b"keep-file").expect("write existing file");

    let overwrite_file_tar = build_raw_tar(
        sandbox.path(),
        "overwrite-file.tar",
        &[RawTarEntry::file(b"existing.txt", b"overwritten")],
    );

    let overwrite_err =
        extract_tar_safely(&overwrite_file_tar, &dest_existing, &CancelToken::new())
            .expect_err("existing regular file must not be overwritten");
    assert!(matches!(overwrite_err, ExportError::Archive(_)));
    assert_eq!(
        fs::read(&existing_file).expect("read kept file"),
        b"keep-file"
    );

    #[cfg(unix)]
    {
        let target_outside = outside.join("kept.txt");
        fs::write(&target_outside, b"keep-outside").expect("write kept outside");

        let dest_symlink = sandbox.path().join("dest-symlink");
        fs::create_dir(&dest_symlink).expect("create dest symlink");

        let link_slot = dest_symlink.join("link_slot");
        std::os::unix::fs::symlink(&target_outside, &link_slot).expect("create symlink slot");

        let dangling_slot = dest_symlink.join("dangling_slot");
        std::os::unix::fs::symlink("missing_target", &dangling_slot).expect("create dangling slot");

        for (tar_name, entry_name) in [
            ("overwrite-symlink.tar", b"link_slot".as_slice()),
            ("overwrite-dangling.tar", b"dangling_slot".as_slice()),
        ] {
            let tar_path = build_raw_tar(
                sandbox.path(),
                tar_name,
                &[RawTarEntry::file(entry_name, b"pwned")],
            );

            let err = extract_tar_safely(&tar_path, &dest_symlink, &CancelToken::new())
                .expect_err("existing symlink must not be overwritten");
            assert!(matches!(err, ExportError::Archive(_)));
        }

        assert_eq!(
            fs::read(&target_outside).expect("outside file untouched"),
            b"keep-outside"
        );
        assert!(
            fs::symlink_metadata(&dangling_slot)
                .expect("dangling slot metadata")
                .file_type()
                .is_symlink()
        );
    }
}

#[test]
fn two_step_replace_replaces_and_rolls_back_on_second_rename_failure() {
    let dir = TempExportDir::new("two-step");

    // 1. 正常两步替换文件：替换内容且清理备份与源路径。
    let src_file = dir.path().join("source.txt");
    let dst_file = dir.path().join("target.txt");
    fs::write(&src_file, b"new-content").expect("write source file");
    fs::write(&dst_file, b"old-content").expect("write dest file");

    two_step_replace(&src_file, &dst_file).expect("two_step_replace should succeed for files");

    assert_eq!(
        fs::read(&dst_file).expect("read replaced dest"),
        b"new-content"
    );
    assert!(!src_file.exists());

    // 2. 正常两步替换目录：整体替换旧目录且不留 `.spooky-backup-*` 残余。
    let src_dir = dir.path().join("src-dir");
    let dst_dir = dir.path().join("dst-dir");
    fs::create_dir_all(&src_dir).expect("create src dir");
    fs::create_dir_all(&dst_dir).expect("create dst dir");
    fs::write(src_dir.join("new.txt"), b"new-dir").expect("write new dir file");
    fs::write(dst_dir.join("old.txt"), b"old-dir").expect("write old dir file");

    two_step_replace(&src_dir, &dst_dir).expect("two_step_replace should succeed for dirs");

    assert!(dst_dir.join("new.txt").exists());
    assert!(!dst_dir.join("old.txt").exists());
    assert!(!src_dir.exists());

    // 3. 第二步重命名失败（不可用源路径）时自动把备份回滚至原目标且不留备份残留。
    let missing_src = dir.path().join("missing-source");

    let file_rollback_err = two_step_replace(&missing_src, &dst_file)
        .expect_err("missing source must trigger step-2 failure");
    assert_eq!(file_rollback_err.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(
        fs::read(&dst_file).expect("dest file should roll back"),
        b"new-content"
    );

    let dir_rollback_err = two_step_replace(&missing_src, &dst_dir)
        .expect_err("missing source for dir must trigger step-2 failure");
    assert_eq!(dir_rollback_err.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(
        fs::read(dst_dir.join("new.txt")).expect("dest dir should roll back"),
        b"new-dir"
    );

    let mut remaining: Vec<String> = fs::read_dir(dir.path())
        .expect("read temp dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    remaining.sort();
    assert_eq!(remaining, vec!["dst-dir", "target.txt"]);
}

/// 待写入手工恶意 tar 包的原始条目定义。
struct RawTarEntry<'a> {
    /// 原始路径字节（允许包含绝对路径与 `..`）。
    path: &'a [u8],

    /// 可选原始链接目标字节。
    link_name: Option<&'a [u8]>,

    /// 条目类型。
    kind: EntryType,

    /// 文件内容字节。
    data: &'a [u8],
}

impl<'a> RawTarEntry<'a> {
    /// 构造普通文件原始条目。
    fn file(path: &'a [u8], data: &'a [u8]) -> Self {
        Self {
            path,
            link_name: None,
            kind: EntryType::Regular,
            data,
        }
    }

    /// 构造符号链接原始条目。
    #[cfg(unix)]
    fn symlink(path: &'a [u8], target: &'a [u8]) -> Self {
        Self {
            path,
            link_name: Some(target),
            kind: EntryType::Symlink,
            data: &[],
        }
    }

    /// 构造硬链接原始条目。
    fn hard_link(path: &'a [u8], target: &'a [u8]) -> Self {
        Self {
            path,
            link_name: Some(target),
            kind: EntryType::Link,
            data: &[],
        }
    }

    /// 构造命名管道原始条目。
    fn fifo(path: &'a [u8]) -> Self {
        Self {
            path,
            link_name: None,
            kind: EntryType::Fifo,
            data: &[],
        }
    }
}

/// 填写原始路径与链接目标字节并打包成 `.tar` 文件，绕过 `Header::set_path` 的客户端拦截。
fn build_raw_tar(dir: &Path, file_name: &str, entries: &[RawTarEntry<'_>]) -> PathBuf {
    let tar_path = dir.join(file_name);
    let file = File::create(&tar_path).expect("create raw tar");
    let mut builder = Builder::new(file);

    for item in entries {
        if item.path.len() > 100 {
            let mut long_bytes = item.path.to_vec();
            long_bytes.push(0);

            let mut long_header = Header::new_gnu();
            long_header.set_entry_type(EntryType::GNULongName);
            long_header.set_size(long_bytes.len() as u64);
            long_header.set_mode(0o644);
            long_header.set_cksum();

            builder
                .append(&long_header, long_bytes.as_slice())
                .expect("append gnu longname");
        }

        if let Some(link) = item.link_name
            && link.len() > 100
        {
            let mut long_bytes = link.to_vec();
            long_bytes.push(0);

            let mut long_header = Header::new_gnu();
            long_header.set_entry_type(EntryType::GNULongLink);
            long_header.set_size(long_bytes.len() as u64);
            long_header.set_mode(0o644);
            long_header.set_cksum();

            builder
                .append(&long_header, long_bytes.as_slice())
                .expect("append gnu longlink");
        }

        let mut header = Header::new_gnu();
        header.set_entry_type(item.kind);
        header.set_mode(0o644);
        header.set_size(item.data.len() as u64);

        let gnu = header.as_gnu_mut().expect("gnu header");
        let name_len = item.path.len().min(gnu.name.len());
        gnu.name[..name_len].copy_from_slice(&item.path[..name_len]);

        if let Some(link) = item.link_name {
            let link_len = link.len().min(gnu.linkname.len());
            gnu.linkname[..link_len].copy_from_slice(&link[..link_len]);
        }

        header.set_cksum();

        builder
            .append(&header, item.data)
            .expect("append raw entry");
    }

    let mut inner = builder.into_inner().expect("finish builder");
    inner.flush().expect("flush tar");
    tar_path
}

/// 使用 `GitRunner` 解析当前仓库 `HEAD` 的完整对象哈希。
async fn resolve_head(runner: &GitRunner) -> String {
    let output = runner
        .run(
            &["rev-parse".to_owned(), "HEAD".to_owned()],
            None,
            CancelToken::new(),
        )
        .await
        .expect("rev-parse HEAD");

    String::from_utf8_lossy(&output).trim().to_owned()
}

/// 在 `folder` 内按 `/` 相对路径写入测试文件，缺少的上层目录随之创建。
fn write_rel_files(folder: &Path, files: &[(&str, &str)]) {
    for (rel, content) in files {
        let mut path = folder.to_path_buf();

        for segment in rel.split('/') {
            path.push(segment);
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }

        fs::write(&path, content).expect("write test file");
    }
}

/// 递归放宽测试临时目录写权限，确保包含 `0o555` 子目录时也可在清理阶段正常删除。
fn relax_permissions_recursive(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let Ok(meta) = fs::symlink_metadata(dir) else {
            return;
        };

        if meta.file_type().is_symlink() {
            return;
        }

        if meta.is_dir() {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));

            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    relax_permissions_recursive(&entry.path());
                }
            }
        } else {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o644));
        }
    }

    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

/// 在 Unix 平台上创建命名管道（FIFO），用于零 `sleep` 确定性同步测试。
#[cfg(unix)]
fn create_unix_fifo(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).expect("fifo path without NUL");

    // SAFETY: `c_path` 来自有效的以 NUL 结尾的 `CString`，并在调用期间保持存活。
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };

    assert_eq!(
        rc,
        0,
        "mkfifo failed for {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
}

/// 构造带自定义 PAX 扩展记录（允许内嵌 NUL 字节）的单条目 `.tar` 文件。
fn build_pax_tar(
    dir: &Path,
    file_name: &str,
    pax_records: &[(&str, &[u8])],
    entry_type: EntryType,
    fallback_name: &[u8],
    data: &[u8],
) -> PathBuf {
    let tar_path = dir.join(file_name);
    let file = File::create(&tar_path).expect("create pax tar");
    let mut builder = Builder::new(file);

    let mut pax_payload = Vec::new();

    for &(key, value) in pax_records {
        let body_len = key.len() + 1 + value.len() + 1;
        let mut total_len = body_len + 2;

        loop {
            let digits = total_len.to_string().len();
            let next_len = digits + 1 + body_len;

            if next_len == total_len {
                break;
            }

            total_len = next_len;
        }

        pax_payload.extend_from_slice(total_len.to_string().as_bytes());
        pax_payload.push(b' ');
        pax_payload.extend_from_slice(key.as_bytes());
        pax_payload.push(b'=');
        pax_payload.extend_from_slice(value);
        pax_payload.push(b'\n');
    }

    let mut pax_header = Header::new_ustar();
    pax_header.set_entry_type(EntryType::XHeader);
    pax_header.set_mode(0o644);
    pax_header.set_size(pax_payload.len() as u64);
    pax_header.set_cksum();

    builder
        .append(&pax_header, pax_payload.as_slice())
        .expect("append pax header");

    let mut item_header = Header::new_ustar();
    item_header.set_entry_type(entry_type);
    item_header.set_mode(0o644);
    item_header.set_size(data.len() as u64);

    let ustar = item_header.as_ustar_mut().expect("ustar header");
    let name_len = fallback_name.len().min(ustar.name.len());
    ustar.name[..name_len].copy_from_slice(&fallback_name[..name_len]);

    if entry_type.is_symlink() {
        let link = b"safe_fallback";
        ustar.linkname[..link.len()].copy_from_slice(link);
    }

    item_header.set_cksum();

    builder
        .append(&item_header, data)
        .expect("append pax entry");

    let mut inner = builder.into_inner().expect("finish pax builder");
    inner.flush().expect("flush pax tar");
    tar_path
}
