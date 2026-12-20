//! `submodules` 模块跨平台单元测试（纯解析规则 + 隔离 `TempGitRepo` 集成测试）。

use std::cmp::Ordering;
use std::fs::OpenOptions;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::files::strip_windows_verbatim_prefix;
use crate::git::test_support::{TempGitRepo, build_isolated_git_environment};
use crate::git::{
    GitError, GitExecutionError, GitExecutionOptions, GitOperationEvent, GitOperationSink,
    GitOutputEvent, GitRunner, LocalGitSettings, git_command_name, is_git_read_only,
};
use crate::runtime::CancelToken;
use crate::undo::{RepositoryState, capture};

use super::queries::normalize_git_path;
use super::{
    StatusRecord, Submodule, SubmoduleConfigurationScope, SubmoduleFetchMode, SubmoduleIgnoreMode,
    SubmoduleOption, SubmoduleProblem, SubmoduleRevision, SubmoduleServiceError, SubmoduleSettings,
    SubmoduleState, SubmoduleSummary, SubmoduleUpdateStrategy, add, addition_record, checkout,
    checkout_record, delete, fetch, initialize, list, local_option_change, local_url_change,
    move_submodule, natural_cmp, parse_fetch_mode, parse_gitlinks, parse_ignore_mode,
    parse_revisions, parse_settings, parse_status, parse_update_strategy, relative_path,
    remote_url, removal_record, remove_git_directory, rename, repair, resolved_url, revision_name,
    revisions, set_option, set_url, staged_record, summary, superproject, synchronize, undo_add,
    undo_checkout, undo_delete, undo_move, undo_rename, undo_setting_change, update,
};

/// 记录实时 `GitOperationEvent` 的测试接收端。
#[derive(Default)]
struct RecordingOperationSink {
    /// 收到的 `Started` 事件计数。
    started_count: AtomicUsize,

    /// 收集到的标准输出与标准错误合并文本。
    output: Mutex<Vec<u8>>,
}

