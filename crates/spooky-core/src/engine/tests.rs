//! `crates/spooky-core/src/engine` 单元测试套件。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc};

use crate::foundation::sha256_hex;
use crate::git::GitRuntime;
use crate::history::MergeDiffMode;
use crate::hosting::{
    DeviceFlowSleeper, HostingAuthentication, HostingError, HostingInstance, HostingRuntime,
    HostingService, HostingUser, HttpRequest, HttpResponse, HttpTransport, OAuthToken,
};
use crate::navigation::LocationKind;
use crate::references::comparison::ReferenceDivergence;
use crate::references::metadata::BranchMetadata;
use crate::references::snapshot::{BranchCondition, ReferenceSnapshot, RepositoryReference};
use crate::references::worktrees::Worktree;
use crate::runtime::{self, CancelToken};
use crate::ssh::{SshRuntime, WrapperBundle};
use crate::stash::StashEntry;
use crate::submodules::{
    Submodule, SubmoduleProblem, SubmoduleSettings, SubmoduleState, SubmoduleSummary,
};
use crate::sync::{SubmodulePushMode, SyncStep};

use super::activity::{
    ActivityArchive, ActivityBaselineArchive, ActivityChangeCounts, ActivityEngine, ActivityEntry,
    ActivityInventory, ActivityKind, ActivityRecord, ActivityStatus, ActivityTarget,
    branches_inventory, parse_transfer_progress, remotes_inventory, stashes_inventory,
    submodules_inventory,
};
use super::bookmarks::{Bookmark, BookmarkEngine, BookmarkWorktreesEngine, WorktreeReader};
use super::credentials::{
    AccountGitCredentialsEngine, PullRequestAssociation, PullRequestAssociations,
    PullRequestServices, PullRequestTarget,
};
use super::host_aliases::HostAliasRecordsEngine;
use super::hosting_accounts::{
    HostingAccount, HostingAccountAuthService, HostingAccountSaveError, HostingAccountsEngine,
    OAuthRenewer, decode_oauth_token, parse_gitlab_instance, project_path_for_remote,
    remote_web_url,
};
use super::ports::{
    CoreEngineEvent, EngineEventBus, InMemoryPersistence, InMemorySecretStore, PersistencePort,
    SecretStoreError, SecretStorePort,
};
use super::profiles::{UserProfile, UserProfileDuplicate, UserProfilesEngine};
use super::settings::{
    EngineSettings, EngineSettingsKey, EngineSettingsStore, ServerConfirmationKind,
};
use super::storage::{BranchArchivingEngine, RemoteFetchTimesEngine};
use super::themes::{FontStyle, PaletteColor, TextTheme, ThemeEngine, ThemeStoreError};
use super::toolbar::{CustomToolbarButton, CustomToolbarButtonEngine};
use super::wire::{
    APPLE_REFERENCE_EPOCH_UNIX_SECS, EngineRepositoryLocation, LocalPathEquivalence,
    WINDOWS_ERROR_LOCK_VIOLATION, WINDOWS_ERROR_SHARING_VIOLATION, atomic_write_file,
    base64_decode, base64_encode, generate_uuid_v4_upper, is_valid_uuid, natural_cmp,
    normalize_uuid_upper, normalize_windows_path, retry_transient_rename_with, serde_apple_date,
    serde_opt_apple_date, windows_path_equivalence_key,
};
use super::{CoreEngine, CoreEngineOptions};

/// 自动清理的临时测试目录守卫。
struct TempDir {
    /// 目录路径。
    path: PathBuf,
}

