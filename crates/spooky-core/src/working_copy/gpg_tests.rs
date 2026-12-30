//! 本机 GPG 探测、输入校验、批处理脚本拼装、私钥导出与真实 `spooky-remote.pl` 端到端通道测试。

use crate::foundation::SecretBytes;
use crate::git::test_support::TempGitRepo;
use crate::runtime::CancelToken;

use super::commit::gnu_pg_version;
use super::gpg::{
    CreateGpgKeyRequest, GpgInputErrorKind, GpgKeyAlgorithm, GpgKeyError, GpgKeyExpiration,
    build_gpg_batch_script, check_remote_gpg, effective_gpg_program, encode_remote_import_payload,
    import_gpg_key_to_remote, parse_effective_gpg_program, parse_key_created_fingerprint,
    trust_remote_gpg_key, validate_gpg_key_input,
};

#[test]
fn validate_gpg_key_input_enforces_field_and_injection_rules() {
    let empty_pass = SecretBytes::new(Vec::new());
    let valid_pass = SecretBytes::from_string("correct horse battery staple".to_owned());

    // 合法中英文姓名、邮箱、空口令与含内部空格的口令通过校验并裁剪首尾空白。
    let ok_en = validate_gpg_key_input("  Alice Doe  ", "  alice@example.com  ", &empty_pass)
        .expect("valid english identity should pass");
    assert_eq!(ok_en.name, "Alice Doe");
    assert_eq!(ok_en.email, "alice@example.com");

    let ok_zh = validate_gpg_key_input("张三", "zhang.san+git@example.org", &valid_pass)
        .expect("valid chinese identity and passphrase should pass");
    assert_eq!(ok_zh.name, "张三");
    assert_eq!(ok_zh.email, "zhang.san+git@example.org");

    // 姓名空串、仅空白与注入控制字符 / 尖括号拒绝。
    assert_eq!(
        validate_gpg_key_input("", "a@b.com", &empty_pass),
        Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::EmptyName,
        })
    );
    assert_eq!(
        validate_gpg_key_input("   ", "a@b.com", &empty_pass),
        Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::EmptyName,
        })
    );

    for bad_name in [
        "Alice\nPassphrase: evil",
        "Alice\rBob",
        "Alice\0Bob",
        "Alice\tBob",
        "Alice <evil>",
        "Alice>Bob",
    ] {
        assert_eq!(
            validate_gpg_key_input(bad_name, "a@b.com", &empty_pass),
            Err(GpgKeyError::InvalidInput {
                reason: GpgInputErrorKind::InvalidNameCharacters,
            }),
            "expected invalid name: {bad_name:?}"
        );
    }

    // 邮箱空串、缺 @、多 @、内部空白、控制字符与尖括号拒绝。
    assert_eq!(
        validate_gpg_key_input("Alice", "   ", &empty_pass),
        Err(GpgKeyError::InvalidInput {
            reason: GpgInputErrorKind::EmptyEmail,
        })
    );

    for bad_email in [
        "not-an-email",
        "@example.com",
        "alice@",
        "a@b@c.com",
        "alice bob@example.com",
        "alice@example.com\n%no-protection",
        "alice@example.com\r",
        "alice@example.com\0",
        "<alice@example.com>",
    ] {
        assert_eq!(
            validate_gpg_key_input("Alice", bad_email, &empty_pass),
            Err(GpgKeyError::InvalidInput {
                reason: GpgInputErrorKind::InvalidEmailFormat,
            }),
            "expected invalid email: {bad_email:?}"
        );
    }

    // 口令控制字符、非法 UTF-8 与首尾空白拒绝。
    for bad_pass in [
        SecretBytes::from_string("line1\nline2".to_owned()),
        SecretBytes::from_string("line1\rline2".to_owned()),
        SecretBytes::from_string("nul\0byte".to_owned()),
        SecretBytes::from_string("tab\there".to_owned()),
        SecretBytes::new(vec![0xff, 0xfe]),
    ] {
        assert_eq!(
            validate_gpg_key_input("Alice", "alice@example.com", &bad_pass),
            Err(GpgKeyError::InvalidInput {
                reason: GpgInputErrorKind::InvalidPassphraseCharacters,
            })
        );
    }

    for edge_space_pass in [" leading", "trailing ", " both "] {
        let secret = SecretBytes::from_string(edge_space_pass.to_owned());

        assert_eq!(
            validate_gpg_key_input("Alice", "alice@example.com", &secret),
            Err(GpgKeyError::InvalidInput {
                reason: GpgInputErrorKind::PassphraseEdgeWhitespace,
            })
        );
    }
}

#[test]
fn build_gpg_batch_script_covers_algorithms_expirations_and_protection() {
    let cases = [
        (
            GpgKeyAlgorithm::Rsa4096,
            GpgKeyExpiration::Never,
            "",
            "Key-Type: RSA\nKey-Length: 4096\nKey-Usage: sign\nName-Real: Alice\nName-Email: alice@example.com\nExpire-Date: 0\n%no-protection\n%commit\n",
        ),
        (
            GpgKeyAlgorithm::Rsa4096,
            GpgKeyExpiration::OneYear,
            "s3cr3t pass",
            "Key-Type: RSA\nKey-Length: 4096\nKey-Usage: sign\nName-Real: Alice\nName-Email: alice@example.com\nExpire-Date: 1y\nPassphrase: s3cr3t pass\n%commit\n",
        ),
        (
            GpgKeyAlgorithm::Ed25519,
            GpgKeyExpiration::TwoYears,
            "my-pass!@#",
            "Key-Type: EDDSA\nKey-Curve: ed25519\nKey-Usage: sign\nName-Real: Alice\nName-Email: alice@example.com\nExpire-Date: 2y\nPassphrase: my-pass!@#\n%commit\n",
        ),
        (
            GpgKeyAlgorithm::Ed25519,
            GpgKeyExpiration::Never,
            "",
            "Key-Type: EDDSA\nKey-Curve: ed25519\nKey-Usage: sign\nName-Real: Alice\nName-Email: alice@example.com\nExpire-Date: 0\n%no-protection\n%commit\n",
        ),
    ];

    for (algorithm, expiration, pass, expected) in cases {
        let req = CreateGpgKeyRequest {
            name: "  Alice ".to_owned(),
            email: " alice@example.com  ".to_owned(),
            passphrase: SecretBytes::from_string(pass.to_owned()),
            algorithm,
            expiration,
        };

        // 确认请求 `Debug` 不泄露姓名、邮箱或口令。
        let debug_text = format!("{req:?}");
        assert!(!debug_text.contains("Alice"));
        assert!(!debug_text.contains("alice@example.com"));

        if !pass.is_empty() {
            assert!(!debug_text.contains(pass));
        }

        let script = build_gpg_batch_script(&req).expect("batch script should build");
        assert_eq!(script.as_slice(), expected.as_bytes());
    }
}

#[test]
fn parse_key_created_fingerprint_config_and_payload_encoding() {
    let primary_status = b"[GNUPG:] PROGRESS primegen\n[GNUPG:] KEY_CREATED P 0123456789abcdef0123456789abcdef01234567\n";
    assert_eq!(
        parse_key_created_fingerprint(primary_status).as_deref(),
        Some("0123456789ABCDEF0123456789ABCDEF01234567")
    );

    let both_status = b"[GNUPG:] KEY_CREATED S FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF\n[GNUPG:] KEY_CREATED B aabbccddeeff00112233445566778899aabbccdd\r\n";
    assert_eq!(
        parse_key_created_fingerprint(both_status).as_deref(),
        Some("AABBCCDDEEFF00112233445566778899AABBCCDD")
    );

    assert_eq!(
        parse_key_created_fingerprint(
            b"[GNUPG:] KEY_CREATED S 0123456789ABCDEF0123456789ABCDEF01234567\n"
        ),
        None
    );
    assert_eq!(
        parse_key_created_fingerprint(b"[GNUPG:] KEY_CREATED P 12345678\n"),
        None
    );
    assert_eq!(
        parse_key_created_fingerprint(
            b"[GNUPG:] KEY_CREATED P ZZZZ56789ABCDEF0123456789ABCDEF012345678\n"
        ),
        None
    );

    // 生效 `gpg.program` / `gpg.openpgp.program` 解析按配置出现顺序覆盖，空值或纯空白清除生效值。
    assert_eq!(parse_effective_gpg_program(b""), None);
    assert_eq!(
        parse_effective_gpg_program(
            b"gpg.program\n/usr/local/bin/gpg1\0gpg.openpgp.program\n/opt/bin/gpg2\0"
        )
        .as_deref(),
        Some("/opt/bin/gpg2")
    );
    assert_eq!(
        parse_effective_gpg_program(
            b"gpg.openpgp.program\n/opt/bin/gpg2\0gpg.program\n/usr/local/bin/gpg1\0"
        )
        .as_deref(),
        Some("/usr/local/bin/gpg1")
    );
    assert_eq!(
        parse_effective_gpg_program(b"gpg.program\n  /usr/bin/gpg  \0").as_deref(),
        Some("/usr/bin/gpg")
    );
    assert_eq!(
        parse_effective_gpg_program(b"gpg.program\n/usr/bin/gpg\0gpg.program\n\0"),
        None
    );
    assert_eq!(
        parse_effective_gpg_program(b"gpg.program\n/usr/bin/gpg\0gpg.program\n   \t \0"),
        None
    );
    assert_eq!(
        parse_effective_gpg_program(b"gpg.program\n/usr/bin/gpg\0gpg.openpgp.program\n\0"),
        None
    );
    assert_eq!(
        parse_effective_gpg_program(b"gpg.openpgp.program\n/opt/bin/gpg2\0gpg.program\n   \0"),
        None
    );

    // 远端导入载荷编码核对大端长度头与空私钥拒绝。
    let pass = SecretBytes::from_string("ultra-secret-42".to_owned());
    let empty_pass = SecretBytes::new(Vec::new());
    let key_bytes = SecretBytes::new(b"\x00KEY-DATA\xff".to_vec());
    let payload_no_pass = encode_remote_import_payload(&empty_pass, &key_bytes)
        .expect("empty passphrase payload should encode");
    assert_eq!(&payload_no_pass.as_slice()[..4], &0u32.to_be_bytes());
    assert_eq!(&payload_no_pass.as_slice()[4..], key_bytes.as_slice());

    let payload_with_pass =
        encode_remote_import_payload(&pass, &key_bytes).expect("passphrase payload should encode");
    assert_eq!(
        &payload_with_pass.as_slice()[..4],
        &(pass.len() as u32).to_be_bytes()
    );
    assert_eq!(
        &payload_with_pass.as_slice()[4..4 + pass.len()],
        pass.as_slice()
    );
    assert_eq!(
        &payload_with_pass.as_slice()[4 + pass.len()..],
        key_bytes.as_slice()
    );

    assert_eq!(
        encode_remote_import_payload(&empty_pass, &SecretBytes::new(Vec::new())),
        Err(GpgKeyError::ExportFailed { exit_code: None })
    );
}

