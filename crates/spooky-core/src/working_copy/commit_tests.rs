//! 提交写入、提交配置与钩子检测、身份配置、本机签名密钥与图片 Diff（含 Git LFS）测试。

use crate::git::GitRunner;
use crate::git::test_support::TempGitRepo;
use crate::process::platform::null_device_path;
use crate::process::{EnvOverride, ProcessEnvironment};
use crate::runtime::CancelToken;

use super::WorkingCopyServiceError;
use super::commit::{
    DiffImageRequest, DiffImageSideContent, GnuPgVersion, LfsPointer, SigningFormat,
    apply_global_identity, apply_identity, clear_identity, commit, commit_configuration,
    commit_message_text, diff_image_contents, encode_base64, gnu_pg_version,
    list_local_signing_keys, parse_agent_keys, parse_commit_configuration, parse_gpg_version,
    parse_lfs_pointer, parse_secret_keys, ssh_literal_fingerprint,
};
use super::operations::stage_all;
use super::progress::context;

/// 构造仅用于测试解析与指纹计算的最小 OpenSSH Ed25519 公钥。
fn sample_ed25519_public_key(payload_seed: u8) -> String {
    let mut blob = Vec::new();
    let key_type = b"ssh-ed25519";
    blob.extend_from_slice(&(key_type.len() as u32).to_be_bytes());
    blob.extend_from_slice(key_type);

    let key_bytes = vec![payload_seed; 32];
    blob.extend_from_slice(&(key_bytes.len() as u32).to_be_bytes());
    blob.extend_from_slice(&key_bytes);

    let b64 = encode_base64(&blob);
    format!("ssh-ed25519 {b64}")
}

/// 构造标准 Git LFS v1 指针字节。
fn lfs_pointer_bytes(pointer: &LfsPointer) -> Vec<u8> {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
        pointer.oid, pointer.size
    )
    .into_bytes()
}

/// 将真实对象字节写入指定 `objects/` 目录下的 LFS 分桶路径。
fn write_lfs_object(objects_dir: &std::path::Path, pointer: &LfsPointer, data: &[u8]) {
    let target = objects_dir.join(pointer.object_relative_path());
    std::fs::create_dir_all(target.parent().expect("LFS 对象目录应有父目录"))
        .expect("创建 LFS 对象目录失败");
    std::fs::write(target, data).expect("写入 LFS 对象失败");
}