impl TempDir {
    /// 在系统临时目录下创建唯一子目录。
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", generate_uuid_v4_upper()));
        fs::create_dir_all(&path).expect("failed to create temp test directory");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct DateCarrier {
    #[serde(with = "serde_apple_date")]
    required: f64,

    #[serde(default, with = "serde_opt_apple_date")]
    optional: Option<f64>,
}

#[test]
fn wire_apple_date_uuid_base64_and_natural_cmp() {
    let carrier = DateCarrier {
        required: APPLE_REFERENCE_EPOCH_UNIX_SECS + 1234.5,
        optional: Some(APPLE_REFERENCE_EPOCH_UNIX_SECS - 50.0),
    };
    let json = serde_json::to_string(&carrier).expect("serialize date carrier");
    assert!(json.contains("1234.5"));
    assert!(json.contains("-50"));

    let decoded: DateCarrier = serde_json::from_str(&json).expect("deserialize date carrier");
    assert_eq!(decoded, carrier);

    let none_carrier = DateCarrier {
        required: APPLE_REFERENCE_EPOCH_UNIX_SECS,
        optional: None,
    };
    let none_json = serde_json::to_string(&none_carrier).expect("serialize none date");
    let none_decoded: DateCarrier =
        serde_json::from_str(&none_json).expect("deserialize none date");
    assert_eq!(none_decoded, none_carrier);

    let uuid = generate_uuid_v4_upper();
    assert!(is_valid_uuid(&uuid));
    assert_eq!(uuid, uuid.to_ascii_uppercase());
    assert_eq!(normalize_uuid_upper(&uuid.to_ascii_lowercase()), Some(uuid));
    assert!(!is_valid_uuid("not-a-uuid"));

    let payload = b"hello spooky\x00\xff";
    let encoded = base64_encode(payload);
    assert_eq!(encoded, "aGVsbG8gc3Bvb2t5AP8=");
    assert_eq!(base64_decode(&encoded).expect("decode base64"), payload);
    assert!(base64_decode("abc").is_err());

    assert_eq!(natural_cmp("File 2", "File 10"), std::cmp::Ordering::Less);
    assert_eq!(natural_cmp("file 2", "FILE 10"), std::cmp::Ordering::Less);
    assert_eq!(natural_cmp("07", "007"), std::cmp::Ordering::Less);
    assert_eq!(natural_cmp("Alpha", "alpha"), std::cmp::Ordering::Less);
}

#[test]
fn wire_repository_location_formats_and_equality() {
    let win_local = EngineRepositoryLocation::local(r"C:\Project\Repo");
    let remote = EngineRepositoryLocation::remote("company", r"/srv/Repo\name");

    for loc in [&win_local, &remote] {
        let encoded = serde_json::to_string(loc).expect("serialize location");
        let parsed: EngineRepositoryLocation =
            serde_json::from_str(&encoded).expect("deserialize structured location");
        assert_eq!(&parsed, loc);
    }

    // 兼容 Swift 合成枚举格式与旧版显示路径字符串。
    let legacy_enum: EngineRepositoryLocation =
        serde_json::from_str(r#"{"remote":{"host":"c","path":"/repo"}}"#)
            .expect("decode swift enum location");
    assert_eq!(legacy_enum, EngineRepositoryLocation::remote("c", "/repo"));

    let legacy_local_enum: EngineRepositoryLocation =
        serde_json::from_str(r#"{"local":{"path":"/tmp/demo"}}"#)
            .expect("decode swift local enum location");
    assert_eq!(
        legacy_local_enum,
        EngineRepositoryLocation::local("/tmp/demo")
    );

    let legacy_str: EngineRepositoryLocation =
        serde_json::from_str(r#""company:/repo""#).expect("decode legacy string location");
    assert_eq!(
        legacy_str,
        EngineRepositoryLocation::remote("company", "/repo")
    );

    // Windows 盘符与 legacy_posix 规则验证。
    assert_eq!(
        EngineRepositoryLocation::parse_display_path(r"C:\Project\Repo", None, false),
        Some(win_local.clone())
    );
    assert_eq!(
        EngineRepositoryLocation::parse_display_path("C:/Project/Repo", None, false),
        Some(EngineRepositoryLocation::local("C:/Project/Repo"))
    );
    assert_eq!(
        EngineRepositoryLocation::parse_display_path("c:/repo", None, true),
        Some(EngineRepositoryLocation::remote("c", "/repo"))
    );
    assert_eq!(
        EngineRepositoryLocation::parse_display_path("c:/repo", Some(LocationKind::Local), true),
        Some(EngineRepositoryLocation::local("c:/repo"))
    );

    assert_eq!(win_local.leaf_name(), "Repo");
    assert_eq!(
        EngineRepositoryLocation::local(r"\\server\share\App\").leaf_name(),
        "App"
    );
    assert_eq!(
        EngineRepositoryLocation::local(r"\\?\UNC\server\share\Demo").leaf_name(),
        "Demo"
    );
    assert_eq!(remote.name(), r"company:Repo\name");

    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let hash_default = |loc: &EngineRepositoryLocation| -> u64 {
        let mut hasher = DefaultHasher::new();
        loc.hash(&mut hasher);
        hasher.finish()
    };

    // NFC 规范等价与散列一致性、远端 UTF-8 字节隔离。
    let composed = EngineRepositoryLocation::local("/srv/caf\u{e9}");
    let decomposed = EngineRepositoryLocation::local("/srv/cafe\u{301}");
    assert_eq!(composed, decomposed);
    assert_eq!(hash_default(&composed), hash_default(&decomposed));

    let mut set = std::collections::HashSet::new();
    set.insert(composed.clone());
    assert!(set.contains(&decomposed));
    assert!(!composed.matches(&decomposed, LocalPathEquivalence::Utf8));

    // 含反斜杠的 POSIX 路径保持区分大小写，不按 Windows 路径折叠。
    let posix_backslash_upper = EngineRepositoryLocation::local(r"/tmp/Work\Repo");
    let posix_backslash_lower = EngineRepositoryLocation::local(r"/tmp/work\repo");
    assert_ne!(posix_backslash_upper, posix_backslash_lower);

    // Windows 路径形态在默认判等与散列上跨平台按大小写不敏感与斜杠归一收敛。
    let win_backslash = EngineRepositoryLocation::local(r"C:\Work\Repo");
    let win_forward = EngineRepositoryLocation::local("c:/work/repo/");
    let win_verbatim = EngineRepositoryLocation::local(r"\\?\C:\WORK\REPO\");
    assert_eq!(win_backslash, win_forward);
    assert_eq!(win_backslash, win_verbatim);
    assert_eq!(hash_default(&win_backslash), hash_default(&win_forward));
    assert_eq!(hash_default(&win_backslash), hash_default(&win_verbatim));

    let win_unc_a = EngineRepositoryLocation::local(r"\\Server\Share\Repo\");
    let win_unc_b = EngineRepositoryLocation::local("//server/share/repo");
    assert_eq!(win_unc_a, win_unc_b);
    assert_eq!(hash_default(&win_unc_a), hash_default(&win_unc_b));

    let win_relative_backslash_a = EngineRepositoryLocation::local(r"\Work\Repo");
    let win_relative_backslash_b = EngineRepositoryLocation::local(r"\work\repo\");
    assert_eq!(win_relative_backslash_a, win_relative_backslash_b);
    assert_eq!(
        hash_default(&win_relative_backslash_a),
        hash_default(&win_relative_backslash_b)
    );

    // Windows 路径形态按 NTFS 语义区分 NFC 与 NFD，同规范形态下的大小写变体等价且散列一致。
    let win_nfc = EngineRepositoryLocation::local("C:\\Users\\Caf\u{00e9}\\Repo");
    let win_nfc_upper = EngineRepositoryLocation::local("c:/users/CAF\u{00c9}/repo/");
    let win_nfd_mixed = EngineRepositoryLocation::local("c:/users/CAFE\u{0301}/repo/");
    let win_nfd_same_case = EngineRepositoryLocation::local("C:\\Users\\Cafe\u{0301}\\Repo");
    assert_eq!(win_nfc, win_nfc_upper);
    assert_eq!(hash_default(&win_nfc), hash_default(&win_nfc_upper));
    assert_ne!(win_nfc, win_nfd_mixed);
    assert_ne!(win_nfc, win_nfd_same_case);

    // 跨路径形态不相等。
    assert_ne!(
        win_backslash,
        EngineRepositoryLocation::local("/c:/work/repo")
    );

    // 校验 `for_repository_path` 按路径形态分派等价规则。
    assert_eq!(
        LocalPathEquivalence::for_repository_path("/srv/caf\u{e9}"),
        LocalPathEquivalence::CanonicalUnicode
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path(r"/tmp/Work\Repo"),
        LocalPathEquivalence::CanonicalUnicode
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path(r"C:\Work\Repo"),
        LocalPathEquivalence::CaseInsensitive
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path("c:/work/repo/"),
        LocalPathEquivalence::CaseInsensitive
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path(r"\\server\share\repo"),
        LocalPathEquivalence::CaseInsensitive
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path("//server/share/repo"),
        LocalPathEquivalence::CaseInsensitive
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path(r"\\?\C:\Work\Repo"),
        LocalPathEquivalence::CaseInsensitive
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path("//?/C:/Work/Repo"),
        LocalPathEquivalence::CaseInsensitive
    );
    assert_eq!(
        LocalPathEquivalence::for_repository_path(r"\Work\Repo"),
        LocalPathEquivalence::CaseInsensitive
    );

    assert!(EngineRepositoryLocation::local("C:/Repo").matches(
        &EngineRepositoryLocation::local("c:/repo"),
        LocalPathEquivalence::CaseInsensitive
    ));
    assert!(!EngineRepositoryLocation::remote("b", "/Repo").matches(
        &EngineRepositoryLocation::remote("b", "/repo"),
        LocalPathEquivalence::CaseInsensitive
    ));
}

#[test]
fn wire_windows_path_equivalence_and_hash_consistency() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;

    let hash_case_insensitive = |loc: &EngineRepositoryLocation| -> u64 {
        let mut hasher = DefaultHasher::new();
        loc.hash_with(LocalPathEquivalence::CaseInsensitive, &mut hasher);
        hasher.finish()
    };

    // 盘符路径大小写、正反斜杠、重复分隔符、尾随斜杠与 `\\?\` 前缀全部收敛。
    assert_eq!(normalize_windows_path("c:/foo/bar/"), r"C:\foo\bar");
    assert_eq!(normalize_windows_path("c:/"), r"C:\");
    assert_eq!(normalize_windows_path(r"\\?\C:\Foo\Bar\"), r"C:\Foo\Bar");
    assert_eq!(
        normalize_windows_path(r"\\Server\Share\Dir\"),
        r"\\Server\Share\Dir"
    );
    assert_eq!(
        normalize_windows_path("//server/share/dir"),
        r"\\server\share\dir"
    );
    assert_eq!(
        normalize_windows_path(r"\\?\UNC\Server\Share\"),
        r"\\Server\Share"
    );

    let slash_repo = EngineRepositoryLocation::local("c:/Users/Dev//Repo/");
    let backslash_repo = EngineRepositoryLocation::local(r"C:\users\dev\repo");
    let verbatim_repo = EngineRepositoryLocation::local(r"\\?\C:\USERS\DEV\REPO\");

    assert!(slash_repo.matches(&backslash_repo, LocalPathEquivalence::CaseInsensitive));
    assert!(slash_repo.matches(&verbatim_repo, LocalPathEquivalence::CaseInsensitive));
    assert_eq!(
        hash_case_insensitive(&slash_repo),
        hash_case_insensitive(&backslash_repo)
    );
    assert_eq!(
        hash_case_insensitive(&slash_repo),
        hash_case_insensitive(&verbatim_repo)
    );

    // UNC 路径与 `\\?\UNC\` 等价且哈希一致，同时保留共享根。
    let unc_a = EngineRepositoryLocation::local(r"\\Server\Share\Dir\");
    let unc_b = EngineRepositoryLocation::local("//server/share/dir");
    let unc_c = EngineRepositoryLocation::local(r"\\?\UNC\SERVER\Share\DIR/");
    assert!(unc_a.matches(&unc_b, LocalPathEquivalence::CaseInsensitive));
    assert!(unc_a.matches(&unc_c, LocalPathEquivalence::CaseInsensitive));
    assert_eq!(hash_case_insensitive(&unc_a), hash_case_insensitive(&unc_b));
    assert_eq!(hash_case_insensitive(&unc_a), hash_case_insensitive(&unc_c));
    assert_eq!(
        windows_path_equivalence_key(r"\\Server\Share\"),
        r"\\server\share"
    );

    // NTFS 区分 NFC 与 NFD，同规范化形式下的大小写变体等价且散列值一致。
    let nfc_repo = EngineRepositoryLocation::local(r"C:\Users\Café\Repo");
    let nfc_upper_repo = EngineRepositoryLocation::local("c:/users/CAFÉ/repo/");
    let nfd_repo = EngineRepositoryLocation::local("c:/users/CAFE\u{0301}/repo/");
    assert!(nfc_repo.matches(&nfc_upper_repo, LocalPathEquivalence::CaseInsensitive));
    assert_eq!(
        hash_case_insensitive(&nfc_repo),
        hash_case_insensitive(&nfc_upper_repo)
    );
    assert!(!nfc_repo.matches(&nfd_repo, LocalPathEquivalence::CaseInsensitive));

    // 校验宿主默认规则常量。
    #[cfg(windows)]
    assert_eq!(
        LocalPathEquivalence::host_default(),
        LocalPathEquivalence::CaseInsensitive
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        LocalPathEquivalence::host_default(),
        LocalPathEquivalence::CanonicalUnicode
    );
    #[cfg(all(not(windows), not(target_os = "macos")))]
    assert_eq!(
        LocalPathEquivalence::host_default(),
        LocalPathEquivalence::Utf8
    );
}

#[test]
fn wire_windows_path_equivalence_is_idempotent_resolves_dots_and_matches_ntfs_case_semantics() {
    // 1. 严格幂等性与规范形态验证。
    let idempotence_cases = [
        (r"\\?\//?/C:/repo", r"c:\repo"),
        (r"//server/share/repo/", r"\\server\share\repo"),
        (
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo\",
            r"\\?\volume{12345678-1234-1234-1234-123456789abc}\repo",
        ),
        (r"//server", r"\\server"),
        (r"\\server", r"\\server"),
    ];

    for (raw, expected) in idempotence_cases {
        let once = windows_path_equivalence_key(raw);
        assert_eq!(once, expected, "unexpected key for: {raw}");

        let twice = windows_path_equivalence_key(&once);
        assert_eq!(twice, once, "key must be idempotent for: {raw}");
    }

    // 2. 盘符根、UNC 共享根、卷 GUID 根与相对路径的词法 `.` / `..` 消解。
    assert_eq!(
        windows_path_equivalence_key(r"C:\Users\Alice\Projects\.."),
        windows_path_equivalence_key(r"C:\Users\Alice")
    );
    assert_eq!(windows_path_equivalence_key(r"C:\a\..\..\b"), r"c:\b");
    assert_eq!(
        windows_path_equivalence_key(r"\\server\share\a\..\.."),
        r"\\server\share"
    );
    assert_eq!(
        windows_path_equivalence_key(
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Repo\..\.."
        ),
        r"\\?\volume{12345678-1234-1234-1234-123456789abc}\"
    );
    assert_eq!(windows_path_equivalence_key(r"../a/./b/.."), r"..\a");

    // 3. 对齐 NTFS 语义：不折叠 NFC 与 NFD，且单字符大小写折叠消除希腊字母词尾 `ς` 偏差。
    let nfc = windows_path_equivalence_key(r"C:\Users\Café\Repo");
    let nfd = windows_path_equivalence_key("C:\\Users\\Cafe\u{0301}\\Repo");
    assert_ne!(nfc, nfd);

    assert_eq!(
        windows_path_equivalence_key(r"C:\Users\Café\Repo"),
        windows_path_equivalence_key("c:/users/CAFÉ/repo/")
    );
    assert_eq!(
        windows_path_equivalence_key("C:\\Users\\Cafe\u{0301}\\Repo"),
        windows_path_equivalence_key("c:/users/CAFE\u{0301}/repo/")
    );

    let greek_upper = windows_path_equivalence_key(r"C:\ΟΣ");
    let greek_final = windows_path_equivalence_key(r"C:\ος");
    let greek_medial = windows_path_equivalence_key(r"C:\οσ");
    assert_eq!(greek_upper, greek_medial);
    assert_eq!(greek_final, greek_medial);
    assert_eq!(windows_path_equivalence_key(&greek_upper), greek_upper);
}

#[test]
fn wire_transient_windows_rename_retry_is_bounded_and_preserves_errors() {
    // 前两次返回共享冲突与锁冲突，第三次成功：仅退避两次。
    let mut attempts = 0usize;
    let mut delays = Vec::new();
    let recovered = retry_transient_rename_with(
        || {
            attempts += 1;

            match attempts {
                1 => Err(std::io::Error::from_raw_os_error(
                    WINDOWS_ERROR_SHARING_VIOLATION,
                )),
                2 => Err(std::io::Error::from_raw_os_error(
                    WINDOWS_ERROR_LOCK_VIOLATION,
                )),
                _ => Ok(()),
            }
        },
        |ms| delays.push(ms),
    );
    assert!(recovered.is_ok());
    assert_eq!(attempts, 3);
    assert_eq!(delays, vec![5, 8]);

    // 持续冲突达到上限后停止重试，原样返回底层错误。
    let mut exhausted_attempts = 0usize;
    let mut exhausted_delays = Vec::new();
    let exhausted = retry_transient_rename_with(
        || {
            exhausted_attempts += 1;
            Err(std::io::Error::from_raw_os_error(
                WINDOWS_ERROR_SHARING_VIOLATION,
            ))
        },
        |ms| exhausted_delays.push(ms),
    )
    .expect_err("exhausted retries should return error");
    assert_eq!(exhausted_attempts, 5);
    assert_eq!(exhausted_delays, vec![5, 8, 12, 15]);
    assert_eq!(
        exhausted.raw_os_error(),
        Some(WINDOWS_ERROR_SHARING_VIOLATION)
    );

    // 非共享冲突错误立即失败，不执行任何退避重试。
    let mut non_retryable_attempts = 0usize;
    let mut non_retryable_delays = Vec::new();
    let immediate = retry_transient_rename_with(
        || {
            non_retryable_attempts += 1;
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "access denied",
            ))
        },
        |ms| non_retryable_delays.push(ms),
    )
    .expect_err("non-retryable error should fail immediately");
    assert_eq!(non_retryable_attempts, 1);
    assert!(non_retryable_delays.is_empty());
    assert_eq!(immediate.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn wire_atomic_write_respects_create_new() {
    let dir = TempDir::new("spooky-atomic");
    let target = dir.path.join("nested").join("sample.json");

    atomic_write_file(&target, b"first", true).expect("initial create_new write succeeds");
    assert_eq!(fs::read(&target).expect("read back"), b"first");

    let err = atomic_write_file(&target, b"second", true).expect_err("create_new must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&target).expect("unchanged content"), b"first");

    atomic_write_file(&target, b"overwritten", false).expect("overwrite succeeds");
    assert_eq!(fs::read(&target).expect("read overwritten"), b"overwritten");
}

#[test]
fn ports_persistence_secrets_and_reentrant_event_bus() {
    let persistence = InMemoryPersistence::default();
    persistence.set_bool("b", true);
    persistence.set_integer("i", 42);
    persistence.set_double("d", 3.5);
    persistence.set_string("s", "hello".to_owned());
    persistence.set_string_array("sa", vec!["a".to_owned(), "b".to_owned()]);
    persistence.set_data("raw", vec![1, 2, 3]);
    persistence.set_date("dt", 1000.0);
    persistence.set_string_pairs("sp", vec![vec!["K".to_owned(), "V".to_owned()]]);

    let mut str_dict = HashMap::new();
    str_dict.insert("k".to_owned(), "v".to_owned());
    persistence.set_string_dictionary("sd", str_dict.clone());

    let mut int_dict = HashMap::new();
    int_dict.insert("k".to_owned(), 7);
    persistence.set_integer_dictionary("id", int_dict.clone());

    let mut dbl_dict = HashMap::new();
    dbl_dict.insert("k".to_owned(), 2.25);
    persistence.set_double_dictionary("dd", dbl_dict.clone());

    let mut nested_dbl = HashMap::new();
    nested_dbl.insert("outer".to_owned(), dbl_dict.clone());
    persistence.set_nested_double_dictionary("ndd", nested_dbl.clone());

    let mut nested_str = HashMap::new();
    nested_str.insert("outer".to_owned(), str_dict.clone());
    persistence.set_nested_string_dictionary("nsd", nested_str.clone());

    assert_eq!(persistence.bool("b"), Some(true));
    assert_eq!(persistence.integer("i"), Some(42));
    // double() 兼容读取已存的 integer 值。
    assert_eq!(persistence.double("i"), Some(42.0));
    assert_eq!(persistence.double("d"), Some(3.5));
    assert_eq!(persistence.string("s").as_deref(), Some("hello"));
    assert_eq!(persistence.string_array("sa").map(|v| v.len()), Some(2));
    assert_eq!(persistence.data("raw"), Some(vec![1, 2, 3]));
    assert_eq!(persistence.date("dt"), Some(1000.0));
    assert_eq!(persistence.string_pairs("sp").map(|v| v.len()), Some(1));
    assert_eq!(persistence.string_dictionary("sd"), Some(str_dict));
    assert_eq!(persistence.integer_dictionary("id"), Some(int_dict));
    assert_eq!(persistence.double_dictionary("dd"), Some(dbl_dict));
    assert_eq!(
        persistence.nested_double_dictionary("ndd"),
        Some(nested_dbl)
    );
    assert_eq!(
        persistence.nested_string_dictionary("nsd"),
        Some(nested_str)
    );

    persistence.remove_object("b");
    assert_eq!(persistence.bool("b"), None);

    let secrets = InMemorySecretStore::new();
    secrets
        .set_password("tok-1", "svc-a", "alice")
        .expect("set secret");
    assert_eq!(secrets.password("svc-a", "alice").as_deref(), Some("tok-1"));
    secrets.move_items("svc-a", "svc-b");
    assert_eq!(secrets.password("svc-a", "alice"), None);
    assert_eq!(secrets.password("svc-b", "alice").as_deref(), Some("tok-1"));
    secrets.remove_password("svc-b", "alice");
    assert_eq!(secrets.password("svc-b", "alice"), None);

    // 验证事件总线在回调内重入订阅与退订不会发生锁死。
    let bus = Arc::new(EngineEventBus::new());
    let hits = Arc::new(AtomicUsize::new(0));
    let bus_for_cb = Arc::clone(&bus);
    let hits_for_cb = Arc::clone(&hits);
    let sub_id_slot = Arc::new(Mutex::new(0u64));
    let sub_id_for_cb = Arc::clone(&sub_id_slot);

    let id = bus.subscribe(Arc::new(move |_event| {
        hits_for_cb.fetch_add(1, AtomicOrdering::SeqCst);
        let current_id = *sub_id_for_cb.lock().expect("slot lock");
        bus_for_cb.unsubscribe(current_id);
        let _extra = bus_for_cb.subscribe(Arc::new(|_| {}));
    }));
    *sub_id_slot.lock().expect("slot lock") = id;

    bus.emit(CoreEngineEvent::ThemesChanged);
    bus.emit(CoreEngineEvent::ThemesChanged);
    assert_eq!(hits.load(AtomicOrdering::SeqCst), 1);

    bus.close();
    assert_eq!(bus.subscribe(Arc::new(|_| {})), 0);
}

#[test]
fn settings_store_defaults_fallbacks_and_deduplicated_events() {
    let persistence = Arc::new(InMemoryPersistence::default());
    let bus = Arc::new(EngineEventBus::new());
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_sink = Arc::clone(&events);
    bus.subscribe(Arc::new(move |event| {
        events_sink.lock().expect("events lock").push(event);
    }));

    // 写入越界值，验证白名单回退与 !alwaysCreateCommit 时 commit 强制为 true。
    persistence.set_integer(EngineSettingsKey::HISTORY_PAGE_SIZE, 999);
    persistence.set_integer(EngineSettingsKey::DIFF_CONTEXT_LINES, 999);
    persistence.set_integer(EngineSettingsKey::AUTO_FETCH_INTERVAL, 123);
    persistence.set_integer(EngineSettingsKey::STALE_BRANCH_INTERVAL, 99);
    persistence.set_bool(EngineSettingsKey::MERGE_ALWAYS_CREATE_COMMIT, false);
    persistence.set_bool(EngineSettingsKey::MERGE_AUTO_COMMIT, false);
    persistence.set_bool(EngineSettingsKey::PUSH_RECURSE_SUBMODULES, true);
    persistence.set_string(EngineSettingsKey::PUSH_SUBMODULE_MODE, "invalid".to_owned());

    let store = EngineSettingsStore::new(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Some(bus),
    );
    let initial = store.current();

    assert_eq!(
        initial.history_page_size,
        EngineSettings::DEFAULT_HISTORY_PAGE_SIZE
    );
    assert_eq!(initial.diff_options.context_lines, 7);
    assert_eq!(
        initial.auto_fetch_interval,
        EngineSettings::DEFAULT_AUTO_FETCH_INTERVAL
    );
    assert_eq!(
        initial.stale_branch_months,
        EngineSettings::DEFAULT_STALE_BRANCH_MONTHS
    );
    assert!(initial.merge_options.commit);
    assert_eq!(
        initial.push_options.submodules,
        Some(SubmodulePushMode::OnDemand)
    );
    assert_eq!(initial.default_merge_diff_mode, MergeDiffMode::FirstParent);
    assert!(initial.is_confirmation_enabled(ServerConfirmationKind::DeletePermanently));

    // 写入同样回退为默认值的无效数值不应发出重复事件。
    store.set_auto_fetch_interval(777);
    assert!(events.lock().expect("events lock").is_empty());

    // 写入有效变更时发出事件。
    let updated = store.set_auto_fetch_interval(300);
    assert_eq!(updated.auto_fetch_interval, 300);
    let updated = store.set_confirmation(ServerConfirmationKind::DeletePermanently, false);
    assert!(!updated.is_confirmation_enabled(ServerConfirmationKind::DeletePermanently));
    assert_eq!(events.lock().expect("events lock").len(), 2);
}

#[test]
fn bookmark_engine_migration_moves_cycle_guard_and_open_rules() {
    let persistence = Arc::new(InMemoryPersistence::default());
    let loc_remote = EngineRepositoryLocation::remote("spooky-test", "/srv/应用 app");
    let loc_local = EngineRepositoryLocation::local("/tmp/repo");

    let legacy_bytes = serde_json::to_vec(&vec![loc_remote.clone(), loc_local.clone()])
        .expect("serialize legacy locations");
    persistence.set_data("recentRepositories", legacy_bytes);

    let bus = Arc::new(EngineEventBus::new());
    let engine = BookmarkEngine::new(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Some(bus),
    );

    assert_eq!(
        engine
            .repositories()
            .into_iter()
            .filter_map(|b| b.location)
            .collect::<Vec<_>>(),
        vec![loc_remote.clone(), loc_local.clone()]
    );
    assert_eq!(
        engine
            .repositories()
            .iter()
            .map(Bookmark::display_name)
            .collect::<Vec<_>>(),
        vec!["spooky-test:应用 app", "repo"]
    );
    assert!(persistence.data("recentRepositories").is_none());
    assert!(persistence.data(BookmarkEngine::KEY).is_some());

    // 文件夹、移动错位修正与循环防护。
    let folder_id = engine
        .add_folder("Work", None, None)
        .expect("add Work folder")
        .id;
    let nested_id = engine
        .add_folder("Nested", Some(&folder_id), None)
        .expect("add Nested folder")
        .id;
    assert!(!engine.can_move(std::slice::from_ref(&folder_id), Some(&folder_id)));
    assert!(!engine.can_move(std::slice::from_ref(&folder_id), Some(&nested_id)));

    let repo_a = engine
        .add(EngineRepositoryLocation::local("/tmp/alpha"), None, None)
        .expect("add alpha")
        .id;
    let repo_b = engine
        .add(EngineRepositoryLocation::local("/tmp/beta"), None, None)
        .expect("add beta")
        .id;
    let root_ids: Vec<String> = engine.items().into_iter().map(|b| b.id).collect();
    let repo_a_index = root_ids
        .iter()
        .position(|id| id == &repo_a)
        .expect("repo_a index");

    // 把前面的 repo_a 移动到末尾，验证扣减移走偏移后仍在正确位置且不会越界。
    let _ = engine.move_bookmarks(std::slice::from_ref(&repo_a), None, Some(root_ids.len()));
    let moved_ids: Vec<String> = engine.items().into_iter().map(|b| b.id).collect();
    assert_eq!(moved_ids.last(), Some(&repo_a));
    assert!(moved_ids.iter().position(|id| id == &repo_b) < Some(moved_ids.len() - 1));
    let _ = repo_a_index;

    // 失效与目录不存在标记。
    engine.mark_missing(&loc_local, true);
    assert!(engine.is_missing(&loc_local));
    assert!(engine.is_directory_gone(&loc_local));

    let snap_missing = engine.snapshot();
    assert_eq!(snap_missing.items, engine.items());
    assert_eq!(snap_missing.missing, vec![loc_local.clone()]);
    assert_eq!(snap_missing.directory_gone, vec![loc_local.clone()]);

    let _ = engine.record_opened(
        loc_local.clone(),
        Some(APPLE_REFERENCE_EPOCH_UNIX_SECS + 500.0),
    );
    assert!(!engine.is_missing(&loc_local));
    assert!(!engine.is_directory_gone(&loc_local));
    assert_eq!(engine.recently_opened().len(), 1);

    engine.clear_recently_opened(Some(APPLE_REFERENCE_EPOCH_UNIX_SECS + 600.0));
    assert!(engine.recently_opened().is_empty());

    let snap_cleared = engine.snapshot();
    assert_eq!(
        snap_cleared.recents_cleared,
        Some(APPLE_REFERENCE_EPOCH_UNIX_SECS + 600.0)
    );
    assert!(snap_cleared.missing.is_empty());
    assert!(snap_cleared.directory_gone.is_empty());

    // 打开自动加入规则。
    let unknown_main = EngineRepositoryLocation::local("/tmp/wt-main");
    let unknown_linked = EngineRepositoryLocation::local("/tmp/wt-linked");
    let worktrees = vec![
        Worktree {
            path: "/tmp/wt-main".to_owned(),
            head: None,
            branch: Some("refs/heads/main".to_owned()),
            is_main: true,
            is_current: false,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
        Worktree {
            path: "/tmp/wt-linked".to_owned(),
            head: None,
            branch: Some("refs/heads/feat".to_owned()),
            is_main: false,
            is_current: true,
            is_bare: false,
            lock_reason: None,
            prunable_reason: None,
        },
    ];
    assert!(!engine.should_add_on_open(&unknown_linked, &unknown_linked, false, Some(&worktrees)));
    assert!(engine.should_add_on_open(&unknown_linked, &unknown_linked, true, Some(&worktrees)));
    assert!(engine.should_add_on_open(&unknown_main, &unknown_main, false, None));
}

/// 可用信号同步控制阻塞/取消的测试工作树读取器（严禁 sleep）。
struct ControlledWorktreeReader {
    /// 每次调用递增计数器。
    calls: AtomicUsize,

    /// 收到请求时发送通知通道。
    started_tx: mpsc::UnboundedSender<(EngineRepositoryLocation, CancelToken)>,

    /// 阻塞指定位置的释放信号。
    gate: Arc<Notify>,

    /// 是否等待门控信号。
    should_wait: bool,
}

impl WorktreeReader for ControlledWorktreeReader {
    fn list_worktrees(
        &self,
        location: EngineRepositoryLocation,
        allows_interaction: bool,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Worktree>, String>> + Send>> {
        assert!(!allows_interaction);
        self.calls.fetch_add(1, AtomicOrdering::SeqCst);
        let _ = self.started_tx.send((location.clone(), cancel.clone()));
        let gate = Arc::clone(&self.gate);
        let wait = self.should_wait;

        Box::pin(async move {
            if wait {
                tokio::select! {
                    _ = cancel.cancelled() => return Err("cancelled".to_owned()),
                    _ = gate.notified() => {}
                }
            }

            Ok(vec![
                Worktree {
                    path: location.path().to_owned(),
                    head: None,
                    branch: Some("refs/heads/main".to_owned()),
                    is_main: true,
                    is_current: true,
                    is_bare: false,
                    lock_reason: None,
                    prunable_reason: None,
                },
                Worktree {
                    path: "/tmp/wt-10".to_owned(),
                    head: None,
                    branch: Some("refs/heads/ten".to_owned()),
                    is_main: false,
                    is_current: false,
                    is_bare: false,
                    lock_reason: None,
                    prunable_reason: None,
                },
                Worktree {
                    path: "/tmp/wt-2".to_owned(),
                    head: None,
                    branch: Some("refs/heads/two".to_owned()),
                    is_main: false,
                    is_current: false,
                    is_bare: false,
                    lock_reason: None,
                    prunable_reason: None,
                },
                Worktree {
                    path: "/tmp/bare.git".to_owned(),
                    head: None,
                    branch: None,
                    is_main: false,
                    is_current: false,
                    is_bare: true,
                    lock_reason: None,
                    prunable_reason: None,
                },
            ])
        })
    }
}

#[test]
fn bookmark_worktrees_expansion_dedup_and_reset_cancellation() {
    runtime::runtime().block_on(async {
        let persistence = Arc::new(InMemoryPersistence::default());
        let bus = Arc::new(EngineEventBus::new());
        let (started_tx, mut started_rx) = mpsc::unbounded_channel();
        let (finished_tx, mut finished_rx) = mpsc::unbounded_channel();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        bus.subscribe(Arc::new(move |event| {
            let _ = event_tx.send(event);
        }));

        let gate = Arc::new(Notify::new());
        let reader = Arc::new(ControlledWorktreeReader {
            calls: AtomicUsize::new(0),
            started_tx,
            gate: Arc::clone(&gate),
            should_wait: true,
        });

        let worktrees = BookmarkWorktreesEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&reader) as Arc<dyn WorktreeReader>,
            Some(Arc::clone(&bus)),
            Some(Arc::new(move |loc| {
                let _ = finished_tx.send(loc);
            })),
        );

        // 展开态持久化与未变更去重。
        let bid = generate_uuid_v4_upper();
        assert!(!worktrees.is_expanded(&bid));
        worktrees.set_expanded(&bid, true);
        assert!(worktrees.is_expanded(&bid));
        worktrees.set_expanded(&bid, true);
        assert_eq!(
            event_rx.recv().await,
            Some(CoreEngineEvent::WorktreeExpansionChanged)
        );
        assert!(event_rx.try_recv().is_err());

        // 并发重复加载同一仓库应被去重。
        let repo = EngineRepositoryLocation::remote("srv", "/srv/repo");
        worktrees.load(vec![repo.clone(), repo.clone()]);
        let (_started_loc, token) = started_rx.recv().await.expect("task started");
        assert_eq!(reader.calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(worktrees.in_flight_count(), 1);

        // reset() 立即取消进行中的读取并清空 lists，但仍会触发 on_finish 归还连接。
        worktrees.reset();
        assert!(token.is_cancelled());
        assert_eq!(worktrees.in_flight_count(), 0);
        let finished_loc = finished_rx.recv().await.expect("on_finish after cancel");
        assert_eq!(finished_loc, repo);
        assert!(worktrees.list_for(&repo).is_none());

        // 正常完成读取：过滤 is_current 与 is_bare 并按目录名自然排序。
        let (done_tx, mut done_rx) = mpsc::unbounded_channel();
        let (fast_started_tx, _fast_rx) = mpsc::unbounded_channel();
        let fast_reader = Arc::new(ControlledWorktreeReader {
            calls: AtomicUsize::new(0),
            started_tx: fast_started_tx,
            gate: Arc::new(Notify::new()),
            should_wait: false,
        });
        let fast_bus = Arc::new(EngineEventBus::new());
        let (fast_evt_tx, mut fast_evt_rx) = mpsc::unbounded_channel();
        fast_bus.subscribe(Arc::new(move |evt| {
            let _ = fast_evt_tx.send(evt);
        }));

        let fast_engine = BookmarkWorktreesEngine::new(
            persistence as Arc<dyn PersistencePort>,
            fast_reader,
            Some(fast_bus),
            Some(Arc::new(move |loc| {
                let _ = done_tx.send(loc);
            })),
        );
        fast_engine.load(vec![repo.clone()]);
        assert_eq!(done_rx.recv().await, Some(repo.clone()));
        assert_eq!(
            fast_evt_rx.recv().await,
            Some(CoreEngineEvent::WorktreesUpdated {
                location: repo.clone()
            })
        );
        let others = fast_engine.list_for(&repo).expect("worktrees cached");
        let names: Vec<&str> = others
            .iter()
            .map(|w| w.path.rsplit('/').next().unwrap_or(""))
            .collect();
        assert_eq!(names, vec!["wt-2", "wt-10"]);
    });
}

#[test]
fn user_profiles_duplicate_validation_and_persistence() {
    let persistence = Arc::new(InMemoryPersistence::default());
    let bus = Arc::new(EngineEventBus::new());
    let engine = UserProfilesEngine::new(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Some(bus),
    );

    let p1 = engine
        .save(UserProfile::new(
            "  Work  ",
            "Alice",
            "alice@example.com",
            Some("KEY1".to_owned()),
        ))
        .expect("save p1")
        .profile;
    assert_eq!(p1.title, "Work");

    // 标题裁剪后重名。
    let dup_title = UserProfile::new("Work ", "Bob", "bob@example.com", None);
    assert_eq!(
        engine.duplicate_of(&dup_title),
        Some(UserProfileDuplicate::Title)
    );
    assert_eq!(
        engine.save(dup_title),
        Err(super::profiles::UserProfileError::DuplicateTitle)
    );

    // 姓名与邮箱相同但标题不同报 Identity 重复。
    let dup_id = UserProfile::new("Personal", "Alice", "alice@example.com", None);
    assert_eq!(
        engine.duplicate_of(&dup_id),
        Some(UserProfileDuplicate::Identity)
    );
    assert_eq!(
        engine.save(dup_id),
        Err(super::profiles::UserProfileError::DuplicateIdentity)
    );

    // 编辑自身不与自己冲突。
    let mut edited = p1.clone();
    edited.signing_key = None;
    let saved_edit = engine.save(edited).expect("edit self succeeds").profile;
    assert_eq!(saved_edit.signing_key, None);
    assert_eq!(engine.profiles().len(), 1);

    // 重新加载与删除。
    let reloaded = UserProfilesEngine::new(persistence as Arc<dyn PersistencePort>, None);
    assert_eq!(reloaded.profiles(), vec![saved_edit.clone()]);
    let _ = reloaded.delete(&saved_edit.id);
    assert!(reloaded.profiles().is_empty());
}

#[test]
fn theme_engine_legacy_retirement_conflicts_duplicate_and_fallbacks() {
    let temp = TempDir::new("spooky-themes");
    let themes_dir = temp.path.join("Themes");
    fs::create_dir_all(&themes_dir).expect("create themes dir");

    // PaletteColor 算法核对。
    let color = PaletteColor::new("#333333", 0.8);
    assert!(color.is_valid());
    assert!(color.is_dark());
    assert_eq!(color.offset(0.2), PaletteColor::new("#666666", 0.8));

    // 写入未修改的旧 Default（应被退役删除）与修改过的旧 Default (Dark)（应保留并自动选中）。
    let legacy = TextTheme::legacy_defaults();
    let legacy_day = legacy["light"][0].clone();
    let mut legacy_night = legacy["dark"][1].clone();
    legacy_night.id = generate_uuid_v4_upper();
    legacy_night
        .colors
        .insert("keyword".to_owned(), PaletteColor::new("#123456", 1.0));

    atomic_write_file(
        &themes_dir.join(TextTheme::file_name(&legacy_day.name)),
        &legacy_day.encoded().expect("encode legacy day"),
        false,
    )
    .expect("write legacy day");
    atomic_write_file(
        &themes_dir.join(TextTheme::file_name(&legacy_night.name)),
        &legacy_night.encoded().expect("encode legacy night"),
        false,
    )
    .expect("write legacy night");

    let persistence = Arc::new(InMemoryPersistence::default());
    let engine = ThemeEngine::new(
        themes_dir.clone(),
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Vec::new(),
        None,
        None,
    );
    engine.select(&legacy_day.id, false);
    engine
        .install_default_themes()
        .expect("install default themes");

    assert!(!themes_dir.join("Default.spookytheme").exists());
    assert!(themes_dir.join("Default (Dark).spookytheme").exists());

    // 浅色回退到 GitHub Light Default；深色自动选中保留的 Default (Dark)。
    let builtin = TextTheme::builtin();
    assert_eq!(engine.current(false), builtin[0]);
    assert_eq!(engine.current(true).id, legacy_night.id);
    assert!(!engine.is_preset(&engine.current(true)));

    // 预设 missing `modified` 时，displayed 仅内存补齐而文件保持原样；duplicate 会固化进新文件。
    let mut light_preset = engine
        .themes()
        .into_iter()
        .find(|t| t.name == "GitHub Light Default")
        .expect("light preset installed");
    light_preset.colors.remove("modified");
    let light_path = engine
        .file_path(&light_preset.id)
        .expect("light preset path");
    atomic_write_file(
        &light_path,
        &light_preset.encoded().expect("encode without modified"),
        false,
    )
    .expect("overwrite without modified");
    engine.reload();

    let shown = engine.current(false);
    assert!(shown.colors.contains_key("modified"));
    let on_disk_preset = TextTheme::decode_standard(&fs::read(&light_path).expect("read disk"))
        .expect("decode disk");
    assert!(!on_disk_preset.colors.contains_key("modified"));

    let copied = engine
        .duplicate(&light_preset.id, false)
        .expect("duplicate succeeds")
        .expect("copy created");
    assert!(copied.colors.contains_key("modified"));
    assert_eq!(copied.name, "GitHub Light Default Copy");
    assert!(!engine.is_preset(&copied));

    // 外部放入同名同 ID 文件时 reload 重写为独立名称与新 UUID。
    let conflict = copied.clone();
    atomic_write_file(
        &themes_dir.join("External Copy.spookytheme"),
        &conflict.encoded().expect("encode conflict"),
        false,
    )
    .expect("write external conflict");
    engine.reload();

    let all = engine.themes();
    let copy_two = all
        .iter()
        .find(|t| t.name == "GitHub Light Default Copy Copy")
        .expect("conflict renamed");
    assert_ne!(copy_two.id, copied.id);

    // 坏文件回退与导入冲突测试。
    let ember = engine.create("Ember", true).expect("create ember");
    let ember_path = engine.file_path(&ember.id).expect("ember path");
    fs::write(&ember_path, b"{").expect("corrupt ember");
    engine.reload();
    assert_eq!(engine.invalid_files(), vec![ember_path.clone()]);
    assert_eq!(engine.current(true), builtin[1]);

    // 导入覆盖同名坏文件。
    let import_src = temp.path.join("ImportSource.spookytheme");
    let mut import_theme = builtin[0].clone();
    import_theme.id = generate_uuid_v4_upper();
    import_theme.name = "Ember".to_owned();
    fs::write(&import_src, import_theme.encoded().expect("encode import"))
        .expect("write import src");

    let exists_err = engine
        .import_theme(&import_src, false)
        .expect_err("must report FileExists");
    assert_eq!(exists_err, ThemeStoreError::FileExists(ember_path));

    let imported = engine
        .import_theme(&import_src, true)
        .expect("replacing succeeds");
    assert_eq!(imported.name, "Ember");
    assert!(engine.invalid_files().is_empty());

    // 大小写改名与删除清理外观选择。
    engine
        .rename(&imported.id, "ember")
        .expect("case-only rename");
    assert_eq!(
        engine
            .themes()
            .into_iter()
            .find(|t| t.id == imported.id)
            .map(|t| t.name),
        Some("ember".to_owned())
    );
    engine.select(&imported.id, false);
    engine.delete(&imported.id).expect("delete theme");
    assert_eq!(engine.light_theme_id(), None);
}

#[test]
fn toolbar_buttons_crud_and_events() {
    let persistence = Arc::new(InMemoryPersistence::default());
    let bus = Arc::new(EngineEventBus::new());
    let count = Arc::new(AtomicUsize::new(0));
    let count_cb = Arc::clone(&count);
    bus.subscribe(Arc::new(move |evt| {
        if evt == CoreEngineEvent::ToolbarButtonsChanged {
            count_cb.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }));

    let engine = CustomToolbarButtonEngine::new(
        Arc::clone(&persistence) as Arc<dyn PersistencePort>,
        Some(bus),
    );
    let mut btn = CustomToolbarButton::default_new("Open Terminal", "open -a Terminal .");
    assert_eq!(btn.symbol, CustomToolbarButton::DEFAULT_SYMBOL);
    let _ = engine.save(btn.clone());
    assert_eq!(engine.button(&btn.id), Some(btn.clone()));

    btn.name = "Terminal".to_owned();
    let _ = engine.save(btn.clone());
    assert_eq!(engine.buttons(), vec![btn.clone()]);

    let _ = engine.remove(&btn.id);
    assert!(engine.buttons().is_empty());
    assert_eq!(count.load(AtomicOrdering::SeqCst), 3);
}

#[test]
fn activity_archive_inventories_progress_and_engine() {
    let temp = TempDir::new("spooky-activity");
    let archive_dir = temp.path.join("Activity");
    let baseline_dir = temp.path.join("Baselines");

    // 1. 旧版 ActivityRecord 与状态反序列化兼容、operation 存在时不写出 legacyTitle。
    let started = APPLE_REFERENCE_EPOCH_UNIX_SECS + 1000.0;
    let legacy_json = format!(
        r#"{{
          "id": "11111111-1111-4111-8111-111111111111",
          "kind": "remote",
          "repository": {{"remote": {{"host": "spooky-test", "path": "/srv/repo"}}}},
          "title": "Legacy Fetch Title",
          "started": {},
          "state": "activity.finished",
          "stdout": "aGVsbG8=",
          "stderr": ""
        }}"#,
        started - APPLE_REFERENCE_EPOCH_UNIX_SECS
    );
    let legacy_record: ActivityRecord =
        serde_json::from_str(&legacy_json).expect("decode legacy activity record");
    assert_eq!(legacy_record.operation, None);
    assert_eq!(
        legacy_record.legacy_title.as_deref(),
        Some("Legacy Fetch Title")
    );
    assert_eq!(legacy_record.status, ActivityStatus::Finished);
    assert_eq!(legacy_record.stdout, b"hello");

    let step_status: ActivityStatus =
        serde_json::from_str(r#""sync.step.push""#).expect("decode legacy sync step");
    assert_eq!(step_status, ActivityStatus::SyncStep(SyncStep::Push));
    assert_eq!(
        serde_json::to_string(&step_status).expect("encode sync step"),
        r#""syncStep.push""#
    );

    let modern_record = ActivityRecord {
        id: generate_uuid_v4_upper(),
        kind: ActivityKind::Remote,
        target: Some(ActivityTarget::push(
            Some("origin".to_owned()),
            Some("refs/heads/main".to_owned()),
        )),
        repository: EngineRepositoryLocation::local("/tmp/demo"),
        operation: Some(serde_json::json!({"sync": "push"})),
        legacy_title: Some("Should Not Persist".to_owned()),
        started,
        status: ActivityStatus::Cancelled,
        stdout: b"out\n".to_vec(),
        stderr: b"err\n".to_vec(),
    };
    let modern_json = serde_json::to_string(&modern_record).expect("encode modern record");
    assert!(!modern_json.contains("Should Not Persist"));
    let decoded_modern: ActivityRecord =
        serde_json::from_str(&modern_json).expect("decode modern record");
    assert_eq!(decoded_modern.legacy_title, None);
    assert_eq!(decoded_modern.status, ActivityStatus::Cancelled);

    // 2. Archive 7 天过期删除与降序恢复。
    let archive = ActivityArchive::new(archive_dir.clone());
    let mut old_record = modern_record.clone();
    old_record.id = generate_uuid_v4_upper();
    old_record.started = 100.0;
    archive.save(&old_record);
    archive.save(&modern_record);
    fs::write(archive_dir.join("broken.json"), b"{").expect("write broken json");

    let loaded = archive.load(started - 10.0);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, modern_record.id);
    assert!(!archive.file_path(&old_record.id).exists());

    // 3. Fingerprint 与四类清单摘要核对。
    let fp = ActivityInventory::fingerprint(&[Some("abc"), None, Some("def")]);
    assert_eq!(fp, sha256_hex(&[b"\x01abc\x00\x00\x01def\x00"]));

    let snapshot = ReferenceSnapshot {
        references: vec![
            RepositoryReference {
                id: "refs/heads/main".to_owned(),
                object_id: "a".repeat(40),
                object_type: "commit".to_owned(),
                upstream: Some("refs/remotes/origin/main".to_owned()),
                upstream_remote: Some("origin".to_owned()),
                upstream_branch: Some("refs/heads/main".to_owned()),
                symbolic_target: None,
                timestamp: None,
                message: None,
            },
            RepositoryReference {
                id: "refs/remotes/origin/main".to_owned(),
                object_id: "a".repeat(40),
                object_type: "commit".to_owned(),
                upstream: None,
                upstream_remote: None,
                upstream_branch: None,
                symbolic_target: None,
                timestamp: None,
                message: None,
            },
        ],
        remotes: vec!["origin".to_owned()],
        metadata: HashMap::new(),
        remote_settings_digests: HashMap::from([("origin".to_owned(), "digest-1".to_owned())]),
    };
    let mut div = HashMap::new();
    div.insert(
        "refs/heads/main".to_owned(),
        ReferenceDivergence {
            ahead: 2,
            behind: 1,
        },
    );
    let branches = branches_inventory(&snapshot, &div);
    assert_eq!(
        branches["refs/heads/main"],
        ActivityInventory::fingerprint(&[
            Some(&"a".repeat(40)),
            Some("refs/remotes/origin/main"),
            Some("2"),
            Some("1")
        ])
    );
    let remotes = remotes_inventory(&snapshot);
    assert!(remotes.contains_key("origin"));

    let stashes = stashes_inventory(&[StashEntry {
        index: 0,
        id: "b".repeat(40),
        parents: vec!["a".repeat(40)],
        date_unix: 100,
        subject: "wip".to_owned(),
    }]);
    assert_eq!(
        stashes[&"b".repeat(40)],
        ActivityInventory::fingerprint(&[Some("0")])
    );

    let submodules = submodules_inventory(
        &[Submodule {
            name: "sub".to_owned(),
            path: "vendor/sub".to_owned(),
            shared: Some(SubmoduleSettings::default()),
            local: None,
            pointer: Some("c".repeat(40)),
            checked_out: Some("c".repeat(40)),
            state: SubmoduleState::Clean,
            problem: Some(SubmoduleProblem::MissingPointer),
            needs_synchronizing: false,
        }],
        &HashMap::from([(
            "vendor/sub".to_owned(),
            SubmoduleSummary {
                changes: 1,
                ahead: 0,
                behind: 2,
            },
        )]),
    );
    assert!(submodules.contains_key("vendor/sub"));

    // 4. BaselineArchive 与身份防碰撞。
    let repo = EngineRepositoryLocation::local("/tmp/demo");
    let baseline_archive = ActivityBaselineArchive::new(baseline_dir.clone());
    baseline_archive.save(
        &HashMap::from([(ActivityInventory::Stashes, stashes.clone())]),
        &repo,
    );
    assert_eq!(
        baseline_archive
            .load(&repo)
            .get(&ActivityInventory::Stashes),
        Some(&stashes)
    );

    // 5. 传输进度解析。
    let mut percents = HashMap::new();
    let p1 = parse_transfer_progress(
        false,
        &mut percents,
        "remote: Compressing objects:  60% (3/5)\n",
    );
    assert_eq!(p1, Some(0.15));
    let p2 = parse_transfer_progress(
        true,
        &mut HashMap::from([("Compressing objects".to_owned(), 100)]),
        "Writing objects: 100%\n",
    );
    assert!((p2.expect("progress") - (200.0 / 300.0)).abs() < 1e-9);

    // 6. ActivityEngine repository_limit = 100 淘汰与增减计数。
    let engine = ActivityEngine::new(Some(archive_dir), Some(baseline_dir), None);
    let running_repo = ActivityEntry::new(
        ActivityKind::Repository,
        Some(repo.clone()),
        None,
        None,
        started,
    );
    let running_id = running_repo.id.clone();
    engine.insert(running_repo);

    for idx in 0..105 {
        let mut entry = ActivityEntry::new(
            ActivityKind::Repository,
            Some(repo.clone()),
            None,
            None,
            started + idx as f64,
        );
        entry.status = ActivityStatus::Finished;
        engine.insert(entry);
    }

    let items = engine.items();
    assert_eq!(items.len(), ActivityEngine::REPOSITORY_LIMIT);
    assert!(items.iter().any(|item| item.id == running_id));

    let first_counts = engine.changes(
        &repo,
        ActivityInventory::Branches,
        HashMap::from([
            ("refs/heads/main".to_owned(), "h1".to_owned()),
            ("refs/heads/dev".to_owned(), "h2".to_owned()),
        ]),
    );
    assert_eq!(
        first_counts,
        ActivityChangeCounts {
            updated: 0,
            added: 2,
            deleted: 0
        }
    );

    let second_counts = engine.changes(
        &repo,
        ActivityInventory::Branches,
        HashMap::from([
            ("refs/heads/main".to_owned(), "h1-updated".to_owned()),
            ("refs/heads/feat".to_owned(), "h3".to_owned()),
        ]),
    );
    assert_eq!(
        second_counts,
        ActivityChangeCounts {
            updated: 1,
            added: 1,
            deleted: 1
        }
    );
}

#[test]
fn core_engine_container_wires_all_engines_and_closes_cleanly() {
    let temp = TempDir::new("spooky-core-engine");
    let persistence = Arc::new(InMemoryPersistence::new(
        temp.path.join("support"),
        temp.path.join("caches"),
    ));
    let secrets = Arc::new(InMemorySecretStore::new());
    let reader = Arc::new(ControlledWorktreeReader {
        calls: AtomicUsize::new(0),
        started_tx: mpsc::unbounded_channel().0,
        gate: Arc::new(Notify::new()),
        should_wait: false,
    });

    let support_dir = temp.path.join("support");
    let engine =
        CoreEngine::with_options(persistence, secrets, reader, CoreEngineOptions::default());

    // 默认未显式指定目录时保持纯内存模式，不向 support/Activity 或 support/Baselines 写盘。
    assert!(engine.activities.archive_directory().is_none());
    assert!(engine.activities.baseline_directory().is_none());

    let repo = EngineRepositoryLocation::local("/tmp/demo");
    let entry = ActivityEntry::new(
        ActivityKind::Remote,
        Some(repo.clone()),
        None,
        Some(ActivityTarget::fetch(Some("origin".to_owned()))),
        1_700_000_000.0,
    );
    let entry_id = entry.id.clone();
    engine.activities.insert(entry);
    engine
        .activities
        .finish(&entry_id, ActivityStatus::Finished, Some(1_700_000_001.0));
    let _ = engine.activities.changes(
        &repo,
        ActivityInventory::Branches,
        HashMap::from([("refs/heads/main".to_owned(), "abc".to_owned())]),
    );

    assert!(!support_dir.join("Activity").exists());
    assert!(!support_dir.join("Baselines").exists());

    // 显式配置目录后，后续 finish 与 changes 正常写入磁盘并可恢复。
    let custom_activity_dir = temp.path.join("custom-activity");
    let custom_baseline_dir = temp.path.join("custom-baselines");
    engine
        .activities
        .set_archive_directory(Some(custom_activity_dir.clone()));
    engine
        .activities
        .set_baseline_directory(Some(custom_baseline_dir.clone()));

    let disk_entry = ActivityEntry::new(
        ActivityKind::Remote,
        Some(repo.clone()),
        None,
        Some(ActivityTarget::fetch(Some("origin".to_owned()))),
        1_700_000_010.0,
    );
    let disk_entry_id = disk_entry.id.clone();
    engine.activities.insert(disk_entry);
    engine.activities.finish(
        &disk_entry_id,
        ActivityStatus::Finished,
        Some(1_700_000_011.0),
    );
    let _ = engine.activities.changes(
        &repo,
        ActivityInventory::Branches,
        HashMap::from([("refs/heads/main".to_owned(), "def".to_owned())]),
    );

    assert!(
        custom_activity_dir
            .join(format!("{disk_entry_id}.json"))
            .exists()
    );
    assert!(
        ActivityBaselineArchive::new(custom_baseline_dir)
            .load(&repo)
            .contains_key(&ActivityInventory::Branches)
    );

    engine.settings.set_fetches_on_enter(false);
    assert!(!engine.settings.current().fetches_on_enter);

    engine
        .themes
        .install_default_themes()
        .expect("install defaults");
    assert_eq!(engine.themes.current(false).name, "GitHub Light Default");

    engine.close();
}

#[allow(dead_code)]
fn _assert_theme_font_style_helper() {
    let theme = TextTheme::new(
        "id",
        "name",
        "Menlo",
        12.0,
        BTreeMap::new(),
        BTreeMap::from([("keyword".to_owned(), FontStyle::new(true, false))]),
    );
    assert!(theme.font_style("keyword").bold);
    assert_eq!(theme.font_style("missing"), FontStyle::REGULAR);
}

/// 可控失败的内存安全凭据存储桩，用于验证写入失败时账号列表不发生变更。
struct FailingSecretStore {
    /// 底层内存凭据存储。
    inner: InMemorySecretStore,

    /// 非空时 `set_password` 直接返回该错误。
    failure: Mutex<Option<SecretStoreError>>,
}

impl FailingSecretStore {
    /// 构造默认不报错的存储桩。
    fn new() -> Self {
        Self {
            inner: InMemorySecretStore::new(),
            failure: Mutex::new(None),
        }
    }

    /// 设置后续写操作应返回的错误。
    fn set_failure(&self, error: Option<SecretStoreError>) {
        *self.failure.lock().expect("failure lock") = error;
    }
}

impl SecretStorePort for FailingSecretStore {
    fn password(&self, service: &str, account: &str) -> Option<String> {
        self.inner.password(service, account)
    }

    fn set_password(
        &self,
        password: &str,
        service: &str,
        account: &str,
    ) -> Result<(), SecretStoreError> {
        if let Some(error) = *self.failure.lock().expect("failure lock") {
            return Err(error);
        }

        self.inner.set_password(password, service, account)
    }

    fn remove_password(&self, service: &str, account: &str) {
        self.inner.remove_password(service, account);
    }

    fn move_items(&self, source_service: &str, destination_service: &str) {
        self.inner.move_items(source_service, destination_service);
    }
}

/// 可用门控通道精确同步控制的 OAuth 续期器桩（零定时等待）。
struct ControlledRenewer {
    /// 每次发起续期时发送 `(instance, refresh_token)`。
    started_tx: mpsc::UnboundedSender<(HostingInstance, String)>,

    /// 测试端放行信号。
    release: CancelToken,

    /// 是否在返回前等待 `release` 信号。
    wait_for_release: Mutex<bool>,

    /// 下一次续期应当返回的结果。
    next_result: Mutex<Result<OAuthToken, HostingError>>,
}

impl ControlledRenewer {
    /// 创建可控续期器桩。
    fn new(
        started_tx: mpsc::UnboundedSender<(HostingInstance, String)>,
        release: CancelToken,
        wait_for_release: bool,
        initial_result: Result<OAuthToken, HostingError>,
    ) -> Self {
        Self {
            started_tx,
            release,
            wait_for_release: Mutex::new(wait_for_release),
            next_result: Mutex::new(initial_result),
        }
    }

    /// 切换后续续期返回的结果。
    fn set_result(&self, result: Result<OAuthToken, HostingError>) {
        *self.next_result.lock().expect("next_result lock") = result;
    }
}

impl OAuthRenewer for ControlledRenewer {
    fn renew(
        &self,
        instance: HostingInstance,
        refresh_token: String,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>> {
        let _ = self.started_tx.send((instance, refresh_token));
        let should_wait = *self.wait_for_release.lock().expect("wait lock");
        let release = self.release.clone();
        let outcome = self.next_result.lock().expect("next_result lock").clone();

        Box::pin(async move {
            if should_wait {
                tokio::select! {
                    biased;

                    () = cancel.cancelled() => return Err(HostingError::Cancelled),
                    () = release.cancelled() => {}
                }
            }

            outcome
        })
    }
}

/// 模拟 HTTP 请求处理器类型别名。
type StubHttpHandler =
    Box<dyn Fn(&HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync>;

/// 拦截托管 HTTP 请求并记录 `Authorization` 头与响应内容的模拟传输实现。
struct StubHostingTransport {
    /// 记录到的 `Authorization` 请求头序列。
    auth_headers: Mutex<Vec<String>>,

    /// 按请求路径匹配或固定返回的应答处理器。
    handler: StubHttpHandler,
}

impl StubHostingTransport {
    /// 构造模拟 HTTP 传输。
    fn new(
        handler: impl Fn(&HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            auth_headers: Mutex::new(Vec::new()),
            handler: Box::new(handler),
        }
    }

    /// 读取已记录的 `Authorization` 请求头列表。
    fn authorizations(&self) -> Vec<String> {
        self.auth_headers.lock().expect("auth headers lock").clone()
    }
}

impl HttpTransport for StubHostingTransport {
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>> {
        let auth = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.clone())
            .unwrap_or_default();

        self.auth_headers
            .lock()
            .expect("auth headers lock")
            .push(auth);
        let result = (self.handler)(&request);

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            result
        })
    }
}

#[test]
fn hosting_instance_parsing_and_remote_project_path_matching() {
    let instance =
        parse_gitlab_instance(" https://Git.Example.com:8443/gitlab/?x=1#y ").expect("valid url");

    assert_eq!(instance.service, HostingService::GitLab);
    assert_eq!(instance.web_url, "https://git.example.com:8443/gitlab");
    assert_eq!(
        instance.api_url(),
        "https://git.example.com:8443/gitlab/api/v4"
    );
    assert_eq!(instance.display_name(), "git.example.com:8443/gitlab");

    assert_eq!(
        parse_gitlab_instance("http://gitlab.local/")
            .map(|item| item.web_url)
            .as_deref(),
        Some("http://gitlab.local")
    );
    assert_eq!(parse_gitlab_instance("ssh://git@gitlab.local"), None);
    assert_eq!(
        parse_gitlab_instance("https://user:pass@gitlab.local"),
        None
    );
    assert_eq!(parse_gitlab_instance("https://@gitlab.local"), None);
    assert_eq!(parse_gitlab_instance("gitlab.local"), None);

    // `remote_web_url` 规范化规则。
    assert_eq!(
        remote_web_url("https://user:pass@Git.Example.com:8443/o/r.git/").as_deref(),
        Some("https://git.example.com:8443/o/r")
    );
    assert_eq!(
        remote_web_url("git@github.com:rakuyoMo/Spooky.GIT").as_deref(),
        Some("https://github.com/rakuyoMo/Spooky")
    );
    assert_eq!(
        remote_web_url("ssh://git@ssh.github.com:443/rakuyoMo/Spooky.git").as_deref(),
        Some("https://ssh.github.com/rakuyoMo/Spooky")
    );
    assert_eq!(remote_web_url("https://github.com/.git"), None);
    assert_eq!(remote_web_url("/srv/git/Spooky.git"), None);

    // GitHub 与私有部署 GitLab 项目路径匹配。
    let github = HostingInstance::github();

    for url in [
        "https://github.com/rakuyoMo/Spooky.git",
        "https://user@github.com/rakuyoMo/Spooky/",
        "git@github.com:rakuyoMo/Spooky.git",
        "ssh://git@github.com/rakuyoMo/Spooky",
        "ssh://git@ssh.github.com:443/rakuyoMo/Spooky.git",
    ] {
        assert_eq!(
            project_path_for_remote(&github, url).as_deref(),
            Some("rakuyoMo/Spooky"),
            "url: {url}"
        );
    }

    assert_eq!(
        project_path_for_remote(&github, "https://github.com/rakuyoMo"),
        None
    );
    assert_eq!(
        project_path_for_remote(&github, "https://github.com/a/b/c"),
        None
    );
    assert_eq!(
        project_path_for_remote(&github, "https://github.com:8443/a/b"),
        None
    );
    assert_eq!(
        project_path_for_remote(&github, "https://ssh.github.com/a/b"),
        None
    );
    assert_eq!(
        project_path_for_remote(&github, "gh-work:rakuyoMo/Spooky.git"),
        None
    );

    assert_eq!(
        project_path_for_remote(
            &instance,
            "https://git.example.com:8443/gitlab/组/子组/项目.git"
        )
        .as_deref(),
        Some("组/子组/项目")
    );
    assert_eq!(
        project_path_for_remote(&instance, "git@git.example.com:组/子组/项目.git").as_deref(),
        Some("组/子组/项目")
    );
    assert_eq!(
        project_path_for_remote(
            &instance,
            "ssh://git@git.example.com:2222/group/project.git"
        )
        .as_deref(),
        Some("group/project")
    );
    assert_eq!(
        project_path_for_remote(
            &instance,
            "https://git.example.com/gitlab/group/project.git"
        ),
        None
    );
    assert_eq!(
        project_path_for_remote(&instance, "https://git.example.com:8443/group/project.git"),
        None
    );
    assert_eq!(
        project_path_for_remote(&instance, "https://git.example.com:8443/gitlab/project"),
        None
    );
    assert_eq!(
        project_path_for_remote(&HostingInstance::gitlab_com(), "http://gitlab.com/a/b"),
        None
    );
}

#[test]
fn hosting_accounts_serialization_secret_failure_and_token_formats() {
    runtime::runtime().block_on(async {
        let persistence = Arc::new(InMemoryPersistence::default());
        let secrets = Arc::new(FailingSecretStore::new());
        let (started_tx, _started_rx) = mpsc::unbounded_channel();
        let renewer = Arc::new(ControlledRenewer::new(
            started_tx,
            CancelToken::new(),
            false,
            Err(HostingError::Unreachable("offline".to_owned())),
        ));
        let fixed_now = 1_700_000_000.0;
        let clock = Arc::new(move || fixed_now);

        let transport = Arc::new(StubHostingTransport::new(|_req| {
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                br#"{"login":"rakuyo","name":null}"#.to_vec(),
            ))
        }));
        let runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>
        ));

        let accounts = Arc::new(HostingAccountsEngine::with_dependencies(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            runtime,
            Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
            clock,
            None,
        ));

        // 1. 钥匙串先写失败时账号列表保持原样。
        secrets.set_failure(Some(SecretStoreError::Exit(36)));
        let err = accounts
            .save_token(
                &HostingUser {
                    username: "rakuyo".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                "gho_fail",
            )
            .expect_err("secret failure must abort save");
        assert_eq!(
            err,
            super::hosting_accounts::HostingAccountStoreError::SecretStore(SecretStoreError::Exit(
                36
            ))
        );
        assert!(accounts.items().is_empty());

        secrets.set_failure(None);

        // 2. GitHub 旧版纯文本 OAuth 令牌兼容并经 HostingClient 带入 Bearer 头。
        let legacy = accounts
            .save_token(
                &HostingUser {
                    username: "rakuyo".to_owned(),
                    name: Some("鸡翅".to_owned()),
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                "gho_legacy",
            )
            .expect("save legacy token");

        let client = accounts
            .client_for_account(&legacy.id)
            .expect("client available");
        let current_user = client
            .current_user(CancelToken::new())
            .await
            .expect("legacy client call");
        assert_eq!(current_user.username, "rakuyo");
        assert_eq!(transport.authorizations(), vec!["Bearer gho_legacy"]);

        // 验证磁盘 JSON 不含令牌原文，且重新加载恢复一致。
        let raw_pref = persistence
            .data(HostingAccountsEngine::KEY)
            .expect("accounts persisted");
        assert!(!String::from_utf8_lossy(&raw_pref).contains("gho_legacy"));
        let reloaded = HostingAccountsEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            Arc::new(HostingRuntime::new().expect("runtime")),
            None,
            None,
        );
        assert_eq!(reloaded.items(), vec![legacy.clone()]);

        // 3. GitLab `.password` 损坏 JSON 返回 Ok(None)。
        let instance = parse_gitlab_instance("https://git.example.com/gitlab").expect("gitlab");
        let corrupted = accounts
            .save_token(
                &HostingUser {
                    username: "dev".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &instance,
                HostingAuthentication::Password,
                "not-valid-json",
            )
            .expect("save raw string");
        assert_eq!(
            accounts
                .token_for_account(&corrupted.id, CancelToken::new())
                .await,
            Ok(None)
        );

        // 4. 续期失败：网络不可达不标记重新认证且保留刷新令牌；Unauthorized 标记重新认证。
        let expired = OAuthToken {
            access_token: "at_old".to_owned(),
            refresh_token: Some("rt_old".to_owned()),
            expires_at_epoch_secs: Some(fixed_now),
        };
        let pw_user = HostingUser {
            username: "dev".to_owned(),
            name: None,
            avatar_url: None,
        };
        let pw_account = accounts
            .save_oauth_token(
                &pw_user,
                &instance,
                HostingAuthentication::Password,
                &expired,
            )
            .expect("save expiring oauth");

        assert_eq!(
            accounts
                .token_for_account(&pw_account.id, CancelToken::new())
                .await,
            Err(HostingError::Unreachable("offline".to_owned()))
        );
        assert!(
            !accounts
                .account(&pw_account.id)
                .expect("still present")
                .needs_reauthentication
        );

        // 验证钥匙串里的 expiresAt 使用 Apple 参考纪元并保持原刷新令牌。
        let stored_raw = secrets
            .password(&pw_account.keychain_service(), &pw_account.id)
            .expect("stored json");
        let expected_apple_secs = fixed_now - APPLE_REFERENCE_EPOCH_UNIX_SECS;
        assert!(stored_raw.contains(&format!("{expected_apple_secs}")));
        assert_eq!(
            decode_oauth_token(&stored_raw)
                .expect("decode stored")
                .refresh_token
                .as_deref(),
            Some("rt_old")
        );

        renewer.set_result(Err(HostingError::Unauthorized("invalid_grant".to_owned())));
        assert_eq!(
            accounts
                .token_for_account(&pw_account.id, CancelToken::new())
                .await,
            Err(HostingError::Unauthorized("invalid_grant".to_owned()))
        );
        assert!(
            accounts
                .account(&pw_account.id)
                .expect("still present")
                .needs_reauthentication
        );

        // 5. 同实例同名重新认证保留 ID、清除标记并更新令牌；移除清理凭据。
        let renewed = accounts
            .save_oauth_token(
                &pw_user,
                &instance,
                HostingAuthentication::Password,
                &OAuthToken {
                    access_token: "at_fresh".to_owned(),
                    refresh_token: Some("rt_fresh".to_owned()),
                    expires_at_epoch_secs: Some(fixed_now + 7200.0),
                },
            )
            .expect("reauth save");
        assert_eq!(renewed.id, pw_account.id);
        assert!(!renewed.needs_reauthentication);
        assert_eq!(
            accounts
                .token_for_account(&renewed.id, CancelToken::new())
                .await,
            Ok(Some("at_fresh".to_owned()))
        );

        let _ = accounts.remove(&renewed.id);
        assert!(accounts.account(&renewed.id).is_none());
        assert!(
            secrets
                .password(&renewed.keychain_service(), &renewed.id)
                .is_none()
        );
    });
}

#[test]
fn hosting_accounts_serializes_concurrent_renewal_and_isolates_late_writeback() {
    runtime::runtime().block_on(async {
        let fixed_now = 1_700_000_000.0;
        let clock = Arc::new(move || fixed_now);

        // 1. 并发取 < 60s 到期令牌仅触发一次续期并写回轮换后的新令牌。
        let persistence = Arc::new(InMemoryPersistence::default());
        let secrets = Arc::new(InMemorySecretStore::new());
        let (started_tx, mut started_rx) = mpsc::unbounded_channel();
        let release = CancelToken::new();
        let renewer = Arc::new(ControlledRenewer::new(
            started_tx,
            release.clone(),
            true,
            Ok(OAuthToken {
                access_token: "ghu_2".to_owned(),
                refresh_token: Some("ghr_2".to_owned()),
                expires_at_epoch_secs: Some(fixed_now + 28_800.0),
            }),
        ));
        let runtime = Arc::new(HostingRuntime::new().expect("runtime"));

        let accounts = Arc::new(HostingAccountsEngine::with_dependencies(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            runtime,
            Arc::clone(&renewer) as Arc<dyn OAuthRenewer>,
            clock.clone(),
            None,
        ));

        let user = HostingUser {
            username: "rakuyo".to_owned(),
            name: None,
            avatar_url: None,
        };
        let account = accounts
            .save_oauth_token(
                &user,
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &OAuthToken {
                    access_token: "ghu_1".to_owned(),
                    refresh_token: Some("ghr_1".to_owned()),
                    expires_at_epoch_secs: Some(fixed_now + 30.0),
                },
            )
            .expect("save expiring");

        let first_task = tokio::spawn({
            let accounts = Arc::clone(&accounts);
            let id = account.id.clone();
            async move { accounts.token_for_account(&id, CancelToken::new()).await }
        });

        let first_req = started_rx.recv().await.expect("first renewal started");
        assert_eq!(first_req, (HostingInstance::github(), "ghr_1".to_owned()));

        let second_task = tokio::spawn({
            let accounts = Arc::clone(&accounts);
            let id = account.id.clone();
            async move { accounts.token_for_account(&id, CancelToken::new()).await }
        });

        // 让出调度确保第二协程进入等待槽后再放行。
        tokio::task::yield_now().await;
        release.cancel();

        assert_eq!(
            first_task.await.expect("join first"),
            Ok(Some("ghu_2".to_owned()))
        );
        assert_eq!(
            second_task.await.expect("join second"),
            Ok(Some("ghu_2".to_owned()))
        );
        assert!(started_rx.try_recv().is_err());

        let rotated = decode_oauth_token(
            &secrets
                .password(&account.keychain_service(), &account.id)
                .expect("stored rotated"),
        )
        .expect("decode rotated");
        assert_eq!(rotated.access_token, "ghu_2");
        assert_eq!(rotated.refresh_token.as_deref(), Some("ghr_2"));

        // 2. 续期途中重新认证：无论迟到结果成功还是 Unauthorized，均不覆盖新令牌、不误标 needs_reauthentication。
        for rejected in [false, true] {
            let (reauth_tx, mut reauth_rx) = mpsc::unbounded_channel();
            let reauth_release = CancelToken::new();
            let reauth_renewer = Arc::new(ControlledRenewer::new(
                reauth_tx,
                reauth_release.clone(),
                true,
                if rejected {
                    Err(HostingError::Unauthorized("invalid_grant".to_owned()))
                } else {
                    Ok(OAuthToken {
                        access_token: "stale".to_owned(),
                        refresh_token: Some("stale_rt".to_owned()),
                        expires_at_epoch_secs: None,
                    })
                },
            ));

            let p = Arc::new(InMemoryPersistence::default());
            let s = Arc::new(InMemorySecretStore::new());
            let eng = Arc::new(HostingAccountsEngine::with_dependencies(
                p,
                Arc::clone(&s) as Arc<dyn SecretStorePort>,
                Arc::new(HostingRuntime::new().expect("runtime")),
                reauth_renewer,
                clock.clone(),
                None,
            ));

            let acc = eng
                .save_oauth_token(
                    &user,
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &OAuthToken {
                        access_token: "expired".to_owned(),
                        refresh_token: Some("old_rt".to_owned()),
                        expires_at_epoch_secs: Some(fixed_now),
                    },
                )
                .expect("save expired");

            let pending = tokio::spawn({
                let eng = Arc::clone(&eng);
                let id = acc.id.clone();
                async move { eng.token_for_account(&id, CancelToken::new()).await }
            });

            let _ = reauth_rx.recv().await.expect("renewal started");

            let fresh_acc = eng
                .save_oauth_token(
                    &user,
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &OAuthToken {
                        access_token: "fresh".to_owned(),
                        refresh_token: Some("fresh_rt".to_owned()),
                        expires_at_epoch_secs: None,
                    },
                )
                .expect("reauth save");
            let fresh_stored = s
                .password(&fresh_acc.keychain_service(), &fresh_acc.id)
                .expect("fresh stored");

            reauth_release.cancel();

            assert_eq!(
                pending.await.expect("join pending"),
                Ok(Some("fresh".to_owned()))
            );
            assert_eq!(
                s.password(&fresh_acc.keychain_service(), &fresh_acc.id)
                    .as_deref(),
                Some(fresh_stored.as_str())
            );
            assert!(
                !eng.account(&fresh_acc.id)
                    .expect("account kept")
                    .needs_reauthentication
            );
        }

        // 3. 续期途中账号被移除：迟到续期不重建凭据，返回 Ok(None)。
        let (rm_tx, mut rm_rx) = mpsc::unbounded_channel();
        let rm_release = CancelToken::new();
        let rm_renewer = Arc::new(ControlledRenewer::new(
            rm_tx,
            rm_release.clone(),
            true,
            Ok(OAuthToken {
                access_token: "zombie".to_owned(),
                refresh_token: Some("zombie_rt".to_owned()),
                expires_at_epoch_secs: None,
            }),
        ));
        let p_rm = Arc::new(InMemoryPersistence::default());
        let s_rm = Arc::new(InMemorySecretStore::new());
        let eng_rm = Arc::new(HostingAccountsEngine::with_dependencies(
            p_rm,
            Arc::clone(&s_rm) as Arc<dyn SecretStorePort>,
            Arc::new(HostingRuntime::new().expect("runtime")),
            rm_renewer,
            clock,
            None,
        ));

        let acc_rm = eng_rm
            .save_oauth_token(
                &user,
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &OAuthToken {
                    access_token: "old".to_owned(),
                    refresh_token: Some("old_rt".to_owned()),
                    expires_at_epoch_secs: Some(fixed_now),
                },
            )
            .expect("save before remove");

        let rm_task = tokio::spawn({
            let eng = Arc::clone(&eng_rm);
            let id = acc_rm.id.clone();
            async move { eng.token_for_account(&id, CancelToken::new()).await }
        });

        let _ = rm_rx.recv().await.expect("renewal started");
        let _ = eng_rm.remove(&acc_rm.id);
        rm_release.cancel();

        assert_eq!(rm_task.await.expect("join removed"), Ok(None));
        assert!(
            s_rm.password(&acc_rm.keychain_service(), &acc_rm.id)
                .is_none()
        );
    });
}

#[test]
fn hosting_accounts_blocks_renewal_when_removed_or_replaced_before_slot_registration() {
    use std::sync::atomic::{AtomicBool, Ordering};

    runtime::runtime().block_on(async {
        let fixed_now = 1_700_000_000.0;
        let user = HostingUser {
            username: "rakuyo".to_owned(),
            name: None,
            avatar_url: None,
        };

        // 1. 读取即将过期令牌后、登记续期槽前删除账号：不得发起续期，也不得写回凭据。
        let (rm_started_tx, mut rm_started_rx) = mpsc::unbounded_channel();
        let rm_renewer = Arc::new(ControlledRenewer::new(
            rm_started_tx,
            CancelToken::new(),
            false,
            Ok(OAuthToken {
                access_token: "zombie_after_delete".to_owned(),
                refresh_token: Some("zombie_rt".to_owned()),
                expires_at_epoch_secs: Some(fixed_now + 28_800.0),
            }),
        ));
        let rm_secrets = Arc::new(InMemorySecretStore::new());
        let (rm_hit_tx, rm_hit_rx) = std::sync::mpsc::channel::<()>();
        let (rm_done_tx, rm_done_rx) = std::sync::mpsc::channel::<()>();
        let rm_triggered = Arc::new(AtomicBool::new(false));
        let rm_done_rx = Arc::new(Mutex::new(rm_done_rx));

        let rm_clock = {
            let rm_triggered = Arc::clone(&rm_triggered);
            let rm_done_rx = Arc::clone(&rm_done_rx);

            Arc::new(move || {
                if !rm_triggered.swap(true, Ordering::SeqCst) {
                    let _ = rm_hit_tx.send(());
                    let _ = rm_done_rx.lock().expect("rm_done_rx lock").recv();
                }

                fixed_now
            })
        };

        let eng_rm = Arc::new(HostingAccountsEngine::with_dependencies(
            Arc::new(InMemoryPersistence::default()),
            Arc::clone(&rm_secrets) as Arc<dyn SecretStorePort>,
            Arc::new(HostingRuntime::new().expect("runtime")),
            rm_renewer,
            rm_clock,
            None,
        ));

        let acc_rm = eng_rm
            .save_oauth_token(
                &user,
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &OAuthToken {
                    access_token: "expiring".to_owned(),
                    refresh_token: Some("old_rt".to_owned()),
                    expires_at_epoch_secs: Some(fixed_now + 10.0),
                },
            )
            .expect("save expiring account");

        let remover = std::thread::spawn({
            let eng = Arc::clone(&eng_rm);
            let id = acc_rm.id.clone();

            move || {
                rm_hit_rx.recv().expect("clock hit");
                let _ = eng.remove(&id);
                let _ = rm_done_tx.send(());
            }
        });

        let rm_outcome = eng_rm
            .token_for_account(&acc_rm.id, CancelToken::new())
            .await;
        remover.join().expect("remover thread finished");

        assert_eq!(rm_outcome, Ok(None));
        assert!(eng_rm.items().is_empty());
        assert!(
            rm_secrets
                .password(&acc_rm.keychain_service(), &acc_rm.id)
                .is_none()
        );
        assert!(rm_started_rx.try_recv().is_err());

        // 2. 读取即将过期令牌后、登记续期槽前重新登录替换凭据：放弃旧续期并返回新令牌。
        let (reauth_started_tx, mut reauth_started_rx) = mpsc::unbounded_channel();
        let reauth_renewer = Arc::new(ControlledRenewer::new(
            reauth_started_tx,
            CancelToken::new(),
            false,
            Ok(OAuthToken {
                access_token: "stale_renewed".to_owned(),
                refresh_token: Some("stale_rt".to_owned()),
                expires_at_epoch_secs: Some(fixed_now + 28_800.0),
            }),
        ));
        let reauth_secrets = Arc::new(InMemorySecretStore::new());
        let (reauth_hit_tx, reauth_hit_rx) = std::sync::mpsc::channel::<()>();
        let (reauth_done_tx, reauth_done_rx) = std::sync::mpsc::channel::<()>();
        let reauth_triggered = Arc::new(AtomicBool::new(false));
        let reauth_done_rx = Arc::new(Mutex::new(reauth_done_rx));

        let reauth_clock = {
            let reauth_triggered = Arc::clone(&reauth_triggered);
            let reauth_done_rx = Arc::clone(&reauth_done_rx);

            Arc::new(move || {
                if !reauth_triggered.swap(true, Ordering::SeqCst) {
                    let _ = reauth_hit_tx.send(());
                    let _ = reauth_done_rx.lock().expect("reauth_done_rx lock").recv();
                }

                fixed_now
            })
        };

        let eng_reauth = Arc::new(HostingAccountsEngine::with_dependencies(
            Arc::new(InMemoryPersistence::default()),
            Arc::clone(&reauth_secrets) as Arc<dyn SecretStorePort>,
            Arc::new(HostingRuntime::new().expect("runtime")),
            reauth_renewer,
            reauth_clock,
            None,
        ));

        let acc_reauth = eng_reauth
            .save_oauth_token(
                &user,
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &OAuthToken {
                    access_token: "expiring".to_owned(),
                    refresh_token: Some("old_rt".to_owned()),
                    expires_at_epoch_secs: Some(fixed_now + 10.0),
                },
            )
            .expect("save expiring account for reauth");

        let replacer = std::thread::spawn({
            let eng = Arc::clone(&eng_reauth);
            let user = user.clone();

            move || {
                reauth_hit_rx.recv().expect("reauth clock hit");
                eng.save_oauth_token(
                    &user,
                    &HostingInstance::github(),
                    HostingAuthentication::OAuth,
                    &OAuthToken {
                        access_token: "fresh_after_reauth".to_owned(),
                        refresh_token: Some("fresh_rt".to_owned()),
                        expires_at_epoch_secs: Some(fixed_now + 28_800.0),
                    },
                )
                .expect("save fresh account");
                let _ = reauth_done_tx.send(());
            }
        });

        let reauth_outcome = eng_reauth
            .token_for_account(&acc_reauth.id, CancelToken::new())
            .await;
        replacer.join().expect("replacer thread finished");

        assert_eq!(reauth_outcome, Ok(Some("fresh_after_reauth".to_owned())));
        assert!(reauth_started_rx.try_recv().is_err());

        let stored = decode_oauth_token(
            &reauth_secrets
                .password(&acc_reauth.keychain_service(), &acc_reauth.id)
                .expect("fresh token stored"),
        )
        .expect("decode fresh token");
        assert_eq!(stored.access_token, "fresh_after_reauth");
        assert_eq!(stored.refresh_token.as_deref(), Some("fresh_rt"));

        // 3. 请求 A 读取旧令牌后、登记续期前暂停；请求 B 自动续期并轮换刷新令牌后，A 必须重读新令牌而非重复续期。
        struct RotatingRenewer {
            calls: AtomicUsize,
            fresh_expires_at: f64,
        }

        impl OAuthRenewer for RotatingRenewer {
            fn renew(
                &self,
                _instance: HostingInstance,
                refresh_token: String,
                _cancel: CancelToken,
            ) -> Pin<Box<dyn Future<Output = Result<OAuthToken, HostingError>> + Send>>
            {
                let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
                let fresh_expires_at = self.fresh_expires_at;

                Box::pin(async move {
                    if attempt == 0 && refresh_token == "rotating_old_rt" {
                        Ok(OAuthToken {
                            access_token: "fresh_after_auto_renew".to_owned(),
                            refresh_token: Some("rotating_new_rt".to_owned()),
                            expires_at_epoch_secs: Some(fresh_expires_at),
                        })
                    } else {
                        Err(HostingError::Unauthorized("invalid_grant".to_owned()))
                    }
                })
            }
        }

        let rotating_renewer = Arc::new(RotatingRenewer {
            calls: AtomicUsize::new(0),
            fresh_expires_at: fixed_now + 28_800.0,
        });
        let rotate_secrets = Arc::new(InMemorySecretStore::new());
        let (pause_hit_tx, pause_hit_rx) = std::sync::mpsc::channel::<()>();
        let (pause_release_tx, pause_release_rx) = std::sync::mpsc::channel::<()>();
        let pause_triggered = Arc::new(AtomicBool::new(false));
        let pause_release_rx = Arc::new(Mutex::new(pause_release_rx));

        let rotate_clock = {
            let pause_triggered = Arc::clone(&pause_triggered);
            let pause_release_rx = Arc::clone(&pause_release_rx);

            Arc::new(move || {
                if !pause_triggered.swap(true, Ordering::SeqCst) {
                    let _ = pause_hit_tx.send(());
                    let _ = pause_release_rx
                        .lock()
                        .expect("pause_release_rx lock")
                        .recv();
                }

                fixed_now
            })
        };

        let eng_rotate = Arc::new(HostingAccountsEngine::with_dependencies(
            Arc::new(InMemoryPersistence::default()),
            Arc::clone(&rotate_secrets) as Arc<dyn SecretStorePort>,
            Arc::new(HostingRuntime::new().expect("runtime")),
            Arc::clone(&rotating_renewer) as Arc<dyn OAuthRenewer>,
            rotate_clock,
            None,
        ));

        let acc_rotate = eng_rotate
            .save_oauth_token(
                &user,
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                &OAuthToken {
                    access_token: "expiring_rotate".to_owned(),
                    refresh_token: Some("rotating_old_rt".to_owned()),
                    expires_at_epoch_secs: Some(fixed_now + 10.0),
                },
            )
            .expect("save rotating expiring account");

        let req_a = tokio::spawn({
            let eng = Arc::clone(&eng_rotate);
            let id = acc_rotate.id.clone();

            async move { eng.token_for_account(&id, CancelToken::new()).await }
        });

        // 等待请求 A 读完旧令牌并停在登记续期槽之前，再让请求 B 完成完整自动续期。
        pause_hit_rx.recv().expect("request A hit clock pause");

        let req_b_outcome = eng_rotate
            .token_for_account(&acc_rotate.id, CancelToken::new())
            .await;
        assert_eq!(req_b_outcome, Ok(Some("fresh_after_auto_renew".to_owned())));

        let _ = pause_release_tx.send(());
        let req_a_outcome = req_a.await.expect("join request A");

        assert_eq!(req_a_outcome, Ok(Some("fresh_after_auto_renew".to_owned())));
        assert_eq!(rotating_renewer.calls.load(Ordering::SeqCst), 1);
        assert!(
            !eng_rotate
                .account(&acc_rotate.id)
                .expect("account preserved")
                .needs_reauthentication
        );
    });
}

/// 立即放行的设备授权等待器桩，消除时间等待依赖。
struct InstantSleeper;

impl DeviceFlowSleeper for InstantSleeper {
    fn sleep(
        &self,
        _duration: std::time::Duration,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), HostingError>> + Send + '_>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            Ok(())
        })
    }
}

#[test]
fn hosting_account_auth_service_validation_and_flows() {
    runtime::runtime().block_on(async {
        let transport = Arc::new(StubHostingTransport::new(|request| {
            if request.url.ends_with("/login/device/code") {
                return Ok(HttpResponse::new(
                    200,
                    Vec::new(),
                    br#"{"device_code":"dc","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#.to_vec(),
                ));
            }

            if request.url.ends_with("/login/oauth/access_token") {
                return Ok(HttpResponse::new(
                    200,
                    Vec::new(),
                    br#"{"access_token":"ghu_df","refresh_token":"ghr_df","expires_in":28800}"#.to_vec(),
                ));
            }

            if request.url.ends_with("/oauth/token") {
                return Ok(HttpResponse::new(
                    200,
                    Vec::new(),
                    br#"{"access_token":"gl_at","refresh_token":"gl_rt","expires_in":3600}"#
                        .to_vec(),
                ));
            }

            if request.url.contains("api.github.com") {
                return Ok(HttpResponse::new(
                    200,
                    Vec::new(),
                    br#"{"login":"octocat","name":"Octo"}"#.to_vec(),
                ));
            }

            Ok(HttpResponse::new(
                200,
                Vec::new(),
                br#"{"username":"alice","name":"Alice"}"#.to_vec(),
            ))
        }));

        let runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>
        ));
        let persistence = Arc::new(InMemoryPersistence::default());
        let secrets = Arc::new(InMemorySecretStore::new());
        let accounts = Arc::new(HostingAccountsEngine::new(
            persistence,
            secrets,
            runtime,
            None,
            None,
        ));
        let auth_service = HostingAccountAuthService::new(Arc::clone(&accounts));

        // 1. PAT 校验保存与重名拦截。
        let gitlab = parse_gitlab_instance("https://git.example.com/gitlab").expect("gitlab");
        let saved = auth_service
            .verify_and_save_pat("glpat-1", gitlab.clone(), None, CancelToken::new())
            .await
            .expect("verify and save pat");
        assert_eq!(saved.username, "alice");

        let dup_err = auth_service
            .verify_and_save_pat("glpat-2", gitlab.clone(), None, CancelToken::new())
            .await
            .expect_err("duplicate username must fail");
        assert_eq!(dup_err, HostingAccountSaveError::ExistingAccount);

        // 2. GitLab 密码登录使用 Bearer 请求校验用户并保存，重认证用户名不匹配报 DifferentUser。
        let github_saved = auth_service
            .verify_and_save_pat("ghp-1", HostingInstance::github(), None, CancelToken::new())
            .await
            .expect("save github pat");
        let diff_err = auth_service
            .sign_in_and_save_gitlab(
                "alice",
                "secret-pw",
                gitlab.clone(),
                Some(&github_saved.id),
                CancelToken::new(),
            )
            .await
            .expect_err("different user must fail");
        assert_eq!(
            diff_err,
            HostingAccountSaveError::Hosting(HostingError::DifferentUser("alice".to_owned()))
        );

        let reauthed = auth_service
            .sign_in_and_save_gitlab(
                "alice",
                "secret-pw",
                gitlab,
                Some(&saved.id),
                CancelToken::new(),
            )
            .await
            .expect("reauth gitlab password");
        assert_eq!(reauthed.id, saved.id);
        assert_eq!(reauthed.authentication, HostingAuthentication::Password);

        // 3. GitHub Device Flow 申请设备码并完成授权保存（先移除 PAT 账号，再测试全新 OAuth 登录）。
        let _ = accounts.remove(&github_saved.id);

        let device_auth = auth_service
            .start_github_device_flow("client-123", CancelToken::new())
            .await
            .expect("start device flow");
        assert_eq!(device_auth.user_code, "ABCD-1234");

        let df_account = auth_service
            .complete_github_device_flow(
                "client-123",
                &device_auth,
                None,
                Some(Arc::new(InstantSleeper)),
                CancelToken::new(),
            )
            .await
            .expect("complete device flow");
        assert_eq!(df_account.username, "octocat");
        assert_eq!(df_account.authentication, HostingAuthentication::OAuth);
    });
}

#[test]
fn credentials_scopes_matching_erase_injection_guard_and_runtime_sync() {
    runtime::runtime().block_on(async {
        let persistence = Arc::new(InMemoryPersistence::default());
        let secrets = Arc::new(InMemorySecretStore::new());
        let bus = Arc::new(EngineEventBus::new());
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_sink = Arc::clone(&events);
        bus.subscribe(Arc::new(move |evt| {
            events_sink.lock().expect("events lock").push(evt);
        }));

        let runtime = Arc::new(HostingRuntime::new().expect("runtime"));
        let accounts = Arc::new(HostingAccountsEngine::new(
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Arc::clone(&secrets) as Arc<dyn SecretStorePort>,
            runtime,
            None,
            Some(Arc::clone(&bus)),
        ));
        let credentials = Arc::new(AccountGitCredentialsEngine::new(
            Arc::clone(&accounts),
            Arc::clone(&persistence) as Arc<dyn PersistencePort>,
            Some(Arc::clone(&bus)),
        ));
        let creds_weak = Arc::downgrade(&credentials);
        accounts.set_on_changed(Arc::new(move || {
            if let Some(c) = creds_weak.upgrade() {
                c.reload();
            }
        }));

        let git_runtime = Arc::new(GitRuntime::new());
        let ssh_runtime = Arc::new(SshRuntime::new(WrapperBundle {
            filename: "spooky-wrapper".to_owned(),
            source: Vec::new(),
        }));
        credentials.bind_runtimes(
            Some(Arc::clone(&git_runtime)),
            Some(Arc::clone(&ssh_runtime)),
        );

        let self_managed = parse_gitlab_instance("https://git.example.com/gitlab").expect("gl");
        let plain = parse_gitlab_instance("http://plain.example.com").expect("plain");

        let github = accounts
            .save_token(
                &HostingUser {
                    username: "rakuyo".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                "gho_token",
            )
            .expect("save github");
        let me = accounts
            .save_token(
                &HostingUser {
                    username: "me".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &self_managed,
                HostingAuthentication::PersonalAccessToken,
                "me-token",
            )
            .expect("save me");
        let bot = accounts
            .save_token(
                &HostingUser {
                    username: "bot".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &self_managed,
                HostingAuthentication::PersonalAccessToken,
                "bot-token",
            )
            .expect("save bot");
        let _old = accounts
            .save_token(
                &HostingUser {
                    username: "old".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &plain,
                HostingAuthentication::PersonalAccessToken,
                "old-token",
            )
            .expect("save http");

        // 外部通过 PullRequestAssociations 写入关联，字节比对缓存能即时识别。
        let _ = PullRequestAssociations::set(
            Some(PullRequestAssociation::new(github.id.clone(), None)),
            "https://me@mirror.example.com/o/r.git",
            persistence.as_ref(),
        );
        let _ = PullRequestAssociations::set(
            Some(PullRequestAssociation::new(github.id.clone(), None)),
            "git@mirror.example.com:o/s.git",
            persistence.as_ref(),
        );
        let _ = PullRequestAssociations::set(
            Some(PullRequestAssociation::new(generate_uuid_v4_upper(), None)),
            "https://gone.example.com/o/r.git",
            persistence.as_ref(),
        );

        let expected_scopes = vec![
            "https://github.com".to_owned(),
            "https://git.example.com/gitlab".to_owned(),
            "https://mirror.example.com/o/r.git".to_owned(),
        ];
        assert_eq!(credentials.scopes(), expected_scopes);

        // reload 同步下发到 GitRuntime 与 SshRuntime 并广播事件。
        assert_eq!(credentials.reload(), expected_scopes);
        assert_eq!(git_runtime.credential_scopes(), expected_scopes);
        assert_eq!(ssh_runtime.credential_scopes(), expected_scopes);
        assert!(
            events
                .lock()
                .expect("events lock")
                .iter()
                .any(|e| e == &CoreEngineEvent::CredentialScopesChanged(expected_scopes.clone()))
        );

        // 同实例多账号未关联返回 None；手动关联后忽略用户名、`.git`、末尾 `/` 并匹配。
        assert_eq!(
            credentials
                .respond(
                    "get",
                    Some("https://git.example.com/gitlab/g/p.git"),
                    "op-1",
                    CancelToken::new()
                )
                .await,
            None
        );

        let _ = credentials.set_association(
            Some(PullRequestAssociation::new(bot.id.clone(), None)),
            "https://deploy@Git.Example.com/gitlab/g/p.git",
        );
        assert_eq!(
            credentials
                .respond(
                    "get",
                    Some("https://git.example.com/gitlab/g/p/"),
                    "op-2",
                    CancelToken::new()
                )
                .await
                .as_deref(),
            Some("username=bot\npassword=bot-token\n")
        );

        // `.password` 格式使用 oauth2。
        let pw_instance = parse_gitlab_instance("https://pw.example.com").expect("pw");
        let _pw = accounts
            .save_oauth_token(
                &HostingUser {
                    username: "dev".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &pw_instance,
                HostingAuthentication::Password,
                &OAuthToken {
                    access_token: "oauth-access".to_owned(),
                    refresh_token: Some("rt".to_owned()),
                    expires_at_epoch_secs: None,
                },
            )
            .expect("save pw");
        assert_eq!(
            credentials
                .respond(
                    "get",
                    Some("https://pw.example.com/g/p.git"),
                    "op-3",
                    CancelToken::new()
                )
                .await
                .as_deref(),
            Some("username=oauth2\npassword=oauth-access\n")
        );

        // 换行注入防护：含 `\n` 或 `\r` 令牌拒绝返回 None。
        let inject_instance = parse_gitlab_instance("https://inject.example.com").expect("inj");
        let _inj = accounts
            .save_token(
                &HostingUser {
                    username: "evil".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &inject_instance,
                HostingAuthentication::PersonalAccessToken,
                "bad\npassword=hijack",
            )
            .expect("save inject");
        assert_eq!(
            credentials
                .respond(
                    "get",
                    Some("https://inject.example.com/a/b.git"),
                    "op-4",
                    CancelToken::new()
                )
                .await,
            None
        );

        // 跨操作 erase 不误标；同操作 erase 标记被拒，rejected_account_for_prompt 可识别，重认证恢复。
        let gh_url = "https://github.com/o/r.git";
        let prompt = "Password for 'https://rakuyo@github.com/o/r.git': ";
        assert_eq!(
            credentials
                .respond("get", Some(gh_url), "first", CancelToken::new())
                .await
                .as_deref(),
            Some("username=rakuyo\npassword=gho_token\n")
        );
        assert_eq!(
            credentials
                .respond("erase", Some(gh_url), "second", CancelToken::new())
                .await
                .as_deref(),
            Some("")
        );
        assert_eq!(credentials.rejected_account_for_prompt(prompt), None);

        assert_eq!(
            credentials
                .respond("erase", Some(gh_url), "first", CancelToken::new())
                .await
                .as_deref(),
            Some("")
        );
        assert_eq!(
            credentials
                .respond("get", Some(gh_url), "third", CancelToken::new())
                .await,
            None
        );
        assert_eq!(
            credentials
                .rejected_account_for_prompt(prompt)
                .map(|a| a.username)
                .as_deref(),
            Some("rakuyo")
        );

        accounts
            .save_token(
                &HostingUser {
                    username: "rakuyo".to_owned(),
                    name: None,
                    avatar_url: None,
                },
                &HostingInstance::github(),
                HostingAuthentication::OAuth,
                "gho_renewed",
            )
            .expect("reauth");
        assert_eq!(credentials.rejected_account_for_prompt(prompt), None);
        assert_eq!(
            credentials
                .respond("get", Some(gh_url), "fourth", CancelToken::new())
                .await
                .as_deref(),
            Some("username=rakuyo\npassword=gho_renewed\n")
        );
        let _ = me;
    });
}

#[test]
fn pull_request_target_storage_archiving_and_fetch_times() {
    let persistence = InMemoryPersistence::default();
    let github = HostingAccount::new(
        HostingInstance::github(),
        "rakuyo",
        None,
        HostingAuthentication::OAuth,
    );
    let instance = parse_gitlab_instance("https://git.example.com/gitlab").expect("gitlab");
    let me = HostingAccount::new(
        instance.clone(),
        "me",
        None,
        HostingAuthentication::PersonalAccessToken,
    );
    let bot = HostingAccount::new(
        instance,
        "bot",
        None,
        HostingAuthentication::PersonalAccessToken,
    );

    assert_eq!(
        PullRequestTarget::resolve(
            "git@github.com:o/r.git",
            std::slice::from_ref(&github),
            &HashMap::new(),
        ),
        PullRequestTarget::Resolved {
            account: github.clone(),
            project: "o/r".to_owned(),
        }
    );
    assert_eq!(
        PullRequestTarget::resolve(
            "https://gitlab.com/g/s/p.git",
            std::slice::from_ref(&github),
            &HashMap::new(),
        ),
        PullRequestTarget::NoAccount(HostingInstance::gitlab_com())
    );
    assert_eq!(
        PullRequestTarget::resolve(
            "git@git.example.com:组/项目.git",
            &[me.clone(), bot.clone()],
            &HashMap::new(),
        ),
        PullRequestTarget::ChooseAccount {
            accounts: vec![me.clone(), bot.clone()],
            project: "组/项目".to_owned(),
        }
    );

    let alias = "work-gitlab:组/项目.git";
    let assoc = PullRequestAssociation::new(me.id.clone(), Some("组/子组/项目".to_owned()));
    assert_eq!(
        PullRequestTarget::resolve(alias, std::slice::from_ref(&me), &HashMap::new()),
        PullRequestTarget::Unsupported
    );
    assert_eq!(
        PullRequestTarget::resolve(
            alias,
            std::slice::from_ref(&me),
            &HashMap::from([(alias.to_owned(), assoc.clone())]),
        ),
        PullRequestTarget::Resolved {
            account: me.clone(),
            project: "组/子组/项目".to_owned(),
        }
    );

    // PullRequestServices 值未变时不重复写存储。
    let repo = EngineRepositoryLocation::local("/tmp/repo");
    assert_eq!(PullRequestServices::stored(&repo, &persistence), None);
    PullRequestServices::store(Some(HostingService::GitLab), &repo, &persistence);
    assert_eq!(
        PullRequestServices::stored(&repo, &persistence),
        Some(HostingService::GitLab)
    );
    PullRequestServices::store(Some(HostingService::GitLab), &repo, &persistence);

    // BranchArchivingEngine 周期与候选规则。
    assert!(BranchArchivingEngine::is_due(
        &repo,
        &persistence,
        1_700_000_000.0
    ));
    BranchArchivingEngine::record_check(&repo, &persistence, 1_700_000_000.0);
    assert!(!BranchArchivingEngine::is_due(
        &repo,
        &persistence,
        1_700_000_000.0 + 3600.0
    ));
    assert!(BranchArchivingEngine::is_due(
        &repo,
        &persistence,
        1_700_000_000.0 + BranchArchivingEngine::INTERVAL_SECS
    ));

    let now = 1_700_000_000.0;
    let snapshot = ReferenceSnapshot {
        references: vec![
            RepositoryReference {
                id: "refs/heads/main".to_owned(),
                object_id: "a".repeat(40),
                object_type: "commit".to_owned(),
                upstream: None,
                upstream_remote: None,
                upstream_branch: None,
                symbolic_target: None,
                timestamp: Some(1_000.0),
                message: None,
            },
            RepositoryReference {
                id: "refs/heads/stale".to_owned(),
                object_id: "b".repeat(40),
                object_type: "commit".to_owned(),
                upstream: None,
                upstream_remote: None,
                upstream_branch: None,
                symbolic_target: None,
                timestamp: Some(now - 200.0 * 86_400.0),
                message: None,
            },
            RepositoryReference {
                id: "refs/heads/merged".to_owned(),
                object_id: "c".repeat(40),
                object_type: "commit".to_owned(),
                upstream: None,
                upstream_remote: None,
                upstream_branch: None,
                symbolic_target: None,
                timestamp: Some(now - 60.0),
                message: None,
            },
            RepositoryReference {
                id: "refs/heads/pinned".to_owned(),
                object_id: "d".repeat(40),
                object_type: "commit".to_owned(),
                upstream: None,
                upstream_remote: None,
                upstream_branch: None,
                symbolic_target: None,
                timestamp: Some(1_000.0),
                message: None,
            },
        ],
        remotes: Vec::new(),
        metadata: HashMap::from([
            (
                "refs/heads/stale".to_owned(),
                BranchMetadata {
                    skips_auto_archive: true,
                    ..BranchMetadata::default()
                },
            ),
            (
                "refs/heads/pinned".to_owned(),
                BranchMetadata {
                    is_pinned: true,
                    ..BranchMetadata::default()
                },
            ),
        ]),
        remote_settings_digests: HashMap::new(),
    };
    let conditions = HashMap::from([
        (
            "refs/heads/main".to_owned(),
            BranchCondition {
                last_updated: Some(1_000.0),
                missing_upstream: None,
                is_base: true,
            },
        ),
        (
            "refs/heads/stale".to_owned(),
            BranchCondition {
                last_updated: Some(now - 200.0 * 86_400.0),
                missing_upstream: None,
                is_base: false,
            },
        ),
        (
            "refs/heads/merged".to_owned(),
            BranchCondition {
                last_updated: Some(now - 60.0),
                missing_upstream: None,
                is_base: false,
            },
        ),
        (
            "refs/heads/pinned".to_owned(),
            BranchCondition {
                last_updated: Some(1_000.0),
                missing_upstream: None,
                is_base: false,
            },
        ),
    ]);
    let merged_set = HashSet::from(["refs/heads/merged".to_owned()]);

    let auto_candidates: Vec<String> =
        BranchArchivingEngine::candidates(&snapshot, &conditions, 3, true, &merged_set, now)
            .into_iter()
            .map(|r| r.id)
            .collect();
    assert_eq!(auto_candidates, vec!["refs/heads/merged"]);

    let manual_candidates: Vec<String> =
        BranchArchivingEngine::candidates(&snapshot, &conditions, 3, false, &merged_set, now)
            .into_iter()
            .map(|r| r.id)
            .collect();
    assert_eq!(
        manual_candidates,
        vec!["refs/heads/merged", "refs/heads/stale"]
    );

    // RemoteFetchTimesEngine。
    let remotes = vec!["origin".to_owned(), "upstream".to_owned()];
    RemoteFetchTimesEngine::record("origin", &repo, 1_000.0, &persistence);
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &repo, &persistence),
        Some(1_000.0)
    );
    assert_eq!(
        RemoteFetchTimesEngine::due_remotes(&remotes, &repo, 1_200.0, 300, false, &persistence),
        vec!["upstream"]
    );
    assert_eq!(
        RemoteFetchTimesEngine::due_remotes(&remotes, &repo, 1_200.0, 300, true, &persistence),
        remotes
    );
}

#[test]
fn host_alias_records_rename_migrates_single_letter_alias_and_isolates_local_drive() {
    let persistence = InMemoryPersistence::default();
    let secrets = InMemorySecretStore::new();
    let bookmarks = BookmarkEngine::new(Arc::new(InMemoryPersistence::default()), None);

    let app = EngineRepositoryLocation::remote("b", "/srv/应用 app");
    let library = EngineRepositoryLocation::remote("b", "/srv/lib");
    let elsewhere = EngineRepositoryLocation::remote("box", "/srv/应用 app");
    let local = EngineRepositoryLocation::local("/tmp/b:repo");
    let drive = EngineRepositoryLocation::local(r"b:\srv\repo");

    let renamed_app = EngineRepositoryLocation::remote("new", "/srv/应用 app");
    let renamed_library = EngineRepositoryLocation::remote("new", "/srv/lib");

    let folder = bookmarks
        .add_folder("Servers", None, None)
        .expect("add Servers folder")
        .id;
    let _ = bookmarks.add(app.clone(), None, None);
    let _ = bookmarks.add(library.clone(), Some(&folder), None);
    let _ = bookmarks.add(elsewhere.clone(), None, None);
    let _ = bookmarks.add(local.clone(), None, None);
    bookmarks.mark_missing(&app, false);

    // 为四个仓库写入全部 6 项显示路径字典。
    let mut server_local = HashMap::new();
    let mut legacy_folders = HashMap::new();
    let mut view_modes = HashMap::new();

    for repo in [&app, &elsewhere, &local, &drive] {
        server_local.insert(
            repo.display_path(),
            HashMap::from([("folder".to_owned(), "/Volumes/app".to_owned())]),
        );
        legacy_folders.insert(repo.display_path(), "/Volumes/legacy".to_owned());
        view_modes.insert(repo.display_path(), 1);
        RemoteFetchTimesEngine::record("origin", repo, 1_000.0, &persistence);
        PullRequestServices::store(Some(HostingService::GitLab), repo, &persistence);
        BranchArchivingEngine::record_check(repo, &persistence, 1_000.0);
    }

    legacy_folders.insert(library.display_path(), "/Volumes/lib".to_owned());
    persistence.set_nested_string_dictionary(
        HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY,
        server_local,
    );
    persistence.set_string_dictionary(
        HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY,
        legacy_folders,
    );
    persistence.set_integer_dictionary(
        HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY,
        view_modes,
    );

    secrets
        .set_password(
            "secret",
            &format!("{}b", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX),
            "password",
        )
        .expect("set b password");
    secrets
        .set_password(
            "kept",
            &format!("{}box", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX),
            "password",
        )
        .expect("set box password");

    HostAliasRecordsEngine::rename("b", "new", &bookmarks, &persistence, &secrets);

    // 书签迁移并保持文件夹归属。
    let locations: Vec<EngineRepositoryLocation> = bookmarks
        .repositories()
        .into_iter()
        .filter_map(|item| item.location)
        .collect();
    assert_eq!(
        locations,
        vec![
            renamed_library.clone(),
            renamed_app.clone(),
            elsewhere.clone(),
            local.clone()
        ]
    );
    let lib_bookmark = bookmarks
        .bookmark_for_location(&renamed_library)
        .expect("renamed library");
    assert_eq!(bookmarks.parent_of(&lib_bookmark.id), Some(folder));
    assert!(!bookmarks.is_missing(&renamed_app));

    // 六类字典迁移并严格隔离 Windows 盘符与本机冒号路径。
    let migrated_local = persistence
        .nested_string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_LOCATIONS_KEY)
        .expect("serverLocalLocations");
    assert!(migrated_local.contains_key(&renamed_app.display_path()));
    assert!(!migrated_local.contains_key(&app.display_path()));
    assert!(migrated_local.contains_key(&elsewhere.display_path()));
    assert!(migrated_local.contains_key(&local.display_path()));
    assert!(migrated_local.contains_key(&drive.display_path()));

    let migrated_legacy = persistence
        .string_dictionary(HostAliasRecordsEngine::SERVER_LOCAL_FOLDERS_KEY)
        .expect("serverLocalFolders");
    assert_eq!(
        migrated_legacy
            .get(&renamed_library.display_path())
            .map(String::as_str),
        Some("/Volumes/lib")
    );
    assert!(!migrated_legacy.contains_key(&library.display_path()));
    assert!(migrated_legacy.contains_key(&drive.display_path()));

    let migrated_modes = persistence
        .integer_dictionary(HostAliasRecordsEngine::WORKING_COPY_VIEW_MODES_KEY)
        .expect("workingCopyViewModes");
    assert_eq!(migrated_modes.get(&renamed_app.display_path()), Some(&1));
    assert!(!migrated_modes.contains_key(&app.display_path()));
    assert_eq!(migrated_modes.get(&drive.display_path()), Some(&1));

    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &renamed_app, &persistence),
        Some(1_000.0)
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &app, &persistence),
        None
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &drive, &persistence),
        Some(1_000.0)
    );

    assert_eq!(
        PullRequestServices::stored(&renamed_app, &persistence),
        Some(HostingService::GitLab)
    );
    assert_eq!(PullRequestServices::stored(&app, &persistence), None);
    assert_eq!(
        PullRequestServices::stored(&local, &persistence),
        Some(HostingService::GitLab)
    );

    assert!(!BranchArchivingEngine::is_due(
        &renamed_app,
        &persistence,
        1_000.0
    ));
    assert!(BranchArchivingEngine::is_due(&app, &persistence, 1_000.0));
    assert!(!BranchArchivingEngine::is_due(
        &drive,
        &persistence,
        1_000.0
    ));

    // 安全凭据迁移。
    assert_eq!(
        secrets
            .password(
                &format!("{}new", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX),
                "password"
            )
            .as_deref(),
        Some("secret")
    );
    assert_eq!(
        secrets.password(
            &format!("{}b", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX),
            "password"
        ),
        None
    );
    assert_eq!(
        secrets
            .password(
                &format!("{}box", HostAliasRecordsEngine::REMOTE_KEYCHAIN_PREFIX),
                "password"
            )
            .as_deref(),
        Some("kept")
    );
}

#[test]
fn repository_handle_integrates_events_availability_disconnect_and_core_close() {
    use crate::ssh::SshConnectionState;
    use crate::undo::RepositoryState;
    use crate::working_copy::{DiffSide, FileChange, StatusEntry, StatusEntryKind};

    use super::diff_selection::{DiffHunkLineMeta, ReconcileHunkInput};
    use super::operation::WorkingCopyOperationKind;
    use super::repository_handle::RepositoryEngineEvent;
    use super::staging::{StagingPhase, StatusRowId};
    use super::undo::UndoEntry;
    use super::write_queue::{WriteQueueItemSpec, WriteQueueReason};

    let core = CoreEngine::in_memory();
    let handle_a = core.open_repository_handle();
    let handle_b = core.open_repository_handle();

    let events_a = Arc::new(Mutex::new(Vec::new()));
    let events_a_clone = Arc::clone(&events_a);
    let sub_a = handle_a.subscribe(Arc::new(move |event| {
        events_a_clone.lock().expect("events_a").push(event);
    }));
    assert_ne!(sub_a, 0);

    let local_a = EngineRepositoryLocation::local("/tmp/handle-repo-a");
    let remote_b = EngineRepositoryLocation::remote("prod", "/srv/repo-b");

    // 打开仓库后触发 Opened，且本机仓库立即可写。
    let (gen_1, cancelled_init, retired_init) = handle_a.open(local_a.clone());
    assert_eq!(gen_1, 1);
    assert!(cancelled_init.ended.is_empty());
    assert!(retired_init.is_empty());
    assert!(handle_a.can_write());
    assert!(handle_a.can_write_files());
    assert!(handle_a.can_toggle_staging());

    // handle_b 打开另一仓库，其写队列与撤销变更不应污染 handle_a。
    handle_b.open(remote_b.clone());
    assert!(!handle_b.can_write());
    assert_eq!(
        handle_b.update_connection_state(Some(SshConnectionState::Connected)),
        None
    );
    assert!(handle_b.can_write());

    let commit_op =
        super::operation::OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Commit);
    let empty_state = RepositoryState {
        head_branch: Some("refs/heads/main".to_owned()),
        head: None,
        references: BTreeMap::new(),
        peeled_references: BTreeMap::new(),
        branch_settings: Vec::new(),
        stashes: Vec::new(),
        index: "0".repeat(40),
        worktree: "0".repeat(40),
        entries: Vec::new(),
    };
    core.undo_history(&remote_b).record(UndoEntry::snapshot(
        commit_op.clone(),
        empty_state.clone(),
        empty_state.clone(),
        vec![],
        false,
    ));

    // staging、diff_selections、settings、write_queue 与 undo_history 事件均转发到 handle_a。
    let tracked = StatusEntry {
        kind: StatusEntryKind::Tracked,
        path: "file.txt".to_owned(),
        original_path: None,
        staged: None,
        unstaged: Some(FileChange::Modified),
        conflict: None,
    };
    let row = StatusRowId::from_entry(&tracked);
    assert!(
        handle_a
            .staging
            .submit(vec![tracked], true, handle_a.can_write())
    );
    assert!(handle_a.can_toggle_staging());

    // 正在执行其它修改工作区的写操作时锁定文件写入；staging 运行中时例外。
    assert!(core.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "exec-a".to_owned(),
        location: local_a.clone(),
        owner_id: Some(handle_a.id().to_owned()),
        owner_generation: Some(gen_1),
        operation: commit_op.clone(),
        is_background: false,
        touches_working_copy: true,
    }));
    assert!(handle_a.has_user_write());
    assert!(handle_a.is_working_copy_locked());
    assert!(!handle_a.can_write_files());
    assert!(!handle_a.can_toggle_staging());

    handle_a.staging.mark_started();
    assert!(!handle_a.is_working_copy_locked());
    assert!(handle_a.can_toggle_staging());

    // 完成暂存与写操作后刷新工作区快照，递增值并广播 WorkingCopyUpdated。
    assert!(handle_a.staging.dequeue_next().is_none());
    assert!(core.write_queue.finish(&local_a, "exec-a").is_none());
    assert_eq!(handle_a.record_working_copy_snapshot(3), 1);

    // 补丁选区发布与作用域切换事件。
    handle_a
        .diff_selections
        .set_scope(Some(row.clone()), DiffSide::Unstaged);
    let summary = handle_a.diff_selections.reconcile(&[ReconcileHunkInput {
        address: super::diff_selection::DiffHunkAddress {
            file_id: 1,
            hunk_id: 1,
        },
        raw: b"@@ -1 +1 @@\n-a\n+b\n",
        lines: &[DiffHunkLineMeta {
            id: 10,
            prefix: b'+',
            no_newline: false,
        }],
    }]);
    let model = &summary.active[0].1;
    model.activate(0, false);

    // 全局设置变更同步转发到句柄。
    core.settings
        .set_integer(super::settings::EngineSettingsKey::HISTORY_PAGE_SIZE, 500);

    // 撤销栈更新转发到句柄，并在切换仓库后跨关窗保留。
    let undo_a = handle_a.undo_history().expect("undo_a");
    undo_a.record(UndoEntry::snapshot(
        commit_op.clone(),
        empty_state.clone(),
        empty_state,
        vec![],
        false,
    ));

    // 校验 handle_a 收到了各类预期事件且未包含 remote_b 的噪声。
    {
        let recorded = events_a.lock().expect("events_a");
        assert!(recorded.iter().any(|e| matches!(
            e,
            RepositoryEngineEvent::Opened { location, generation: 1 } if location == &local_a
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            RepositoryEngineEvent::StagingChanged {
                phase: StagingPhase::Waiting,
                ..
            }
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            RepositoryEngineEvent::DiffSelectionChanged {
                hunk: Some(_),
                published_count: 1,
                ..
            }
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            RepositoryEngineEvent::WorkingCopyUpdated {
                revision: 1,
                entry_count: 3,
            }
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            RepositoryEngineEvent::SettingsChanged(s) if s.history_page_size == 500
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            RepositoryEngineEvent::WriteQueueChanged { location, is_idle: true, .. } if location == &local_a
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            RepositoryEngineEvent::UndoHistoryChanged {
                location,
                can_undo: true,
                can_redo: false,
            } if location == &local_a
        )));
        assert!(!recorded.iter().any(|e| match e {
            RepositoryEngineEvent::WriteQueueChanged { location, .. }
            | RepositoryEngineEvent::UndoHistoryChanged { location, .. } => location == &remote_b,
            _ => false,
        }));
    }

    // handle_b 排队一项后再模拟断线（Connected -> Reconnecting），应自动取消排队项。
    assert!(core.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "b-exec".to_owned(),
        location: remote_b.clone(),
        owner_id: Some(handle_b.id().to_owned()),
        owner_generation: Some(1),
        operation: commit_op.clone(),
        is_background: false,
        touches_working_copy: true,
    }));
    core.write_queue.enqueue(WriteQueueItemSpec {
        slot_id: 0,
        id: "b-wait".to_owned(),
        location: remote_b.clone(),
        owner_id: Some(handle_b.id().to_owned()),
        owner_generation: Some(1),
        operation: commit_op.clone(),
        is_background: false,
        touches_working_copy: true,
    });
    let disconnect_outcome = handle_b
        .update_connection_state(Some(SshConnectionState::Reconnecting))
        .expect("disconnect outcome");
    assert_eq!(disconnect_outcome.ended.len(), 1);
    assert_eq!(
        disconnect_outcome.ended[0].reason,
        WriteQueueReason::Disconnected
    );

    // 置为 None 不触发断线。
    assert_eq!(
        handle_b.update_connection_state(Some(SshConnectionState::Connected)),
        None
    );
    assert_eq!(handle_b.update_connection_state(None), None);

    // handle_a 切换到新仓库时取消自身排队写入、退役选区模型并递增代次。
    assert!(core.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "a-hold".to_owned(),
        location: local_a.clone(),
        owner_id: Some("other-win".to_owned()),
        owner_generation: Some(1),
        operation: commit_op.clone(),
        is_background: false,
        touches_working_copy: true,
    }));
    core.write_queue.enqueue(WriteQueueItemSpec {
        slot_id: 0,
        id: "a-mine".to_owned(),
        location: local_a.clone(),
        owner_id: Some(handle_a.id().to_owned()),
        owner_generation: Some(gen_1),
        operation: commit_op,
        is_background: false,
        touches_working_copy: true,
    });