#[tokio::test]
async fn effective_gpg_program_reads_repository_local_config() {
    let repo = TempGitRepo::new();
    let runner = repo.runner();
    let cancel = CancelToken::new();

    assert_eq!(
        effective_gpg_program(&runner, cancel.clone())
            .await
            .expect("query unconfigured gpg.program"),
        None
    );

    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "gpg.program".to_owned(),
                "/opt/custom/gpg".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("set gpg.program");

    assert_eq!(
        effective_gpg_program(&runner, cancel.clone())
            .await
            .expect("query gpg.program")
            .as_deref(),
        Some("/opt/custom/gpg")
    );

    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "gpg.openpgp.program".to_owned(),
                "/opt/openpgp/gpg2".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("set gpg.openpgp.program");

    assert_eq!(
        effective_gpg_program(&runner, cancel.clone())
            .await
            .expect("query gpg.openpgp.program")
            .as_deref(),
        Some("/opt/openpgp/gpg2")
    );

    // 全局配置 `gpg.openpgp.program` 被仓库本地 `gpg.program` 覆盖时，与真实 Git 一致选用本地 `gpg.program`。
    let global_cfg_path = repo.path().join("isolated-global.gitconfig");
    std::fs::write(
        &global_cfg_path,
        "[gpg \"openpgp\"]\n\tprogram = /opt/global-openpgp/gpg\n",
    )
    .expect("write isolated global gitconfig");

    runner
        .run(
            &[
                "config".to_owned(),
                "--local".to_owned(),
                "--unset-all".to_owned(),
                "gpg.openpgp.program".to_owned(),
            ],
            None,
            cancel.clone(),
        )
        .await
        .expect("unset local gpg.openpgp.program");

    let mut env_overrides = vec![
        crate::process::EnvOverride {
            key: "GIT_CONFIG_GLOBAL".to_owned(),
            value: Some(global_cfg_path.to_string_lossy().into_owned()),
        },
        crate::process::EnvOverride {
            key: "GIT_CONFIG_NOSYSTEM".to_owned(),
            value: Some("1".to_owned()),
        },
        crate::process::EnvOverride {
            key: "GIT_CONFIG_SYSTEM".to_owned(),
            value: Some(crate::process::platform::null_device_path().to_owned()),
        },
    ];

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
            env_overrides.push(crate::process::EnvOverride {
                key: key.to_owned(),
                value: Some(value),
            });
        }
    }

    let scoped_runner = crate::git::GitRunner::new_local(
        repo.path().to_string_lossy().into_owned(),
        std::sync::Arc::new(crate::git::GitRuntime::new()),
    )
    .with_base_environment(crate::process::ProcessEnvironment {
        inherit_current: false,
        overrides: env_overrides,
    })
    .with_fixed_settings(crate::git::LocalGitSettings {
        git_executable: crate::git::test_support::find_git_executable(),
        ..crate::git::LocalGitSettings::default()
    });

    assert_eq!(
        effective_gpg_program(&scoped_runner, cancel.clone())
            .await
            .expect("query local override over global openpgp")
            .as_deref(),
        Some("/opt/custom/gpg")
    );

    // 本机仓库不支持远端预检或信任配置；预先取消的令牌立即返回 `Cancelled`。
    assert_eq!(
        check_remote_gpg(&runner, cancel.clone()).await,
        Err(GpgKeyError::RemoteUnavailable)
    );
    assert_eq!(
        trust_remote_gpg_key(&runner, "ABCDEF0123456789ABCDEF0123456789ABCDEF01", cancel,).await,
        Err(GpgKeyError::RemoteUnavailable)
    );

    let cancelled = CancelToken::new();
    cancelled.cancel();

    assert_eq!(
        check_remote_gpg(&runner, cancelled.clone()).await,
        Err(GpgKeyError::Cancelled)
    );
    assert_eq!(
        import_gpg_key_to_remote(
            &runner,
            "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
            SecretBytes::new(Vec::new()),
            None,
            &[],
            cancelled.clone(),
        )
        .await,
        Err(GpgKeyError::Cancelled)
    );
    assert_eq!(
        trust_remote_gpg_key(
            &runner,
            "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
            cancelled,
        )
        .await,
        Err(GpgKeyError::Cancelled)
    );
}

#[cfg(unix)]
mod unix_integration_tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::foundation::sha256_hex;
    use crate::git::{GitLocation, GitRunner, GitRuntime};
    use crate::ssh::{SshConfig, SshOperationError, SshRuntime, WrapperBundle};

    use super::super::commit::{GnuPgVersion, SigningFormat};
    use super::super::gpg::{
        LocalGpgAvailability, create_local_gpg_key, export_local_gpg_secret_key, resolve_local_gpg,
    };
    use super::*;

    /// 隔离测试目录全局递增计数。
    static DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// 退出作用域时自动删除的临时目录守卫。
    struct TempDirGuard {
        /// 临时目录根路径。
        path: PathBuf,
    }

    impl TempDirGuard {
        /// 创建唯一临时目录并规范化符号链接路径。
        fn new(prefix: &str) -> Self {
            let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let raw = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&raw).expect("create temp test dir");
            let path = std::fs::canonicalize(&raw).unwrap_or(raw);
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// 写出可执行脚本（权限 `0755`）。
    fn write_executable(path: &Path, content: &str) {
        std::fs::write(path, content).expect("write executable script");
        let mut perms = std::fs::metadata(path)
            .expect("read script metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod 0755");
    }

    /// 构造指向真实 `spooky-remote.pl` 与隔离 fake-SSH 的远端仓库测试夹具。
    struct FakeRemoteRepoFixture {
        /// 临时根目录。
        root: TempDirGuard,

        /// 模拟远端用户的隔离 `HOME` 目录。
        remote_home: PathBuf,

        /// 远端测试仓库路径。
        repo_path: PathBuf,

        /// fake-SSH 包装脚本路径。
        ssh_executable: PathBuf,

        /// 真实远端包装器资源包。
        wrapper: WrapperBundle,
    }

    impl FakeRemoteRepoFixture {
        /// 创建隔离 fake-SSH、远端仓库与真实 `spooky-remote.pl` 资源包。
        fn new(prefix: &str) -> Self {
            let root = TempDirGuard::new(prefix);
            let remote_home = root.path.join("remote_home");
            let repo_path = root.path.join("repo");
            let ssh_executable = root.path.join("fake-ssh");

            std::fs::create_dir_all(&remote_home).expect("create remote_home");
            std::fs::create_dir_all(&repo_path).expect("create repo_path");

            write_executable(
                &ssh_executable,
                r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
    case "$1" in
        --)
            shift
            break
            ;;
        -o|-F|-i|-S)
            shift 2
            ;;
        -T|-a)
            shift
            ;;
        *)
            break
            ;;
    esac
done
if [ "$#" -gt 0 ]; then
    shift