/// 读取当前仓库 `HEAD` 完整提交哈希。
async fn head_oid(runner: &GitRunner, cancel: &CancelToken) -> String {
    let out = runner
        .run(
            &["rev-parse".to_owned(), "HEAD".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("rev-parse HEAD 失败");

    String::from_utf8_lossy(&out).trim().to_owned()
}

/// 读取指定本地配置项的去换行值。
async fn local_config_get(runner: &GitRunner, key: &str, cancel: &CancelToken) -> String {
    let out = runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--get".to_owned(),
                key.to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取本地配置失败");

    String::from_utf8_lossy(&out)
        .trim_end_matches(['\r', '\n'])
        .to_owned()
}

/// 验证 `commit` 的 NFC 规范化、`--cleanup=whitespace` 保留注释、`amend`、`sign_off`、`allow_empty` 及未出生分支上下文。
#[tokio::test]
async fn commit_nfc_cleanup_amend_signoff_allow_empty_and_unborn_context() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    // 非法 head 报 `InvalidQuery`，未出生分支 `context(None)` 返回空信息。
    assert_eq!(
        context(&runner, Some("HEAD"), cancel.clone()).await,
        Err(WorkingCopyServiceError::InvalidQuery)
    );
    let unborn_ctx = context(&runner, None, cancel.clone())
        .await
        .expect("空仓库 context(None) 应成功");
    assert_eq!(unborn_ctx.last_message, "");
    assert_eq!(unborn_ctx.operation, None);

    // 即使仓库配置 `commit.cleanup=strip`，`commit` 仍使用 `--cleanup=whitespace` 保留注释行并做 NFC 规范化。
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "commit.cleanup".to_owned(),
                "strip".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("配置 commit.cleanup 失败");

    repo.write_file("a.txt", b"one\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存失败");

    commit(
        &runner,
        "cafe\u{301} ' $HOME",
        "正文\n# 保留注释",
        false,
        false,
        false,
        false,
        None,
        None,
        false,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("第一次提交应成功");

    let oid1 = head_oid(&runner, &cancel).await;
    let ctx1 = context(&runner, Some(&oid1), cancel.clone())
        .await
        .expect("读取提交上下文失败");
    assert_eq!(ctx1.last_message, "café ' $HOME\n\n正文\n# 保留注释");

    // `amend = true` + `sign_off = true` 保持总提交数为 1 且附加 Signed-off-by 尾注。
    commit(
        &runner,
        "署名提交",
        "正文",
        true,
        true,
        false,
        false,
        Some(&oid1),
        None,
        false,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("amend 提交应成功");

    assert_eq!(
        runner
            .run(
                &[
                    "rev-list".to_owned(),
                    "--count".to_owned(),
                    "HEAD".to_owned(),
                ],
                None,
                cancel.clone(),
            )
            .await
            .expect("rev-list 失败"),
        b"1\n"
    );

    let msg_bytes = runner
        .run(
            &["log".to_owned(), "-1".to_owned(), "--format=%B".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取提交信息失败");
    let msg_text = String::from_utf8_lossy(&msg_bytes);
    assert!(msg_text.contains("Signed-off-by: Spooky Tester <tester@spooky.local>"));

    // `allow_empty = true` 允许在无改动时提交。
    commit(
        &runner,
        "空提交",
        "",
        false,
        false,
        false,
        true,
        None,
        None,
        false,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("allow_empty 提交应成功");

    assert_eq!(
        runner
            .run(
                &[
                    "rev-list".to_owned(),
                    "--count".to_owned(),
                    "HEAD".to_owned(),
                ],
                None,
                cancel,
            )
            .await
            .expect("rev-list 失败"),
        b"2\n"
    );
}

/// 在 Unix 上验证 `pre-commit` 钩子失败保留暂存与 `HEAD` 且 `skip_hooks: true` 跳过钩子。
#[cfg(unix)]
#[tokio::test]
async fn unix_commit_pre_commit_hook_failure_and_skip_hooks() {
    use std::os::unix::fs::PermissionsExt;

    use crate::git::{GitErrorKind, GitExecutionError};

    use super::operations::load_status;

    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    repo.write_file("a.txt", b"one\n");
    repo.commit_all("base");
    let head_before = head_oid(&runner, &cancel).await;

    let hook_path = repo.path().join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook_path.parent().expect("hooks 目录存在"))
        .expect("创建 hooks 目录失败");
    std::fs::write(
        &hook_path,
        "#!/bin/sh\necho 'hook 拒绝提交' >&2\nexit 3\n".as_bytes(),
    )
    .expect("写入钩子失败");
    let mut perms = std::fs::metadata(&hook_path)
        .expect("读取钩子元数据失败")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&hook_path, perms).expect("设置钩子权限失败");

    repo.write_file("a.txt", b"two\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存失败");

    let err = commit(
        &runner,
        "被钩子拒绝",
        "retain",
        true,
        false,
        false,
        false,
        Some(&head_before),
        None,
        false,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect_err("pre-commit 失败应拒绝提交");

    match err {
        WorkingCopyServiceError::Execution(GitExecutionError::Git(git_err)) => {
            assert_eq!(git_err.exit_code(), Some(1));
            assert_eq!(git_err.kind, GitErrorKind::CommandFailed);
            assert!(String::from_utf8_lossy(&git_err.result.stderr).contains("hook 拒绝提交"));
        }

        other => panic!("期望 Git 命令失败，实际为 {other:?}"),
    }

    // 失败后暂存改动与 HEAD 原封不动。
    let status = load_status(&runner, false, cancel.clone())
        .await
        .expect("读取状态失败");
    assert!(status.entries.iter().any(|e| e.staged.is_some()));
    assert_eq!(head_oid(&runner, &cancel).await, head_before);

    // `skip_hooks = true` 绕过失败的钩子并完成提交。
    commit(
        &runner,
        "跳过钩子",
        "",
        false,
        false,
        true,
        false,
        None,
        None,
        false,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("skip_hooks=true 应跳过钩子并提交成功");
    assert!(
        load_status(&runner, false, cancel)
            .await
            .expect("读取状态失败")
            .entries
            .is_empty()
    );
}

/// 验证写事务内提交前基准校验：修补目标 HEAD 或暂存索引变化时返回 `StaleSnapshot` 且不改写仓库，
/// 仅新增未跟踪文件或修改工作区未暂存内容时正常通过。
#[tokio::test]
async fn commit_verifies_head_and_staged_index_baseline_in_write_transaction() {
    use super::WorkingCopyError;
    use super::status::compute_staged_index_baseline;

    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    repo.write_file("a.txt", b"base\n");
    repo.commit_all("base");

    let head_a = head_oid(&runner, &cancel).await;

    repo.write_file("a.txt", b"v1\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存 v1 失败");

    let porcelain_v1 = runner
        .run(
            &[
                "status".to_owned(),
                "--porcelain=v2".to_owned(),
                "-z".to_owned(),
                "--branch".to_owned(),
                "--untracked-files=normal".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取 v1 状态失败");

    let (parsed_head, baseline_v1) =
        compute_staged_index_baseline(&porcelain_v1).expect("计算 v1 基准失败");
    assert_eq!(parsed_head.as_deref(), Some(head_a.as_str()));

    // 暂存区改为 v2 后，携带 v1 基准的普通提交必须在写事务内报 `StaleSnapshot`，保留 HEAD 与索引 v2。
    repo.write_file("a.txt", b"v2\n");
    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存 v2 失败");

    let stale_index_err = commit(
        &runner,
        "stale v1",
        "",
        false,
        false,
        false,
        false,
        None,
        Some(&baseline_v1),
        false,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect_err("暂存基准失配应拒绝提交");

    assert!(matches!(
        stale_index_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    ));
    assert_eq!(head_oid(&runner, &cancel).await, head_a);

    let indexed_v2 = runner
        .run(
            &["show".to_owned(), ":a.txt".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取索引 v2 失败");
    assert_eq!(indexed_v2, b"v2\n");

    // 仅新增未跟踪文件并修改未暂存工作区内容，不会使 v2 暂存基准失效，提交应正常落盘。
    let porcelain_v2 = runner
        .run(
            &[
                "status".to_owned(),
                "--porcelain=v2".to_owned(),
                "-z".to_owned(),
                "--branch".to_owned(),
                "--untracked-files=normal".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取 v2 状态失败");

    let (_, baseline_v2) = compute_staged_index_baseline(&porcelain_v2).expect("计算 v2 基准失败");

    repo.write_file("untracked.txt", b"noise\n");
    repo.write_file("a.txt", b"worktree-only\n");

    commit(
        &runner,
        "commit v2",
        "",
        false,
        false,
        false,
        false,
        None,
        Some(&baseline_v2),
        true,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect("未暂存改动不应阻塞匹配基准的提交");

    let head_b = head_oid(&runner, &cancel).await;
    assert_ne!(head_b, head_a);

    let committed_blob = runner
        .run(
            &["show".to_owned(), "HEAD:a.txt".to_owned()],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取已提交内容失败");
    assert_eq!(committed_blob, b"v2\n");

    // 修补目标仍是旧 HEAD A 时，写事务内必须拒绝且保留 HEAD B。
    let stale_amend_err = commit(
        &runner,
        "stale amend A",
        "",
        true,
        false,
        false,
        false,
        Some(&head_a),
        None,
        false,
        None,
        None,
        cancel.clone(),
    )
    .await
    .expect_err("修补目标 HEAD 变化应拒绝提交");

    assert!(matches!(
        stale_amend_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    ));
    assert_eq!(head_oid(&runner, &cancel).await, head_b);

    // 期望处于 `Merge` 进行中操作但磁盘已中止合并（无进行中操作）时，写事务内门禁 3 必须拒绝创建孤立空提交。
    let porcelain_clean = runner
        .run(
            &[
                "status".to_owned(),
                "--porcelain=v2".to_owned(),
                "-z".to_owned(),
                "--branch".to_owned(),
                "--untracked-files=no".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("读取干净工作区状态失败");

    let (_, clean_baseline) =
        compute_staged_index_baseline(&porcelain_clean).expect("计算干净索引基准失败");

    let stale_operation_err = commit(
        &runner,
        "stale merge empty commit",
        "",
        false,
        false,
        false,
        true,
        None,
        Some(&clean_baseline),
        true,
        Some(super::progress::RepositoryOperationState::Merge),
        Some(&head_a),
        cancel.clone(),
    )
    .await
    .expect_err("进行中操作已中止时必须拒绝空提交");

    assert!(matches!(
        stale_operation_err,
        WorkingCopyServiceError::WorkingCopy(WorkingCopyError::StaleSnapshot)
    ));
    assert_eq!(head_oid(&runner, &cancel).await, head_b);
}

/// 验证提交消息拼接、配置解析（含 `core.commentchar`/`commentstring` 末项覆盖与 `auto`）以及签名密钥解析与匹配。
#[test]
fn commit_message_config_and_signing_key_parsers() {
    assert_eq!(
        commit_message_text("Cafe\u{0301}", ""),
        "Caf\u{00e9}\n".to_owned()
    );
    assert_eq!(
        commit_message_text("Cafe\u{0301}", "re\u{0301}sume\u{0301}"),
        "Caf\u{00e9}\n\nr\u{00e9}sum\u{00e9}\n".to_owned()
    );

    let raw_cfg = b"user.name\nAlice\0user.email\n\0commit.gpgsign\0gpg.format\nssh\0core.commentchar\n;\0core.commentstring\n//\0";
    let cfg = parse_commit_configuration(raw_cfg, true).expect("合法配置应解析成功");
    assert_eq!(cfg.user_name.as_deref(), Some("Alice"));
    assert_eq!(cfg.user_email, None);
    assert!(cfg.signs_commits);
    assert_eq!(cfg.signing_format, SigningFormat::Ssh);
    assert_eq!(cfg.comment_prefix.as_deref(), Some("//"));
    assert!(cfg.has_commit_hooks);

    let char_after_string = b"core.commentstring\n//\0core.commentchar\n%\0";
    assert_eq!(
        parse_commit_configuration(char_after_string, false)
            .unwrap()
            .comment_prefix
            .as_deref(),
        Some("%")
    );

    let auto_cfg = parse_commit_configuration(b"core.commentchar\nauto\0", false).unwrap();
    assert_eq!(auto_cfg.comment_prefix, None);

    assert_eq!(
        SigningFormat::infer_from_key("key::ssh-ed25519 AAAA"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("~/.ssh/id.pub"),
        SigningFormat::Ssh
    );
    assert_eq!(
        SigningFormat::infer_from_key("0xABCDEF12"),
        SigningFormat::OpenPgp
    );

    // `parse_secret_keys` 过滤无签名能力密钥、忽略子密钥指纹、跳过吊销 uid 并解码 `\x3a`。
    let gpg_output = "\
sec:u:255:22:0123456789ABCDEF:1700000000:::u:::scESC:::+:::ed25519:::0:\n\
fpr:::::::::0A1B2C3D4E5F60718293A4B50123456789ABCDEF:\n\
grp:::::::::FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF:\n\
uid:r::::1690000000::AAAA::旧 名字 <old@example.invalid>::::::::::0:\n\
uid:u::::1700000000::BBBB::签名 人 (工作\\x3a 主力) <sign@example.invalid>::::::::::0:\n\
ssb:u:255:18:1111222233334444:1700000000::::::s:::+:::cv25519::\n\
fpr:::::::::9999999999999999999999991111222233334444:\n\
sec:e:255:22:FEDCBA9876543210:1500000000:1600000000::u:::e:::+:::ed25519:::0:\n\
fpr:::::::::FEDCBA9876543210FEDCBA9876543210FEDCBA98:\n"
        .as_bytes();

    let gpg_keys = parse_secret_keys(gpg_output);
    assert_eq!(gpg_keys.len(), 1);
    assert_eq!(gpg_keys[0].format, SigningFormat::OpenPgp);
    assert_eq!(
        gpg_keys[0].fingerprint,
        "0A1B2C3D4E5F60718293A4B50123456789ABCDEF"
    );
    assert_eq!(
        gpg_keys[0].signer.as_deref(),
        Some("签名 人 (工作: 主力) <sign@example.invalid>")
    );
    assert_eq!(gpg_keys[0].public_key_line(), None);

    for matching in [
        "0a1b2c3d4e5f60718293a4b50123456789abcdef",
        "0x89ABCDEF",
        "0123456789ABCDEF!",
    ] {
        assert!(gpg_keys[0].matches(matching));
    }

    for non_matching in ["ABCDEF", "sign@example.invalid", "11112222", "zzzz1111"] {
        assert!(!gpg_keys[0].matches(non_matching));
    }

    let malformed_gpg = "\
fpr:::::::::0A1B2C3D4E5F60718293A4B5C6D7E8F901234567:\n\
sec:u:255\n\
fpr:::::::::0A1B2C3D4E5F60718293A4B5C6D7E8F901234567:\n\
sec:u:255:22:0123456789ABCDEF:1700000000:::u:::scESC:::+:::ed25519:::0:\n\
fpr:::::::::不是指纹:\n"
        .as_bytes();
    assert!(parse_secret_keys(malformed_gpg).is_empty());
    assert!(parse_secret_keys(b"").is_empty());

    // SSH 密钥解析、指纹计算与匹配。
    let pub_line = sample_ed25519_public_key(7);
    let other_pub = sample_ed25519_public_key(99);
    let ssh_input = format!(
        "{pub_line} /Users/测试/.ssh/签名 key\n\
         {pub_line}\n\
         The agent has no identities.\n\
         ssh-rsa AAAA 类型不符\n\
         ssh-ed25519 !!!不是Base64 坏行\n"
    );

    let ssh_keys = parse_agent_keys(ssh_input.as_bytes());
    assert_eq!(ssh_keys.len(), 2);
    assert_eq!(ssh_keys[0].format, SigningFormat::Ssh);
    assert_eq!(
        ssh_keys[0].comment.as_deref(),
        Some("/Users/测试/.ssh/签名 key")
    );
    assert_eq!(ssh_keys[1].comment, None);
    assert!(ssh_keys[0].fingerprint.starts_with("SHA256:"));
    assert_eq!(
        ssh_literal_fingerprint(&format!("key::{pub_line}")).as_deref(),
        Some(ssh_keys[0].fingerprint.as_str())
    );
    assert_eq!(ssh_literal_fingerprint("~/.ssh/id_ed25519.pub"), None);
    assert_eq!(
        ssh_keys[0].public_key_line(),
        Some(format!("{pub_line} /Users/测试/.ssh/签名 key").as_str())
    );

    assert!(ssh_keys[0].matches(&format!("key::{pub_line} 别的注释")));
    assert!(ssh_keys[0].matches(&format!("key::{pub_line}")));
    assert!(ssh_keys[0].matches(&pub_line));
    assert!(!ssh_keys[0].matches(&format!("key::{other_pub}")));
    assert!(!ssh_keys[0].matches("~/.ssh/id_ed25519.pub"));
    assert!(!gpg_keys[0].matches(&format!("key::{pub_line}")));

    // GnuPG 版本号解析与排序。
    assert_eq!(
        parse_gpg_version(b"gpg (GnuPG) 2.4.5\nlibgcrypt 1.10.3\n"),
        Some(GnuPgVersion {
            major: 2,
            minor: 4,
            patch: 5,
        })
    );
    assert_eq!(
        parse_gpg_version(b"gpg (GnuPG/MacGPG2) 2.2\n"),
        Some(GnuPgVersion {
            major: 2,
            minor: 2,
            patch: 0,
        })
    );
    assert!(
        GnuPgVersion {
            major: 2,
            minor: 10,
            patch: 0,
        } > GnuPgVersion {
            major: 2,
            minor: 9,
            patch: 9,
        }
    );
    assert_eq!(
        GnuPgVersion::MINIMUM,
        GnuPgVersion {
            major: 2,
            minor: 1,
            patch: 0,
        }
    );
    assert_eq!(parse_gpg_version(b"ssh-keygen 9.0"), None);
}

/// 在真实仓库中验证 `commit_configuration`、`apply_identity`、`apply_global_identity`、`clear_identity` 与 `core.hooksPath`。
#[tokio::test]
async fn real_repo_commit_configuration_hooks_path_and_identity() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "commit.gpgsign".to_owned(),
                "yes".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("配置 gpgsign 失败");
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "user.signingkey".to_owned(),
                "0123ABCD".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("配置 signingkey 失败");

    let initial_cfg = commit_configuration(&runner, cancel.clone())
        .await
        .expect("读取初始配置失败");
    assert!(initial_cfg.signs_commits);
    assert_eq!(initial_cfg.signing_key.as_deref(), Some("0123ABCD"));
    assert!(!initial_cfg.has_commit_hooks);

    // 相对路径与含方括号特殊字符的 `core.hooksPath`。
    let hooks_rel = "钩子 [1]";
    let hooks_dir = repo.path().join(hooks_rel);
    std::fs::create_dir_all(&hooks_dir).expect("创建 hooks 目录失败");
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "core.hooksPath".to_owned(),
                hooks_rel.to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("设置 core.hooksPath 失败");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let hook_path = hooks_dir.join("commit-msg");
        std::fs::write(&hook_path, b"#!/bin/sh\nexit 0\n").expect("写入 commit-msg 失败");

        assert!(
            !commit_configuration(&runner, cancel.clone())
                .await
                .expect("读取配置失败")
                .has_commit_hooks
        );

        let mut perms = std::fs::metadata(&hook_path)
            .expect("读取钩子元数据失败")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&hook_path, perms).expect("设置可执行位失败");

        assert!(
            commit_configuration(&runner, cancel.clone())
                .await
                .expect("读取配置失败")
                .has_commit_hooks
        );
    }

    // 验证以 `-` 开头的值不被视为参数，且带 SSH 密钥时同步写 `gpg.format = ssh`。
    apply_identity(
        &runner,
        "-渡边 ' \"",
        "-me@example.invalid",
        Some("~/.ssh/key.pub"),
        cancel.clone(),
    )
    .await
    .expect("apply_identity 应成功");

    assert_eq!(
        local_config_get(&runner, "user.name", &cancel).await,
        "-渡边 ' \""
    );
    assert_eq!(
        local_config_get(&runner, "user.email", &cancel).await,
        "-me@example.invalid"
    );
    assert_eq!(
        local_config_get(&runner, "user.signingkey", &cancel).await,
        "~/.ssh/key.pub"
    );
    assert_eq!(
        local_config_get(&runner, "gpg.format", &cancel).await,
        "ssh"
    );

    // 再以 `signing_key = None` 应用身份时保留原有的签名配置。
    apply_identity(
        &runner,
        "Second",
        "second@example.invalid",
        None,
        cancel.clone(),
    )
    .await
    .expect("apply_identity(None) 应成功");

    let cfg_second = commit_configuration(&runner, cancel.clone())
        .await
        .expect("读取配置失败");
    assert_eq!(cfg_second.user_name.as_deref(), Some("Second"));
    assert_eq!(
        cfg_second.user_email.as_deref(),
        Some("second@example.invalid")
    );
    assert_eq!(cfg_second.signing_key.as_deref(), Some("~/.ssh/key.pub"));
    assert_eq!(cfg_second.signing_format, SigningFormat::Ssh);

    // `clear_identity` 仅清除姓名与邮箱，签名密钥保持不变。
    clear_identity(&runner, cancel.clone())
        .await
        .expect("clear_identity 应成功");
    let cleared = commit_configuration(&runner, cancel.clone())
        .await
        .expect("读取清除后配置失败");
    assert_eq!(cleared.user_name, None);
    assert_eq!(cleared.user_email, None);
    assert_eq!(cleared.signing_key.as_deref(), Some("~/.ssh/key.pub"));

    // 隔离全局配置验证 `apply_global_identity`。
    let global_cfg_file = repo.path().join(".git/test-global.gitconfig");
    let global_env = ProcessEnvironment {
        inherit_current: true,
        overrides: vec![
            EnvOverride {
                key: "GIT_CONFIG_GLOBAL".to_owned(),
                value: Some(global_cfg_file.to_string_lossy().into_owned()),
            },
            EnvOverride {
                key: "GIT_CONFIG_SYSTEM".to_owned(),
                value: Some(null_device_path().to_owned()),
            },
            EnvOverride {
                key: "GIT_CONFIG_NOSYSTEM".to_owned(),
                value: Some("1".to_owned()),
            },
        ],
    };
    let global_runner = runner.clone().with_base_environment(global_env);

    apply_global_identity(
        &global_runner,
        "Global User",
        "global@example.com",
        cancel.clone(),
    )
    .await
    .expect("apply_global_identity 应成功");

    let with_global = commit_configuration(&global_runner, cancel.clone())
        .await
        .expect("读取全局配置失败");
    assert_eq!(with_global.user_name.as_deref(), Some("Global User"));
    assert_eq!(
        with_global.user_email.as_deref(),
        Some("global@example.com")
    );

    // 不存在的可执行程序安全返回 `None` / 空密钥列表。
    assert_eq!(
        gnu_pg_version("/nonexistent/spooky-gpg", &cancel).await,
        None
    );
    assert!(
        list_local_signing_keys(
            None,
            &["/nonexistent/spooky-gpg-dir".to_owned()],
            "/nonexistent/spooky-ssh-add",
            &[],
            &cancel,
        )
        .await
        .is_empty()
    );
}

/// 在 Unix 上使用临时模拟脚本验证 `list_local_signing_keys` 与 `gnu_pg_version` 的真实进程调用。
#[cfg(unix)]
#[tokio::test]
async fn list_local_signing_keys_and_gnu_pg_version_with_mock_programs() {
    use std::os::unix::fs::PermissionsExt;

    let temp_repo = TempGitRepo::new();
    let bin_dir = temp_repo.path().join("mock-bin");
    std::fs::create_dir_all(&bin_dir).expect("创建 mock-bin 失败");

    let gpg_path = bin_dir.join("gpg");
    let ssh_add_path = bin_dir.join("ssh-add");

    let gpg_script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "gpg (GnuPG/MacGPG2) 2.4.5"
  exit 0
fi
cat <<'EOF'
sec:u:255:22:1122334455667788:1700000000:::u:::scESC::::::23::0:
fpr:::::::::AABBCCDDEEFF00112233445566778899AABBCCDD:
uid:u::::1700000000::ACTIVE::Alice <alice@example.com>:
EOF
"#;

    let pub_line = sample_ed25519_public_key(9);
    let ssh_add_script = format!(
        "#!/bin/sh\nif [ \"$MOCK_SSH_EMPTY\" = \"1\" ]; then exit 1; fi\necho \"{pub_line} $MOCK_SSH_COMMENT\"\n"
    );

    std::fs::write(&gpg_path, gpg_script).expect("写入模拟 gpg 失败");
    std::fs::write(&ssh_add_path, ssh_add_script).expect("写入模拟 ssh-add 失败");

    for path in [&gpg_path, &ssh_add_path] {
        let mut perms = std::fs::metadata(path)
            .expect("读取模拟脚本元数据失败")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("设置模拟脚本权限失败");
    }

    let cancel = CancelToken::new();

    let version = gnu_pg_version(&gpg_path.to_string_lossy(), &cancel).await;
    assert_eq!(
        version,
        Some(GnuPgVersion {
            major: 2,
            minor: 4,
            patch: 5,
        })
    );

    let keys = list_local_signing_keys(
        None,
        &[bin_dir.to_string_lossy().into_owned()],
        &ssh_add_path.to_string_lossy(),
        &[("MOCK_SSH_COMMENT".to_owned(), "custom-agent-key".to_owned())],
        &cancel,
    )
    .await;

    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].format, SigningFormat::OpenPgp);
    assert_eq!(keys[1].format, SigningFormat::Ssh);
    assert_eq!(keys[1].comment.as_deref(), Some("custom-agent-key"));

    let gpg_only = list_local_signing_keys(
        None,
        &[bin_dir.to_string_lossy().into_owned()],
        &ssh_add_path.to_string_lossy(),
        &[("MOCK_SSH_EMPTY".to_owned(), "1".to_owned())],
        &cancel,
    )
    .await;

    assert_eq!(gpg_only.len(), 1);
    assert_eq!(gpg_only[0].format, SigningFormat::OpenPgp);

    // 显式配置的 `configured_gpg_program` 优先于默认搜索目录，且搜索目录在仅有 `gpg2` 时也能命中。
    let gpg2_dir = temp_repo.path().join("mock-gpg2-bin");
    std::fs::create_dir_all(&gpg2_dir).expect("创建 mock-gpg2-bin 失败");

    let gpg2_path = gpg2_dir.join("gpg2");
    let gpg2_script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "gpg (GnuPG) 2.4.5"
  exit 0
fi
cat <<'EOF'
sec:u:255:22:9988776655443322:1700000000:::u:::scESC::::::23::0:
fpr:::::::::1111222233334444555566667777888899990000:
uid:u::::1700000000::ACTIVE::Bob <bob@example.com>:
EOF
"#;
    std::fs::write(&gpg2_path, gpg2_script).expect("写入模拟 gpg2 失败");

    let mut gpg2_perms = std::fs::metadata(&gpg2_path)
        .expect("读取模拟 gpg2 元数据失败")
        .permissions();
    gpg2_perms.set_mode(0o755);
    std::fs::set_permissions(&gpg2_path, gpg2_perms).expect("设置模拟 gpg2 权限失败");

    let configured_keys = list_local_signing_keys(
        Some(&gpg2_path.to_string_lossy()),
        &[bin_dir.to_string_lossy().into_owned()],
        "/nonexistent/spooky-ssh-add",
        &[],
        &cancel,
    )
    .await;

    assert_eq!(configured_keys.len(), 1);
    assert_eq!(
        configured_keys[0].fingerprint,
        "1111222233334444555566667777888899990000"
    );

    let fallback_gpg2_keys = list_local_signing_keys(
        None,
        &[gpg2_dir.to_string_lossy().into_owned()],
        "/nonexistent/spooky-ssh-add",
        &[],
        &cancel,
    )
    .await;

    assert_eq!(fallback_gpg2_keys.len(), 1);
    assert_eq!(
        fallback_gpg2_keys[0].fingerprint,
        "1111222233334444555566667777888899990000"
    );
}

/// 验证 `list_local_signing_keys` 与 `resolve_local_gpg` 共用最低版本校验与显式配置无回退语义。
#[cfg(unix)]
#[tokio::test]
async fn list_local_signing_keys_matches_resolve_local_gpg_rules() {
    use std::os::unix::fs::PermissionsExt;

    let temp_repo = TempGitRepo::new();
    let dir1 = temp_repo.path().join("old-gpg-dir");
    let dir2 = temp_repo.path().join("modern-gpg2-dir");
    std::fs::create_dir_all(&dir1).expect("创建 dir1 失败");
    std::fs::create_dir_all(&dir2).expect("创建 dir2 失败");

    let old_gpg = dir1.join("gpg");
    let modern_gpg2 = dir2.join("gpg2");

    std::fs::write(
        &old_gpg,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'gpg (GnuPG) 2.0.30'; exit 0; fi\nexit 0\n",
    )
    .expect("写入旧版 gpg 失败");

    std::fs::write(
        &modern_gpg2,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
    echo "gpg (GnuPG) 2.4.5"
    exit 0
fi
cat <<'EOF'
sec:u:255:22:9988776655443322:1700000000:::u:::scESC::::::23::0:
fpr:::::::::1111222233334444555566667777888899990000:
uid:u::::1700000000::ACTIVE::Modern <modern@example.com>:
EOF
"#,
    )
    .expect("写入新版 gpg2 失败");

    for path in [&old_gpg, &modern_gpg2] {
        let mut perms = std::fs::metadata(path).expect("读取权限失败").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("设置权限失败");
    }

    let cancel = CancelToken::new();
    let search_paths = vec![
        dir1.to_string_lossy().into_owned(),
        dir2.to_string_lossy().into_owned(),
    ];

    // 1. dir1/gpg 为 2.0.30（低于 2.1.0），须跳过并命中 dir2/gpg2（2.4.5）。
    let auto_keys = list_local_signing_keys(
        None,
        &search_paths,
        "/nonexistent/spooky-ssh-add",
        &[],
        &cancel,
    )
    .await;
    assert_eq!(
        auto_keys.len(),
        1,
        "expected skipping 2.0.30 dir1/gpg and listing dir2/gpg2 key"
    );
    assert_eq!(
        auto_keys[0].fingerprint,
        "1111222233334444555566667777888899990000"
    );

    // 2. 显式配置无效路径时严禁静默回退到 dir2/gpg2，应返回空 OpenPGP 列表。
    let invalid_keys = list_local_signing_keys(
        Some("/nonexistent/gpg"),
        &[dir2.to_string_lossy().into_owned()],
        "/nonexistent/spooky-ssh-add",
        &[],
        &cancel,
    )
    .await;
    assert!(
        invalid_keys.is_empty(),
        "invalid configured gpg program must not silently fall back to search_paths"
    );
}

/// 验证 `parse_lfs_pointer` 对有效与无效 Git LFS v1 指针字节的严格校验。
#[test]
fn parse_lfs_pointer_validates_spec_strictly() {
    let oid = "a".repeat(64);
    let valid_lf =
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 4096\n");
    let valid_crlf = format!(
        "version https://git-lfs.github.com/spec/v1\r\next-0-foo bar\r\noid sha256:{oid}\r\nsize 0\r\n"
    );

    let parsed = parse_lfs_pointer(valid_lf.as_bytes()).expect("LF 指针应解析成功");
    assert_eq!(
        parsed,
        LfsPointer {
            oid: oid.clone(),
            size: 4096,
        }
    );
    assert_eq!(parsed.object_relative_path(), format!("aa/aa/{oid}"));

    let parsed_crlf = parse_lfs_pointer(valid_crlf.as_bytes()).expect("CRLF 指针应解析成功");
    assert_eq!(parsed_crlf.size, 0);

    // 刚好 1024 字节的合法指针应被接受，超过 1024 字节则拒收。
    let pad_len = 1024 - valid_lf.len() - "ext-0-pad ".len() - 1;
    let max_valid = format!(
        "version https://git-lfs.github.com/spec/v1\next-0-pad {}\noid sha256:{oid}\nsize 4096\n",
        "p".repeat(pad_len)
    );
    assert_eq!(max_valid.len(), 1024);
    assert!(parse_lfs_pointer(max_valid.as_bytes()).is_some());

    // 刚好等于 `i64::MAX` 的 `size` 应被接受，超过 `i64::MAX`（如 `i64::MAX + 1`）则拒收。
    let max_i64_pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n",
        i64::MAX
    );
    assert_eq!(
        parse_lfs_pointer(max_i64_pointer.as_bytes()),
        Some(LfsPointer {
            oid: oid.clone(),
            size: i64::MAX as u64,
        })
    );

    let over_i64_size = (i64::MAX as u64) + 1;
    let invalid: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![b'x'; 1025],
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\0\nsize 1\n")
            .into_bytes(),
        format!("version https://git-lfs.github.com/spec/v2\noid sha256:{oid}\nsize 1\n")
            .into_bytes(),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\noid sha256:{oid}\nsize 1\n"
        )
        .into_bytes(),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 1\n",
            "A".repeat(64)
        )
        .into_bytes(),
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize -5\n")
            .into_bytes(),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {over_i64_size}\n"
        )
        .into_bytes(),
    ];

    for data in invalid {
        assert_eq!(parse_lfs_pointer(&data), None);
    }
}

/// 在真实临时仓库中验证工作区图、暂存区对象图、未跟踪新增图、LFS 缺失 / 截断 / 混合迁移与链接工作树存储解析。
#[tokio::test]
async fn real_repo_diff_image_contents_and_worktree_lfs_storage() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    // 1. 普通图片：工作区修改、暂存区对象读取、未跟踪新增图（含空格路径）与非法哈希。
    let first_png = b"\x89PNG\r\n\x1a\nold-bytes".to_vec();
    let second_png = b"\x89PNG\r\n\x1a\nnew-worktree".to_vec();
    let image_path = "图 片.png";

    repo.write_file(image_path, &first_png);
    repo.commit_all("add image");

    let old_blob = String::from_utf8_lossy(
        &runner
            .run(
                &["rev-parse".to_owned(), format!("HEAD:{image_path}")],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取旧图片对象哈希失败"),
    )
    .trim()
    .to_owned();

    repo.write_file(image_path, &second_png);
    let worktree_res = diff_image_contents(
        &runner,
        &DiffImageRequest {
            path: image_path.to_owned(),
            new_from_working_tree: true,
            is_added: false,
            is_deleted: false,
            old_object_id: Some(old_blob.clone()),
            new_object_id: None,
            lfs_pointer_old: None,
            lfs_pointer_new: None,
        },
        cancel.clone(),
    )
    .await
    .expect("工作区图片 Diff 读取应成功");
    assert_eq!(
        worktree_res.old,
        Some(DiffImageSideContent::Data(first_png.clone()))
    );
    assert_eq!(
        worktree_res.new,
        Some(DiffImageSideContent::Data(second_png.clone()))
    );

    stage_all(&runner, true, cancel.clone())
        .await
        .expect("暂存图片失败");
    let new_blob = String::from_utf8_lossy(
        &runner
            .run(
                &["rev-parse".to_owned(), format!(":{image_path}")],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取暂存图片对象哈希失败"),
    )
    .trim()
    .to_owned();

    let staged_res = diff_image_contents(
        &runner,
        &DiffImageRequest {
            path: image_path.to_owned(),
            new_from_working_tree: false,
            is_added: false,
            is_deleted: false,
            old_object_id: Some(old_blob.clone()),
            new_object_id: Some(new_blob),
            lfs_pointer_old: None,
            lfs_pointer_new: None,
        },
        cancel.clone(),
    )
    .await
    .expect("暂存图片 Diff 读取应成功");
    assert_eq!(
        staged_res.old,
        Some(DiffImageSideContent::Data(first_png.clone()))
    );
    assert_eq!(staged_res.new, Some(DiffImageSideContent::Data(second_png)));

    repo.write_file("new 图片.png", &first_png);
    let untracked_res = diff_image_contents(
        &runner,
        &DiffImageRequest {
            path: "new 图片.png".to_owned(),
            new_from_working_tree: true,
            is_added: true,
            is_deleted: false,
            old_object_id: None,
            new_object_id: None,
            lfs_pointer_old: None,
            lfs_pointer_new: None,
        },
        cancel.clone(),
    )
    .await
    .expect("未跟踪新增图片读取应成功");
    assert_eq!(untracked_res.old, None);
    assert_eq!(
        untracked_res.new,
        Some(DiffImageSideContent::Data(first_png.clone()))
    );

    let invalid_oid_err = diff_image_contents(
        &runner,
        &DiffImageRequest {
            path: image_path.to_owned(),
            new_from_working_tree: false,
            is_added: false,
            is_deleted: true,
            old_object_id: Some("HEAD".to_owned()),
            new_object_id: None,
            lfs_pointer_old: None,
            lfs_pointer_new: None,
        },
        cancel.clone(),
    )
    .await
    .expect_err("非法对象哈希应报 InvalidQuery");
    assert_eq!(invalid_oid_err, WorkingCopyServiceError::InvalidQuery);

    // 2. Git LFS 指针图片：缺失、截断（大小不符）、完整与混合迁移（工作区直接写入新真实字节）。
    let old_lfs_img = b"RIFF-OLD-WEBP-PAYLOAD".to_vec();
    let new_lfs_img = b"RIFF-NEW-WEBP-PAYLOAD-EXTENDED".to_vec();
    let old_pointer = LfsPointer {
        oid: "1".repeat(64),
        size: old_lfs_img.len() as u64,
    };
    let new_pointer = LfsPointer {
        oid: "2".repeat(64),
        size: new_lfs_img.len() as u64,
    };

    repo.write_file("图 片.webp", &lfs_pointer_bytes(&old_pointer));
    repo.commit_all("lfs v1");
    let lfs_old_blob = String::from_utf8_lossy(
        &runner
            .run(
                &["rev-parse".to_owned(), "HEAD:图 片.webp".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取 lfs v1 blob 失败"),
    )
    .trim()
    .to_owned();

    repo.write_file("图 片.webp", &lfs_pointer_bytes(&new_pointer));
    repo.commit_all("lfs v2");
    let lfs_new_blob = String::from_utf8_lossy(
        &runner
            .run(
                &["rev-parse".to_owned(), "HEAD:图 片.webp".to_owned()],
                None,
                cancel.clone(),
            )
            .await
            .expect("读取 lfs v2 blob 失败"),
    )
    .trim()
    .to_owned();

    let common_objects = repo.path().join(".git/lfs/objects");
    write_lfs_object(&common_objects, &new_pointer, &new_lfs_img);

    let lfs_commit_req = DiffImageRequest {
        path: "图 片.webp".to_owned(),
        new_from_working_tree: false,
        is_added: false,
        is_deleted: false,
        old_object_id: Some(lfs_old_blob),
        new_object_id: Some(lfs_new_blob.clone()),
        lfs_pointer_old: None,
        lfs_pointer_new: None,
    };

    let partial_lfs = diff_image_contents(&runner, &lfs_commit_req, cancel.clone())
        .await
        .expect("部分缺失 LFS 对象读取应成功");
    assert_eq!(
        partial_lfs.old,
        Some(DiffImageSideContent::MissingLfsObject(old_pointer.clone()))
    );
    assert_eq!(
        partial_lfs.new,
        Some(DiffImageSideContent::Data(new_lfs_img.clone()))
    );

    // 截断对象（字节数与指针声明不符）同样视为 `MissingLfsObject`。
    write_lfs_object(&common_objects, &old_pointer, &[1, 2, 3]);
    let truncated_lfs = diff_image_contents(&runner, &lfs_commit_req, cancel.clone())
        .await
        .expect("截断 LFS 对象读取应成功");
    assert_eq!(
        truncated_lfs.old,
        Some(DiffImageSideContent::MissingLfsObject(old_pointer.clone()))
    );

    // 补全旧对象后，两侧均返回真实图片字节。
    write_lfs_object(&common_objects, &old_pointer, &old_lfs_img);
    let complete_lfs = diff_image_contents(&runner, &lfs_commit_req, cancel.clone())
        .await
        .expect("完整 LFS 对象读取应成功");
    assert_eq!(
        complete_lfs.old,
        Some(DiffImageSideContent::Data(old_lfs_img.clone()))
    );
    assert_eq!(
        complete_lfs.new,
        Some(DiffImageSideContent::Data(new_lfs_img.clone()))
    );

    // 混合迁移：旧侧对象库是 LFS 指针，新侧工作区直接写入真实图片字节。
    let edited_webp = b"RIFF-EDITED-DIRECT-BYTES".to_vec();
    repo.write_file("图 片.webp", &edited_webp);
    let mixed_res = diff_image_contents(
        &runner,
        &DiffImageRequest {
            path: "图 片.webp".to_owned(),
            new_from_working_tree: true,
            is_added: false,
            is_deleted: false,
            old_object_id: Some(lfs_new_blob),
            new_object_id: None,
            lfs_pointer_old: None,
            lfs_pointer_new: None,
        },
        cancel.clone(),
    )
    .await
    .expect("混合迁移图片读取应成功");
    assert_eq!(
        mixed_res.old,
        Some(DiffImageSideContent::Data(new_lfs_img.clone()))
    );
    assert_eq!(mixed_res.new, Some(DiffImageSideContent::Data(edited_webp)));

    // 3. 链接工作树通过 `--git-common-dir` 解析主仓库对象目录，并验证相对与绝对 `lfs.storage`。
    let wt_dir = repo.path().parent().expect("父目录存在").join("wt-link");
    runner
        .run(
            &[
                "worktree".to_owned(),
                "add".to_owned(),
                "--detach".to_owned(),
                wt_dir.to_string_lossy().into_owned(),
                "HEAD".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("创建链接工作树失败");

    let wt_runner = repo.runner_at(&wt_dir);
    let ptr_req = DiffImageRequest {
        path: "图 片.webp".to_owned(),
        new_from_working_tree: false,
        is_added: false,
        is_deleted: false,
        old_object_id: None,
        new_object_id: None,
        lfs_pointer_old: Some(old_pointer.clone()),
        lfs_pointer_new: Some(new_pointer.clone()),
    };

    let wt_res = diff_image_contents(&wt_runner, &ptr_req, cancel.clone())
        .await
        .expect("链接工作树读取主仓库 LFS 对象应成功");
    assert_eq!(
        wt_res.old,
        Some(DiffImageSideContent::Data(old_lfs_img.clone()))
    );
    assert_eq!(
        wt_res.new,
        Some(DiffImageSideContent::Data(new_lfs_img.clone()))
    );

    // 相对 `lfs.storage` 解析为主仓库公共 Git 目录下的 `custom-lfs/objects`。
    let relative_objects = repo.path().join(".git/custom-lfs/objects");
    write_lfs_object(&relative_objects, &old_pointer, &old_lfs_img);
    write_lfs_object(&relative_objects, &new_pointer, &new_lfs_img);
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "lfs.storage".to_owned(),
                "custom-lfs".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("设置相对 lfs.storage 失败");

    let rel_res = diff_image_contents(&wt_runner, &ptr_req, cancel.clone())
        .await
        .expect("相对 lfs.storage 读取应成功");
    assert_eq!(
        rel_res.old,
        Some(DiffImageSideContent::Data(old_lfs_img.clone()))
    );
    assert_eq!(rel_res.new, Some(DiffImageSideContent::Data(new_lfs_img)));

    // 绝对 `lfs.storage` 解析为 `<abs>/objects`。
    let abs_storage = repo.path().parent().expect("父目录存在").join("abs-lfs");
    write_lfs_object(&abs_storage.join("objects"), &old_pointer, &old_lfs_img);
    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "lfs.storage".to_owned(),
                abs_storage.to_string_lossy().into_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("设置绝对 lfs.storage 失败");

    let abs_res = diff_image_contents(&wt_runner, &ptr_req, cancel)
        .await
        .expect("绝对 lfs.storage 读取应成功");
    assert_eq!(abs_res.old, Some(DiffImageSideContent::Data(old_lfs_img)));
    assert_eq!(
        abs_res.new,
        Some(DiffImageSideContent::MissingLfsObject(new_pointer))
    );
}