    let local_c = EngineRepositoryLocation::local("/tmp/handle-repo-c");
    let (gen_2, cancelled_switch, retired_switch) = handle_a.open(local_c.clone());
    assert_eq!(gen_2, 2);
    assert_eq!(cancelled_switch.ended.len(), 1);
    assert_eq!(cancelled_switch.ended[0].id, "a-mine");
    assert_eq!(cancelled_switch.ended[0].reason, WriteQueueReason::Closed);
    assert!(!retired_switch.is_empty());

    // detach_repository 分离仓库后保留句柄供复用。
    let (gen_3, _, _) = handle_a.detach_repository();
    assert_eq!(gen_3, 3);
    assert_eq!(handle_a.location(), None);
    assert!(!handle_a.is_closed());

    // 重新打开后再次关闭 CoreEngine，应关闭全部活跃句柄与底层引擎。
    handle_a.open(local_a.clone());
    core.close();

    assert!(handle_a.is_closed());
    assert!(handle_b.is_closed());
    assert!(handle_a.close().is_none());
    assert_eq!(handle_a.subscribe(Arc::new(|_| {})), 0);
    assert_eq!(core.write_queue.subscribe(Arc::new(|_| {})), 0);

    // 跨关窗保留的撤销栈在关闭前依然保有记录。
    assert!(core.undo_history(&local_a).can_undo());
}