impl RecordingOperationSink {
    /// 读取已收到的输出文本快照。
    fn text(&self) -> String {
        let bytes = self.output.lock().expect("sink lock");
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl GitOperationSink for RecordingOperationSink {
    fn on_event(&self, event: GitOperationEvent) {
        match event {
            GitOperationEvent::Started => {
                self.started_count.fetch_add(1, AtomicOrdering::Relaxed);
            }

            GitOperationEvent::Output(GitOutputEvent::Stdout(chunk))
            | GitOperationEvent::Output(GitOutputEvent::Stderr(chunk)) => {
                self.output
                    .lock()
                    .expect("sink lock")
                    .extend_from_slice(&chunk);
            }
        }
    }
}

/// 由隔离上游仓库与父仓库组成的子模块测试夹具。
struct SubmoduleFixture {
    /// 上游仓库（保留句柄以确保生命周期结束时清理目录）。
    upstream: TempGitRepo,

    /// 父仓库（保留句柄以确保生命周期结束时清理目录）。
    parent: TempGitRepo,

    /// 指向 `upstream` 工作区的跨平台 URL 路径字符串。
    upstream_url: String,

    /// 上游仓库最新提交的完整哈希。
    upstream_head: String,

    /// 注入临时全局 `protocol.file.allow=always` 的父仓库执行器。
    runner: GitRunner,
}

impl SubmoduleFixture {
    /// 创建并初始化带两个上游提交与一个父仓库提交的隔离测试环境。
    async fn new() -> Self {
        let upstream = TempGitRepo::new();
        let parent = TempGitRepo::new();

        upstream.write_file("a.txt", b"\xe4\xb8\x80\n");
        upstream.commit_all("第 1 个提交");

        upstream.write_file("a.txt", b"\xe4\xba\x8c\n");
        upstream.commit_all("第 2 个提交");

        parent.write_file("README", b"\xe7\x88\xb6\n");
        parent.commit_all("父仓库");

        // 在父仓库临时根目录写入隔离全局 gitconfig，允许测试通过本地 `file` 协议克隆子模块。
        let global_config = parent
            .path()
            .parent()
            .expect("parent root")
            .join("global.gitconfig");

        std::fs::write(&global_config, b"[protocol \"file\"]\n\tallow = always\n")
            .expect("write global gitconfig");

        let runner = Self::runner_with_global_config(&parent, parent.path(), &global_config);
        let upstream_runner =
            Self::runner_with_global_config(&upstream, upstream.path(), &global_config);

        let head_bytes = upstream_runner
            .run(
                &["rev-parse".to_owned(), "HEAD".to_owned()],
                None,
                CancelToken::new(),
            )
            .await
            .expect("读取上游 HEAD 失败");

        let upstream_head = String::from_utf8_lossy(&head_bytes)
            .trim_end_matches(['\r', '\n'])
            .to_owned();

        let upstream_url = strip_windows_verbatim_prefix(upstream.path())
            .to_string_lossy()
            .replace('\\', "/");

        Self {
            upstream,
            parent,
            upstream_url,
            upstream_head,
            runner,
        }
    }

    /// 构造指向指定目录并加载临时全局 gitconfig 的隔离 `GitRunner`。
    fn runner_at(&self, dir: &Path) -> GitRunner {
        let global_config = self
            .parent
            .path()
            .parent()
            .expect("parent root")
            .join("global.gitconfig");

        Self::runner_with_global_config(&self.parent, dir, &global_config)
    }

    /// 构造以指定全局配置文件替代空设备的隔离 `GitRunner`。
    fn runner_with_global_config(
        repo: &TempGitRepo,
        target_dir: &Path,
        global_config: &Path,
    ) -> GitRunner {
        let home_dir = repo.path().parent().expect("repo root").join("home");
        let mut env = build_isolated_git_environment(&home_dir);
        let global_str = strip_windows_verbatim_prefix(global_config)
            .to_string_lossy()
            .into_owned();

        for entry in &mut env.overrides {
            if entry.key == "GIT_CONFIG_GLOBAL" {
                entry.value = Some(global_str.clone());
            }
        }

        GitRunner::new_local(target_dir.to_string_lossy(), Arc::clone(repo.runtime()))
            .with_base_environment(env)
            .with_fixed_settings(LocalGitSettings {
                git_executable: repo.git_executable().to_owned(),
                ..LocalGitSettings::default()
            })
    }
}

/// 对齐 Swift `SubmoduleSnapshot` 的完整仓库快照，用于核对撤销前后状态、`.gitmodules` 原文、本地配置与分支完全复原。
#[derive(Debug, PartialEq, Eq)]
struct SubmoduleSnapshot {
    /// 引用、索引、储藏与工作区快照。
    state: RepositoryState,

    /// `.gitmodules` 的原始字节；不存在时为 `None`。
    file: Option<Vec<u8>>,

    /// 本地配置中子模块各段的原始 `config -z` 输出。
    settings: Vec<u8>,

    /// 第一个已检出子模块的当前分支名；分离 HEAD 为空串，无已检出子模块为 `None`。
    branch: Option<String>,
}

impl SubmoduleSnapshot {
    /// 采集父仓库当前快照。
    async fn capture(fixture: &SubmoduleFixture) -> Self {
        let cancel = CancelToken::new();

        let state = capture(&fixture.runner, cancel.clone())
            .await
            .expect("捕获撤销快照失败");

        let file = std::fs::read(fixture.parent.path().join(".gitmodules")).ok();

        let settings_res = fixture
            .runner
            .execute(
                &[
                    "config".to_owned(),
                    "-z".to_owned(),
                    "--local".to_owned(),
                    "--get-regexp".to_owned(),
                    r"^submodule\.".to_owned(),
                ],
                None,
                &GitExecutionOptions {
                    accepted_exit_codes: vec![0, 1],
                    ..Default::default()
                },
                None,
                cancel.clone(),
            )
            .await
            .expect("读取本地子模块配置失败");

        let items = list(&fixture.runner, cancel.clone())
            .await
            .expect("列出子模块失败");

        let branch = if let Some(populated) = items.into_iter().find(Submodule::is_populated) {
            let output = fixture
                .runner
                .run(
                    &[
                        "-C".to_owned(),
                        populated.path,
                        "branch".to_owned(),
                        "--show-current".to_owned(),
                    ],
                    None,
                    cancel,
                )
                .await
                .expect("读取子模块当前分支失败");

            Some(
                String::from_utf8_lossy(&output)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned(),
            )
        } else {
            None
        };

        Self {
            state,
            file,
            settings: settings_res.stdout,
            branch,
        }
    }
}

/// 将静态切片转换为 `Vec<String>`。
fn str_args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

// MARK: - Pure Parsing Unit Tests

#[test]
fn parse_modes_and_strategies_handle_aliases_case_and_unknown_values() {
    assert_eq!(
        parse_fetch_mode("on-demand"),
        Some(SubmoduleFetchMode::OnDemand)
    );
    assert_eq!(
        parse_fetch_mode("ON-DEMAND"),
        Some(SubmoduleFetchMode::OnDemand)
    );

    for truthy in ["true", "TRUE", "yes", "on", "1"] {
        assert_eq!(parse_fetch_mode(truthy), Some(SubmoduleFetchMode::Always));
    }

    for falsy in ["false", "False", "no", "off", "0"] {
        assert_eq!(parse_fetch_mode(falsy), Some(SubmoduleFetchMode::Never));
    }

    assert_eq!(parse_fetch_mode("maybe"), None);
    assert_eq!(parse_fetch_mode(""), None);

    assert_eq!(SubmoduleFetchMode::Always.as_str(), "true");
    assert_eq!(SubmoduleFetchMode::OnDemand.as_str(), "on-demand");
    assert_eq!(SubmoduleFetchMode::Never.as_str(), "false");

    assert_eq!(parse_ignore_mode("all"), Some(SubmoduleIgnoreMode::All));
    assert_eq!(parse_ignore_mode("ALL"), Some(SubmoduleIgnoreMode::All));
    assert_eq!(parse_ignore_mode("Dirty"), Some(SubmoduleIgnoreMode::Dirty));
    assert_eq!(
        parse_ignore_mode("untracked"),
        Some(SubmoduleIgnoreMode::Untracked)
    );
    assert_eq!(
        parse_ignore_mode("NONE"),
        Some(SubmoduleIgnoreMode::Nothing)
    );
    assert_eq!(parse_ignore_mode("other"), None);

    assert_eq!(SubmoduleIgnoreMode::All.as_str(), "all");
    assert_eq!(SubmoduleIgnoreMode::Dirty.as_str(), "dirty");
    assert_eq!(SubmoduleIgnoreMode::Untracked.as_str(), "untracked");
    assert_eq!(SubmoduleIgnoreMode::Nothing.as_str(), "none");

    assert_eq!(
        parse_update_strategy("REBASE"),
        Some(SubmoduleUpdateStrategy::Rebase)
    );
    assert_eq!(
        parse_update_strategy("merge"),
        Some(SubmoduleUpdateStrategy::Merge)
    );
    assert_eq!(
        parse_update_strategy("Checkout"),
        Some(SubmoduleUpdateStrategy::Checkout)
    );
    assert_eq!(
        parse_update_strategy("none"),
        Some(SubmoduleUpdateStrategy::Skip)
    );
    assert_eq!(parse_update_strategy("!custom-script"), None);
    assert_eq!(parse_update_strategy("unknown"), None);

    assert_eq!(SubmoduleUpdateStrategy::Rebase.as_str(), "rebase");
    assert_eq!(SubmoduleUpdateStrategy::Merge.as_str(), "merge");
    assert_eq!(SubmoduleUpdateStrategy::Checkout.as_str(), "checkout");
    assert_eq!(SubmoduleUpdateStrategy::Skip.as_str(), "none");
}

#[test]
fn parse_settings_handles_dots_valueless_booleans_order_and_errors() {
    let input = concat!(
        "submodule.recurse\ntrue\0",
        "submodule.\0",
        "submodule.a.b.path\nlib/a.b\0",
        "submodule.a.b.url\n../a\0",
        "submodule.a.b.fetchrecursesubmodules\0",
        "submodule.c.ignore\nDirty\0",
        "submodule.c.update\n\0",
    );

    let parsed = parse_settings(input.as_bytes()).expect("合法配置应解析成功");
    let names: Vec<&str> = parsed.iter().map(|(name, _)| name.as_str()).collect();

    assert_eq!(names, vec!["a.b", "c"]);
    assert_eq!(
        parsed[0].1,
        SubmoduleSettings {
            path: Some("lib/a.b".to_owned()),
            url: Some("../a".to_owned()),
            fetch_recurse_submodules: Some("true".to_owned()),
            ignore: None,
            update: None,
        }
    );

    assert_eq!(parsed[1].1.ignore.as_deref(), Some("Dirty"));
    assert_eq!(parsed[1].1.update, None);

    assert_eq!(parse_settings(b"").expect("空输入应返回空列表"), Vec::new());

    assert_eq!(
        parse_settings(b"core.bare\ntrue\0"),
        Err(SubmoduleServiceError::MalformedOutput("config".to_owned()))
    );
    assert_eq!(
        parse_settings(b"submodule.a.path\nlib"),
        Err(SubmoduleServiceError::MalformedOutput("config".to_owned()))
    );
}

#[test]
fn resolved_url_handles_urls_scp_posix_windows_drives_and_bounds() {
    assert_eq!(
        resolved_url("../lib", "https://example.com/a/b/super.git").as_deref(),
        Some("https://example.com/a/b/lib")
    );
    assert_eq!(
        resolved_url("./lib/", "https://example.com/a/").as_deref(),
        Some("https://example.com/a/lib")
    );
    assert_eq!(
        resolved_url("../../x.git", "git@example.com:team/repo.git").as_deref(),
        Some("git@example.com:x.git")
    );
    assert_eq!(
        resolved_url("../lib", "/srv/git/super").as_deref(),
        Some("/srv/git/lib")
    );

    // Windows 盘符路径不能被误判为 scp 的 `<host>:` 分隔符。
    assert_eq!(
        resolved_url("../lib", "C:/srv/git/super").as_deref(),
        Some("C:/srv/git/lib")
    );
    assert_eq!(
        resolved_url("../lib", r"C:\srv\git\super").as_deref(),
        Some("C:/srv/git/lib")
    );
    assert_eq!(
        resolved_url("../lib", "C:/super").as_deref(),
        Some("C:/lib")
    );
    assert_eq!(
        resolved_url("../../lib", "C:/super").as_deref(),
        Some("lib")
    );

    assert_eq!(resolved_url("../lib", "super").as_deref(), Some("lib"));
    assert_eq!(resolved_url("../../lib", "super"), None);
    assert_eq!(
        resolved_url("https://example.com/x", "/srv").as_deref(),
        Some("https://example.com/x")
    );
}

#[test]
fn parse_gitlinks_filters_mode_handles_conflicts_special_paths_and_errors() {
    let input = concat!(
        "100644 aaaa 0\ta.txt\0",
        "160000 bbbb 0\t子 模块/x\0",
        "160000 cccc 2\t冲突 路径\0",
        "160000 dddd 3\t冲突 路径\0",
    );

    let gitlinks = parse_gitlinks(input.as_bytes()).expect("合法 gitlinks 应解析成功");

    assert_eq!(gitlinks.len(), 2);
    assert_eq!(gitlinks.get("子 模块/x"), Some(&Some("bbbb".to_owned())));
    assert_eq!(gitlinks.get("冲突 路径"), Some(&None));

    assert!(parse_gitlinks(b"").expect("空输入应返回空表").is_empty());

    assert_eq!(
        parse_gitlinks(b"160000 x 0\0"),
        Err(SubmoduleServiceError::MalformedOutput(
            "ls-files".to_owned()
        ))
    );
    assert_eq!(
        parse_gitlinks(b"160000 x 0\ta.txt"),
        Err(SubmoduleServiceError::MalformedOutput(
            "ls-files".to_owned()
        ))
    );
}

#[test]
fn parse_status_supports_sha1_sha256_crlf_special_paths_and_errors() {
    let sha256 = "a".repeat(64);
    let sha1 = "b".repeat(40);
    let zero_sha1 = "0".repeat(40);

    let output = format!(
        "+{sha256} 路 径 (x) (heads/main)\r\n-{sha1} 换\n行\r\nU{zero_sha1} 冲突\n {sha1} 干净 (v1.0)\n"
    );

    let paths = vec![
        "路 径 (x)".to_owned(),
        "换\n行".to_owned(),
        "冲突".to_owned(),
        "干净".to_owned(),
        "路".to_owned(),
    ];

    let records = parse_status(output.as_bytes(), &paths).expect("状态输出应解析成功");

    assert_eq!(
        records.get("路 径 (x)"),
        Some(&StatusRecord {
            state: SubmoduleState::Updated,
            commit: sha256,
        })
    );
    assert_eq!(
        records.get("换\n行").map(|rec| rec.state),
        Some(SubmoduleState::Uninitialized)
    );
    assert_eq!(
        records.get("冲突").map(|rec| rec.state),
        Some(SubmoduleState::Unmerged)
    );
    assert_eq!(
        records.get("干净").map(|rec| rec.state),
        Some(SubmoduleState::Clean)
    );
    assert!(!records.contains_key("路"));

    assert_eq!(
        parse_status(b"*abc lib\n", &["lib".to_owned()]),
        Err(SubmoduleServiceError::MalformedOutput(
            "submodule".to_owned()
        ))
    );
    assert_eq!(
        parse_status(b" abcdef other\n", &["lib".to_owned()]),
        Err(SubmoduleServiceError::MalformedOutput(
            "submodule".to_owned()
        ))
    );
}

#[test]
fn parse_revisions_orders_branches_then_tags_naturally_and_handles_crlf() {
    let oid1 = "1".repeat(40);
    let oid2 = "2".repeat(40);
    let tag_obj = "3".repeat(40);
    let peeled = "4".repeat(40);

    // 停在分支 `main` 上时，标签即使指向同一提交也不标为当前版本。
    let branch_head_output = format!(
        "refs/tags/旧版\0\0{oid2}\0\r\n\
         refs/tags/v10\0\0{oid2}\0\r\n\
         refs/tags/v2\0\0{tag_obj}\0{peeled}\r\n\
         refs/tags/1.0\0\0{oid2}\0\n\
         refs/heads/main\0*\0{oid1}\0\n\
         refs/heads/alpha\0 \0{oid2}\0\n"
    );

    let on_branch =
        parse_revisions(branch_head_output.as_bytes(), Some(&oid1)).expect("分支状态解析失败");

    assert_eq!(
        on_branch,
        vec![
            SubmoduleRevision {
                reference: "refs/heads/alpha".to_owned(),
                is_current: false,
            },
            SubmoduleRevision {
                reference: "refs/heads/main".to_owned(),
                is_current: true,
            },
            SubmoduleRevision {
                reference: "refs/tags/1.0".to_owned(),
                is_current: false,
            },
            SubmoduleRevision {
                reference: "refs/tags/v2".to_owned(),
                is_current: false,
            },
            SubmoduleRevision {
                reference: "refs/tags/v10".to_owned(),
                is_current: false,
            },
            SubmoduleRevision {
                reference: "refs/tags/旧版".to_owned(),
                is_current: false,
            },
        ]
    );

    assert_eq!(natural_cmp("1.0", "旧版"), Ordering::Less);
    assert_eq!(natural_cmp("v2", "v10"), Ordering::Less);

    // 分离 HEAD 指向附注标签的 `*objectname`（即 `peeled`）时，该标签应标为当前版本。
    let detached_output = format!(
        "refs/heads/main\0 \0{oid1}\0\r\n\
         refs/tags/v2\0\0{tag_obj}\0{peeled}\r\n\
         refs/tags/1.0\0\0{oid2}\0\r\n"
    );

    let detached =
        parse_revisions(detached_output.as_bytes(), Some(&peeled)).expect("分离 HEAD 解析失败");

    assert!(!detached[0].is_current);
    assert!(!detached[1].is_current);
    assert!(detached[2].is_current);

    assert_eq!(
        parse_revisions(b"refs/heads/main\0*\0not-an-oid\0\n", None),
        Err(SubmoduleServiceError::MalformedOutput(
            "for-each-ref".to_owned()
        ))
    );
}

#[test]
fn staged_record_relative_path_and_command_dispatch() {
    let oid = "a".repeat(40);

    assert_eq!(staged_record(b""), Ok(None));
    assert_eq!(
        staged_record(format!("100644 {oid} 0\t.gitmodules\0").as_bytes()),
        Ok(Some(format!("100644 {oid}")))
    );
    assert_eq!(
        staged_record(format!("100644 {oid} 0 .gitmodules\0").as_bytes()),
        Err(SubmoduleServiceError::MalformedOutput(
            "ls-files".to_owned()
        ))
    );
    assert_eq!(
        staged_record(format!("100644 {oid} 2\t.gitmodules\0").as_bytes()),
        Err(SubmoduleServiceError::UnresolvedConflicts)
    );

    assert_eq!(relative_path("/a/b/c", "/a/d/e"), "../../d/e");
    assert_eq!(relative_path("/a/b", "/a/b"), ".");
    assert_eq!(
        relative_path(r"C:\Repo\Sub", "c:/Repo/Modules/lib"),
        "../Modules/lib"
    );

    assert!(is_git_read_only(&str_args(&[
        "submodule--helper",
        "status"
    ])));
    assert!(is_git_read_only(&str_args(&[
        "--literal-pathspecs",
        "submodule--helper",
        "status",
        "--",
        "lib"
    ])));
    assert!(!is_git_read_only(&str_args(&[
        "submodule",
        "update",
        "--init"
    ])));
    assert!(is_git_read_only(&str_args(&[
        "-C",
        "config",
        "config",
        "-z",
        "--local",
        "--get-regexp",
        "x"
    ])));
    assert!(is_git_read_only(&str_args(&[
        "-C",
        "lib",
        "status",
        "--porcelain=v2"
    ])));
    assert!(!is_git_read_only(&str_args(&[
        "-C", "lib", "checkout", "main"
    ])));
    assert_eq!(
        git_command_name(&str_args(&["-C", "lib", "fetch", "--all"])),
        Some("fetch")
    );
}

// MARK: - TempGitRepo Integration Tests

#[tokio::test]
async fn add_list_summary_superproject_revisions_checkout_and_options() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();

    add(
        &fixture.runner,
        &fixture.upstream_url,
        "依赖/my lib",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加子模块失败");

    let items = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取子模块列表失败");

    assert_eq!(items.len(), 1);
    let added = &items[0];
    assert_eq!(added.name, "依赖/my lib");
    assert_eq!(added.path, "依赖/my lib");
    assert!(added.is_valid() && added.is_initialized() && !added.needs_synchronizing);
    assert_eq!(added.state, SubmoduleState::Clean);
    assert_eq!(
        added.pointer.as_deref(),
        Some(fixture.upstream_head.as_str())
    );
    assert_eq!(
        added.checked_out.as_deref(),
        Some(fixture.upstream_head.as_str())
    );

    assert_eq!(
        summary(
            &fixture.runner,
            &added.path,
            added.state,
            added.pointer.as_deref(),
            cancel.clone(),
        )
        .await
        .expect("读取概况失败"),
        SubmoduleSummary {
            changes: 0,
            ahead: 0,
            behind: 0,
        }
    );

    // 验证子模块内读取 `superproject` 与父仓库读取 `superproject` 各自结果。
    let child_runner = fixture.runner_at(&fixture.parent.path().join("依赖/my lib"));
    let super_path = superproject(&child_runner, cancel.clone())
        .await
        .expect("读取父仓库路径失败")
        .expect("子模块应返回父仓库路径");

    assert_eq!(
        normalize_git_path(&super_path),
        normalize_git_path(&fixture.parent.path().to_string_lossy())
    );
    assert_eq!(
        superproject(&fixture.runner, cancel.clone())
            .await
            .expect("父仓库查询 superproject 失败"),
        None
    );

    // 制造未跟踪文件并检出旧提交后，制造分叉提交以覆盖并发 `ahead/behind` 读取。
    fixture.parent.write_file("依赖/my lib/新 文件.txt", b"x\n");
    fixture
        .runner
        .run(
            &str_args(&["-C", "依赖/my lib", "checkout", "-q", "HEAD~1"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("子模块检出旧提交失败");

    let updated = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取更新后清单失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert_eq!(updated.state, SubmoduleState::Updated);
    assert_eq!(
        summary(
            &fixture.runner,
            &updated.path,
            updated.state,
            updated.pointer.as_deref(),
            cancel.clone(),
        )
        .await
        .expect("读取 Updated 概况失败"),
        SubmoduleSummary {
            changes: 1,
            ahead: 0,
            behind: 1,
        }
    );

    // 核对分离 HEAD 与自然排序后的标签/分支版本列表与名称。
    fixture
        .runner
        .run(
            &str_args(&["-C", "依赖/my lib", "tag", "旧版"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("打旧版标签失败");

    let revs = revisions(
        &fixture.runner,
        &updated.path,
        updated.checked_out.as_deref(),
        cancel.clone(),
    )
    .await
    .expect("读取子模块版本列表失败");

    assert_eq!(
        revs,
        vec![
            SubmoduleRevision {
                reference: "refs/heads/main".to_owned(),
                is_current: false,
            },
            SubmoduleRevision {
                reference: "refs/tags/旧版".to_owned(),
                is_current: true,
            },
        ]
    );

    let checked_out = updated.checked_out.as_deref().expect("应有检出提交");
    fixture
        .runner
        .run(
            &str_args(&["-C", "依赖/my lib", "tag", "1.0"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("打 1.0 标签失败");

    assert_eq!(
        revision_name(&fixture.runner, &updated.path, checked_out, cancel.clone())
            .await
            .expect("读取检出提交版本名失败")
            .as_deref(),
        Some("1.0")
    );
    assert_eq!(
        revision_name(
            &fixture.runner,
            &updated.path,
            &fixture.upstream_head,
            cancel.clone()
        )
        .await
        .expect("读取无标签提交版本名失败"),
        None
    );

    // 检出 `main` 分支后无论查询哪个提交都返回当前分支名。
    checkout(&fixture.runner, &updated.path, &revs[0], cancel.clone())
        .await
        .expect("检出 main 失败");

    let clean = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取检出后列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert_eq!(clean.state, SubmoduleState::Clean);
    assert_eq!(
        revision_name(
            &fixture.runner,
            &clean.path,
            &fixture.upstream_head,
            cancel.clone()
        )
        .await
        .expect("读取分支名失败")
        .as_deref(),
        Some("main")
    );

    // 核对 `set_url`、`set_option` 的 shared/local 优先级以及 unset 缺失项不报错。
    assert!(clean.fetch_mode().is_none());
    assert!(clean.ignore_mode().is_none());
    assert!(clean.update_strategy().is_none());

    set_option(
        &fixture.runner,
        &clean.name,
        SubmoduleOption::FetchRecurseSubmodules,
        Some("false"),
        SubmoduleConfigurationScope::Shared,
        cancel.clone(),
    )
    .await
    .expect("设置共享 fetch 选项失败");

    set_option(
        &fixture.runner,
        &clean.name,
        SubmoduleOption::Ignore,
        Some("dirty"),
        SubmoduleConfigurationScope::Shared,
        cancel.clone(),
    )
    .await
    .expect("设置共享 ignore 选项失败");

    set_option(
        &fixture.runner,
        &clean.name,
        SubmoduleOption::Update,
        Some("rebase"),
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("设置本地 update 选项失败");

    set_option(
        &fixture.runner,
        &clean.name,
        SubmoduleOption::FetchRecurseSubmodules,
        Some("on-demand"),
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("设置本地 fetch 选项失败");

    let configured = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取配置后列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert_eq!(configured.fetch_mode(), Some(SubmoduleFetchMode::OnDemand));
    assert_eq!(
        configured
            .shared
            .as_ref()
            .and_then(|item| item.fetch_recurse_submodules.as_deref()),
        Some("false")
    );
    assert_eq!(configured.ignore_mode(), Some(SubmoduleIgnoreMode::Dirty));
    assert_eq!(
        configured.update_strategy(),
        Some(SubmoduleUpdateStrategy::Rebase)
    );

    set_option(
        &fixture.runner,
        &configured.name,
        SubmoduleOption::FetchRecurseSubmodules,
        None,
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("清除本地 fetch 选项失败");

    set_option(
        &fixture.runner,
        &configured.name,
        SubmoduleOption::Ignore,
        None,
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("清除未设置的本地 ignore 选项不应失败");

    let after_unset = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取 unset 后列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert_eq!(after_unset.fetch_mode(), Some(SubmoduleFetchMode::Never));
    assert_eq!(after_unset.ignore_mode(), Some(SubmoduleIgnoreMode::Dirty));

    set_url(
        &fixture.runner,
        &after_unset.name,
        "https://example.com/override.git",
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("修改本地 URL 失败");

    let after_url = list(&fixture.runner, cancel)
        .await
        .expect("读取改 URL 后列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert_eq!(after_url.url(), Some("https://example.com/override.git"));
    assert!(after_url.needs_synchronizing);
}

#[tokio::test]
async fn incomplete_and_repair() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();

    // 直接克隆到工作区并加入索引：只有指针没有 `.gitmodules` 配置。
    fixture
        .runner
        .run(
            &str_args(&["clone", "-q", &fixture.upstream_url, "内 嵌"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("克隆内嵌仓库失败");

    fixture
        .runner
        .run(&str_args(&["add", "内 嵌"]), None, cancel.clone())
        .await
        .expect("暂存内嵌仓库失败");

    let embedded = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取列表失败")
        .into_iter()
        .next()
        .expect("应列出不完整子模块");

    assert_eq!(
        embedded.problem,
        Some(SubmoduleProblem::MissingConfiguration)
    );
    assert_eq!(embedded.name, "内 嵌");

    repair(
        &fixture.runner,
        &embedded.name,
        &embedded.path,
        embedded.problem,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("修复 MissingConfiguration 失败");

    let repaired = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取修复后列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert!(repaired.is_valid() && repaired.is_initialized());
    assert_eq!(
        repaired.shared.as_ref().and_then(|s| s.url.as_deref()),
        Some(fixture.upstream_url.as_str())
    );
    assert_eq!(repaired.state, SubmoduleState::Clean);

    // 移除索引指针后变为 `MissingPointer`，再经 `repair` 恢复。
    fixture
        .runner
        .run(
            &str_args(&["rm", "-q", "--cached", "--", "内 嵌"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("移除索引指针失败");

    let missing_pointer = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取缺少指针列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert_eq!(
        missing_pointer.problem,
        Some(SubmoduleProblem::MissingPointer)
    );
    assert_eq!(missing_pointer.pointer, None);

    // 缺少 `shared_url` 时应返回 `MissingRemoteUrl`。
    assert_eq!(
        repair(
            &fixture.runner,
            &missing_pointer.name,
            &missing_pointer.path,
            missing_pointer.problem,
            None,
            None,
            cancel.clone(),
        )
        .await,
        Err(SubmoduleServiceError::MissingRemoteUrl)
    );

    repair(
        &fixture.runner,
        &missing_pointer.name,
        &missing_pointer.path,
        missing_pointer.problem,
        missing_pointer
            .shared
            .as_ref()
            .and_then(|s| s.url.as_deref()),
        None,
        cancel.clone(),
    )
    .await
    .expect("修复 MissingPointer 失败");

    let restored = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取最终列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");

    assert!(restored.is_valid());
    assert_eq!(
        restored.pointer.as_deref(),
        Some(fixture.upstream_head.as_str())
    );

    // 无远端的子模块修复 `MissingConfiguration` 应报 `MissingRemoteUrl`。
    assert_eq!(
        repair(
            &fixture.runner,
            "missing-dir",
            "missing-dir",
            Some(SubmoduleProblem::MissingConfiguration),
            None,
            None,
            cancel,
        )
        .await,
        Err(SubmoduleServiceError::MissingRemoteUrl)
    );
}

#[tokio::test]
async fn structure_and_operations() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();

    add(
        &fixture.runner,
        &fixture.upstream_url,
        "lib",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加 lib 失败");
    fixture.parent.commit_all("提交 lib");

    // 移动到尚未创建的嵌套父目录并同步改名。
    move_submodule(
        &fixture.runner,
        "lib",
        "lib",
        "nested/sub/新 lib",
        true,
        cancel.clone(),
    )
    .await
    .expect("移动并改名失败");

    let moved = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取移动后列表失败");
    assert_eq!(moved[0].name, "nested/sub/新 lib");
    assert_eq!(moved[0].path, "nested/sub/新 lib");
    assert!(
        fixture
            .parent
            .path()
            .join(".git/modules/nested/sub/新 lib/HEAD")
            .exists()
    );

    // 单独改名，并测试与第二个子模块重名时的 `NameInUse` 拦截。
    rename(
        &fixture.runner,
        "nested/sub/新 lib",
        "nested/sub/新 lib",
        "自定义名",
        cancel.clone(),
    )
    .await
    .expect("重命名失败");

    add(
        &fixture.runner,
        &fixture.upstream_url,
        "other",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加 other 失败");

    assert_eq!(
        rename(
            &fixture.runner,
            "自定义名",
            "nested/sub/新 lib",
            "other",
            cancel.clone(),
        )
        .await,
        Err(SubmoduleServiceError::NameInUse("other".to_owned()))
    );

    // 共享 URL 变更触发 `needs_synchronizing`，调用 `synchronize` 后同步到本地与子模块远端。
    set_url(
        &fixture.runner,
        "自定义名",
        &fixture.upstream_url,
        SubmoduleConfigurationScope::Shared,
        cancel.clone(),
    )
    .await
    .expect("写入共享 URL 失败");

    let new_upstream = TempGitRepo::new();
    new_upstream.write_file("a.txt", b"new\n");
    new_upstream.commit_all("新上游");
    let new_url = strip_windows_verbatim_prefix(new_upstream.path())
        .to_string_lossy()
        .replace('\\', "/");

    set_url(
        &fixture.runner,
        "自定义名",
        &new_url,
        SubmoduleConfigurationScope::Shared,
        cancel.clone(),
    )
    .await
    .expect("更新共享 URL 失败");

    let unsynced = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取列表失败")
        .into_iter()
        .find(|item| item.name == "自定义名")
        .expect("应存在自定义名");
    assert!(unsynced.needs_synchronizing);

    synchronize(
        &fixture.runner,
        Some(&["nested/sub/新 lib".to_owned()]),
        cancel.clone(),
    )
    .await
    .expect("同步子模块 URL 失败");

    let synced = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取同步后列表失败")
        .into_iter()
        .find(|item| item.name == "自定义名")
        .expect("应存在自定义名");
    assert!(!synced.needs_synchronizing);
    assert_eq!(
        remote_url(&fixture.runner, &synced.path, cancel.clone())
            .await
            .expect("读取子模块远端 URL 失败")
            .as_deref(),
        Some(new_url.as_str())
    );

    // 验证 `fetch` 与进度接收端。
    new_upstream.write_file("b.txt", b"fetched\n");
    new_upstream.commit_all("新提交");

    let fetch_sink = Arc::new(RecordingOperationSink::default());
    fetch(
        &fixture.runner,
        &synced.path,
        true,
        Some(Arc::clone(&fetch_sink) as Arc<dyn GitOperationSink>),
        cancel.clone(),
    )
    .await
    .expect("子模块 fetch 失败");
    assert_eq!(fetch_sink.started_count.load(AtomicOrdering::Relaxed), 1);
    assert!(!fetch_sink.text().is_empty());

    // 暂存因 `set_url` 改动的 `.gitmodules` 后再测试 `git rm` 删除行为。
    fixture
        .runner
        .run(
            &str_args(&["add", "--", ".gitmodules"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("暂存 .gitmodules 失败");

    // 有本地改动时普通删除被 `LocalModifications` 拦截，强制删除后允许复用或移除 Git 目录。
    fixture
        .parent
        .write_file("nested/sub/新 lib/dirty.txt", b"dirty\n");

    assert_eq!(
        delete(
            &fixture.runner,
            "自定义名",
            "nested/sub/新 lib",
            None,
            false,
            false,
            cancel.clone(),
        )
        .await,
        Err(SubmoduleServiceError::LocalModifications)
    );

    delete(
        &fixture.runner,
        "自定义名",
        "nested/sub/新 lib",
        None,
        false,
        true,
        cancel.clone(),
    )
    .await
    .expect("强制删除失败");
    assert!(!fixture.parent.path().join("nested/sub/新 lib").exists());
    assert!(fixture.parent.path().join(".git/modules/自定义名").exists());

    // 路径上残留同名 Git 目录时未勾选复用应报 `GitDirectoryExists`，勾选后可复用。
    assert_eq!(
        add(
            &fixture.runner,
            &fixture.upstream_url,
            "自定义名",
            false,
            None,
            cancel.clone(),
        )
        .await,
        Err(SubmoduleServiceError::GitDirectoryExists {
            name: "自定义名".to_owned(),
        })
    );

    add(
        &fixture.runner,
        &fixture.upstream_url,
        "自定义名",
        true,
        None,
        cancel.clone(),
    )
    .await
    .expect("复用 Git 目录重新添加失败");

    // 保留工作区删除后工作区仍在，随后通过 `remove_git_directory` 清理 Git 目录。
    delete(
        &fixture.runner,
        "自定义名",
        "自定义名",
        None,
        true,
        false,
        cancel.clone(),
    )
    .await
    .expect("保留工作区删除失败");
    assert!(fixture.parent.path().join("自定义名/a.txt").exists());

    remove_git_directory(&fixture.runner, "自定义名", cancel.clone())
        .await
        .expect("清理子模块 Git 目录失败");
    assert!(!fixture.parent.path().join(".git/modules/自定义名").exists());

    // 验证 `initialize` 与 `update`。
    fixture
        .runner
        .run(
            &str_args(&["submodule", "deinit", "-q", "-f", "--", "other"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("deinit 失败");

    let deinit_item = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取 deinit 列表失败")
        .into_iter()
        .find(|item| item.path == "other")
        .expect("应存在 other");
    assert!(!deinit_item.is_initialized());
    assert_eq!(deinit_item.state, SubmoduleState::Uninitialized);

    initialize(&fixture.runner, &["other".to_owned()], cancel.clone())
        .await
        .expect("初始化失败");
    let init_item = list(&fixture.runner, cancel.clone())
        .await
        .expect("读取 init 列表失败")
        .into_iter()
        .find(|item| item.path == "other")
        .expect("应存在 other");
    assert!(init_item.is_initialized());

    update(
        &fixture.runner,
        Some(&["other".to_owned()]),
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("update 失败");
    let updated_item = list(&fixture.runner, cancel)
        .await
        .expect("读取 update 列表失败")
        .into_iter()
        .find(|item| item.path == "other")
        .expect("应存在 other");
    assert_eq!(updated_item.state, SubmoduleState::Clean);
    assert!(updated_item.is_populated());
}

#[tokio::test]
async fn undo_addition_and_offline_redo() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();

    let before = SubmoduleSnapshot::capture(&fixture).await;
    assert_eq!(before.file, None);

    let record = addition_record(&fixture.runner, "依赖/my lib", cancel.clone())
        .await
        .expect("记录添加前快照失败");

    add(
        &fixture.runner,
        &fixture.upstream_url,
        "依赖/my lib",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加子模块失败");

    undo_add(&fixture.runner, &record, cancel.clone())
        .await
        .expect("撤销添加失败");
    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, before);

    // 上游改名后复用留在父仓库里的 Git 目录离线重做。
    let moved_upstream = fixture.upstream.path().with_file_name("上游 已移动");
    std::fs::rename(fixture.upstream.path(), &moved_upstream).expect("改名上游目录失败");

    add(
        &fixture.runner,
        &fixture.upstream_url,
        "依赖/my lib",
        true,
        None,
        cancel.clone(),
    )
    .await
    .expect("离线重做添加失败");

    let restored = list(&fixture.runner, cancel)
        .await
        .expect("读取重做后列表失败")
        .into_iter()
        .next()
        .expect("应存在子模块");
    assert_eq!(restored.path, "依赖/my lib");
    assert_eq!(
        restored.pointer.as_deref(),
        Some(fixture.upstream_head.as_str())
    );
    assert_eq!(restored.state, SubmoduleState::Clean);
}

#[tokio::test]
async fn undo_removal_variants() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();

    for path in ["a.b", "子 模块/c"] {
        add(
            &fixture.runner,
            &fixture.upstream_url,
            path,
            false,
            None,
            cancel.clone(),
        )
        .await
        .expect("添加子模块失败");
    }

    fixture.parent.commit_all("子模块");

    // `a.b` 停在特性分支并带有本地设置；`子 模块/c` 取消初始化留下空目录。
    fixture
        .runner
        .run(
            &str_args(&["-C", "a.b", "checkout", "-q", "-b", "特性"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("切换分支失败");

    fixture
        .runner
        .run(
            &str_args(&["config", "--local", "submodule.a.b.ignore", "dirty"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("写入本地设置失败");

    fixture
        .runner
        .run(
            &str_args(&["submodule", "deinit", "-q", "-f", "--", "子 模块/c"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("deinit 失败");

    let before = SubmoduleSnapshot::capture(&fixture).await;
    assert_eq!(before.branch.as_deref(), Some("特性"));

    for (path, keeps_working_tree) in [("a.b", false), ("a.b", true), ("子 模块/c", false)] {
        let items = list(&fixture.runner, cancel.clone())
            .await
            .expect("读取子模块列表失败");
        let target = items
            .into_iter()
            .find(|item| item.path == path)
            .expect("应找到目标子模块");

        let record = removal_record(
            &fixture.runner,
            &target.name,
            &target.path,
            keeps_working_tree,
            cancel.clone(),
        )
        .await
        .expect("记录删除前快照失败");

        delete(
            &fixture.runner,
            &target.name,
            &target.path,
            target.problem,
            keeps_working_tree,
            false,
            cancel.clone(),
        )
        .await
        .expect("删除子模块失败");

        assert_ne!(SubmoduleSnapshot::capture(&fixture).await, before);

        undo_delete(&fixture.runner, &record, cancel.clone())
            .await
            .expect("撤销删除失败");

        assert_eq!(
            SubmoduleSnapshot::capture(&fixture).await,
            before,
            "path={path}, keeps_working_tree={keeps_working_tree}"
        );
    }
}

#[tokio::test]
async fn undo_move_and_rename() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();

    add(
        &fixture.runner,
        &fixture.upstream_url,
        "lib",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加 lib 失败");
    fixture.parent.commit_all("子模块");

    let before = SubmoduleSnapshot::capture(&fixture).await;

    move_submodule(
        &fixture.runner,
        "lib",
        "lib",
        "外层/新 位置",
        true,
        cancel.clone(),
    )
    .await
    .expect("移动并改名失败");

    assert_eq!(
        list(&fixture.runner, cancel.clone())
            .await
            .expect("读取列表失败")[0]
            .name,
        "外层/新 位置"
    );

    undo_move(
        &fixture.runner,
        "lib",
        "lib",
        "外层/新 位置",
        true,
        cancel.clone(),
    )
    .await
    .expect("撤销移动失败");

    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, before);
    assert_eq!(
        list(&fixture.runner, cancel.clone())
            .await
            .expect("读取列表失败")[0]
            .state,
        SubmoduleState::Clean
    );

    let modules = fixture.parent.path().join(".git/modules");
    assert!(modules.join("lib/HEAD").exists());
    assert!(!modules.join("外层/新 位置").exists());

    rename(&fixture.runner, "lib", "lib", "新名", cancel.clone())
        .await
        .expect("改名失败");
    undo_rename(&fixture.runner, "lib", "lib", "新名", cancel.clone())
        .await
        .expect("撤销改名失败");

    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, before);
    assert_eq!(
        list(&fixture.runner, cancel).await.expect("读取列表失败")[0].state,
        SubmoduleState::Clean
    );
}

#[tokio::test]
async fn undo_local_settings_and_checkout() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();
    let path = "依赖/my lib";

    add(
        &fixture.runner,
        &fixture.upstream_url,
        path,
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加子模块失败");
    fixture.parent.commit_all("子模块");

    fixture
        .runner
        .run(
            &str_args(&["-C", path, "branch", "特性", "HEAD~1"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("创建特性分支失败");

    fixture
        .runner
        .run(
            &str_args(&["-C", path, "tag", "-a", "-m", "标签", "v1", "HEAD~1"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("创建附注标签失败");

    fixture
        .runner
        .run(
            &str_args(&[
                "config",
                "--local",
                "submodule.依赖/my lib.update",
                "rebase",
            ]),
            None,
            cancel.clone(),
        )
        .await
        .expect("预置本地 update 设置失败");

    let before_settings = SubmoduleSnapshot::capture(&fixture).await;

    let url_change = local_url_change(
        &fixture.runner,
        path,
        "https://example.com/lib.git",
        cancel.clone(),
    )
    .await
    .expect("记录 URL 变更失败")
    .expect("URL 应发生变化");
    set_url(
        &fixture.runner,
        path,
        "https://example.com/lib.git",
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("设置本地 URL 失败");

    let ignore_change = local_option_change(
        &fixture.runner,
        path,
        SubmoduleOption::Ignore,
        Some("all"),
        cancel.clone(),
    )
    .await
    .expect("记录 ignore 变更失败")
    .expect("ignore 应发生变化");
    set_option(
        &fixture.runner,
        path,
        SubmoduleOption::Ignore,
        Some("all"),
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("设置本地 ignore 失败");

    let update_change = local_option_change(
        &fixture.runner,
        path,
        SubmoduleOption::Update,
        None,
        cancel.clone(),
    )
    .await
    .expect("记录 update 清除失败")
    .expect("update 应发生变化");
    set_option(
        &fixture.runner,
        path,
        SubmoduleOption::Update,
        None,
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("清除本地 update 失败");

    for change in [update_change, ignore_change, url_change] {
        undo_setting_change(&fixture.runner, &change, cancel.clone())
            .await
            .expect("撤销本地设置变更失败");
    }

    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, before_settings);
    assert_eq!(
        local_option_change(
            &fixture.runner,
            path,
            SubmoduleOption::Ignore,
            None,
            cancel.clone()
        )
        .await
        .expect("同值检查失败"),
        None
    );
    assert_eq!(
        local_option_change(
            &fixture.runner,
            path,
            SubmoduleOption::Update,
            Some("rebase"),
            cancel.clone(),
        )
        .await
        .expect("同值检查失败"),
        None
    );

    // 仅改变 `.gitmodules` 修改时间戳不应干扰后续 `stash create` / 撤销状态核对。
    let gitmodules_file = OpenOptions::new()
        .write(true)
        .open(fixture.parent.path().join(".gitmodules"))
        .expect("打开 .gitmodules 失败");
    gitmodules_file
        .set_modified(SystemTime::UNIX_EPOCH)
        .expect("设置 .gitmodules 时间戳失败");
    drop(gitmodules_file);

    let branch_rev = SubmoduleRevision {
        reference: "refs/heads/特性".to_owned(),
        is_current: false,
    };
    let tag_rev = SubmoduleRevision {
        reference: "refs/tags/v1".to_owned(),
        is_current: false,
    };

    // 从分支检出分支与附注标签并撤销。
    let on_branch = SubmoduleSnapshot::capture(&fixture).await;

    for rev in [&branch_rev, &tag_rev] {
        let record = checkout_record(&fixture.runner, path, rev, cancel.clone())
            .await
            .expect("记录检出失败");
        checkout(&fixture.runner, path, rev, cancel.clone())
            .await
            .expect("检出版本失败");
        assert_ne!(SubmoduleSnapshot::capture(&fixture).await, on_branch);

        undo_checkout(&fixture.runner, &record, cancel.clone())
            .await
            .expect("撤销检出失败");
        assert_eq!(SubmoduleSnapshot::capture(&fixture).await, on_branch);
    }

    // 从分离 HEAD 检出分支并撤销。
    fixture
        .runner
        .run(
            &str_args(&["-C", path, "checkout", "-q", "--detach", "main"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("进入分离 HEAD 失败");

    let detached = SubmoduleSnapshot::capture(&fixture).await;
    assert_eq!(detached.branch.as_deref(), Some(""));

    let detached_record = checkout_record(&fixture.runner, path, &branch_rev, cancel.clone())
        .await
        .expect("记录分离 HEAD 检出失败");
    checkout(&fixture.runner, path, &branch_rev, cancel.clone())
        .await
        .expect("检出分支失败");
    undo_checkout(&fixture.runner, &detached_record, cancel.clone())
        .await
        .expect("撤销分离 HEAD 检出失败");
    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, detached);

    // 切回 `main`，验证外部切换报 `RepositoryChanged` 与本地冲突改动报 `GitError`。
    fixture
        .runner
        .run(
            &str_args(&["-C", path, "checkout", "-q", "main"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("切回 main 失败");

    let switched = checkout_record(&fixture.runner, path, &branch_rev, cancel.clone())
        .await
        .expect("记录检出失败");
    checkout(&fixture.runner, path, &branch_rev, cancel.clone())
        .await
        .expect("检出失败");
    fixture
        .runner
        .run(
            &str_args(&["-C", path, "checkout", "-q", "main"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("外部切回 main 失败");

    let elsewhere = SubmoduleSnapshot::capture(&fixture).await;
    assert_eq!(
        undo_checkout(&fixture.runner, &switched, cancel.clone()).await,
        Err(SubmoduleServiceError::RepositoryChanged)
    );
    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, elsewhere);

    let conflict_record = checkout_record(&fixture.runner, path, &branch_rev, cancel.clone())
        .await
        .expect("记录冲突场景检出失败");
    checkout(&fixture.runner, path, &branch_rev, cancel.clone())
        .await
        .expect("检出特性分支失败");

    fixture
        .parent
        .write_file("依赖/my lib/a.txt", b"\xe6\x94\xb9\xe5\x8a\xa8\n");
    let modified = SubmoduleSnapshot::capture(&fixture).await;

    let err = undo_checkout(&fixture.runner, &conflict_record, cancel)
        .await
        .expect_err("本地冲突改动应阻止检出撤销");

    match err {
        SubmoduleServiceError::Execution(GitExecutionError::Git(GitError { result, .. })) => {
            assert_eq!(result.exit_code(), Some(1));
            assert!(
                String::from_utf8_lossy(&result.stderr)
                    .contains("would be overwritten by checkout")
            );
        }

        other => panic!("预期 GitError，实际得到 {other:?}"),
    }

    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, modified);
    assert_eq!(
        std::fs::read(fixture.parent.path().join("依赖/my lib/a.txt")).expect("读取改动文件"),
        b"\xe6\x94\xb9\xe5\x8a\xa8\n"
    );
}

#[tokio::test]
async fn rejected_undo_and_unrecoverable_removal() {
    let fixture = SubmoduleFixture::new().await;
    let cancel = CancelToken::new();

    // 外部删除已添加的子模块后，`undo_add` 报 `RepositoryChanged`。
    let addition = addition_record(&fixture.runner, "lib", cancel.clone())
        .await
        .expect("记录添加快照失败");
    add(
        &fixture.runner,
        &fixture.upstream_url,
        "lib",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加 lib 失败");
    fixture
        .runner
        .run(&str_args(&["rm", "-q", "-f", "lib"]), None, cancel.clone())
        .await
        .expect("外部移除 lib 失败");

    assert_eq!(
        undo_add(&fixture.runner, &addition, cancel.clone()).await,
        Err(SubmoduleServiceError::RepositoryChanged)
    );

    // 删除后原路径出现占位文件时，`undo_delete` 报 `RepositoryChanged`。
    add(
        &fixture.runner,
        &fixture.upstream_url,
        "other",
        false,
        None,
        cancel.clone(),
    )
    .await
    .expect("添加 other 失败");

    let removal = removal_record(&fixture.runner, "other", "other", false, cancel.clone())
        .await
        .expect("记录删除快照失败");
    delete(
        &fixture.runner,
        "other",
        "other",
        None,
        false,
        false,
        cancel.clone(),
    )
    .await
    .expect("删除 other 失败");
    fixture.parent.write_file("other", b"placeholder\n");

    let occupied = SubmoduleSnapshot::capture(&fixture).await;
    assert_eq!(
        undo_delete(&fixture.runner, &removal, cancel.clone()).await,
        Err(SubmoduleServiceError::RepositoryChanged)
    );
    assert_eq!(SubmoduleSnapshot::capture(&fixture).await, occupied);

    // 移除占位文件并还原后，外部修改本地配置导致 `undo_setting_change` 报 `RepositoryChanged`。
    std::fs::remove_file(fixture.parent.path().join("other")).expect("删除占位文件失败");
    undo_delete(&fixture.runner, &removal, cancel.clone())
        .await
        .expect("还原 other 失败");

    let change = local_option_change(
        &fixture.runner,
        "other",
        SubmoduleOption::Ignore,
        Some("all"),
        cancel.clone(),
    )
    .await
    .expect("记录设置变更失败")
    .expect("应记录设置变更");

    set_option(
        &fixture.runner,
        "other",
        SubmoduleOption::Ignore,
        Some("all"),
        SubmoduleConfigurationScope::Local,
        cancel.clone(),
    )
    .await
    .expect("写入本地设置失败");

    fixture
        .runner
        .run(
            &str_args(&["config", "--local", "submodule.other.ignore", "dirty"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("外部篡改本地设置失败");

    assert_eq!(
        undo_setting_change(&fixture.runner, &change, cancel.clone()).await,
        Err(SubmoduleServiceError::RepositoryChanged)
    );

    // 不可恢复工作区内容：本地改动报 `LocalModifications`，内嵌 Git 目录报 `UntrackedFiles`，保留工作区则允许记录。
    fixture
        .runner
        .run(
            &str_args(&["clone", "-q", &fixture.upstream_url, "内嵌"]),
            None,
            cancel.clone(),
        )
        .await
        .expect("克隆内嵌子模块失败");

    for path in ["改动", "内嵌"] {
        add(
            &fixture.runner,
            &fixture.upstream_url,
            path,
            false,
            None,
            cancel.clone(),
        )
        .await
        .expect("添加子模块失败");
    }

    fixture
        .parent
        .write_file("改动/a.txt", b"\xe6\x94\xb9\xe5\x8a\xa8\n");

    assert_eq!(
        removal_record(&fixture.runner, "改动", "改动", false, cancel.clone()).await,
        Err(SubmoduleServiceError::LocalModifications)
    );
    assert_eq!(
        removal_record(&fixture.runner, "内嵌", "内嵌", false, cancel.clone()).await,
        Err(SubmoduleServiceError::UntrackedFiles)
    );

    assert!(
        removal_record(&fixture.runner, "改动", "改动", true, cancel.clone())
            .await
            .is_ok()
    );
    assert!(
        removal_record(&fixture.runner, "内嵌", "内嵌", true, cancel)
            .await
            .is_ok()
    );
}
