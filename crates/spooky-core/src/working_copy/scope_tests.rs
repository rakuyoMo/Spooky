//! 单文件 Diff 范围、旁支排除、独立旧路径、SHA-1 / SHA-256 对象格式与确定性重读 / 二次校验测试。

use crate::git::test_support::TempGitRepo;
#[cfg(unix)]
use crate::git::{GitErrorKind, LocalGitSettings};
use crate::git::{GitExecutionError, GitRunner};
use crate::runtime::CancelToken;

use super::operations::{apply, diff, diff_scope, is_current, load_status, patch};
use super::operations_tests::{build_apply_request, find_entry};
use super::types::{DiffOptions, DiffSide, WorkingCopyDiffScope};
use super::{
    FileChange, StatusEntry, StatusEntryKind, WorkingCopyError, WorkingCopyServiceError,
    parse_status_records,
};

/// 单文件范围与重命名测试夹具：创建隔离仓库并建立真实 R100 重命名。
struct ScopeFixture {
    /// 隔离临时 Git 仓库。
    repo: TempGitRepo,

    /// 重命名之前的旧路径。
    old_path: String,

    /// 重命名之后的新路径。
    new_path: String,
}

impl ScopeFixture {
    /// 固定 12 行文本原文，确保局部修改后仍能被 Git 识别为同一重命名。
    fn original() -> String {
        (1..=12).map(|n| format!("line {n}\n")).collect()
    }