#[test]
fn staging_tail_window_keeps_checkboxes_unlocked_for_own_session_only() {
    use crate::working_copy::{FileChange, StatusEntry, StatusEntryKind};

    use super::operation::{OperationDescriptor, WorkingCopyOperationKind};
    use super::staging::{StagingPhase, StatusRowId};
    use super::write_queue::WriteQueueItemSpec;

    let core = CoreEngine::in_memory();
    let handle_a = core.open_repository_handle();
    let handle_b = core.open_repository_handle();
    let repo = EngineRepositoryLocation::local("/tmp/staging-tail-window");

    handle_a.open(repo.clone());
    handle_b.open(repo.clone());

    let file_a = StatusEntry {
        kind: StatusEntryKind::Tracked,
        path: "a.swift".to_owned(),
        original_path: None,
        staged: None,
        unstaged: Some(FileChange::Modified),
        conflict: None,
    };
    let file_b = StatusEntry {
        kind: StatusEntryKind::Tracked,
        path: "b.swift".to_owned(),
        original_path: None,
        staged: None,
        unstaged: Some(FileChange::Modified),
        conflict: None,
    };

    let stage_op = OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::Stage);

    // 本窗口启动暂存写操作并进入执行中。
    assert!(
        handle_a
            .staging
            .submit(vec![file_a.clone()], true, handle_a.can_write())
    );
    assert!(core.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "stage-own".to_owned(),
        location: repo.clone(),
        owner_id: Some(handle_a.id().to_owned()),
        owner_generation: Some(1),
        operation: stage_op,
        is_background: false,
        touches_working_copy: true,
    }));
    handle_a.staging.mark_started();

    // 队列出队完毕回到 “Idle”，但写队列槽位仍在结算撤销快照。
    assert!(handle_a.staging.dequeue_next().is_none());
    assert_eq!(handle_a.staging.phase(), StagingPhase::Idle);

    // 本窗口仍允许继续勾选，且不会因此触发列表变灰锁定。
    assert!(!handle_a.is_working_copy_locked());
    assert!(!handle_a.can_write_files());
    assert!(handle_a.can_toggle_staging());

    // 在该收尾窗口内提交新文件，不清空前一批未刷新的覆盖并返回 “true” 排入下一写队列批次。
    assert!(
        handle_a
            .staging
            .submit(vec![file_b.clone()], true, handle_a.can_write())
    );
    assert_eq!(handle_a.staging.phase(), StagingPhase::Waiting);
    assert!(
        handle_a
            .staging
            .is_row_busy(&StatusRowId::from_entry(&file_a))
    );
    assert!(
        handle_a
            .staging
            .is_row_busy(&StatusRowId::from_entry(&file_b))
    );

    // 同时打开同仓库的另一窗口必须被锁定并禁用勾选框。
    assert!(handle_b.is_working_copy_locked());
    assert!(!handle_b.can_write_files());
    assert!(!handle_b.can_toggle_staging());

    // 同一窗口按块应用（非 Stage / Unstage）仍正常锁定其它行勾选框。
    assert!(core.write_queue.finish(&repo, "stage-own").is_none());
    assert!(core.write_queue.begin(WriteQueueItemSpec {
        slot_id: 0,
        id: "stage-chunk-own".to_owned(),
        location: repo.clone(),
        owner_id: Some(handle_a.id().to_owned()),
        owner_generation: Some(1),
        operation: OperationDescriptor::WorkingCopy(WorkingCopyOperationKind::StageChunk),
        is_background: false,
        touches_working_copy: true,
    }));
    assert!(handle_a.is_working_copy_locked());
    assert!(!handle_a.can_toggle_staging());

    assert!(core.write_queue.finish(&repo, "stage-chunk-own").is_none());
    core.close();
}