fi
remote_cmd="$*"
export HOME="${SPOOKY_FAKE_REMOTE_HOME:?}"
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_NOSYSTEM=1
exec /bin/sh -c "$remote_cmd"
"#,
            );

            run_git(&repo_path, &["init"]);
            run_git(&repo_path, &["config", "user.name", "Spooky Remote Tester"]);
            run_git(&repo_path, &["config", "user.email", "remote@spooky.local"]);
            std::fs::write(repo_path.join("README.md"), b"hello\n").expect("write README");
            run_git(&repo_path, &["add", "README.md"]);
            run_git(&repo_path, &["commit", "-m", "initial"]);

            let perl_path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../Sources/SpookyServices/Resources/spooky-remote.pl");
            let source = std::fs::read(&perl_path).expect("read spooky-remote.pl");
            let digest = sha256_hex(&[&source]);
            let filename = format!("spooky-remote-v1-{}", &digest[..16]);

            Self {
                root,
                remote_home,
                repo_path,
                ssh_executable,
                wrapper: WrapperBundle { filename, source },
            }
        }

        /// 打开真实 `SshConnection` 并返回绑定的远端 `GitRunner`。
        async fn open_remote_runner(&self) -> (Arc<SshRuntime>, GitRunner) {
            let ssh_runtime = Arc::new(SshRuntime::new(self.wrapper.clone()));
            ssh_runtime.set_local_ssh_overrides(vec![(
                "SPOOKY_FAKE_REMOTE_HOME".to_owned(),
                self.remote_home.to_string_lossy().into_owned(),
            )]);

            let config = SshConfig {
                ssh_executable: Some(self.ssh_executable.to_string_lossy().into_owned()),
                readiness_timeout_ms: 8_000,
                cancellation_grace_ms: 400,
                ..SshConfig::default()
            };

            let repo_str = self.repo_path.to_string_lossy().into_owned();
            let connection = ssh_runtime.connection("fake-host", repo_str.clone(), config);
            connection.open().await.expect("open fake-ssh connection");

            let git_runtime = Arc::new(GitRuntime::new());
            let runner = GitRunner::new_remote(
                GitLocation::Remote {
                    host: "fake-host".to_owned(),
                    path: repo_str,
                },
                connection,
                git_runtime,
            );

            (ssh_runtime, runner)
        }
    }

    /// 以隔离配置在指定目录执行单条本地 `git` 命令。
    fn run_git(repo_path: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(repo_path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    #[tokio::test]
    async fn resolve_local_gpg_covers_configured_outdated_gpg2_and_not_found() {
        let dir = TempDirGuard::new("spooky-resolve-gpg");
        let dir1 = dir.path.join("bin1");
        let dir2 = dir.path.join("bin2");
        std::fs::create_dir_all(&dir1).expect("create bin1");
        std::fs::create_dir_all(&dir2).expect("create bin2");

        let old_gpg = dir1.join("gpg");
        write_executable(&old_gpg, "#!/bin/sh\necho 'gpg (GnuPG) 2.0.30'\n");

        let new_gpg2 = dir2.join("gpg2");
        write_executable(&new_gpg2, "#!/bin/sh\necho 'gpg (GnuPG) 2.4.5'\n");

        let not_gpg = dir1.join("not-gpg");
        write_executable(&not_gpg, "#!/bin/sh\necho 'ssh-keygen 9.6'\n");

        let cancel = CancelToken::new();
        let search_both = vec![
            dir1.to_string_lossy().into_owned(),
            dir2.to_string_lossy().into_owned(),
        ];

        // 1. 未配置 `gpg.program` 时跳过 `dir1/gpg`（2.0.30），继续命中 `dir2/gpg2`（2.4.5）。
        assert_eq!(
            resolve_local_gpg(None, &search_both, &cancel).await,
            LocalGpgAvailability::Available {
                program: new_gpg2.to_string_lossy().into_owned(),
                version: GnuPgVersion {
                    major: 2,
                    minor: 4,
                    patch: 5,
                },
            }
        );

        // 2. 搜索目录仅存在过旧 `gpg` 时返回 `Outdated`。
        assert_eq!(
            resolve_local_gpg(None, &[dir1.to_string_lossy().into_owned()], &cancel).await,
            LocalGpgAvailability::Outdated {
                program: old_gpg.to_string_lossy().into_owned(),
                version: GnuPgVersion {
                    major: 2,
                    minor: 0,
                    patch: 30,
                },
            }
        );

        // 3. 搜索目录无任何 GnuPG 时返回 `NotFound`。
        assert_eq!(
            resolve_local_gpg(None, &["/nonexistent/spooky-empty-dir".to_owned()], &cancel).await,
            LocalGpgAvailability::NotFound
        );

        // 4. 显式配置有效程序优先于搜索目录；显式裸名 `gpg2` 在搜索目录内解析。
        assert_eq!(
            resolve_local_gpg(Some(&new_gpg2.to_string_lossy()), &[], &cancel).await,
            LocalGpgAvailability::Available {
                program: new_gpg2.to_string_lossy().into_owned(),
                version: GnuPgVersion {
                    major: 2,
                    minor: 4,
                    patch: 5,
                },
            }
        );

        assert_eq!(
            resolve_local_gpg(Some("gpg2"), &search_both, &cancel).await,
            LocalGpgAvailability::Available {
                program: new_gpg2.to_string_lossy().into_owned(),
                version: GnuPgVersion {
                    major: 2,
                    minor: 4,
                    patch: 5,
                },
            }
        );

        // 5. 显式配置无效路径、非 GnuPG 程序或过旧版本严格拦截，不回退搜索目录。
        assert_eq!(
            resolve_local_gpg(Some("/nonexistent/gpg"), &search_both, &cancel).await,
            LocalGpgAvailability::InvalidConfiguredProgram {
                program: "/nonexistent/gpg".to_owned(),
            }
        );

        assert_eq!(
            resolve_local_gpg(Some(&not_gpg.to_string_lossy()), &search_both, &cancel).await,
            LocalGpgAvailability::InvalidConfiguredProgram {
                program: not_gpg.to_string_lossy().into_owned(),
            }
        );

        assert_eq!(
            resolve_local_gpg(Some(&old_gpg.to_string_lossy()), &search_both, &cancel).await,
            LocalGpgAvailability::Outdated {
                program: old_gpg.to_string_lossy().into_owned(),
                version: GnuPgVersion {
                    major: 2,
                    minor: 0,
                    patch: 30,
                },
            }
        );

        // 搜索目录名包含 `:` 时仍按切片条目完整解析，不被 Unix `PATH` 分隔符拆分。
        let colon_dir = dir.path.join("dir:with:colon");
        std::fs::create_dir_all(&colon_dir).expect("create colon dir");
        let colon_gpg2 = colon_dir.join("gpg2");
        write_executable(&colon_gpg2, "#!/bin/sh\necho 'gpg (GnuPG) 2.4.5'\n");

        let colon_search = vec![colon_dir.to_string_lossy().into_owned()];

        assert_eq!(
            resolve_local_gpg(Some("gpg2"), &colon_search, &cancel).await,
            LocalGpgAvailability::Available {
                program: colon_gpg2.to_string_lossy().into_owned(),
                version: GnuPgVersion {
                    major: 2,
                    minor: 4,
                    patch: 5,
                },
            }
        );

        assert_eq!(
            resolve_local_gpg(None, &colon_search, &cancel).await,
            LocalGpgAvailability::Available {
                program: colon_gpg2.to_string_lossy().into_owned(),
                version: GnuPgVersion {
                    major: 2,
                    minor: 4,
                    patch: 5,
                },
            }
        );
    }

    #[tokio::test]
    async fn local_create_and_export_use_memory_pipes_without_leaking_stderr() {
        let dir = TempDirGuard::new("spooky-local-gpg-create");
        let log_dir = dir.path.join("logs");
        std::fs::create_dir_all(&log_dir).expect("create log dir");

        let mock_gpg = dir.path.join("mock-gpg");
        let fingerprint = "1234567890ABCDEF1234567890ABCDEF12345678";
        let secret_pass = "L0cal-Secret-Pass!";

        let script = format!(
            r#"#!/usr/bin/perl
use strict;
use warnings;

my $log_dir = '{log_dir}';
my $fpr = '{fpr}';

if (@ARGV == 1 && $ARGV[0] eq '--version') {{
    print "gpg (GnuPG) 2.4.5\n";
    exit 0;
}}

if (grep {{ $_ eq '--gen-key' }} @ARGV) {{
    die "stdin must be a memory pipe\n" unless -p STDIN;
    binmode STDIN;
    local $/;
    my $batch = <STDIN> // '';

    open my $af, '>:raw', "$log_dir/gen_args.txt" or die $!;
    print {{$af}} join("\n", @ARGV), "\n";
    close $af;

    open my $ef, '>:raw', "$log_dir/gen_env.txt" or die $!;
    for my $k (sort keys %ENV) {{
        print {{$ef}} "$k=$ENV{{$k}}\n";
    }}
    close $ef;

    open my $bf, '>:raw', "$log_dir/gen_batch.txt" or die $!;
    print {{$bf}} $batch;
    close $bf;

    if ($batch =~ /Name-Real: FailWithEcho/) {{
        print STDERR "gpg: failed while handling '{pass}'\n";
        exit 2;
    }}

    if ($batch =~ /Name-Real: MissingKeyCreated/) {{
        print "[GNUPG:] PROGRESS done\n";
        exit 0;
    }}

    print "[GNUPG:] KEY_CREATED P " . lc($fpr) . "\n";
    exit 0;
}}

if (grep {{ $_ eq '--list-secret-keys' }} @ARGV) {{
    print "sec:u:4096:1:90ABCDEF12345678:1700000000:::u:::scSC:::+:::rsa4096:::0:\n";
    print "fpr:::::::::$fpr:\n";
    print "uid:u::::1700000000::UID1::Alice <alice\@example.com>::::::::::0:\n";
    exit 0;
}}

if (grep {{ $_ eq '--export-secret-keys' }} @ARGV) {{
    open my $af, '>:raw', "$log_dir/export_args.txt" or die $!;
    print {{$af}} join("\n", @ARGV), "\n";
    close $af;

    open my $ef, '>:raw', "$log_dir/export_env.txt" or die $!;
    for my $k (sort keys %ENV) {{
        print {{$ef}} "$k=$ENV{{$k}}\n";
    }}
    close $ef;

    if (grep {{ $_ eq '--passphrase-fd' }} @ARGV) {{
        die "export stdin must be a memory pipe\n" unless -p STDIN;
        binmode STDIN;
        local $/;
        my $in = <STDIN> // '';
        open my $pf, '>:raw', "$log_dir/export_pass.txt" or die $!;
        print {{$pf}} $in;
        close $pf;
    }}

    binmode STDOUT;
    print "\x00BINARY-SECRET-KEY-BYTES\xff";
    exit 0;
}}

print STDERR "unexpected mock gpg args\n";
exit 1;
"#,
            log_dir = log_dir.to_string_lossy(),
            fpr = fingerprint,
            pass = secret_pass,
        );
        write_executable(&mock_gpg, &script);

        let cancel = CancelToken::new();
        let mock_str = mock_gpg.to_string_lossy().into_owned();

        // 1. 有口令生成：验证参数与环境变量均不含口令，stdin 为内存管道且含完整批处理脚本。
        let created = create_local_gpg_key(
            CreateGpgKeyRequest {
                name: "Alice".to_owned(),
                email: "alice@example.com".to_owned(),
                passphrase: SecretBytes::from_string(secret_pass.to_owned()),
                algorithm: GpgKeyAlgorithm::Ed25519,
                expiration: GpgKeyExpiration::OneYear,
            },
            Some(&mock_str),
            &[],
            &cancel,
        )
        .await
        .expect("create_local_gpg_key with passphrase should succeed");

        assert_eq!(created.format, SigningFormat::OpenPgp);
        assert_eq!(created.fingerprint, fingerprint);
        assert_eq!(created.value, fingerprint);
        assert_eq!(created.signer.as_deref(), Some("Alice <alice@example.com>"));

        let gen_args = std::fs::read_to_string(log_dir.join("gen_args.txt")).expect("read args");
        let gen_env = std::fs::read_to_string(log_dir.join("gen_env.txt")).expect("read env");
        let gen_batch = std::fs::read_to_string(log_dir.join("gen_batch.txt")).expect("read batch");

        assert!(!gen_args.contains(secret_pass));
        assert!(!gen_env.contains(secret_pass));
        assert!(gen_batch.contains("Key-Type: EDDSA\nKey-Curve: ed25519\nKey-Usage: sign\n"));
        assert!(gen_batch.contains("Expire-Date: 1y\n"));
        assert!(gen_batch.contains(&format!("Passphrase: {secret_pass}\n")));
        assert!(gen_batch.ends_with("%commit\n"));

        // 2. 有口令导出私钥：通过 `--passphrase-fd 0` 纯内存管道传口令，argv 与 env 零泄露。
        let exported = export_local_gpg_secret_key(
            &mock_str,
            fingerprint,
            &SecretBytes::from_string(secret_pass.to_owned()),
            &cancel,
        )
        .await
        .expect("export with passphrase should succeed");

        assert_eq!(exported.as_slice(), b"\x00BINARY-SECRET-KEY-BYTES\xff");

        let export_args =
            std::fs::read_to_string(log_dir.join("export_args.txt")).expect("read export args");
        let export_env =
            std::fs::read_to_string(log_dir.join("export_env.txt")).expect("read export env");
        let export_pass =
            std::fs::read_to_string(log_dir.join("export_pass.txt")).expect("read export pass");

        assert!(export_args.contains("--passphrase-fd\n0\n"));
        assert!(!export_args.contains(secret_pass));
        assert!(!export_env.contains(secret_pass));
        assert_eq!(export_pass, format!("{secret_pass}\n"));

        // 3. 无口令导出私钥：不附带 `--passphrase-fd`。
        let exported_nopass = export_local_gpg_secret_key(
            &mock_str,
            fingerprint,
            &SecretBytes::new(Vec::new()),
            &cancel,
        )
        .await
        .expect("export without passphrase should succeed");

        assert_eq!(
            exported_nopass.as_slice(),
            b"\x00BINARY-SECRET-KEY-BYTES\xff"
        );
        let export_args_nopass =
            std::fs::read_to_string(log_dir.join("export_args.txt")).expect("read nopass args");
        assert!(!export_args_nopass.contains("--passphrase-fd"));

        // 4. 生成失败时仅保留结构化退出码，绝不把 stderr 原文或口令写入错误对象。
        let failed = create_local_gpg_key(
            CreateGpgKeyRequest {
                name: "FailWithEcho".to_owned(),
                email: "alice@example.com".to_owned(),
                passphrase: SecretBytes::from_string(secret_pass.to_owned()),
                algorithm: GpgKeyAlgorithm::Rsa4096,
                expiration: GpgKeyExpiration::Never,
            },
            Some(&mock_str),
            &[],
            &cancel,
        )
        .await
        .expect_err("mock failure should return error");

        assert_eq!(failed, GpgKeyError::GenerationFailed { exit_code: Some(2) });
        assert!(!format!("{failed:?}").contains(secret_pass));
        assert!(!format!("{failed}").contains(secret_pass));

        // 5. 缺少 `KEY_CREATED` 状态行时返回 `GenerationFailed`。
        let missing_fpr = create_local_gpg_key(
            CreateGpgKeyRequest {
                name: "MissingKeyCreated".to_owned(),
                email: "alice@example.com".to_owned(),
                passphrase: SecretBytes::new(Vec::new()),
                algorithm: GpgKeyAlgorithm::Rsa4096,
                expiration: GpgKeyExpiration::Never,
            },
            Some(&mock_str),
            &[],
            &cancel,
        )
        .await
        .expect_err("missing KEY_CREATED should fail");

        assert_eq!(
            missing_fpr,
            GpgKeyError::GenerationFailed { exit_code: Some(0) }
        );
    }

    #[tokio::test]
    async fn real_remote_wrapper_check_gpg_and_import_gpg_key_end_to_end() {
        let fixture = FakeRemoteRepoFixture::new("spooky-remote-gpg-e2e");
        let cancel = CancelToken::new();

        let state_dir = fixture.root.path.join("remote-gpg-state");
        std::fs::create_dir_all(&state_dir).expect("create state dir");

        let local_gpg = fixture.root.path.join("local-gpg");
        let remote_gpg = fixture.root.path.join("remote-gpg");
        let remote_old_gpg = fixture.root.path.join("remote-old-gpg");

        let fingerprint = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        let secret_pass = "R3mote-Import-Pass#99";

        // 构造超过 4 KiB 且含 NUL / 非 UTF-8 字节的二进制私钥载荷，验证跨通道与双管道逐字节保真。
        let mut expected_secret_key = b"\x00\x89PGP-SECRET-KEY-HEADER\xff\n".to_vec();
        expected_secret_key.extend(vec![0xA5u8; 8 * 1024]);

        let expected_key_file = state_dir.join("expected-secret.bin");
        std::fs::write(&expected_key_file, &expected_secret_key).expect("write expected key");

        // 本机 mock gpg：负责 `--version` 与 `--export-secret-keys`。
        let local_gpg_script = format!(
            r#"#!/usr/bin/perl
use strict;
use warnings;

if (@ARGV == 1 && $ARGV[0] eq '--version') {{
    print "gpg (GnuPG) 2.4.5\n";
    exit 0;
}}

if (grep {{ $_ eq '--export-secret-keys' }} @ARGV) {{
    open my $cf, '>>:raw', '{state_dir}/local_export_calls.log' or die $!;
    print {{$cf}} "1\n";
    close $cf;

    if (-e '{state_dir}/fail_local_export') {{
        print STDERR "local export failure with {pass}\n";
        exit 2;
    }}

    if (grep {{ $_ eq '--passphrase-fd' }} @ARGV) {{
        binmode STDIN;
        local $/;
        my $in = <STDIN> // '';
        die "wrong local export passphrase\n" unless $in eq "{pass}\n";
    }}

    open my $fh, '<:raw', '{key_file}' or die $!;
    binmode STDOUT;
    local $/;
    print <$fh>;
    close $fh;
    exit 0;
}}

exit 1;
"#,
            state_dir = state_dir.to_string_lossy(),
            pass = secret_pass,
            key_file = expected_key_file.to_string_lossy(),
        );
        write_executable(&local_gpg, &local_gpg_script);

        // 远端过旧 mock gpg（2.0.22）。
        write_executable(&remote_old_gpg, "#!/bin/sh\necho 'gpg (GnuPG) 2.0.22'\n");

        // 远端 mock gpg：验证 `--version`、双管道 `--import` 与 `--import-ownertrust` 及故障移位。
        let remote_gpg_script = format!(
            r#"#!/usr/bin/perl
use strict;
use warnings;

my $state_dir = '{state_dir}';

if (@ARGV == 1 && $ARGV[0] eq '--version') {{
    print "gpg (GnuPG) 2.4.6\n";
    exit 0;
}}

if (grep {{ $_ eq '--import' }} @ARGV) {{
    open my $cf, '>>:raw', "$state_dir/remote_import_calls.log" or die $!;
    print {{$cf}} "1\n";
    close $cf;

    open my $af, '>:raw', "$state_dir/import_args.txt" or die $!;
    print {{$af}} join("\n", @ARGV), "\n";
    close $af;

    open my $ef, '>:raw', "$state_dir/import_env.txt" or die $!;
    for my $k (sort keys %ENV) {{
        print {{$ef}} "$k=$ENV{{$k}}\n";
    }}
    close $ef;

    my $pass_fd;
    for (my $i = 0; $i < @ARGV; $i++) {{
        if ($ARGV[$i] eq '--passphrase-fd' && $i + 1 < @ARGV) {{
            $pass_fd = $ARGV[$i + 1];
            last;
        }}
    }}

    if (defined $pass_fd) {{
        open my $pfh, "<&=$pass_fd" or die "cannot open passphrase-fd $pass_fd: $!\n";
        binmode $pfh;
        local $/;
        my $pass_data = <$pfh> // '';
        close $pfh;

        open my $out, '>:raw', "$state_dir/import_pass.txt" or die $!;
        print {{$out}} $pass_data;
        close $out;
    }} else {{
        unlink "$state_dir/import_pass.txt";
    }}

    binmode STDIN;
    local $/;
    my $key_data = <STDIN> // '';

    open my $kf, '>:raw', "$state_dir/import_key.bin" or die $!;
    print {{$kf}} $key_data;
    close $kf;

    if (-e "$state_dir/fail_remote_import") {{
        print STDERR "remote import rejected '{pass}'\n";
        exit 2;
    }}

    exit 0;
}}

if (grep {{ $_ eq '--list-secret-keys' }} @ARGV) {{
    if (-e "$state_dir/remote_key_missing") {{
        print STDERR "gpg: error reading key: No secret key\n";
        exit 2;
    }}

    print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::scSC:::+:::rsa4096:::0:\n";
    print "fpr:::::::::{fpr}:\n";
    exit 0;
}}

if (grep {{ $_ eq '--import-ownertrust' }} @ARGV) {{
    binmode STDIN;
    local $/;
    my $trust_data = <STDIN> // '';

    open my $tf, '>:raw', "$state_dir/ownertrust.txt" or die $!;
    print {{$tf}} $trust_data;
    close $tf;

    if (-e "$state_dir/fail_ownertrust_once") {{
        unlink "$state_dir/fail_ownertrust_once";
        print STDERR "ownertrust db locked\n";
        exit 3;
    }}

    exit 0;
}}

print STDERR "unexpected remote gpg args\n";
exit 1;
"#,
            state_dir = state_dir.to_string_lossy(),
            pass = secret_pass,
            fpr = fingerprint,
        );
        write_executable(&remote_gpg, &remote_gpg_script);

        let (ssh_runtime, runner) = fixture.open_remote_runner().await;
        let local_gpg_str = local_gpg.to_string_lossy().into_owned();

        // 1. 远端预检：不存在的程序报 `RemoteGpgUnavailable`，过旧版本报 `RemoteGpgOutdated`，满足 2.4.6 返回版本。
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                "/nonexistent/remote-gpg",
            ],
        );
        let unavailable_res = check_remote_gpg(&runner, cancel.clone()).await;
        assert!(
            matches!(
                unavailable_res,
                Err(GpgKeyError::RemoteGpgUnavailable { .. })
            ),
            "expected RemoteGpgUnavailable, got {unavailable_res:?}"
        );

        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &remote_old_gpg.to_string_lossy(),
            ],
        );
        assert_eq!(
            check_remote_gpg(&runner, cancel.clone()).await,
            Err(GpgKeyError::RemoteGpgOutdated {
                version: GnuPgVersion {
                    major: 2,
                    minor: 0,
                    patch: 22,
                },
            })
        );

        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &remote_gpg.to_string_lossy(),
            ],
        );
        assert_eq!(
            check_remote_gpg(&runner, cancel.clone()).await,
            Ok(GnuPgVersion {
                major: 2,
                minor: 4,
                patch: 6,
            })
        );

        // 1b. 配置顺序校验（与真实 Git 末项覆盖语义对齐）：`gpg.openpgp.program` 在前、`gpg.program` 在后选用 `gpg.program`。
        run_git(
            &fixture.repo_path,
            &["config", "--local", "--unset-all", "gpg.program"],
        );
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.openpgp.program",
                &remote_old_gpg.to_string_lossy(),
            ],
        );
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &remote_gpg.to_string_lossy(),
            ],
        );
        assert_eq!(
            check_remote_gpg(&runner, cancel.clone()).await,
            Ok(GnuPgVersion {
                major: 2,
                minor: 4,
                patch: 6,
            })
        );

        // `gpg.program` 在前、`gpg.openpgp.program` 在后选用 `gpg.openpgp.program`。
        run_git(
            &fixture.repo_path,
            &["config", "--local", "--unset-all", "gpg.openpgp.program"],
        );
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.openpgp.program",
                &remote_old_gpg.to_string_lossy(),
            ],
        );
        assert_eq!(
            check_remote_gpg(&runner, cancel.clone()).await,
            Err(GpgKeyError::RemoteGpgOutdated {
                version: GnuPgVersion {
                    major: 2,
                    minor: 0,
                    patch: 22,
                },
            })
        );

        run_git(
            &fixture.repo_path,
            &["config", "--local", "--unset-all", "gpg.openpgp.program"],
        );
        assert_eq!(
            check_remote_gpg(&runner, cancel.clone()).await,
            Ok(GnuPgVersion {
                major: 2,
                minor: 4,
                patch: 6,
            })
        );

        // 2. 有口令端到端导入：核对 STDIN 私钥字节逐字节一致、`--passphrase-fd <N>` 独立管道、argv/env 零泄露与 ownertrust。
        import_gpg_key_to_remote(
            &runner,
            fingerprint,
            SecretBytes::from_string(secret_pass.to_owned()),
            Some(&local_gpg_str),
            &[],
            cancel.clone(),
        )
        .await
        .expect("passphrase-protected remote import should succeed");

        let import_args =
            std::fs::read_to_string(state_dir.join("import_args.txt")).expect("read import args");
        let import_env =
            std::fs::read_to_string(state_dir.join("import_env.txt")).expect("read import env");
        let import_pass =
            std::fs::read_to_string(state_dir.join("import_pass.txt")).expect("read import pass");
        let import_key =
            std::fs::read(state_dir.join("import_key.bin")).expect("read imported key bytes");
        let ownertrust =
            std::fs::read_to_string(state_dir.join("ownertrust.txt")).expect("read ownertrust");

        assert!(import_args.contains("--passphrase-fd\n"));
        assert!(!import_args.contains(secret_pass));
        assert!(!import_env.contains(secret_pass));
        assert_eq!(import_pass, format!("{secret_pass}\n"));
        assert_eq!(import_key, expected_secret_key);
        assert_eq!(ownertrust, format!("{fingerprint}:6:\n"));

        // 3. 无口令端到端导入：不传 `--passphrase-fd`，私钥与 ownertrust 完整落地。
        let _ = std::fs::remove_file(state_dir.join("ownertrust.txt"));

        import_gpg_key_to_remote(
            &runner,
            fingerprint,
            SecretBytes::new(Vec::new()),
            Some(&local_gpg_str),
            &[],
            cancel.clone(),
        )
        .await
        .expect("unprotected remote import should succeed");

        let nopass_args =
            std::fs::read_to_string(state_dir.join("import_args.txt")).expect("read nopass args");
        assert!(!nopass_args.contains("--passphrase-fd"));
        assert!(!state_dir.join("import_pass.txt").exists());
        assert_eq!(
            std::fs::read_to_string(state_dir.join("ownertrust.txt")).expect("read ownertrust"),
            format!("{fingerprint}:6:\n")
        );

        // 3b. 超 1 MiB 流式 `SshStdin::SecretBytes` 载荷端到端导入：验证滑窗流式发送与远端 `IO::Select` 双管道无死锁。
        let mut large_secret_key = b"\x00LARGE-STREAMED-SECRET-KEY\xff".to_vec();
        large_secret_key.resize(1_200_000, 0x5Au8);
        std::fs::write(&expected_key_file, &large_secret_key).expect("write large expected key");

        import_gpg_key_to_remote(
            &runner,
            fingerprint,
            SecretBytes::from_string(secret_pass.to_owned()),
            Some(&local_gpg_str),
            &[],
            cancel.clone(),
        )
        .await
        .expect("streamed >1 MiB secret key import should succeed");

        assert_eq!(
            std::fs::read(state_dir.join("import_key.bin")).expect("read streamed key bytes"),
            large_secret_key
        );
        assert_eq!(
            std::fs::read_to_string(state_dir.join("import_pass.txt")).expect("read streamed pass"),
            format!("{secret_pass}\n")
        );
        std::fs::write(&expected_key_file, &expected_secret_key)
            .expect("restore small expected key");

        // 4. 故障移位 A：远端 `--import` 失败时不执行 `--import-ownertrust`，且错误仅携带结构化退出码不含 stderr / 口令。
        let _ = std::fs::remove_file(state_dir.join("ownertrust.txt"));
        std::fs::write(state_dir.join("fail_remote_import"), b"1").expect("arm import failure");

        let import_err = import_gpg_key_to_remote(
            &runner,
            fingerprint,
            SecretBytes::from_string(secret_pass.to_owned()),
            Some(&local_gpg_str),
            &[],
            cancel.clone(),
        )
        .await
        .expect_err("remote --import failure must return error");

        std::fs::remove_file(state_dir.join("fail_remote_import")).expect("clear import failure");

        assert_eq!(
            import_err,
            GpgKeyError::RemoteImportFailed { exit_code: Some(2) }
        );
        assert!(!format!("{import_err:?}").contains(secret_pass));
        assert!(!state_dir.join("ownertrust.txt").exists());

        // 5. 故障移位 B：`--import` 成功但 `--import-ownertrust` 首次失败返回 `RemoteTrustFailed`；
        //    随后调用 `trust_remote_gpg_key` 仅补写信任度，不增加本机导出与远端 `--import` 次数。
        std::fs::write(state_dir.join("fail_ownertrust_once"), b"1")
            .expect("arm ownertrust failure");

        let trust_err = import_gpg_key_to_remote(
            &runner,
            fingerprint,
            SecretBytes::from_string(secret_pass.to_owned()),
            Some(&local_gpg_str),
            &[],
            cancel.clone(),
        )
        .await
        .expect_err("first ownertrust failure should return RemoteTrustFailed");
        assert_eq!(
            trust_err,
            GpgKeyError::RemoteTrustFailed { exit_code: Some(3) }
        );

        let exports_before_trust_retry =
            std::fs::read_to_string(state_dir.join("local_export_calls.log"))
                .expect("read export call log")
                .lines()
                .count();
        let imports_before_trust_retry =
            std::fs::read_to_string(state_dir.join("remote_import_calls.log"))
                .expect("read import call log")
                .lines()
                .count();

        let _ = std::fs::remove_file(state_dir.join("ownertrust.txt"));
        trust_remote_gpg_key(&runner, fingerprint, cancel.clone())
            .await
            .expect("trust_remote_gpg_key should converge without re-exporting or re-importing");

        let exports_after_trust_retry =
            std::fs::read_to_string(state_dir.join("local_export_calls.log"))
                .expect("read export call log")
                .lines()
                .count();
        let imports_after_trust_retry =
            std::fs::read_to_string(state_dir.join("remote_import_calls.log"))
                .expect("read import call log")
                .lines()
                .count();

        assert_eq!(exports_after_trust_retry, exports_before_trust_retry);
        assert_eq!(imports_after_trust_retry, imports_before_trust_retry);
        assert_eq!(
            std::fs::read_to_string(state_dir.join("ownertrust.txt")).expect("read ownertrust"),
            format!("{fingerprint}:6:\n")
        );

        // 5b. 远端私钥被删除后调用 `trust_remote_gpg_key` 须拒绝写信任度并返回 `RemoteImportFailed`。
        let _ = std::fs::remove_file(state_dir.join("ownertrust.txt"));
        std::fs::write(state_dir.join("remote_key_missing"), b"1").expect("arm missing remote key");

        let missing_trust_err = trust_remote_gpg_key(&runner, fingerprint, cancel.clone())
            .await
            .expect_err("trust_remote_gpg_key must reject missing remote key");

        std::fs::remove_file(state_dir.join("remote_key_missing"))
            .expect("clear missing remote key");

        assert_eq!(
            missing_trust_err,
            GpgKeyError::RemoteImportFailed { exit_code: Some(1) }
        );
        assert!(!state_dir.join("ownertrust.txt").exists());

        // 6. 故障移位 C：本机导出失败返回 `ExportFailed` 且不含口令或 stderr 原文。
        std::fs::write(state_dir.join("fail_local_export"), b"1").expect("arm export failure");

        let export_err = import_gpg_key_to_remote(
            &runner,
            fingerprint,
            SecretBytes::from_string(secret_pass.to_owned()),
            Some(&local_gpg_str),
            &[],
            cancel.clone(),
        )
        .await
        .expect_err("local export failure must return ExportFailed");

        std::fs::remove_file(state_dir.join("fail_local_export")).expect("clear export failure");

        assert_eq!(export_err, GpgKeyError::ExportFailed { exit_code: Some(2) });
        assert!(!format!("{export_err:?}").contains(secret_pass));

        // 7. 连接已断开时 `check_remote_gpg` 返回 `RemoteUnavailable`。
        ssh_runtime.close_all().await;

        assert_eq!(
            check_remote_gpg(&runner, cancel).await,
            Err(GpgKeyError::RemoteUnavailable)
        );
    }

    #[tokio::test]
    async fn gpg_errors_never_leak_raw_stderr_or_truncated_passphrase() {
        let fixture = FakeRemoteRepoFixture::new("spooky-gpg-no-stderr-leak");
        let cancel = CancelToken::new();
        let mock_gpg = fixture.root.path.join("leaky-gpg");

        let full_pass = "Full-Secret-Passphrase-9876";
        let truncated_pass = "Full-Secret";
        let fake_key_marker = "BEGIN PGP PRIVATE KEY BLOCK FAKE-LEAK";

        let script = format!(
            r#"#!/usr/bin/perl
use strict;
use warnings;

if (@ARGV == 1 && $ARGV[0] eq '--version') {{
    if ($ENV{{SPOOKY_FAIL_VERSION}}) {{
        print STDERR "check failed near '{truncated}' and {marker}\n";
        exit 2;
    }}
    print "gpg (GnuPG) 2.4.5\n";
    exit 0;
}}

if (grep {{ $_ eq '--gen-key' }} @ARGV) {{
    print STDERR "gen failed near '{truncated}' and {marker}\n";
    exit 2;
}}

if (grep {{ $_ eq '--export-secret-keys' }} @ARGV) {{
    if (-e '{root}/fail_export') {{
        print STDERR "export failed near '{truncated}' and {marker}\n";
        exit 2;
    }}
    binmode STDOUT;
    print "\x00KEY-BYTES\xff";
    exit 0;
}}

if (grep {{ $_ eq '--import' }} @ARGV) {{
    print STDERR "import failed near '{truncated}' and {marker}\n";
    exit 2;
}}

exit 1;
"#,
            truncated = truncated_pass,
            marker = fake_key_marker,
            root = fixture.root.path.to_string_lossy(),
        );
        write_executable(&mock_gpg, &script);

        let mock_str = mock_gpg.to_string_lossy().into_owned();
        let fpr = "1234567890ABCDEF1234567890ABCDEF12345678";

        let gen_err = create_local_gpg_key(
            CreateGpgKeyRequest {
                name: "Alice".to_owned(),
                email: "alice@example.com".to_owned(),
                passphrase: SecretBytes::from_string(full_pass.to_owned()),
                algorithm: GpgKeyAlgorithm::Ed25519,
                expiration: GpgKeyExpiration::Never,
            },
            Some(&mock_str),
            &[],
            &cancel,
        )
        .await
        .expect_err("gen-key failure should error");

        let gen_debug = format!("{gen_err:?}");
        let gen_display = format!("{gen_err}");
        assert!(
            !gen_debug.contains(truncated_pass),
            "gen Debug leaked stderr: {gen_debug}"
        );
        assert!(
            !gen_debug.contains(fake_key_marker),
            "gen Debug leaked key marker: {gen_debug}"
        );
        assert!(
            !gen_display.contains(truncated_pass),
            "gen Display leaked stderr: {gen_display}"
        );
        assert!(
            !gen_display.contains(fake_key_marker),
            "gen Display leaked key marker: {gen_display}"
        );

        std::fs::write(fixture.root.path.join("fail_export"), b"1").expect("arm fail_export");
        let export_err = export_local_gpg_secret_key(
            &mock_str,
            fpr,
            &SecretBytes::from_string(full_pass.to_owned()),
            &cancel,
        )
        .await
        .expect_err("export failure should error");
        std::fs::remove_file(fixture.root.path.join("fail_export")).expect("clear fail_export");

        let export_debug = format!("{export_err:?}");
        let export_display = format!("{export_err}");
        assert!(
            !export_debug.contains(truncated_pass),
            "export Debug leaked stderr: {export_debug}"
        );
        assert!(
            !export_display.contains(fake_key_marker),
            "export Display leaked marker: {export_display}"
        );

        let failing_check_gpg = fixture.root.path.join("failing-check-gpg");
        write_executable(
            &failing_check_gpg,
            &format!(
                "#!/bin/sh\necho \"check failed '{truncated_pass}' {fake_key_marker}\" >&2\nexit 2\n"
            ),
        );

        let (ssh_runtime, runner) = fixture.open_remote_runner().await;

        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &failing_check_gpg.to_string_lossy(),
            ],
        );
        let check_err = check_remote_gpg(&runner, cancel.clone())
            .await
            .expect_err("check_remote_gpg failure should error");
        let check_debug = format!("{check_err:?}");
        assert!(
            !check_debug.contains(truncated_pass),
            "check Debug leaked stderr: {check_debug}"
        );
        assert!(
            !check_debug.contains(fake_key_marker),
            "check Debug leaked marker: {check_debug}"
        );

        run_git(
            &fixture.repo_path,
            &["config", "--local", "gpg.program", &mock_str],
        );
        let import_err = import_gpg_key_to_remote(
            &runner,
            fpr,
            SecretBytes::from_string(full_pass.to_owned()),
            Some(&mock_str),
            &[],
            cancel,
        )
        .await
        .expect_err("remote import failure should error");
        let import_debug = format!("{import_err:?}");
        assert!(
            !import_debug.contains(truncated_pass),
            "import Debug leaked stderr: {import_debug}"
        );
        assert!(
            !import_debug.contains(fake_key_marker),
            "import Debug leaked marker: {import_debug}"
        );

        ssh_runtime.close_all().await;
    }

    #[tokio::test]
    async fn remote_import_verifies_secret_signing_key_before_writing_ownertrust() {
        let fixture = FakeRemoteRepoFixture::new("spooky-remote-gpg-verify-trust");
        let cancel = CancelToken::new();
        let state_dir = fixture.root.path.join("state");
        std::fs::create_dir_all(&state_dir).expect("create state dir");

        let fingerprint = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        let wrong_fpr = "0000000000000000000000000000000000000000";

        let local_gpg = fixture.root.path.join("local-gpg");
        write_executable(
            &local_gpg,
            r#"#!/bin/sh
if [ "${1:-}" = "--version" ]; then
    echo "gpg (GnuPG) 2.4.5"
    exit 0
fi
printf '\000SECRET-KEY-DATA\377'
"#,
        );

        let remote_gpg = fixture.root.path.join("remote-gpg");
        let remote_script = format!(
            r#"#!/usr/bin/perl
use strict;
use warnings;

my $state_dir = '{state_dir}';
my $fpr = '{fpr}';
my $wrong_fpr = '{wrong_fpr}';

if (@ARGV == 1 && $ARGV[0] eq '--version') {{
    print "gpg (GnuPG) 2.4.6\n";
    exit 0;
}}

if (grep {{ $_ eq '--import' }} @ARGV) {{
    binmode STDIN;
    local $/;
    my $in = <STDIN>;
    exit 0;
}}

if (grep {{ $_ eq '--list-secret-keys' }} @ARGV) {{
    my $mode = '';
    if (open my $fh, '<', "$state_dir/list_mode.txt") {{
        $mode = <$fh> // '';
        chomp $mode;
        close $fh;
    }}

    if ($mode eq 'wrong_fpr') {{
        print "sec:u:4096:1:0000000000000000:1700000000:::u:::scSC:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$wrong_fpr:\n";
        exit 0;
    }} elsif ($mode eq 'empty') {{
        exit 0;
    }} elsif ($mode eq 'revoked') {{
        print "sec:r:4096:1:ABCDEF0123456789:1700000000:::r:::scSC:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        exit 0;
    }} elsif ($mode eq 'expired') {{
        print "sec:e:4096:1:ABCDEF0123456789:1700000000:::e:::scSC:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        exit 0;
    }} elsif ($mode eq 'no_sign') {{
        print "sec:u:4096:1:ABCDEF0123456789:1700000000:::u:::ceCE:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        exit 0;
    }} elsif ($mode eq 'revoked_subkey') {{
        print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::cC:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        print "ssb:r:4096:1:1111222233334444:1700000000::::::s:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$wrong_fpr:\n";
        exit 0;
    }} elsif ($mode eq 'offline_signing_subkey') {{
        print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::cSC:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        print "ssb:-:4096:1:1111222233334444:1700000000::::::s:::#:::rsa4096:::0:\n";
        print "fpr:::::::::$wrong_fpr:\n";
        exit 0;
    }} elsif ($mode eq 'smartcard_primary') {{
        print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::scSC:::D27600012401030400060123456789AB:::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        exit 0;
    }} elsif ($mode eq 'smartcard_subkey') {{
        print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::cSC:::#:::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        print "ssb:-:4096:1:1111222233334444:1700000000::::::s:::D27600012401030400060123456789AB:::rsa4096:::0:\n";
        print "fpr:::::::::$wrong_fpr:\n";
        exit 0;
    }} elsif ($mode eq 'valid_subkey') {{
        print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::cSC:::#:::rsa4096:::0:\n";
        print "fpr:::::::::" . lc($fpr) . ":\n";
        print "ssb:-:4096:1:1111222233334444:1700000000::::::s:::+:::rsa4096:::0:\n";
        print "fpr:::::::::$wrong_fpr:\n";
        exit 0;
    }} elsif ($mode eq 'valid_empty_stub') {{
        print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::scSC::::::rsa4096:::0:\n";
        print "fpr:::::::::$fpr:\n";
        exit 0;
    }}

    print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::scSC:::+:::rsa4096:::0:\n";
    print "fpr:::::::::$fpr:\n";
    exit 0;
}}

if (grep {{ $_ eq '--import-ownertrust' }} @ARGV) {{
    binmode STDIN;
    local $/;
    my $trust = <STDIN> // '';
    open my $tf, '>:raw', "$state_dir/ownertrust.txt" or die $!;
    print {{$tf}} $trust;
    close $tf;
    exit 0;
}}

exit 1;
"#,
            state_dir = state_dir.to_string_lossy(),
            fpr = fingerprint,
            wrong_fpr = wrong_fpr,
        );
        write_executable(&remote_gpg, &remote_script);

        let (ssh_runtime, runner) = fixture.open_remote_runner().await;
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &remote_gpg.to_string_lossy(),
            ],
        );

        let local_str = local_gpg.to_string_lossy().into_owned();

        // --import 退出 0 但远端钥匙环无目标可用签名私钥时，拒绝写 ownertrust 并返回 RemoteImportFailed。
        for mode in [
            "wrong_fpr",
            "empty",
            "revoked",
            "expired",
            "no_sign",
            "revoked_subkey",
            "offline_signing_subkey",
            "smartcard_primary",
            "smartcard_subkey",
        ] {
            let _ = std::fs::remove_file(state_dir.join("ownertrust.txt"));
            std::fs::write(state_dir.join("list_mode.txt"), mode).expect("set list_mode");

            let res = import_gpg_key_to_remote(
                &runner,
                fingerprint,
                SecretBytes::new(Vec::new()),
                Some(&local_str),
                &[],
                cancel.clone(),
            )
            .await;

            assert_eq!(
                res,
                Err(GpgKeyError::RemoteImportFailed { exit_code: Some(1) }),
                "mode {mode} must fail verification instead of writing ownertrust"
            );
            assert!(
                !state_dir.join("ownertrust.txt").exists(),
                "mode {mode} must not write ownertrust.txt"
            );
        }

        // 主密钥有效且存在有效签名子密钥（且主密钥指纹为小写）以及空私钥桩字段时均允许写入 ownertrust。
        for valid_mode in ["valid_subkey", "valid_empty_stub"] {
            let _ = std::fs::remove_file(state_dir.join("ownertrust.txt"));
            std::fs::write(state_dir.join("list_mode.txt"), valid_mode).expect("set valid mode");

            import_gpg_key_to_remote(
                &runner,
                fingerprint,
                SecretBytes::new(Vec::new()),
                Some(&local_str),
                &[],
                cancel.clone(),
            )
            .await
            .unwrap_or_else(|err| panic!("mode {valid_mode} should pass verification: {err:?}"));
            assert_eq!(
                std::fs::read_to_string(state_dir.join("ownertrust.txt")).expect("read ownertrust"),
                format!("{fingerprint}:6:\n")
            );
        }

        ssh_runtime.close_all().await;
    }

    #[tokio::test]
    async fn remote_wrapper_select_configured_program_clears_on_blank_and_whitespace() {
        let fixture = FakeRemoteRepoFixture::new("spooky-remote-gpg-blank-override");
        let cancel = CancelToken::new();

        let fallback_bin = fixture.root.path.join("fallback-bin");
        std::fs::create_dir_all(&fallback_bin).expect("create fallback bin");

        let fallback_gpg = fallback_bin.join("gpg");
        write_executable(&fallback_gpg, "#!/bin/sh\necho 'gpg (GnuPG) 2.4.6'\n");

        let old_gpg = fixture.root.path.join("old-gpg");
        write_executable(&old_gpg, "#!/bin/sh\necho 'gpg (GnuPG) 2.0.22'\n");

        let path_with_fallback = format!(
            "{}:{}",
            fallback_bin.to_string_lossy(),
            std::env::var("PATH").unwrap_or_default()
        );

        let ssh_runtime = Arc::new(SshRuntime::new(fixture.wrapper.clone()));
        ssh_runtime.set_local_ssh_overrides(vec![
            (
                "SPOOKY_FAKE_REMOTE_HOME".to_owned(),
                fixture.remote_home.to_string_lossy().into_owned(),
            ),
            ("PATH".to_owned(), path_with_fallback),
        ]);

        let config = SshConfig {
            ssh_executable: Some(fixture.ssh_executable.to_string_lossy().into_owned()),
            readiness_timeout_ms: 8_000,
            cancellation_grace_ms: 400,
            ..SshConfig::default()
        };

        let repo_str = fixture.repo_path.to_string_lossy().into_owned();
        let connection = ssh_runtime.connection("fake-host", repo_str.clone(), config);
        connection.open().await.expect("open fake-ssh connection");

        let runner = GitRunner::new_remote(
            GitLocation::Remote {
                host: "fake-host".to_owned(),
                path: repo_str,
            },
            connection,
            Arc::new(GitRuntime::new()),
        );

        // 1. 同键先设过旧程序再置空：应清空生效程序并回退到 `PATH` 中的默认 `gpg`（2.4.6）。
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &old_gpg.to_string_lossy(),
            ],
        );
        run_git(
            &fixture.repo_path,
            &["config", "--local", "--add", "gpg.program", ""],
        );

        assert_eq!(
            check_remote_gpg(&runner, cancel.clone()).await,
            Ok(GnuPgVersion {
                major: 2,
                minor: 4,
                patch: 6,
            })
        );

        // 2. 同键后置纯空白：应裁剪后视为空并回退到默认 `gpg`，不得尝试执行 `"   "`。
        run_git(
            &fixture.repo_path,
            &["config", "--local", "--unset-all", "gpg.program"],
        );
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &old_gpg.to_string_lossy(),
            ],
        );
        run_git(
            &fixture.repo_path,
            &["config", "--local", "--add", "gpg.program", "   \t  "],
        );

        assert_eq!(
            check_remote_gpg(&runner, cancel.clone()).await,
            Ok(GnuPgVersion {
                major: 2,
                minor: 4,
                patch: 6,
            })
        );

        // 3. `gpg.program` 后跟空 `gpg.openpgp.program`：与真实 Git 同槽覆盖一致，清空并回退默认 `gpg`。
        run_git(
            &fixture.repo_path,
            &["config", "--local", "--unset-all", "gpg.program"],
        );
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &old_gpg.to_string_lossy(),
            ],
        );
        run_git(
            &fixture.repo_path,
            &["config", "--local", "gpg.openpgp.program", ""],
        );

        assert_eq!(
            check_remote_gpg(&runner, cancel).await,
            Ok(GnuPgVersion {
                major: 2,
                minor: 4,
                patch: 6,
            })
        );

        ssh_runtime.close_all().await;
    }

    #[tokio::test]
    async fn resolve_local_gpg_never_falls_back_to_cwd() {
        // 子进程模式：直接在隔离子进程中将当前工作目录指向含 `./gpg` 的临时目录并执行探测。
        if std::env::var_os("SPOOKY_VERIFY_CWD_NO_FALLBACK").is_some() {
            let empty_dir = std::env::var("SPOOKY_EMPTY_SEARCH_DIR").expect("empty search dir");
            let cancel = CancelToken::new();
            let resolved = resolve_local_gpg(Some("gpg"), &[empty_dir], &cancel).await;

            assert_eq!(
                resolved,
                LocalGpgAvailability::InvalidConfiguredProgram {
                    program: "gpg".to_owned(),
                },
                "bare command name must never fall back to current working directory"
            );

            let bare_version = gnu_pg_version("gpg", &cancel).await;

            assert_eq!(
                bare_version, None,
                "gnu_pg_version must never resolve bare command name from current working directory"
            );

            return;
        }

        let dir = TempDirGuard::new("spooky-gpg-cwd-hijack");
        let cwd_dir = dir.path.join("cwd");
        let empty_dir = dir.path.join("empty");
        std::fs::create_dir_all(&cwd_dir).expect("create cwd dir");
        std::fs::create_dir_all(&empty_dir).expect("create empty dir");

        write_executable(
            &cwd_dir.join("gpg"),
            "#!/bin/sh\necho 'gpg (GnuPG) 2.4.5'\n",
        );

        let current_exe = std::env::current_exe().expect("current test binary");
        let output = Command::new(current_exe)
            .current_dir(&cwd_dir)
            .env("PATH", ".")
            .env("SPOOKY_VERIFY_CWD_NO_FALLBACK", "1")
            .env("SPOOKY_EMPTY_SEARCH_DIR", &empty_dir)
            .args([
                "--exact",
                "working_copy::gpg_tests::unix_integration_tests::resolve_local_gpg_never_falls_back_to_cwd",
                "--nocapture",
            ])
            .output()
            .expect("spawn cwd check child test");

        assert!(
            output.status.success(),
            "child CWD fallback check failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn remote_import_marks_trust_failed_stage_on_ownertrust_error() {
        let fixture = FakeRemoteRepoFixture::new("spooky-remote-gpg-trust-stage");
        let cancel = CancelToken::new();
        let state_dir = fixture.root.path.join("state");
        std::fs::create_dir_all(&state_dir).expect("create state dir");

        let fingerprint = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        let remote_gpg = fixture.root.path.join("remote-gpg");
        let remote_script = format!(
            r#"#!/usr/bin/perl
use strict;
use warnings;

my $fpr = '{fpr}';

if (@ARGV == 1 && $ARGV[0] eq '--version') {{
    print "gpg (GnuPG) 2.4.6\n";
    exit 0;
}}

if (grep {{ $_ eq '--import' }} @ARGV) {{
    binmode STDIN;
    local $/;
    my $in = <STDIN>;
    exit 0;
}}

if (grep {{ $_ eq '--list-secret-keys' }} @ARGV) {{
    print "sec:-:4096:1:ABCDEF0123456789:1700000000:::-:::scSC:::+:::rsa4096:::0:\n";
    print "fpr:::::::::$fpr:\n";
    exit 0;
}}

if (grep {{ $_ eq '--import-ownertrust' }} @ARGV) {{
    print STDERR "trustdb locked\n";
    exit 3;
}}

exit 1;
"#,
            fpr = fingerprint,
        );
        write_executable(&remote_gpg, &remote_script);

        let (ssh_runtime, runner) = fixture.open_remote_runner().await;
        run_git(
            &fixture.repo_path,
            &[
                "config",
                "--local",
                "gpg.program",
                &remote_gpg.to_string_lossy(),
            ],
        );

        let payload = encode_remote_import_payload(
            &SecretBytes::new(Vec::new()),
            &SecretBytes::new(b"\x00SECRET-KEY-DATA\xff".to_vec()),
        )
        .expect("encode payload");

        let remote_conn = runner.remote().expect("remote connection");
        let raw_err = remote_conn
            .import_remote_gpg_key(
                &fixture.repo_path.to_string_lossy(),
                fingerprint,
                payload,
                cancel,
            )
            .await
            .expect_err("ownertrust failure should return CommandFailed");

        match raw_err {
            SshOperationError::CommandFailed(res) => {
                let stdout_text = String::from_utf8_lossy(&res.stdout);
                assert!(
                    stdout_text.contains("SPOOKY_GPG_STAGE=TRUST_FAILED"),
                    "expected SPOOKY_GPG_STAGE=TRUST_FAILED in stdout, got: {stdout_text:?}"
                );
            }

            other => panic!("expected CommandFailed, got {other:?}"),
        }

        ssh_runtime.close_all().await;
    }

    /// 创建用于零 `sleep` 确定性进程同步的命名管道。
    fn create_fifo(path: &Path) {
        let status = Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo failed for {}", path.display());
    }

    /// 写出在 `--version` 执行时先写就绪管道、再在阻塞管道上挂起的模拟 `gpg` 脚本。
    fn write_blocking_version_gpg(path: &Path, ready_fifo: &Path, hold_fifo: &Path) {
        let script = format!(
            "#!/bin/sh\nset -eu\nif [ \"${{1:-}}\" = \"--version\" ]; then\n    printf 'ready\\n' > '{}'\n    exec /bin/cat '{}'\nfi\nexit 0\n",
            ready_fifo.display(),
            hold_fifo.display(),
        );
        write_executable(path, &script);
    }

    /// 创建一组隔离的就绪 / 阻塞命名管道与对应的模拟 `gpg` 脚本，返回脚本路径与就绪管道路径。
    fn prepare_blocking_gpg(fifo_dir: &Path, binary_path: &Path, stem: &str) -> (PathBuf, PathBuf) {
        let ready_fifo = fifo_dir.join(format!("ready-{stem}.fifo"));
        let hold_fifo = fifo_dir.join(format!("hold-{stem}.fifo"));
        create_fifo(&ready_fifo);
        create_fifo(&hold_fifo);
        write_blocking_version_gpg(binary_path, &ready_fifo, &hold_fifo);

        (binary_path.to_path_buf(), ready_fifo)
    }

    #[tokio::test]
    async fn resolve_local_gpg_and_create_return_cancelled_on_midflight_cancel() {
        let dir = TempDirGuard::new("spooky-gpg-cancel");

        // 1. 显式配置有效 `gpg.program` 在 `gnu_pg_version` 执行中途被取消：
        //    直接调用 `resolve_local_gpg` 须精确返回 `NotFound`（非 `InvalidConfiguredProgram`），
        //    `create_local_gpg_key` 须返回 `GpgKeyError::Cancelled`。
        let (resolve_configured_bin, resolve_configured_ready) = prepare_blocking_gpg(
            &dir.path,
            &dir.path.join("blocking-resolve-configured-gpg"),
            "resolve-configured",
        );

        let resolve_configured_reader = tokio::task::spawn_blocking(move || {
            std::fs::read_to_string(resolve_configured_ready)
                .expect("wait for direct resolve configured gpg ready signal")
        });

        let cancel_resolve_configured = CancelToken::new();
        let resolve_configured_str = resolve_configured_bin.to_string_lossy().into_owned();

        let resolve_configured_task = tokio::spawn({
            let cancel = cancel_resolve_configured.clone();
            let program = resolve_configured_str.clone();
            async move { resolve_local_gpg(Some(&program), &[], &cancel).await }
        });

        assert_eq!(
            resolve_configured_reader
                .await
                .expect("join direct resolve configured reader"),
            "ready\n"
        );
        cancel_resolve_configured.cancel();

        let resolved_configured = resolve_configured_task
            .await
            .expect("join direct resolve configured task");
        assert_eq!(resolved_configured, LocalGpgAvailability::NotFound);

        let (create_configured_bin, create_configured_ready) = prepare_blocking_gpg(
            &dir.path,
            &dir.path.join("blocking-create-configured-gpg"),
            "create-configured",
        );

        let create_configured_reader = tokio::task::spawn_blocking(move || {
            std::fs::read_to_string(create_configured_ready)
                .expect("wait for create configured gpg ready signal")
        });

        let cancel_create_configured = CancelToken::new();
        let create_configured_str = create_configured_bin.to_string_lossy().into_owned();

        let create_configured_task = tokio::spawn({
            let cancel = cancel_create_configured.clone();
            let program = create_configured_str.clone();
            async move {
                create_local_gpg_key(
                    CreateGpgKeyRequest {
                        name: "Alice".to_owned(),
                        email: "alice@example.com".to_owned(),
                        passphrase: SecretBytes::new(Vec::new()),
                        algorithm: GpgKeyAlgorithm::Ed25519,
                        expiration: GpgKeyExpiration::Never,
                    },
                    Some(&program),
                    &[],
                    &cancel,
                )
                .await
            }
        });

        assert_eq!(
            create_configured_reader
                .await
                .expect("join create configured reader"),
            "ready\n"
        );
        cancel_create_configured.cancel();

        let configured_err = create_configured_task
            .await
            .expect("join configured create task")
            .expect_err("midflight cancel must fail with Cancelled");
        assert_eq!(configured_err, GpgKeyError::Cancelled);

        // 2. 自动搜索 `[outdated_dir, blocking_dir, third_valid_dir]` 中途被取消：
        //    直接调用 `resolve_local_gpg` 须返回 `NotFound`（非 `Outdated`）且绝不探测 `third_valid_dir`，
        //    `create_local_gpg_key` 须返回 `GpgKeyError::Cancelled` 且同样不探测 `third_valid_dir`。
        let outdated_dir = dir.path.join("outdated");
        let resolve_blocking_dir = dir.path.join("resolve-blocking");
        let create_blocking_dir = dir.path.join("create-blocking");
        let third_valid_dir = dir.path.join("third-valid");
        let third_probe_marker = dir.path.join("third-valid-probed");

        for sub_dir in [
            &outdated_dir,
            &resolve_blocking_dir,
            &create_blocking_dir,
            &third_valid_dir,
        ] {
            std::fs::create_dir_all(sub_dir).expect("create search dir");
        }

        write_executable(
            &outdated_dir.join("gpg"),
            "#!/bin/sh\necho 'gpg (GnuPG) 2.0.30'\n",
        );

        let third_script = format!(
            "#!/bin/sh\nprintf 'probed\\n' > '{}'\necho 'gpg (GnuPG) 2.4.5'\n",
            third_probe_marker.display(),
        );
        write_executable(&third_valid_dir.join("gpg"), &third_script);

        let (_, resolve_search_ready) = prepare_blocking_gpg(
            &dir.path,
            &resolve_blocking_dir.join("gpg2"),
            "resolve-search",
        );

        let resolve_search_reader = tokio::task::spawn_blocking(move || {
            std::fs::read_to_string(resolve_search_ready)
                .expect("wait for direct resolve search gpg2 ready signal")
        });

        let cancel_resolve_search = CancelToken::new();
        let resolve_search_paths = vec![
            outdated_dir.to_string_lossy().into_owned(),
            resolve_blocking_dir.to_string_lossy().into_owned(),
            third_valid_dir.to_string_lossy().into_owned(),
        ];

        let resolve_search_task = tokio::spawn({
            let cancel = cancel_resolve_search.clone();
            let paths = resolve_search_paths.clone();
            async move { resolve_local_gpg(None, &paths, &cancel).await }
        });

        assert_eq!(
            resolve_search_reader
                .await
                .expect("join direct resolve search reader"),
            "ready\n"
        );
        cancel_resolve_search.cancel();

        let resolved_search = resolve_search_task
            .await
            .expect("join direct resolve search task");
        assert_eq!(resolved_search, LocalGpgAvailability::NotFound);
        assert!(
            !third_probe_marker.exists(),
            "cancelled resolve_local_gpg must not probe third_valid_dir"
        );

        let (_, create_search_ready) = prepare_blocking_gpg(
            &dir.path,
            &create_blocking_dir.join("gpg2"),
            "create-search",
        );

        let create_search_reader = tokio::task::spawn_blocking(move || {
            std::fs::read_to_string(create_search_ready)
                .expect("wait for create search gpg2 ready signal")
        });

        let cancel_create_search = CancelToken::new();
        let create_search_paths = vec![
            outdated_dir.to_string_lossy().into_owned(),
            create_blocking_dir.to_string_lossy().into_owned(),
            third_valid_dir.to_string_lossy().into_owned(),
        ];

        let create_search_task = tokio::spawn({
            let cancel = cancel_create_search.clone();
            let paths = create_search_paths.clone();
            async move {
                create_local_gpg_key(
                    CreateGpgKeyRequest {
                        name: "Alice".to_owned(),
                        email: "alice@example.com".to_owned(),
                        passphrase: SecretBytes::new(Vec::new()),
                        algorithm: GpgKeyAlgorithm::Ed25519,
                        expiration: GpgKeyExpiration::Never,
                    },
                    None,
                    &paths,
                    &cancel,
                )
                .await
            }
        });

        assert_eq!(
            create_search_reader
                .await
                .expect("join create search ready reader"),
            "ready\n"
        );
        cancel_create_search.cancel();

        let search_err = create_search_task
            .await
            .expect("join search create task")
            .expect_err("midflight search cancel must fail with Cancelled");
        assert_eq!(search_err, GpgKeyError::Cancelled);
        assert!(
            !third_probe_marker.exists(),
            "cancelled create_local_gpg_key must not probe third_valid_dir"
        );
    }
}