    /// 按指定对象哈希格式与旁支列表准备真实重命名仓库。
    async fn prepare(
        old_path: &str,
        new_path: &str,
        object_format: &str,
        siblings: &[&str],
    ) -> Self {
        let repo = TempGitRepo::initialize_with_object_format(object_format);
        repo.write_file(old_path, Self::original().as_bytes());
        repo.write_file("outside", b"unrelated\n");

        for sibling in siblings {
            repo.write_file(sibling, b"sibling base\n");
        }

        repo.commit_all("base");

        // 模拟移动旧路径到新路径（处理互为祖先的路径转换）。
        let original_bytes = std::fs::read(repo.path().join(old_path)).expect("读取旧路径内容失败");
        let old_prefix = format!("{old_path}/");
        let new_prefix = format!("{new_path}/");

        if new_path.starts_with(&old_prefix) {
            std::fs::remove_file(repo.path().join(old_path)).expect("移除旧文件失败");
        } else if old_path.starts_with(&new_prefix) {
            std::fs::remove_dir_all(repo.path().join(new_path)).expect("移除旧目录失败");
        } else {
            std::fs::remove_file(repo.path().join(old_path)).expect("移除旧文件失败");
        }

        repo.write_file(new_path, &original_bytes);

        let runner = repo.runner();
        let cancel = CancelToken::new();
        runner
            .run(
                &["add".to_owned(), "--all".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("暂存重命名失败");

        let fixture = Self {
            repo,
            old_path: old_path.to_owned(),
            new_path: new_path.to_owned(),
        };

        let renamed = fixture.entry(&cancel).await;
        assert_eq!(renamed.original_path.as_deref(), Some(old_path));
        assert_eq!(renamed.staged, Some(FileChange::Renamed));

        fixture
    }

    /// 在新路径写入两处语义修改，并可选附带一处第 6 行的前导空白变化。
    fn change(&self, whitespace: bool) {
        self.repo
            .write_file(&self.new_path, self.changed(whitespace).as_bytes());
    }

    /// 返回新路径两处语义修改后的期望文本。
    fn changed(&self, whitespace: bool) -> String {
        let mut text = Self::original()
            .replace("line 2\n", "changed 2\n")
            .replace("line 10\n", "changed 10\n");

        if whitespace {
            text = text.replace("line 6\n", "  line 6\n");
        }

        text
    }

    /// 返回默认隔离的 `GitRunner`。
    fn runner(&self) -> GitRunner {
        self.repo.runner()
    }

    /// 读取当前重命名状态条目。
    async fn entry(&self, cancel: &CancelToken) -> StatusEntry {
        find_entry(&self.runner(), &self.new_path, cancel).await
    }

    /// 校验独立旧路径文件存在、内容匹配且仍保持未跟踪身份。
    async fn verify_independent(&self, expected: &[u8], cancel: &CancelToken) {
        assert_eq!(
            std::fs::read(self.repo.path().join(&self.old_path)).expect("读取独立旧路径失败"),
            expected
        );

        let entries = load_status(&self.runner(), false, cancel.clone())
            .await
            .expect("读取状态失败")
            .entries;

        assert!(entries.iter().any(|entry| {
            entry.path.as_bytes() == self.old_path.as_bytes()
                && entry.kind == StatusEntryKind::Untracked
        }));
    }

    /// 在 Unix 下构建前后注入确定性 shell 钩子的包装 `GitRunner`。
    #[cfg(unix)]
    fn wrapped_runner(&self, before: &str, after: &str) -> GitRunner {
        use std::os::unix::fs::PermissionsExt;

        let script = self.repo.path().join(".git/scope-git");
        let repo_quoted = shell_quote(self.repo.path_str());
        let git_quoted = shell_quote(self.repo.git_executable());
        let after_cmd = if after.is_empty() { ":" } else { after };

        let source = format!(
            r#"#!/bin/sh
set -eu
repo={repo_quoted}
git_bin={git_quoted}
root="$repo/.git"
kind=other
for arg in "$@"; do
    case "$arg" in status|diff|apply) kind="$arg"; break ;; esac
done
if [ "$kind" = apply ]; then
    for arg in "$@"; do
        if [ "$arg" = --check ]; then kind=check; fi
    done
fi
printf '%s\n' "$kind" >> "$root/scope-log"
count=$(grep -c '^status$' "$root/scope-log" || true)
{before}
output="$root/scope-output-$$"
trap 'rm -f "$output"' EXIT
code=0
"$git_bin" "$@" > "$output" || code=$?
if [ "$code" -eq 0 ]; then
    {after_cmd}
fi
cat "$output"
exit "$code"
"#
        );

        std::fs::write(&script, source).expect("写入包装脚本失败");
        let mut perms = std::fs::metadata(&script)
            .expect("读取脚本元数据失败")
            .permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(&script, perms).expect("设置脚本权限失败");

        self.repo.runner().with_fixed_settings(LocalGitSettings {
            git_executable: script.to_string_lossy().into_owned(),
            ..LocalGitSettings::default()
        })
    }

    /// 读取包装脚本记录的命令类型序列。
    #[cfg(unix)]
    fn commands(&self) -> Vec<String> {
        let log_path = self.repo.path().join(".git/scope-log");
        std::fs::read_to_string(log_path)
            .expect("读取 scope-log 失败")
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// 对路径或可执行文件名做 POSIX 单引号转义。
#[cfg(unix)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// 根据选择模式（0 = 整块，1 = 单行新增，2 = 删增配对）提取目标行 ID 列表。
fn selected_line_ids(snap: &super::types::DiffSnapshotResult, mode: usize) -> Vec<i64> {
    if mode == 0 {
        return Vec::new();
    }

    let patch_bytes = snap.patch_bytes.as_ref().expect("应存在补丁字节");
    let hunk = &snap.parsed_diff.as_ref().expect("应存在 Diff").files[0].hunks[0];

    let addition_id = hunk
        .lines
        .iter()
        .find(|line| {
            let start = line.content_start as usize;
            let end = start + line.content_len as usize;
            line.prefix == b'+' && &patch_bytes[start..end] == b"changed 2"
        })
        .expect("应找到新增行 changed 2")
        .id;

    if mode == 1 {
        return vec![addition_id];
    }

    let deletion_id = hunk
        .lines
        .iter()
        .find(|line| {
            let start = line.content_start as usize;
            let end = start + line.content_len as usize;
            line.prefix == b'-' && &patch_bytes[start..end] == b"line 2"
        })
        .expect("应找到删除行 line 2")
        .id;

    vec![deletion_id, addition_id]
}

/// 计算独立旧路径测试中按动作与选区应得到的目标文件期望内容。
fn expected_independent_content(
    action: &str,
    selection: usize,
    whitespace: bool,
    fixture: &ScopeFixture,
) -> String {
    let original = ScopeFixture::original();

    if action == "stage" {
        return match selection {
            0 => fixture.changed(false),
            1 => original.replace("line 2\n", "line 2\nchanged 2\n"),
            _ => original.replace("line 2\n", "changed 2\n"),
        };
    }

    if selection == 0 {
        return if whitespace {
            original.replace("line 6\n", "  line 6\n")
        } else {
            original
        };
    }

    fixture
        .changed(whitespace)
        .replace("changed 2\n", if selection == 1 { "" } else { "line 2\n" })
}

/// 验证正反祖先重命名与 SHA-1 / SHA-256 对象格式均保留单文件重命名配对，旁支增改不污染补丁与指纹且写入不触及旁支。
#[tokio::test]
async fn ancestor_rename_single_file_scope_sha1_and_sha256() {
    for (reverse, object_format) in [(false, "sha1"), (false, "sha256"), (true, "sha1")] {
        let (old_path, new_path) = if reverse {
            ("node/sub/a.txt", "node")
        } else {
            ("node", "node/sub/a.txt")
        };

        let siblings = if reverse {
            &["node/side/file", "node/sub/side", "node/sub/deeper/file"][..]
        } else {
            &[]
        };

        let fixture = ScopeFixture::prepare(old_path, new_path, object_format, siblings).await;
        let runner = fixture.runner();
        let cancel = CancelToken::new();

        fixture.change(false);

        let entry = fixture.entry(&cancel).await;
        let staged_patch = patch(
            &runner,
            &entry,
            DiffSide::Staged,
            DiffOptions::default(),
            cancel.clone(),
        )
        .await
        .expect("读取暂存侧补丁应成功");

        let parsed_staged = super::parse_repository_diff(&staged_patch).expect("解析补丁应成功");
        assert_eq!(parsed_staged.files.len(), 1);
        assert_eq!(
            parsed_staged.files[0]
                .metadata
                .rename
                .as_ref()
                .map(|r| r.old_path.as_str()),
            Some(old_path)
        );
        assert_eq!(
            parsed_staged.files[0]
                .metadata
                .rename
                .as_ref()
                .map(|r| r.new_path.as_str()),
            Some(new_path)
        );

        let snap = diff(
            &runner,
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("读取未暂存 Diff 应成功");
        assert_eq!(snap.parsed_diff.as_ref().unwrap().files.len(), 1);

        // 祖先变成目录时，取样之后在其下加入并暂存旁支。
        if !reverse {
            for sibling in ["node/side/one", "node/sub/side", "node/sub/deeper/file"] {
                fixture.repo.write_file(sibling, b"sibling\n");
            }

            runner
                .run(
                    &[
                        "add".to_owned(),
                        "--".to_owned(),
                        "node/side".to_owned(),
                        "node/sub/side".to_owned(),
                        "node/sub/deeper".to_owned(),
                    ],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("暂存旁支失败");
        }

        // 范围外文件修改不使目标快照过期，写入后也不碰范围外与旁支的索引及工作区。
        fixture.repo.write_file("outside", b"outside changed\n");
        assert!(
            is_current(
                &runner,
                &entry,
                DiffOptions::default(),
                &snap.fingerprint,
                cancel.clone(),
            )
            .await
            .expect("is_current 应成功")
        );

        let outside_index = runner
            .run(
                &[
                    "ls-files".to_owned(),
                    "--stage".to_owned(),
                    "-z".to_owned(),
                    "--".to_owned(),
                    "outside".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取 outside 索引失败");

        let req = build_apply_request(
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            &snap,
            0,
            Vec::new(),
            false,
        );
        apply(&runner, &req, cancel.clone())
            .await
            .expect("应用重命名工作区补丁应成功");

        let new_index = runner
            .run(
                &["show".to_owned(), format!(":{new_path}")],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取新路径索引失败");
        assert_ne!(new_index, ScopeFixture::original().as_bytes());

        assert_eq!(
            runner
                .run(
                    &[
                        "ls-files".to_owned(),
                        "--stage".to_owned(),
                        "-z".to_owned(),
                        "--".to_owned(),
                        "outside".to_owned(),
                    ],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("读取 outside 索引失败"),
            outside_index
        );
        assert_eq!(
            std::fs::read(fixture.repo.path().join("outside")).expect("读取 outside 失败"),
            b"outside changed\n"
        );

        if !reverse {
            assert_eq!(
                std::fs::read(fixture.repo.path().join("node/sub/deeper/file"))
                    .expect("读取旁支失败"),
                b"sibling\n"
            );
            assert_eq!(
                runner
                    .run(
                        &["show".to_owned(), ":node/sub/deeper/file".to_owned()],
                        None,
                        cancel,
                    )
                    .await
                    .expect("读取旁支索引失败"),
                b"sibling\n"
            );
        }
    }
}

/// 验证文件与目录互换时只读所选叶文件，且取消暂存遭遇索引结构冲突时保留 Git 退出码 `128`。
#[tokio::test]
async fn file_and_directory_swap_read_and_write() {
    for reverse in [false, true] {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();

        let base_rel = if reverse { "node/child" } else { "node" };
        repo.write_file(base_rel, b"original child content\n");
        repo.commit_all("base");

        let root = repo.path().join("node");

        if reverse {
            std::fs::remove_dir_all(&root).expect("移除目录失败");
            repo.write_file("node", b"new parent\n");
        } else {
            std::fs::remove_file(&root).expect("移除文件失败");
            repo.write_file("node/child", b"new unrelated descendant\n");
            repo.write_file("node/sibling", b"another descendant\n");
        }

        runner
            .run(
                &["add".to_owned(), "--all".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("暂存类型互换失败");

        let entry = find_entry(&runner, "node", &cancel).await;
        let snap = diff(
            &runner,
            &entry,
            DiffSide::Staged,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("读取暂存侧 Diff 应成功");
        assert_eq!(snap.parsed_diff.as_ref().unwrap().files.len(), 1);
        assert!(
            patch(
                &runner,
                &entry,
                DiffSide::Unstaged,
                DiffOptions::default(),
                cancel.clone(),
            )
            .await
            .expect("读取未暂存补丁应成功")
            .is_empty()
        );

        let req = build_apply_request(
            &entry,
            DiffSide::Staged,
            DiffOptions::default(),
            &snap,
            0,
            Vec::new(),
            false,
        );

        if reverse {
            apply(&runner, &req, cancel.clone())
                .await
                .expect("反向取消暂存应成功");
            assert!(
                runner
                    .run(
                        &["ls-files".to_owned(), "--stage".to_owned(), "-z".to_owned(),],
                        None,
                        cancel,
                    )
                    .await
                    .expect("ls-files 失败")
                    .is_empty()
            );
            assert_eq!(
                std::fs::read(&root).expect("读取 node 失败"),
                b"new parent\n"
            );
            continue;
        }

        let index_before = runner
            .run(
                &["ls-files".to_owned(), "--stage".to_owned(), "-z".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("ls-files 失败");

        let err = apply(&runner, &req, cancel.clone())
            .await
            .expect_err("文件与目录互换取消暂存应报 Git 错误");

        match err {
            WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err)) => {
                assert_eq!(git_err.exit_code(), Some(128));
                assert!(
                    String::from_utf8_lossy(&git_err.result.stderr)
                        .contains("both a file and as a directory")
                );
            }

            other => panic!("期望 Git 退出码 128 错误，实际为 {other:?}"),
        }

        assert_eq!(
            runner
                .run(
                    &["ls-files".to_owned(), "--stage".to_owned(), "-z".to_owned(),],
                    None,
                    cancel,
                )
                .await
                .expect("ls-files 失败"),
            index_before
        );
        assert_eq!(
            std::fs::read(repo.path().join("node/child")).expect("读取 node/child 失败"),
            b"new unrelated descendant\n"
        );
    }
}

/// 验证首次取样前已失效的重命名配对在 `diff` 与 `patch` 入口均按重命名身份拒绝并抛 `StaleSnapshot`。
#[tokio::test]
async fn stale_rename_rejected_before_first_sampling() {
    let fixture = ScopeFixture::prepare("node", "node/sub/a.txt", "sha1", &[]).await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();
    let requested = fixture.entry(&cancel).await;

    for destination in ["node/sub", "cancelled", "side"] {
        // 移除当前路径并改写到新位置（`side` 从普通文件 `node` 出发）。
        let node_path = fixture.repo.path().join("node");

        if node_path.is_dir() {
            std::fs::remove_dir_all(&node_path).expect("清理 node 目录失败");
        } else if node_path.exists() {
            std::fs::remove_file(&node_path).expect("清理 node 文件失败");
        }

        let target_path = match destination {
            "cancelled" => "node",
            "side" => fixture.new_path.as_str(),
            other => other,
        };

        fixture
            .repo
            .write_file(target_path, ScopeFixture::original().as_bytes());
        runner
            .run(
                &["add".to_owned(), "--all".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("重新暂存失败");

        if destination == "side" {
            runner
                .run(
                    &[
                        "reset".to_owned(),
                        "-q".to_owned(),
                        "HEAD".to_owned(),
                        "--".to_owned(),
                        "node".to_owned(),
                    ],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("重置旧路径失败");
        }

        // 挪到 `node/sub` 时旧路径规格仍能读出一段补丁，但必须被重命名校验拦截。
        if destination == "node/sub" {
            let old_plan = crate::file_views::path_rules::file_pathspecs(
                &super::types::operation_paths(&requested),
                &[],
            );
            let mut raw_args = vec![
                "--no-literal-pathspecs".to_owned(),
                "diff".to_owned(),
                "--cached".to_owned(),
            ];
            raw_args.extend(
                super::types::DIFF_ARGUMENTS
                    .iter()
                    .map(|arg| (*arg).to_owned()),
            );
            raw_args.push("--".to_owned());
            raw_args.extend(old_plan);

            let mistaken = runner
                .run(&raw_args, None, cancel.clone())
                .await
                .expect("直接 diff 应成功");
            assert_eq!(
                super::parse_repository_diff(&mistaken)
                    .expect("解析补丁应成功")
                    .files
                    .len(),
                1
            );
        }

        let diff_err = diff(
            &runner,
            &requested,
            DiffSide::Staged,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect_err("过期重命名 diff 应失败");
        assert_eq!(
            diff_err,
            WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
        );

        let patch_err = patch(
            &runner,
            &requested,
            DiffSide::Staged,
            DiffOptions::default(),
            cancel.clone(),
        )
        .await
        .expect_err("过期重命名 patch 应失败");
        assert_eq!(
            patch_err,
            WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
        );
    }
}

/// 在 Unix 上验证普通文件与符号链接互换保留两段补丁，且 `apply` 拒绝并返回 `InvalidSelection`。
#[cfg(unix)]
#[tokio::test]
async fn symbolic_link_two_section_patch_remains_read_only() {
    for (reverse, staged) in [(false, false), (true, true)] {
        let repo = TempGitRepo::new();
        let runner = repo.runner();
        let cancel = CancelToken::new();
        let file_path = repo.path().join("file");

        if reverse {
            std::os::unix::fs::symlink("missing", &file_path).expect("创建符号链接失败");
        } else {
            repo.write_file("file", b"regular\n");
        }

        repo.commit_all("base");
        std::fs::remove_file(&file_path).expect("删除旧文件或链接失败");

        if reverse {
            repo.write_file("file", b"regular\n");
        } else {
            std::os::unix::fs::symlink("missing", &file_path).expect("创建符号链接失败");
        }

        if staged {
            runner
                .run(
                    &["add".to_owned(), "--all".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("暂存类型互换失败");
        }

        let entry = find_entry(&runner, "file", &cancel).await;
        let side = if staged {
            DiffSide::Staged
        } else {
            DiffSide::Unstaged
        };

        let snap = diff(
            &runner,
            &entry,
            side,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("符号链接 Diff 应成功");
        assert_eq!(snap.parsed_diff.as_ref().unwrap().files.len(), 2);

        let index_before = runner
            .run(
                &["ls-files".to_owned(), "--stage".to_owned(), "-z".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取索引失败");

        let req = build_apply_request(
            &entry,
            side,
            DiffOptions::default(),
            &snap,
            0,
            Vec::new(),
            false,
        );
        let err = apply(&runner, &req, cancel.clone())
            .await
            .expect_err("两段补丁应拒绝应用");
        assert_eq!(
            err,
            WorkingCopyServiceError::WorkingCopy(WorkingCopyError::InvalidSelection)
        );

        assert_eq!(
            runner
                .run(
                    &["ls-files".to_owned(), "--stage".to_owned(), "-z".to_owned(),],
                    None,
                    cancel,
                )
                .await
                .expect("读取索引失败"),
            index_before
        );

        if reverse {
            assert_eq!(
                std::fs::read(&file_path).expect("读取普通文件失败"),
                b"regular\n"
            );
        } else {
            assert_eq!(
                std::fs::read_link(&file_path).expect("读取符号链接失败"),
                std::path::PathBuf::from("missing")
            );
        }
    }
}

/// 验证重命名旧路径上的独立未跟踪二进制文件在按块 / 单行 / 多行 × 是否忽略空白 × stage / unstage / discard 下均不被触碰。
#[tokio::test]
async fn independent_old_path_preserved_across_writes() {
    let cases = [
        ("stage", 1usize, false),
        ("stage", 2usize, true),
        ("unstage", 0usize, true),
        ("unstage", 2usize, false),
        ("discard", 0usize, false),
        ("discard", 1usize, true),
    ];

    let fixture = ScopeFixture::prepare("old", "new", "sha1", &[]).await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();
    let mut index_dirty = false;

    for (action, selection, whitespace) in cases {
        if action == "unstage" {
            fixture.change(whitespace);
            runner
                .run(
                    &["add".to_owned(), "--".to_owned(), "new".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("暂存 new 失败");
            index_dirty = true;
        } else {
            if index_dirty {
                fixture
                    .repo
                    .write_file("new", ScopeFixture::original().as_bytes());
                runner
                    .run(
                        &["add".to_owned(), "--".to_owned(), "new".to_owned()],
                        None,
                        cancel.clone(),
                    )
                    .await
                    .expect("复位 new 索引失败");
            }

            fixture.change(whitespace);
            index_dirty = action == "stage";
        }

        // 取样时旧路径已有未跟踪二进制文件，取样后再换掉它的内容，快照仍然有效。
        fixture.repo.write_file("old", &[0, 0xFF, 65]);
        let entry = fixture.entry(&cancel).await;
        let options = DiffOptions {
            shows_entire_file: true,
            ignores_whitespace: whitespace,
            ..DiffOptions::default()
        };
        let side = if action == "unstage" {
            DiffSide::Staged
        } else {
            DiffSide::Unstaged
        };

        let snap = diff(
            &runner,
            &entry,
            side,
            options,
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("读取独立旧路径测试 Diff 失败");

        let protected = [0u8, 0xFE, 66, 10];
        fixture.repo.write_file("old", &protected);
        assert!(
            is_current(&runner, &entry, options, &snap.fingerprint, cancel.clone())
                .await
                .expect("is_current 应成功")
        );

        let lines = selected_line_ids(&snap, selection);
        let req = build_apply_request(&entry, side, options, &snap, 0, lines, action == "discard");
        apply(&runner, &req, cancel.clone())
            .await
            .expect("写入新路径应成功");
        fixture.verify_independent(&protected, &cancel).await;

        let index = runner
            .run(
                &["show".to_owned(), ":new".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取 :new 失败");
        let working = std::fs::read(fixture.repo.path().join("new")).expect("读取 new 失败");

        let (written, untouched) = if action == "discard" {
            (working, index)
        } else {
            (index, working)
        };

        let expected = expected_independent_content(action, selection, whitespace, &fixture);
        let unchanged = if action == "discard" {
            ScopeFixture::original()
        } else {
            fixture.changed(whitespace)
        };

        assert_eq!(written, expected.as_bytes());
        assert_eq!(untouched, unchanged.as_bytes());
        assert_eq!(
            std::fs::read(fixture.repo.path().join("outside")).expect("读取 outside 失败"),
            b"unrelated\n"
        );
    }
}

/// 验证非法选行、目标变化、只改空白以及旧路径身份变化均拒绝写入且不破坏独立旧路径二进制文件。
#[tokio::test]
async fn independent_old_path_preserved_after_rejections_and_identity_changes() {
    let fixture = ScopeFixture::prepare("old", "new", "sha1", &[]).await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    for reason in ["invalid", "target", "whitespace"] {
        fixture.change(false);
        let protected = [0u8, 0xFF, 0x80, 10];
        fixture.repo.write_file("old", &protected);

        let entry = fixture.entry(&cancel).await;
        let options = DiffOptions {
            ignores_whitespace: reason == "whitespace",
            ..DiffOptions::default()
        };
        let snap = diff(
            &runner,
            &entry,
            DiffSide::Unstaged,
            options,
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("Diff 应成功");

        let status_before = diff_scope(&runner, &entry, cancel.clone())
            .await
            .expect("diff_scope 应成功")
            .status;

        if reason != "invalid" {
            let replacement = if reason == "whitespace" {
                "  line 6\n"
            } else {
                "edited again\n"
            };
            let edited = fixture.changed(false).replace("line 6\n", replacement);
            fixture.repo.write_file("new", edited.as_bytes());
            assert_eq!(
                diff_scope(&runner, &entry, cancel.clone())
                    .await
                    .expect("diff_scope 应成功")
                    .status,
                status_before
            );
        }

        let selected = if reason == "invalid" {
            vec![999]
        } else {
            Vec::new()
        };
        let req = build_apply_request(
            &entry,
            DiffSide::Unstaged,
            options,
            &snap,
            0,
            selected,
            false,
        );

        let expected_err = if reason == "invalid" {
            WorkingCopyError::InvalidSelection
        } else {
            WorkingCopyError::StaleSnapshot
        };

        let err = apply(&runner, &req, cancel.clone())
            .await
            .expect_err("非法选行或过期快照应报错");
        assert_eq!(err, WorkingCopyServiceError::WorkingCopy(expected_err));
        fixture.verify_independent(&protected, &cancel).await;
    }

    // 旧路径出现或加入暂存区均使快照过期。
    let _ = std::fs::remove_file(fixture.repo.path().join("old"));

    for identity_change in ["appear", "stage"] {
        fixture.change(false);
        let bytes = [0u8, 0xFF, 65];

        if identity_change == "stage" {
            fixture.repo.write_file("old", &bytes);
        }

        let entry = fixture.entry(&cancel).await;
        let snap = diff(
            &runner,
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("Diff 应成功");

        if identity_change == "appear" {
            fixture.repo.write_file("old", &bytes);
        } else {
            runner
                .run(
                    &["add".to_owned(), "--".to_owned(), "old".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("暂存 old 失败");
        }

        let req = build_apply_request(
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            &snap,
            0,
            Vec::new(),
            false,
        );
        let err = apply(&runner, &req, cancel.clone())
            .await
            .expect_err("旧路径身份变化应报 StaleSnapshot");
        assert_eq!(
            err,
            WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
        );
        assert_eq!(
            std::fs::read(fixture.repo.path().join("new")).expect("读取 new 失败"),
            fixture.changed(false).as_bytes()
        );
        assert_eq!(
            std::fs::read(fixture.repo.path().join("old")).expect("读取 old 失败"),
            bytes
        );
    }
}

/// 在 Unix 上验证预检与正式 `apply` 失败（含 `index.lock` 命中正式写入返回 `128`）均保留原退出码且不动旧路径。
#[cfg(unix)]
#[tokio::test]
async fn independent_old_path_preserved_on_two_phase_git_failures() {
    for (action, formal) in [("stage", true), ("unstage", false), ("discard", true)] {
        let fixture = ScopeFixture::prepare("old", "new", "sha1", &[]).await;
        let runner = fixture.runner();
        let cancel = CancelToken::new();

        fixture.change(false);

        if action == "unstage" {
            runner
                .run(
                    &["add".to_owned(), "--".to_owned(), "new".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("暂存 new 失败");
        }

        let protected = [0u8, 0xFE, 0xFF, 10];
        fixture.repo.write_file("old", &protected);

        let entry = fixture.entry(&cancel).await;
        let side = if action == "unstage" {
            DiffSide::Staged
        } else {
            DiffSide::Unstaged
        };
        let snap = diff(
            &runner,
            &entry,
            side,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("Diff 应成功");

        let locks_index = formal && action != "discard";
        let replace = if action == "discard" {
            "printf 'incompatible\\n' > \"$repo/new\"".to_owned()
        } else {
            "hash=$(printf 'incompatible\\n' | \"$git_bin\" -C \"$repo\" hash-object -w --stdin)\n\
             \"$git_bin\" -C \"$repo\" update-index --cacheinfo 100644 \"$hash\" new"
                .to_owned()
        };

        let phase = if formal { "apply" } else { "check" };
        let before = if locks_index {
            String::new()
        } else {
            format!("if [ \"$kind\" = {phase} ]; then\n{replace}\nfi")
        };
        let after = if locks_index {
            "if [ \"$kind\" = check ]; then : > \"$root/index.lock\"; fi"
        } else {
            ""
        };

        let wrapped = fixture.wrapped_runner(&before, after);
        let req = build_apply_request(
            &entry,
            side,
            DiffOptions::default(),
            &snap,
            0,
            Vec::new(),
            action == "discard",
        );

        let expected_code = if locks_index { 128 } else { 1 };
        let err = apply(&wrapped, &req, cancel.clone())
            .await
            .expect_err("Git 两阶段写入失败应报错");

        match err {
            WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err)) => {
                assert_eq!(git_err.exit_code(), Some(expected_code));
                assert!(!git_err.result.stderr.is_empty());
            }

            other => panic!("期望 GitExecutionError::Git，实际为 {other:?}"),
        }

        let cmds = fixture.commands();
        assert_eq!(cmds.iter().filter(|cmd| *cmd == "check").count(), 1);
        assert_eq!(
            cmds.iter().filter(|cmd| *cmd == "apply").count(),
            usize::from(formal)
        );
        fixture.verify_independent(&protected, &cancel).await;
    }
}

/// 在 Unix 上通过命名管道闸门确定性阻塞首次 `status` 读取并取消任务，验证不执行预检与写入且不动旧路径。
#[cfg(unix)]
#[tokio::test]
async fn independent_old_path_cancellation_during_status_gate() {
    let fixture = ScopeFixture::prepare("old", "new", "sha1", &[]).await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    fixture.change(false);
    let protected = [0u8, 0x80, 0xFF];
    fixture.repo.write_file("old", &protected);

    let entry = fixture.entry(&cancel).await;
    let snap = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("Diff 应成功");

    let arrived_fifo = fixture.repo.path().join(".git/gate_arrived");
    let hold_fifo = fixture.repo.path().join(".git/gate_hold");

    for fifo in [&arrived_fifo, &hold_fifo] {
        let status = std::process::Command::new("mkfifo")
            .arg(fifo)
            .status()
            .expect("执行 mkfifo 失败");
        assert!(status.success(), "mkfifo 应成功");
    }

    let wrapped = fixture.wrapped_runner(
        "if [ \"$kind\" = status ]; then\n    printf 'arrived\\n' > \"$root/gate_arrived\"\n    read -r _ < \"$root/gate_hold\"\nfi",
        "",
    );

    let arrived_reader = tokio::task::spawn_blocking(move || {
        std::fs::read_to_string(&arrived_fifo).expect("读取 gate_arrived 失败")
    });

    let req = build_apply_request(
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &snap,
        0,
        Vec::new(),
        false,
    );
    let op_cancel = CancelToken::new();
    let trigger = op_cancel.clone();

    let task = tokio::spawn(async move { apply(&wrapped, &req, op_cancel).await });

    // 等到包装脚本在 `status` 处报到后再触发取消。
    let marker = arrived_reader.await.expect("等待报到任务失败");
    assert_eq!(marker.trim(), "arrived");
    trigger.cancel();

    let err = task
        .await
        .expect("等待取消任务失败")
        .expect_err("取消任务应返回错误");

    match err {
        WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err)) => {
            assert_eq!(git_err.kind, GitErrorKind::Cancelled);
            assert_eq!(git_err.exit_code(), None);
        }

        other => panic!("期望 Cancelled 错误，实际为 {other:?}"),
    }

    assert_eq!(fixture.commands(), vec!["status".to_owned()]);
    fixture.verify_independent(&protected, &cancel).await;
}

/// 在 Unix 上通过计数器包装脚本确定性注入旁支变化，验证有界重读（1 次成功、2 次拒绝 `StaleSnapshot`）。
#[cfg(unix)]
#[tokio::test]
async fn dynamic_scope_bounded_resampling() {
    let cases = [
        ("stable", false),
        ("existing", true),
        ("once", true),
        ("twice", false),
    ];

    let mut shared_fixture: Option<ScopeFixture> = None;

    for (change, whitespace) in cases {
        let fixture = if matches!(change, "stable" | "existing") {
            if let Some(existing) = shared_fixture.take() {
                let _ = std::fs::remove_file(existing.repo.path().join(".git/scope-log"));
                existing
            } else {
                let created = ScopeFixture::prepare("node", "node/sub/a.txt", "sha1", &[]).await;
                created.repo.write_file("node/side/existing", b"branch\n");
                created
                    .runner()
                    .run(
                        &["add".to_owned(), "--".to_owned(), "node/side".to_owned()],
                        None,
                        CancelToken::new(),
                    )
                    .await
                    .expect("暂存已有旁支失败");
                created
            }
        } else {
            let created = ScopeFixture::prepare("node", "node/sub/a.txt", "sha1", &[]).await;
            created.repo.write_file("node/side/existing", b"branch\n");
            created
                .runner()
                .run(
                    &["add".to_owned(), "--".to_owned(), "node/side".to_owned()],
                    None,
                    CancelToken::new(),
                )
                .await
                .expect("暂存已有旁支失败");
            created
        };

        let runner = fixture.runner();
        let cancel = CancelToken::new();

        fixture.change(whitespace);

        let entry = fixture.entry(&cancel).await;
        let options = DiffOptions {
            shows_entire_file: true,
            ignores_whitespace: whitespace,
            ..DiffOptions::default()
        };

        let baseline = diff(
            &runner,
            &entry,
            DiffSide::Unstaged,
            options,
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("读取基线快照失败");

        let hook = if change == "stable" {
            String::new()
        } else {
            let path = if change == "existing" {
                "node/side/new"
            } else {
                "node/sub/branch-$count"
            };
            let condition = if change == "twice" {
                "[ \"$count\" -eq 1 ] || [ \"$count\" -eq 3 ]"
            } else {
                "[ \"$count\" -eq 1 ]"
            };

            format!(
                "if [ \"$kind\" = status ] && {{ {condition}; }}; then\n\
                 printf 'sibling content\\n' > \"$repo/{path}\"\n\
                 \"$git_bin\" -C \"$repo\" add -- \"{path}\"\n\
                 fi"
            )
        };

        let wrapped = fixture.wrapped_runner("", &hook);

        if change == "twice" {
            let err = diff(
                &wrapped,
                &entry,
                DiffSide::Unstaged,
                options,
                DiffOptions::DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .expect_err("旁支连续变化两次应报 StaleSnapshot");
            assert_eq!(
                err,
                WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
            );
        } else {
            let snap = diff(
                &wrapped,
                &entry,
                DiffSide::Unstaged,
                options,
                DiffOptions::DEFAULT_WARNING_KILOBYTES,
                false,
                cancel.clone(),
            )
            .await
            .expect("一次旁支变化或已有旁支应重读成功");
            assert_eq!(snap.fingerprint, baseline.fingerprint);
            assert_eq!(snap.parsed_diff.as_ref().unwrap().files.len(), 1);
        }

        let rounds = if change == "once" || change == "twice" {
            2
        } else {
            1
        };
        let cmds = fixture.commands();
        assert_eq!(cmds.len(), rounds * if whitespace { 6 } else { 4 });
        assert_eq!(
            cmds.iter().filter(|cmd| *cmd == "status").count(),
            rounds * 2
        );
        assert_eq!(
            cmds.iter().filter(|cmd| *cmd == "diff").count(),
            rounds * if whitespace { 4 } else { 2 }
        );

        if change == "stable" {
            shared_fixture = Some(fixture);
        }
    }
}

/// 在 Unix 上验证快照发出的全部状态与补丁查询保持只读调度身份。
#[cfg(unix)]
#[tokio::test]
async fn snapshot_queries_preserve_read_only_classification() {
    let fixture = ScopeFixture::prepare("old", "new", "sha1", &[]).await;
    let cancel = CancelToken::new();

    fixture.change(false);
    let entry = fixture.entry(&cancel).await;

    let wrapped = fixture.wrapped_runner(
        "sequence=$(wc -l < \"$root/scope-log\" | tr -d ' ')\n\
         printf '%s\\0' \"$@\" > \"$root/arguments-$sequence\"",
        "",
    );

    let snap = diff(
        &wrapped,
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel,
    )
    .await
    .expect("快照读取应成功");
    assert_eq!(snap.parsed_diff.as_ref().unwrap().files.len(), 1);

    let cmds = fixture.commands();
    assert_eq!(
        cmds,
        vec![
            "status".to_owned(),
            "diff".to_owned(),
            "diff".to_owned(),
            "status".to_owned(),
        ]
    );

    for (index, command) in cmds.iter().enumerate() {
        let raw = std::fs::read(
            fixture
                .repo
                .path()
                .join(format!(".git/arguments-{}", index + 1)),
        )
        .expect("读取记录参数失败");
        let args: Vec<String> = raw
            .split(|&byte| byte == 0)
            .filter(|seg| !seg.is_empty())
            .map(|seg| String::from_utf8_lossy(seg).into_owned())
            .collect();

        let start = args
            .iter()
            .position(|arg| arg == "--no-literal-pathspecs")
            .expect("应包含 --no-literal-pathspecs");
        let query = &args[start..];

        assert_eq!(crate::git::git_command_name(query), Some(command.as_str()));
        assert!(crate::git::is_git_read_only(query));
    }
}

/// 在 Unix 上验证 `apply --check` 后的第二次快照校验：目标改动拦截并跳过正式 `apply`，仅旁支改动放行。
#[cfg(unix)]
#[tokio::test]
async fn second_snapshot_validation_after_apply_check() {
    let fixture = ScopeFixture::prepare("node", "node/sub/a.txt", "sha1", &[]).await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    for target_changes in [true, false] {
        let _ = std::fs::remove_file(fixture.repo.path().join(".git/scope-log"));
        fixture.change(false);
        let entry = fixture.entry(&cancel).await;
        let snap = diff(
            &runner,
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            DiffOptions::DEFAULT_WARNING_KILOBYTES,
            false,
            cancel.clone(),
        )
        .await
        .expect("读取基线 Diff 失败");

        let hook = if target_changes {
            "if [ \"$kind\" = check ]; then printf 'externally changed\\n' > \"$repo/node/sub/a.txt\"; fi"
        } else {
            "if [ \"$kind\" = check ]; then\n\
                 printf 'new sibling\\n' > \"$repo/node/sub/sibling\"\n\
                 \"$git_bin\" -C \"$repo\" add -- node/sub/sibling\n\
             fi"
        };

        let wrapped = fixture.wrapped_runner("", hook);
        let req = build_apply_request(
            &entry,
            DiffSide::Unstaged,
            DiffOptions::default(),
            &snap,
            0,
            Vec::new(),
            false,
        );

        if target_changes {
            let err = apply(&wrapped, &req, cancel.clone())
                .await
                .expect_err("check 后目标变化应报 StaleSnapshot");
            assert_eq!(
                err,
                WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
            );
            assert!(!fixture.commands().iter().any(|cmd| cmd == "apply"));
            assert_eq!(
                runner
                    .run(
                        &["show".to_owned(), ":node/sub/a.txt".to_owned()],
                        None,
                        cancel.clone(),
                    )
                    .await
                    .expect("读取目标索引失败"),
                ScopeFixture::original().as_bytes()
            );
            continue;
        }

        apply(&wrapped, &req, cancel.clone())
            .await
            .expect("仅旁支变化时正式写入应成功");
        assert_eq!(
            fixture
                .commands()
                .iter()
                .filter(|cmd| *cmd == "apply")
                .count(),
            1
        );
        assert_eq!(
            runner
                .run(
                    &["show".to_owned(), ":node/sub/sibling".to_owned()],
                    None,
                    cancel.clone(),
                )
                .await
                .expect("读取旁支索引失败"),
            b"new sibling\n"
        );
        assert_eq!(
            std::fs::read(fixture.repo.path().join("node/sub/sibling"))
                .expect("读取旁支工作区失败"),
            b"new sibling\n"
        );
    }
}

/// 在 Unix 上验证畸形旁支状态记录在过滤前即抛 `StatusParseError`，且合法旁支增删改不影响目标指纹。
#[cfg(unix)]
#[tokio::test]
async fn malformed_sibling_status_rejected_before_filtering_and_sibling_lifecycle() {
    let fixture = ScopeFixture::prepare("node", "node/sub/a.txt", "sha1", &[]).await;
    let runner = fixture.runner();
    let cancel = CancelToken::new();

    fixture.change(false);
    fixture.repo.write_file("node/branch/file", b"branch\n");
    runner
        .run(
            &["add".to_owned(), "--".to_owned(), "node/branch".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存旁支失败");

    let entry = fixture.entry(&cancel).await;

    // 混入损坏的旁支记录必须在过滤之前就报错，不能悄悄忽略。
    let broken = fixture.wrapped_runner(
        "",
        "if [ \"$kind\" = status ]; then printf '1 broken sibling\\0' >> \"$output\"; fi",
    );
    let parse_err = diff(
        &broken,
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect_err("损坏旁支记录应报 StatusParseError");
    assert!(matches!(parse_err, WorkingCopyServiceError::StatusParse(_)));
    assert_eq!(fixture.commands(), vec!["status".to_owned()]);

    // 旁支修改、暂存、删除期间，目标快照指纹始终保持有效。
    let snap = diff(
        &runner,
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        DiffOptions::DEFAULT_WARNING_KILOBYTES,
        false,
        cancel.clone(),
    )
    .await
    .expect("读取基线快照失败");

    fixture
        .repo
        .write_file("node/branch/file", b"changed branch\n");
    assert!(
        is_current(
            &runner,
            &entry,
            DiffOptions::default(),
            &snap.fingerprint,
            cancel.clone(),
        )
        .await
        .expect("is_current 应成功")
    );

    runner
        .run(
            &["add".to_owned(), "--".to_owned(), "node/branch".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存旁支修改失败");
    assert!(
        is_current(
            &runner,
            &entry,
            DiffOptions::default(),
            &snap.fingerprint,
            cancel.clone(),
        )
        .await
        .expect("is_current 应成功")
    );

    std::fs::remove_dir_all(fixture.repo.path().join("node/branch")).expect("删除旁支目录失败");
    runner
        .run(
            &[
                "add".to_owned(),
                "--all".to_owned(),
                "--".to_owned(),
                "node/branch".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存旁支删除失败");
    assert!(
        is_current(
            &runner,
            &entry,
            DiffOptions::default(),
            &snap.fingerprint,
            cancel.clone(),
        )
        .await
        .expect("is_current 应成功")
    );

    // 目标自身被暂存后旧快照立即失效。
    runner
        .run(
            &["add".to_owned(), "--".to_owned(), fixture.new_path.clone()],
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存目标失败");
    assert!(
        !is_current(
            &runner,
            &entry,
            DiffOptions::default(),
            &snap.fingerprint,
            cancel.clone(),
        )
        .await
        .expect("is_current 应成功")
    );

    let req = build_apply_request(
        &entry,
        DiffSide::Unstaged,
        DiffOptions::default(),
        &snap,
        0,
        Vec::new(),
        false,
    );
    let stale_err = apply(&runner, &req, cancel)
        .await
        .expect_err("目标暂存后应用旧快照应报错");
    assert_eq!(
        stale_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    );
}

/// 验证同路径双记录（暂存删除 + 未跟踪）完整保留，且 `WorkingCopyDiffScope::has_same_paths` 按原始字节区分 NFC 与 NFD。
#[tokio::test]
async fn scope_preserves_duplicate_records_and_has_same_paths_is_byte_exact() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    repo.write_file("file", b"file\n");
    repo.commit_all("base");
    runner
        .run(
            &[
                "rm".to_owned(),
                "--cached".to_owned(),
                "--".to_owned(),
                "file".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("rm --cached 失败");

    let tracked_entry = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败")
        .entries
        .into_iter()
        .find(|entry| entry.kind == StatusEntryKind::Tracked)
        .expect("应存在已跟踪删除条目");

    let scope = diff_scope(&runner, &tracked_entry, cancel.clone())
        .await
        .expect("diff_scope 应成功");
    let parsed = parse_status_records(&scope.status).expect("解析 scope 状态字节失败");
    let entries: Vec<&StatusEntry> = parsed
        .records
        .iter()
        .filter_map(|rec| rec.entry.as_ref())
        .collect();

    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, "file");
    assert_eq!(entries[1].path, "file");
    assert_eq!(entries[0].staged, Some(FileChange::Deleted));
    assert_eq!(entries[1].kind, StatusEntryKind::Untracked);

    let raw_status = runner
        .run(
            &[
                "status".to_owned(),
                "--porcelain=v2".to_owned(),
                "-z".to_owned(),
                "--untracked-files=all".to_owned(),
            ],
            None,
            cancel,
        )
        .await
        .expect("读取原始状态失败");
    assert_eq!(scope.status, raw_status);

    // 路径比较严格区分 NFC 与 NFD 原始 UTF-8 字节。
    let nfc = WorkingCopyDiffScope {
        status: Vec::new(),
        staged: vec!["café".to_owned()],
        unstaged: vec!["new".to_owned()],
    };
    let nfd = WorkingCopyDiffScope {
        status: Vec::new(),
        staged: vec!["cafe\u{301}".to_owned()],
        unstaged: vec!["new".to_owned()],
    };

    assert!(!nfc.has_same_paths(&nfd));
    assert!(nfc.has_same_paths(&nfc));
}