#[test]
fn windows_repository_storage_keys_converge_across_variants_and_preserve_legacy_data() {
    use crate::foundation::sha256_hex;

    let temp_dir = TempDir::new("spooky-win-storage-keys");
    let baseline_dir = temp_dir.path.join("Baselines");
    let persistence = InMemoryPersistence::new(temp_dir.path.clone(), temp_dir.path.join("Caches"));

    let win_backslash = EngineRepositoryLocation::local(r"C:\Work\Repo");
    let win_forward = EngineRepositoryLocation::local("c:/work/repo/");
    let win_verbatim = EngineRepositoryLocation::local(r"\\?\C:\Work\Repo");
    let posix_repo = EngineRepositoryLocation::local("/Users/alice/Repo");
    let remote_repo = EngineRepositoryLocation::remote("dev", "/srv/Repo");

    // 1. `ActivityBaselineArchive`：POSIX / Remote 保持原有 `display_path` 哈希文件名；
    //    Windows 异形路径收敛至同一规范文件并兼容回退读取与清理历史旧文件。
    let baseline_archive = ActivityBaselineArchive::new(baseline_dir.clone());

    assert_eq!(
        baseline_archive.file_path(&posix_repo),
        baseline_dir.join(format!(
            "{}.json",
            sha256_hex(&[posix_repo.display_path().as_bytes()])
        ))
    );
    assert_eq!(
        baseline_archive.file_path(&remote_repo),
        baseline_dir.join(format!(
            "{}.json",
            sha256_hex(&[remote_repo.display_path().as_bytes()])
        ))
    );
    assert_eq!(
        baseline_archive.file_path(&win_backslash),
        baseline_archive.file_path(&win_forward)
    );
    assert_eq!(
        baseline_archive.file_path(&win_backslash),
        baseline_archive.file_path(&win_verbatim)
    );

    // 模拟历史版本以未归一 `display_path` 写入的旧基准文件。
    let legacy_baseline_path = baseline_dir.join(format!(
        "{}.json",
        sha256_hex(&[win_backslash.display_path().as_bytes()])
    ));
    assert_ne!(
        legacy_baseline_path,
        baseline_archive.file_path(&win_backslash)
    );

    std::fs::create_dir_all(&baseline_dir).expect("create baseline dir");
    let legacy_json = serde_json::json!({
        "repository": { "kind": "local", "path": r"C:\Work\Repo" },
        "inventories": {
            "branches": { "refs/heads/main": "digest-1" }
        }
    });
    std::fs::write(
        &legacy_baseline_path,
        serde_json::to_vec(&legacy_json).expect("encode legacy baseline"),
    )
    .expect("write legacy baseline");

    // 以另一异形路径读回时必须回退命中历史旧文件。
    let loaded_from_legacy = baseline_archive.load(&win_forward);
    assert_eq!(
        loaded_from_legacy.get(&ActivityInventory::Branches),
        Some(&HashMap::from([(
            "refs/heads/main".to_owned(),
            "digest-1".to_owned(),
        )]))
    );

    // 写入新分组后，应合并保留旧分组到规范文件，并顺带清理旧文件杜绝双份残留。
    baseline_archive.save(
        &HashMap::from([(
            ActivityInventory::Stashes,
            HashMap::from([("stash-1".to_owned(), "digest-s".to_owned())]),
        )]),
        &win_forward,
    );
    assert!(baseline_archive.file_path(&win_backslash).exists());
    assert!(!legacy_baseline_path.exists());

    let loaded_merged = baseline_archive.load(&win_verbatim);
    assert_eq!(
        loaded_merged.get(&ActivityInventory::Branches),
        Some(&HashMap::from([(
            "refs/heads/main".to_owned(),
            "digest-1".to_owned(),
        )]))
    );
    assert_eq!(
        loaded_merged.get(&ActivityInventory::Stashes),
        Some(&HashMap::from([(
            "stash-1".to_owned(),
            "digest-s".to_owned(),
        )]))
    );

    // `ActivityEngine` 跨异形 Windows 路径计算增减时必须共享同一基准，不产生虚假新增。
    let activity_engine = ActivityEngine::new(None, Some(baseline_dir.clone()), None);
    let branches_map = HashMap::from([("refs/heads/main".to_owned(), "digest-1".to_owned())]);
    assert_eq!(
        activity_engine.changes(
            &win_backslash,
            ActivityInventory::Branches,
            branches_map.clone()
        ),
        ActivityChangeCounts {
            updated: 0,
            added: 0,
            deleted: 0,
        }
    );
    assert_eq!(
        activity_engine.changes(&win_forward, ActivityInventory::Branches, branches_map),
        ActivityChangeCounts {
            updated: 0,
            added: 0,
            deleted: 0,
        }
    );

    // 模拟历史旧文件与规范文件同时存在，调用 `delete` 必须一并清除两份文件。
    std::fs::write(
        &legacy_baseline_path,
        serde_json::to_vec(&legacy_json).expect("encode legacy baseline for delete"),
    )
    .expect("write legacy baseline for delete");
    assert!(baseline_archive.file_path(&win_backslash).exists());
    assert!(legacy_baseline_path.exists());

    baseline_archive.delete(&win_forward);
    assert!(!baseline_archive.file_path(&win_backslash).exists());
    assert!(!legacy_baseline_path.exists());
    assert!(baseline_archive.load(&win_backslash).is_empty());

    // 2. `PullRequestServices`：回退读旧键、更新收敛清理全部异形重复键、删除彻底清零。
    persistence.set_string_dictionary(
        PullRequestServices::KEY,
        HashMap::from([
            (r"C:\Work\Repo".to_owned(), "github".to_owned()),
            ("C:/Work/Repo/".to_owned(), "github".to_owned()),
            ("/Users/alice/Repo".to_owned(), "gitlab".to_owned()),
            ("dev:/srv/Repo".to_owned(), "github".to_owned()),
        ]),
    );

    assert_eq!(
        PullRequestServices::stored(&win_forward, &persistence),
        Some(HostingService::GitHub)
    );
    assert_eq!(
        PullRequestServices::stored(&posix_repo, &persistence),
        Some(HostingService::GitLab)
    );
    assert_eq!(
        PullRequestServices::stored(&remote_repo, &persistence),
        Some(HostingService::GitHub)
    );

    PullRequestServices::store(Some(HostingService::GitLab), &win_verbatim, &persistence);
    let services_dict = persistence
        .string_dictionary(PullRequestServices::KEY)
        .expect("services dict");
    assert_eq!(
        services_dict.get(r"c:\work\repo").map(String::as_str),
        Some("gitlab")
    );
    assert!(!services_dict.contains_key(r"C:\Work\Repo"));
    assert!(!services_dict.contains_key("C:/Work/Repo/"));
    assert_eq!(
        services_dict.get("/Users/alice/Repo").map(String::as_str),
        Some("gitlab")
    );
    assert_eq!(
        services_dict.get("dev:/srv/Repo").map(String::as_str),
        Some("github")
    );

    PullRequestServices::store(None, &win_backslash, &persistence);
    assert_eq!(
        PullRequestServices::stored(&win_forward, &persistence),
        None
    );
    let services_after_delete = persistence
        .string_dictionary(PullRequestServices::KEY)
        .expect("services dict after delete");
    assert!(!services_after_delete.contains_key(r"c:\work\repo"));

    // 3. `BranchArchivingEngine`：回退取异形旧键最大时间戳，写入时单调迁移并清理旧键。
    persistence.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([
            (r"C:\Work\Repo".to_owned(), 2_000.0),
            ("C:/Work/Repo/".to_owned(), 1_500.0),
            ("/Users/alice/Repo".to_owned(), 5_000.0),
        ]),
    );

    assert!(!BranchArchivingEngine::is_due(
        &win_forward,
        &persistence,
        2_000.0 + 3_600.0,
    ));

    // 传入较旧时间戳时必须单调保留历史最大值 2,000.0 并清理异形重复键。
    BranchArchivingEngine::record_check(&win_verbatim, &persistence, 1_800.0);
    let checks_dict = persistence
        .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
        .expect("checks dict");
    assert_eq!(checks_dict.get(r"c:\work\repo"), Some(&2_000.0));
    assert!(!checks_dict.contains_key(r"C:\Work\Repo"));
    assert!(!checks_dict.contains_key("C:/Work/Repo/"));
    assert_eq!(checks_dict.get("/Users/alice/Repo"), Some(&5_000.0));

    // 4. `RemoteFetchTimesEngine`：回退合并历史异形键中所有远端，写入时迁入规范键并清除旧键。
    persistence.set_nested_double_dictionary(
        RemoteFetchTimesEngine::KEY,
        HashMap::from([
            (
                r"C:\Work\Repo".to_owned(),
                HashMap::from([
                    ("origin".to_owned(), 1_000.0),
                    ("upstream".to_owned(), 900.0),
                ]),
            ),
            (
                "C:/Work/Repo/".to_owned(),
                HashMap::from([("origin".to_owned(), 1_200.0)]),
            ),
            (
                "dev:/srv/Repo".to_owned(),
                HashMap::from([("origin".to_owned(), 700.0)]),
            ),
        ]),
    );

    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &win_forward, &persistence),
        Some(1_200.0)
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("upstream", &win_forward, &persistence),
        Some(900.0)
    );
    assert_eq!(
        RemoteFetchTimesEngine::due_remotes(
            &["origin".to_owned(), "upstream".to_owned()],
            &win_verbatim,
            1_250.0,
            300,
            false,
            &persistence,
        ),
        vec!["upstream".to_owned()]
    );

    RemoteFetchTimesEngine::record("origin", &win_forward, 1_500.0, &persistence);
    let fetches_dict = persistence
        .nested_double_dictionary(RemoteFetchTimesEngine::KEY)
        .expect("fetches dict");
    assert!(!fetches_dict.contains_key(r"C:\Work\Repo"));
    assert!(!fetches_dict.contains_key("C:/Work/Repo/"));
    assert_eq!(
        fetches_dict
            .get(r"c:\work\repo")
            .and_then(|map| map.get("origin")),
        Some(&1_500.0)
    );
    assert_eq!(
        fetches_dict
            .get(r"c:\work\repo")
            .and_then(|map| map.get("upstream")),
        Some(&900.0)
    );
    assert_eq!(
        fetches_dict
            .get("dev:/srv/Repo")
            .and_then(|map| map.get("origin")),
        Some(&700.0)
    );
}

#[test]
fn nested_double_dict_empty_legacy_outer_key_removal_replays_after_lock_contention() {
    use super::file_persistence::FilePersistence;
    use super::file_persistence::wire::STORAGE_LOCK_FILE_NAME;

    let temp_dir = TempDir::new("spooky-win-nested-empty-replay");
    let support_dir = temp_dir.path.join("Support");
    let caches_dir = temp_dir.path.join("Caches");
    std::fs::create_dir_all(&support_dir).expect("create support dir");

    let persistence = FilePersistence::new(support_dir.clone(), caches_dir.clone());
    let win_repo = EngineRepositoryLocation::local("c:/work/repo/");

    // 先在磁盘写入含空旧外层键 `C:\Work\Repo: {}` 与规范外层键的嵌套浮点字典。
    persistence.set_nested_double_dictionary(
        RemoteFetchTimesEngine::KEY,
        HashMap::from([
            (r"C:\Work\Repo".to_owned(), HashMap::new()),
            (
                r"c:\work\repo".to_owned(),
                HashMap::from([("origin".to_owned(), 100.0)]),
            ),
        ]),
    );

    // 用同名目录占位阻塞 `.storage.lock`，迫使下一次移除空旧外层键的更新进入离线挂起队列。
    let lock_path = support_dir.join(STORAGE_LOCK_FILE_NAME);
    let _ = std::fs::remove_file(&lock_path);
    std::fs::create_dir(&lock_path).expect("block storage lock with dir");

    RemoteFetchTimesEngine::record("origin", &win_repo, 200.0, persistence.as_ref());

    // 解除目录锁占位并冲刷挂起队列，随后以全新持久化实例重读磁盘验证空旧外层键已彻底消失。
    std::fs::remove_dir(&lock_path).expect("unblock storage lock dir");

    assert!(persistence.flush_pending_writes());

    let reopened = FilePersistence::new(support_dir, caches_dir);
    let disk_map = reopened
        .nested_double_dictionary(RemoteFetchTimesEngine::KEY)
        .expect("reopened remoteLastFetch");

    assert!(
        !disk_map.contains_key(r"C:\Work\Repo"),
        "empty legacy outer key must be removed from disk after offline replay: {disk_map:?}"
    );
    assert_eq!(
        disk_map
            .get(r"c:\work\repo")
            .and_then(|inner| inner.get("origin")),
        Some(&200.0)
    );

    // 并发保护：离线挂起删除空外层键期间若另一实例向该外层键写入了新远端，重放时不得误删并发新数据。
    let peer_support = temp_dir.path.join("SupportConcurrent");
    let peer_caches = temp_dir.path.join("CachesConcurrent");
    std::fs::create_dir_all(&peer_support).expect("create peer support dir");

    let inst_a = FilePersistence::new(peer_support.clone(), peer_caches.clone());
    let inst_b = FilePersistence::new(peer_support.clone(), peer_caches.clone());

    inst_a.set_nested_double_dictionary(
        RemoteFetchTimesEngine::KEY,
        HashMap::from([
            (r"C:\Work\Repo".to_owned(), HashMap::new()),
            (
                r"c:\work\repo".to_owned(),
                HashMap::from([("origin".to_owned(), 100.0)]),
            ),
        ]),
    );

    let peer_lock = peer_support.join(STORAGE_LOCK_FILE_NAME);
    let _ = std::fs::remove_file(&peer_lock);
    std::fs::create_dir(&peer_lock).expect("block peer lock");

    RemoteFetchTimesEngine::record("origin", &win_repo, 250.0, inst_a.as_ref());

    std::fs::remove_dir(&peer_lock).expect("unblock peer lock");

    // 解锁后另一实例抢先在旧外层键写入了新远端时间戳，随后 inst_a 重放不得将其抹除。
    inst_b.set_nested_double_dictionary_entry(
        RemoteFetchTimesEngine::KEY,
        r"C:\Work\Repo",
        "upstream",
        Some(500.0),
    );

    assert!(inst_a.flush_pending_writes());

    let verified = FilePersistence::new(peer_support, peer_caches);
    let verified_map = verified
        .nested_double_dictionary(RemoteFetchTimesEngine::KEY)
        .expect("verified map");
    assert_eq!(
        verified_map
            .get(r"C:\Work\Repo")
            .and_then(|inner| inner.get("upstream")),
        Some(&500.0),
        "replaying empty outer key removal must not clobber concurrently added inner entries"
    );
    assert_eq!(
        verified_map
            .get(r"c:\work\repo")
            .and_then(|inner| inner.get("origin")),
        Some(&250.0)
    );
}

#[test]
fn windows_storage_reads_and_atomic_merges_prevent_resurrection_and_lost_updates() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// 可注入并发写入与分步写失败的测试持久化包装器，用于验证单次锁内原子合并与防旧值复活。
    struct FaultInjectingPersistence {
        /// 底层内存持久化端口。
        inner: InMemoryPersistence,

        /// 写入计数器（达到故障阈值时跳过后续写盘模拟崩溃中断）。
        write_calls: AtomicUsize,

        /// 允许执行的写操作上限（`0` 表示不限制）。
        fail_after_writes: AtomicUsize,

        /// 读完浮点字典后一次性注入外部并发写入到旧键。
        inject_double_on_read: AtomicBool,

        /// 读完嵌套浮点字典后一次性注入外部并发写入到旧键。
        inject_nested_on_read: AtomicBool,
    }

    impl FaultInjectingPersistence {
        /// 构造包装器。
        fn new() -> Self {
            Self {
                inner: InMemoryPersistence::default(),
                write_calls: AtomicUsize::new(0),
                fail_after_writes: AtomicUsize::new(0),
                inject_double_on_read: AtomicBool::new(false),
                inject_nested_on_read: AtomicBool::new(false),
            }
        }

        /// 判断本次写操作是否允许落盘。
        fn allow_write(&self) -> bool {
            let limit = self.fail_after_writes.load(Ordering::SeqCst);
            let current = self.write_calls.fetch_add(1, Ordering::SeqCst) + 1;
            limit == 0 || current <= limit
        }
    }

    impl PersistencePort for FaultInjectingPersistence {
        fn application_support_directory(&self) -> PathBuf {
            self.inner.application_support_directory()
        }

        fn caches_directory(&self) -> PathBuf {
            self.inner.caches_directory()
        }

        fn bool(&self, key: &str) -> Option<bool> {
            self.inner.bool(key)
        }

        fn integer(&self, key: &str) -> Option<i64> {
            self.inner.integer(key)
        }

        fn double(&self, key: &str) -> Option<f64> {
            self.inner.double(key)
        }

        fn string(&self, key: &str) -> Option<String> {
            self.inner.string(key)
        }

        fn string_array(&self, key: &str) -> Option<Vec<String>> {
            self.inner.string_array(key)
        }

        fn data(&self, key: &str) -> Option<Vec<u8>> {
            self.inner.data(key)
        }

        fn date(&self, key: &str) -> Option<f64> {
            self.inner.date(key)
        }

        fn string_pairs(&self, key: &str) -> Option<Vec<Vec<String>>> {
            self.inner.string_pairs(key)
        }

        fn string_dictionary(&self, key: &str) -> Option<HashMap<String, String>> {
            self.inner.string_dictionary(key)
        }

        fn integer_dictionary(&self, key: &str) -> Option<HashMap<String, i64>> {
            self.inner.integer_dictionary(key)
        }

        fn double_dictionary(&self, key: &str) -> Option<HashMap<String, f64>> {
            let snapshot = self.inner.double_dictionary(key);

            if key == BranchArchivingEngine::LAST_CHECK_KEY
                && self.inject_double_on_read.swap(false, Ordering::SeqCst)
            {
                // 模拟锁外读之后、持锁更新之前，另一实例往旧键写入了更大时间戳 `3_000.0`。
                self.inner
                    .set_double_dictionary_entry(key, r"C:\Work\Repo", Some(3_000.0));
            }

            snapshot
        }

        fn nested_double_dictionary(
            &self,
            key: &str,
        ) -> Option<HashMap<String, HashMap<String, f64>>> {
            let snapshot = self.inner.nested_double_dictionary(key);

            if key == RemoteFetchTimesEngine::KEY
                && self.inject_nested_on_read.swap(false, Ordering::SeqCst)
            {
                // 模拟锁外读之后、持锁更新之前，另一实例往旧键写入了新远端与更大时间戳。
                self.inner.set_nested_double_dictionary_entry(
                    key,
                    r"C:\Work\Repo",
                    "origin",
                    Some(3_000.0),
                );
                self.inner.set_nested_double_dictionary_entry(
                    key,
                    r"C:\Work\Repo",
                    "mirror",
                    Some(2_500.0),
                );
            }

            snapshot
        }

        fn nested_string_dictionary(
            &self,
            key: &str,
        ) -> Option<HashMap<String, HashMap<String, String>>> {
            self.inner.nested_string_dictionary(key)
        }

        fn set_bool(&self, key: &str, value: bool) {
            self.inner.set_bool(key, value);
        }

        fn set_integer(&self, key: &str, value: i64) {
            self.inner.set_integer(key, value);
        }

        fn set_double(&self, key: &str, value: f64) {
            self.inner.set_double(key, value);
        }

        fn set_string(&self, key: &str, value: String) {
            self.inner.set_string(key, value);
        }

        fn set_string_array(&self, key: &str, value: Vec<String>) {
            self.inner.set_string_array(key, value);
        }

        fn set_data(&self, key: &str, value: Vec<u8>) {
            self.inner.set_data(key, value);
        }

        fn set_date(&self, key: &str, value: f64) {
            self.inner.set_date(key, value);
        }

        fn set_string_pairs(&self, key: &str, value: Vec<Vec<String>>) {
            self.inner.set_string_pairs(key, value);
        }

        fn set_string_dictionary(&self, key: &str, value: HashMap<String, String>) {
            if self.allow_write() {
                self.inner.set_string_dictionary(key, value);
            }
        }

        fn set_integer_dictionary(&self, key: &str, value: HashMap<String, i64>) {
            self.inner.set_integer_dictionary(key, value);
        }

        fn set_double_dictionary(&self, key: &str, value: HashMap<String, f64>) {
            if self.allow_write() {
                self.inner.set_double_dictionary(key, value);
            }
        }

        fn set_nested_double_dictionary(
            &self,
            key: &str,
            value: HashMap<String, HashMap<String, f64>>,
        ) {
            if self.allow_write() {
                self.inner.set_nested_double_dictionary(key, value);
            }
        }

        fn set_nested_string_dictionary(
            &self,
            key: &str,
            value: HashMap<String, HashMap<String, String>>,
        ) {
            self.inner.set_nested_string_dictionary(key, value);
        }

        fn remove_object(&self, key: &str) {
            self.inner.remove_object(key);
        }

        fn update_string_dictionary_with_status(
            &self,
            key: &str,
            _allow_pending_queue: bool,
            mutator: &mut dyn FnMut(HashMap<String, String>) -> Option<HashMap<String, String>>,
        ) -> super::ports::DictionaryUpdateStatus {
            let Some(current) = self.inner.string_dictionary(key) else {
                return super::ports::DictionaryUpdateStatus::Unchanged;
            };

            if let Some(next) = mutator(current) {
                if self.allow_write() {
                    self.inner.set_string_dictionary(key, next);
                    super::ports::DictionaryUpdateStatus::Persisted
                } else {
                    super::ports::DictionaryUpdateStatus::QueuedPending
                }
            } else {
                super::ports::DictionaryUpdateStatus::Unchanged
            }
        }

        fn update_double_dictionary_with_status(
            &self,
            key: &str,
            _allow_pending_queue: bool,
            mutator: &mut dyn FnMut(HashMap<String, f64>) -> Option<HashMap<String, f64>>,
        ) -> super::ports::DictionaryUpdateStatus {
            let Some(current) = self.inner.double_dictionary(key) else {
                return super::ports::DictionaryUpdateStatus::Unchanged;
            };

            if let Some(next) = mutator(current) {
                if self.allow_write() {
                    self.inner.set_double_dictionary(key, next);
                    super::ports::DictionaryUpdateStatus::Persisted
                } else {
                    super::ports::DictionaryUpdateStatus::QueuedPending
                }
            } else {
                super::ports::DictionaryUpdateStatus::Unchanged
            }
        }

        fn update_nested_double_dictionary_with_status(
            &self,
            key: &str,
            _allow_pending_queue: bool,
            mutator: super::ports::NestedDoubleMapMutator<'_>,
        ) -> super::ports::DictionaryUpdateStatus {
            let Some(current) = self.inner.nested_double_dictionary(key) else {
                return super::ports::DictionaryUpdateStatus::Unchanged;
            };

            if let Some(next) = mutator(current) {
                if self.allow_write() {
                    self.inner.set_nested_double_dictionary(key, next);
                    super::ports::DictionaryUpdateStatus::Persisted
                } else {
                    super::ports::DictionaryUpdateStatus::QueuedPending
                }
            } else {
                super::ports::DictionaryUpdateStatus::Unchanged
            }
        }
    }

    let win_repo = EngineRepositoryLocation::local("c:/work/repo/");

    // 1. `PullRequestServices::store(None, ...)` 必须在单次写盘内原子移除规范键与所有旧键，
    // 即使只允许 1 次写盘也不得先删规范键留下旧键导致复活。
    let pr_port = FaultInjectingPersistence::new();
    pr_port.inner.set_string_dictionary(
        PullRequestServices::KEY,
        HashMap::from([
            (r"c:\work\repo".to_owned(), "gitlab".to_owned()),
            (r"C:\Work\Repo".to_owned(), "github".to_owned()),
        ]),
    );
    pr_port.fail_after_writes.store(1, Ordering::SeqCst);

    PullRequestServices::store(None, &win_repo, &pr_port);
    assert_eq!(
        PullRequestServices::stored(&win_repo, &pr_port),
        None,
        "deleting PullRequestServices must atomically remove canonical and legacy keys"
    );
    assert_eq!(pr_port.write_calls.load(Ordering::SeqCst), 1);

    // 2. `BranchArchivingEngine::is_due` 与 `RemoteFetchTimesEngine::last_fetch` 不得因命中规范键就忽略并存旧键的更大时间戳。
    let read_port = InMemoryPersistence::default();
    read_port.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([
            (r"c:\work\repo".to_owned(), 1_000.0),
            (r"C:\Work\Repo".to_owned(), 50_000.0),
        ]),
    );
    assert!(
        !BranchArchivingEngine::is_due(&win_repo, &read_port, 50_000.0 + 1_000.0,),
        "is_due must take max across canonical and legacy Windows keys"
    );

    read_port.set_nested_double_dictionary(
        RemoteFetchTimesEngine::KEY,
        HashMap::from([
            (
                r"c:\work\repo".to_owned(),
                HashMap::from([("origin".to_owned(), 1_000.0)]),
            ),
            (
                r"C:\Work\Repo".to_owned(),
                HashMap::from([("origin".to_owned(), 2_000.0)]),
            ),
        ]),
    );
    assert_eq!(
        RemoteFetchTimesEngine::last_fetch("origin", &win_repo, &read_port),
        Some(2_000.0),
        "last_fetch must take max across canonical and legacy Windows keys"
    );

    // 3. `BranchArchivingEngine::record_check` 与 `RemoteFetchTimesEngine::record` 必须在单次锁内闭包重读最新字典并合并，
    // 不得丢失锁外读之后并发写入旧键的更大时间戳或新远端。
    let merge_port = FaultInjectingPersistence::new();
    merge_port.inner.set_double_dictionary(
        BranchArchivingEngine::LAST_CHECK_KEY,
        HashMap::from([
            (r"c:\work\repo".to_owned(), 1_000.0),
            (r"C:\Work\Repo".to_owned(), 1_200.0),
        ]),
    );
    merge_port
        .inject_double_on_read
        .store(true, Ordering::SeqCst);

    BranchArchivingEngine::record_check(&win_repo, &merge_port, 1_500.0);
    let merged_checks = merge_port
        .inner
        .double_dictionary(BranchArchivingEngine::LAST_CHECK_KEY)
        .expect("merged checks");
    assert_eq!(merged_checks.get(r"c:\work\repo"), Some(&3_000.0));
    assert!(!merged_checks.contains_key(r"C:\Work\Repo"));

    merge_port.inner.set_nested_double_dictionary(
        RemoteFetchTimesEngine::KEY,
        HashMap::from([
            (
                r"c:\work\repo".to_owned(),
                HashMap::from([("origin".to_owned(), 1_000.0)]),
            ),
            (
                r"C:\Work\Repo".to_owned(),
                HashMap::from([("origin".to_owned(), 1_200.0)]),
            ),
        ]),
    );
    merge_port
        .inject_nested_on_read
        .store(true, Ordering::SeqCst);

    RemoteFetchTimesEngine::record("origin", &win_repo, 1_500.0, &merge_port);
    let merged_fetches = merge_port
        .inner
        .nested_double_dictionary(RemoteFetchTimesEngine::KEY)
        .expect("merged fetches");
    assert!(!merged_fetches.contains_key(r"C:\Work\Repo"));
    assert_eq!(
        merged_fetches
            .get(r"c:\work\repo")
            .and_then(|inner| inner.get("origin")),
        Some(&3_000.0)
    );
    assert_eq!(
        merged_fetches
            .get(r"c:\work\repo")
            .and_then(|inner| inner.get("mirror")),
        Some(&2_500.0)
    );
}

#[test]
fn activity_baseline_load_symmetrically_merges_canonical_and_multiple_legacy_files() {
    use crate::foundation::sha256_hex;

    let temp_dir = TempDir::new("spooky-win-baseline-merge-load");
    let baseline_dir = temp_dir.path.join("Baselines");
    std::fs::create_dir_all(&baseline_dir).expect("create baseline dir");

    let archive = ActivityBaselineArchive::new(baseline_dir.clone());
    let win_a = EngineRepositoryLocation::local(r"C:\Work\Repo");
    let win_b = EngineRepositoryLocation::local("C:/Work/Repo/");
    let win_query = EngineRepositoryLocation::local(r"\\?\C:\Work\Repo");

    // 写入两份历史异形旧文件（分别保存 `Branches` 与 `Stashes`）及一份规范文件（保存 `Remotes` 与覆盖版 `Branches`）。
    let legacy_a = baseline_dir.join(format!(
        "{}.json",
        sha256_hex(&[win_a.display_path().as_bytes()])
    ));
    let legacy_b = baseline_dir.join(format!(
        "{}.json",
        sha256_hex(&[win_b.display_path().as_bytes()])
    ));

    std::fs::write(
        &legacy_a,
        serde_json::to_vec(&serde_json::json!({
            "repository": { "kind": "local", "path": r"C:\Work\Repo" },
            "inventories": {
                "branches": { "refs/heads/main": "legacy-branch-digest" }
            }
        }))
        .expect("encode legacy a"),
    )
    .expect("write legacy a");

    std::fs::write(
        &legacy_b,
        serde_json::to_vec(&serde_json::json!({
            "repository": { "kind": "local", "path": "C:/Work/Repo/" },
            "inventories": {
                "stashes": { "stash-0": "legacy-stash-digest" }
            }
        }))
        .expect("encode legacy b"),
    )
    .expect("write legacy b");

    // 1. 尚无规范文件时，`load` 必须合并两份历史旧文件的全部清单分组。
    let loaded_two_legacy = archive.load(&win_query);
    assert_eq!(
        loaded_two_legacy.get(&ActivityInventory::Branches),
        Some(&HashMap::from([(
            "refs/heads/main".to_owned(),
            "legacy-branch-digest".to_owned(),
        )]))
    );
    assert_eq!(
        loaded_two_legacy.get(&ActivityInventory::Stashes),
        Some(&HashMap::from([(
            "stash-0".to_owned(),
            "legacy-stash-digest".to_owned(),
        )]))
    );

    // 2. 规范文件已存在且只含部分分组时，`load` 必须优先保留规范文件已有分组并从旧文件补齐缺失分组。
    let canonical_path = archive.file_path(&win_query);
    std::fs::write(
        &canonical_path,
        serde_json::to_vec(&serde_json::json!({
            "repository": { "kind": "local", "path": r"c:\work\repo" },
            "inventories": {
                "branches": { "refs/heads/main": "canonical-branch-digest" },
                "remotes": { "origin": "canonical-remote-digest" }
            }
        }))
        .expect("encode canonical"),
    )
    .expect("write canonical");

    let loaded_with_canonical = archive.load(&win_query);
    assert_eq!(
        loaded_with_canonical.get(&ActivityInventory::Branches),
        Some(&HashMap::from([(
            "refs/heads/main".to_owned(),
            "canonical-branch-digest".to_owned(),
        )]))
    );
    assert_eq!(
        loaded_with_canonical.get(&ActivityInventory::Remotes),
        Some(&HashMap::from([(
            "origin".to_owned(),
            "canonical-remote-digest".to_owned(),
        )]))
    );
    assert_eq!(
        loaded_with_canonical.get(&ActivityInventory::Stashes),
        Some(&HashMap::from([(
            "stash-0".to_owned(),
            "legacy-stash-digest".to_owned(),
        )]))
    );
}
