//! 视图引用、仓库位置解析、导航历史栈与 `spooky://` / GitHub Desktop 链接单元测试。

use super::*;

#[test]
fn parses_and_compares_local_and_remote_locations_across_platforms() {
    assert_eq!(
        NavRepositoryLocation::parse_display_path("b:/srv/app", None, true),
        Some(NavRepositoryLocation::Remote {
            host: "b".to_owned(),
            path: "/srv/app".to_owned(),
        })
    );

    assert_eq!(
        NavRepositoryLocation::parse_display_path("C:/Project/Repo", None, false),
        Some(NavRepositoryLocation::Local {
            path: "C:/Project/Repo".to_owned(),
        })
    );

    assert_eq!(
        NavRepositoryLocation::parse_display_path(r"C:\Project\Repo", None, true),
        Some(NavRepositoryLocation::Local {
            path: r"C:\Project\Repo".to_owned(),
        })
    );

    assert_eq!(
        NavRepositoryLocation::parse_display_path(r"\\server\share\repo", None, true),
        Some(NavRepositoryLocation::Local {
            path: r"\\server\share\repo".to_owned(),
        })
    );

    assert_eq!(
        NavRepositoryLocation::parse_display_path(
            "C:/Project/Repo",
            Some(LocationKind::Local),
            true
        ),
        Some(NavRepositoryLocation::Local {
            path: "C:/Project/Repo".to_owned(),
        })
    );

    assert_eq!(
        NavRepositoryLocation::parse_display_path("/tmp/repo", Some(LocationKind::Remote), true),
        None
    );

    let local_nfd = NavRepositoryLocation::Local {
        path: "/tmp/e\u{301}".to_owned(),
    };

    let local_nfc = NavRepositoryLocation::Local {
        path: "/tmp/é".to_owned(),
    };

    assert!(local_nfd.matches_canonical(&local_nfc));

    let remote_nfd = NavRepositoryLocation::Remote {
        host: "srv".to_owned(),
        path: "/srv/e\u{301}".to_owned(),
    };

    let remote_nfc = NavRepositoryLocation::Remote {
        host: "srv".to_owned(),
        path: "/srv/é".to_owned(),
    };

    // 远端路径按原始 UTF-8 字节区分，不做 NFC 等价折叠
    assert!(!remote_nfd.matches_canonical(&remote_nfc));

    // Windows 大小写不敏感与斜杠归一规则下，本机等价路径匹配，远端仍严格区分大小写。
    let win_a = NavRepositoryLocation::Local {
        path: r"C:\Users\Dev\Repo\".to_owned(),
    };
    let win_b = NavRepositoryLocation::Local {
        path: "c:/users/dev/repo".to_owned(),
    };
    let unc_a = NavRepositoryLocation::Local {
        path: r"\\Server\Share\Repo\".to_owned(),
    };
    let unc_b = NavRepositoryLocation::Local {
        path: "//server/share/repo".to_owned(),
    };

    assert!(win_a.matches_with(&win_b, LocalPathEquivalence::CaseInsensitive));
    assert!(unc_a.matches_with(&unc_b, LocalPathEquivalence::CaseInsensitive));

    // `matches_canonical` 按路径形态分派：Windows 形态忽略大小写与斜杠但区分 NFC / NFD，POSIX 形态走 NFC 等价。
    let win_canonical_a = NavRepositoryLocation::Local {
        path: r"C:\Work\Repo".to_owned(),
    };
    let win_canonical_b = NavRepositoryLocation::Local {
        path: "c:/work/repo/".to_owned(),
    };
    assert!(win_canonical_a.matches_canonical(&win_canonical_b));

    let win_nfc = NavRepositoryLocation::Local {
        path: "C:\\Users\\Caf\u{00e9}\\Repo".to_owned(),
    };
    let win_nfc_upper = NavRepositoryLocation::Local {
        path: "c:/users/CAF\u{00c9}/repo/".to_owned(),
    };
    let win_nfd_mixed = NavRepositoryLocation::Local {
        path: "c:/users/CAFE\u{0301}/repo/".to_owned(),
    };
    let win_nfd_same_case = NavRepositoryLocation::Local {
        path: "C:\\Users\\Cafe\u{0301}\\Repo".to_owned(),
    };
    assert!(win_nfc.matches_canonical(&win_nfc_upper));
    assert!(!win_nfc.matches_canonical(&win_nfd_mixed));
    assert!(!win_nfc.matches_canonical(&win_nfd_same_case));

    let win_rel_backslash_a = NavRepositoryLocation::Local {
        path: r"\Work\Repo".to_owned(),
    };
    let win_rel_backslash_b = NavRepositoryLocation::Local {
        path: r"\work\repo\".to_owned(),
    };
    assert!(win_rel_backslash_a.matches_canonical(&win_rel_backslash_b));

    let posix_backslash_upper = NavRepositoryLocation::Local {
        path: r"/tmp/Work\Repo".to_owned(),
    };
    let posix_backslash_lower = NavRepositoryLocation::Local {
        path: r"/tmp/work\repo".to_owned(),
    };
    assert!(!posix_backslash_upper.matches_canonical(&posix_backslash_lower));

    let remote_upper = NavRepositoryLocation::Remote {
        host: "srv".to_owned(),
        path: "/srv/Repo".to_owned(),
    };
    let remote_lower = NavRepositoryLocation::Remote {
        host: "srv".to_owned(),
        path: "/srv/repo".to_owned(),
    };
    assert!(!remote_upper.matches_with(&remote_lower, LocalPathEquivalence::CaseInsensitive));
}

#[test]
fn view_reference_round_trips_all_13_destinations_and_preserves_nfd_and_plus() {
    let local = NavRepositoryLocation::Local {
        path: "/tmp/spooky repo".to_owned(),
    };

    let remote = NavRepositoryLocation::Remote {
        host: "b".to_owned(),
        path: "/srv/git/app & co".to_owned(),
    };

    let windows = NavRepositoryLocation::Local {
        path: r"C:\Users\alice\Repo".to_owned(),
    };

    let special_path = "dir a/e\u{301} [1]&x=y+z#.txt";

    let references = vec![
        ViewReference::Repositories,
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::WorkingCopy,
        },
        ViewReference::Repository {
            location: remote.clone(),
            destination: NavRepositoryDestination::History { references: vec![] },
        },
        ViewReference::Repository {
            location: remote.clone(),
            destination: NavRepositoryDestination::History {
                references: vec!["refs/heads/a&b".to_owned(), "refs/heads/功能".to_owned()],
            },
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::Commit(
                "0123456789abcdef0123456789abcdef01234567".to_owned(),
            ),
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::Stashes,
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::Reflog,
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::PullRequests,
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::BranchesReview,
        },
        ViewReference::Repository {
            location: remote.clone(),
            destination: NavRepositoryDestination::Settings,
        },
        ViewReference::Repository {
            location: remote.clone(),
            destination: NavRepositoryDestination::Remote("origin".to_owned()),
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::Submodule {
                path: "vendor/sub".to_owned(),
            },
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::Worktree {
                path: "/tmp/wt-1".to_owned(),
            },
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::NestedRepository {
                path: "packages/tool".to_owned(),
            },
        },
        ViewReference::Repository {
            location: local.clone(),
            destination: NavRepositoryDestination::FileHistory {
                path: special_path.to_owned(),
            },
        },
        ViewReference::Repository {
            location: remote.clone(),
            destination: NavRepositoryDestination::File {
                path: special_path.to_owned(),
                revision: None,
                mode: NavFileContentMode::Raw,
            },
        },
        ViewReference::Repository {
            location: windows,
            destination: NavRepositoryDestination::File {
                path: "a+b.txt".to_owned(),
                revision: Some("abc123".to_owned()),
                mode: NavFileContentMode::Blame,
            },
        },
    ];

    for reference in references {
        let encoded = reference.encode();
        let parsed = ViewReference::parse(&encoded).expect("round-trip view reference");
        assert_eq!(parsed, reference, "mismatch for {encoded}");
    }

    // 验证 NFD 路径的逐字节保留与字面 `+` 号不被误转为空格
    let nfd_ref = ViewReference::Repository {
        location: local,
        destination: NavRepositoryDestination::FileHistory {
            path: special_path.to_owned(),
        },
    };

    let decoded = ViewReference::parse(&nfd_ref.encode()).expect("decode NFD ref");

    match decoded {
        ViewReference::Repository {
            destination: NavRepositoryDestination::FileHistory { path },
            ..
        } => {
            assert_eq!(path.as_bytes(), special_path.as_bytes());
        }

        other => panic!("unexpected variant: {other:?}"),
    }

    // 验证字面 `+` 不会被查询解码器变成空格
    let plus_ref =
        ViewReference::parse("repository?location=/tmp/a+b&view=fileHistory&path=c+d.txt")
            .expect("literal plus");

    assert_eq!(
        plus_ref,
        ViewReference::Repository {
            location: NavRepositoryLocation::Local {
                path: "/tmp/a+b".to_owned(),
            },
            destination: NavRepositoryDestination::FileHistory {
                path: "c+d.txt".to_owned(),
            },
        }
    );

    let server = ViewReference::Repository {
        location: NavRepositoryLocation::Remote {
            host: "b".to_owned(),
            path: "/srv/app".to_owned(),
        },
        destination: NavRepositoryDestination::WorkingCopy,
    };

    assert_eq!(
        server.encode(),
        "repository?location=b:/srv/app&view=workingCopy"
    );
}

#[test]
fn view_reference_parse_returns_structured_errors() {
    assert_eq!(
        ViewReference::parse(""),
        Err(ViewReferenceError::MalformedReference)
    );
    assert_eq!(
        ViewReference::parse("repository?location=/tmp/a b&view=workingCopy"),
        Err(ViewReferenceError::MalformedReference)
    );
    assert_eq!(
        ViewReference::parse("repository?location=/tmp/%ZZ&view=workingCopy"),
        Err(ViewReferenceError::MalformedReference)
    );
    assert_eq!(
        ViewReference::parse("repository?location=/tmp/%FF&view=workingCopy"),
        Err(ViewReferenceError::MalformedReference)
    );
    assert_eq!(
        ViewReference::parse("settings"),
        Err(ViewReferenceError::UnknownKind)
    );

    let invalid_locations = [
        "repository",
        "repository?view=workingCopy",
        "repository?location=relative/app&view=workingCopy",
        "repository?location=-oProxyCommand%3Dx:/app&view=workingCopy",
        "repository?location=:/app&view=workingCopy",
        "repository?location=b:&view=workingCopy",
        "repository?location=a%20b:/app&view=workingCopy",
    ];

    for raw in invalid_locations {
        assert_eq!(
            ViewReference::parse(raw),
            Err(ViewReferenceError::InvalidLocation),
            "expected InvalidLocation for {raw}"
        );
    }

    let invalid_destinations = [
        "repository?location=/tmp/app",
        "repository?location=/tmp/app&view=unknown",
        "repository?location=/tmp/app&view=commit",
        "repository?location=/tmp/app&view=remote&remote=",
        "repository?location=/tmp/app&view=submodule",
        "repository?location=/tmp/app&view=worktree",
        "repository?location=/tmp/app&view=nestedRepository",
        "repository?location=/tmp/app&view=nestedRepository&path=",
        "repository?location=/tmp/app&view=fileHistory",
        "repository?location=/tmp/app&view=file",
    ];

    for raw in invalid_destinations {
        assert_eq!(
            ViewReference::parse(raw),
            Err(ViewReferenceError::InvalidDestination),
            "expected InvalidDestination for {raw}"
        );
    }
}

#[test]
fn navigation_history_records_dedups_truncates_and_navigates() {
    let mut history = NavigationHistory::new();
    assert_eq!(history.index(), -1);
    assert!(!history.can_go_back());
    assert!(!history.can_go_forward());
    assert_eq!(history.current(), None);
    assert_eq!(history.previous(), None);
    assert_eq!(history.next(), None);

    let repos = ViewReference::Repositories;

    let work_nfd = ViewReference::Repository {
        location: NavRepositoryLocation::Local {
            path: "/tmp/e\u{301}".to_owned(),
        },
        destination: NavRepositoryDestination::WorkingCopy,
    };

    let work_nfc = ViewReference::Repository {
        location: NavRepositoryLocation::Local {
            path: "/tmp/é".to_owned(),
        },
        destination: NavRepositoryDestination::WorkingCopy,
    };

    let stashes = ViewReference::Repository {
        location: NavRepositoryLocation::Local {
            path: "/tmp/é".to_owned(),
        },
        destination: NavRepositoryDestination::Stashes,
    };

    let reflog = ViewReference::Repository {
        location: NavRepositoryLocation::Local {
            path: "/tmp/é".to_owned(),
        },
        destination: NavRepositoryDestination::Reflog,
    };

    history.record(repos.clone());
    history.record(work_nfd.clone());

    // 规范等价的视图引用不会重复入栈
    history.record(work_nfc);
    assert_eq!(history.entries().len(), 2);

    history.record(stashes.clone());
    assert_eq!(history.index(), 2);
    assert_eq!(history.previous(), Some(&work_nfd));
    assert!(history.can_go_back());
    assert!(!history.can_go_forward());

    assert_eq!(history.go_back(), Some(&work_nfd));
    assert!(history.can_go_forward());
    assert_eq!(history.next(), Some(&stashes));

    // 从中间位置记录新视图时截断后方历史
    history.record(reflog.clone());
    assert_eq!(history.entries().len(), 3);
    assert!(!history.can_go_forward());
    assert_eq!(history.current(), Some(&reflog));

    assert_eq!(history.go_back(), Some(&work_nfd));
    assert_eq!(history.go_forward(), Some(&reflog));
    assert_eq!(history.go_forward(), None);
}

#[test]
fn navigation_cursor_handles_clamping_dedup_truncation_and_bounds() {
    let mut cursor = NavigationCursor::new();
    assert!(cursor.is_empty());
    assert_eq!(cursor.len(), 0);
    assert_eq!(cursor.index(), -1);
    assert!(!cursor.can_go_back());
    assert!(!cursor.can_go_forward());
    assert_eq!(cursor.go_back(), None);
    assert_eq!(cursor.go_forward(), None);

    // 空游标即使误传 matches_current=true 也会落入第 0 项
    assert_eq!(cursor.record(true), Some(0));
    assert_eq!(cursor.len(), 1);
    assert_eq!(cursor.index(), 0);

    // 非空时等价条目直接去重
    assert_eq!(cursor.record(true), None);
    assert_eq!(cursor.len(), 1);

    assert_eq!(cursor.record(false), Some(1));
    assert_eq!(cursor.record(false), Some(2));
    assert_eq!(cursor.len(), 3);
    assert_eq!(cursor.index(), 2);

    assert_eq!(cursor.go_back(), Some(1));
    assert_eq!(cursor.record(false), Some(2));
    assert_eq!(cursor.len(), 3);
    assert_eq!(cursor.index(), 2);

    assert_eq!(NavigationCursor::from_parts(0, 5).index(), -1);
    assert_eq!(NavigationCursor::from_parts(3, -5).index(), -1);
    assert_eq!(NavigationCursor::from_parts(3, 99).index(), 2);
}

#[test]
fn spooky_url_parses_and_encodes_open_clone_and_github_links() {
    let open_branch = SpookyUrl::parse("spooky://open?repository=/tmp/app&branch=main")
        .expect("parse branch shortcut");

    assert_eq!(
        open_branch,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Local {
                path: "/tmp/app".to_owned(),
            },
            destination: Some(NavRepositoryDestination::History {
                references: vec!["refs/heads/main".to_owned()],
            }),
        }
    );

    let open_commit = SpookyUrl::parse("spooky://open?repository=dev:/srv/app&commit=deadbeef")
        .expect("parse commit shortcut");

    assert_eq!(
        open_commit,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Remote {
                host: "dev".to_owned(),
                path: "/srv/app".to_owned(),
            },
            destination: Some(NavRepositoryDestination::Commit("deadbeef".to_owned())),
        }
    );

    let open_windows =
        SpookyUrl::parse("spooky://open?repository=C%3A%5CRepo&repositoryKind=local&view=settings")
            .expect("parse windows local repo");

    assert_eq!(
        open_windows,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Local {
                path: r"C:\Repo".to_owned(),
            },
            destination: Some(NavRepositoryDestination::Settings),
        }
    );

    let encoded_windows = open_windows.encode();
    assert!(encoded_windows.contains("repositoryKind=local"));
    assert_eq!(SpookyUrl::parse(&encoded_windows), Ok(open_windows));

    let open_bare =
        SpookyUrl::parse("spooky://open?repository=/tmp/app").expect("open without destination");
    assert_eq!(
        open_bare,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Local {
                path: "/tmp/app".to_owned(),
            },
            destination: None,
        }
    );
    assert_eq!(SpookyUrl::parse(&open_bare.encode()), Ok(open_bare));

    let clone_url = SpookyUrl::parse("spooky://clone?url=https%3A%2F%2Fexample.com%2Fa%2Bb.git")
        .expect("parse clone");
    assert_eq!(
        clone_url,
        SpookyUrl::Clone {
            url: "https://example.com/a+b.git".to_owned(),
        }
    );
    assert_eq!(SpookyUrl::parse(&clone_url.encode()), Ok(clone_url));

    let gh_1 = SpookyUrl::parse("x-github-client://openRepo/https://github.com/rakuyoMo/Spooky")
        .expect("github client link");
    assert_eq!(
        gh_1,
        SpookyUrl::Clone {
            url: "https://github.com/rakuyoMo/Spooky.git".to_owned(),
        }
    );

    let gh_2 = SpookyUrl::parse(
        "github-mac://openRepo/https://github.com/rakuyoMo/Spooky.git?branch=main#readme",
    )
    .expect("github-mac link");
    assert_eq!(gh_2, gh_1);
}

#[test]
fn spooky_url_rejects_untrusted_and_malformed_inputs_with_exact_errors() {
    let cases = [
        ("", SpookyUrlError::MalformedUrl),
        (
            "spooky://open?repository=/tmp/a b",
            SpookyUrlError::MalformedUrl,
        ),
        ("no-scheme", SpookyUrlError::MalformedUrl),
        (
            "https://github.com/rakuyoMo/Spooky",
            SpookyUrlError::UnsupportedScheme,
        ),
        (
            "spooky://delete?repository=/tmp/app",
            SpookyUrlError::UnsupportedAction,
        ),
        (
            "spooky://open/extra?repository=/tmp/app",
            SpookyUrlError::UnsupportedAction,
        ),
        ("spooky://open", SpookyUrlError::InvalidRepositoryLocation),
        (
            "spooky://open?repository=relative/path",
            SpookyUrlError::InvalidRepositoryLocation,
        ),
        (
            "spooky://open?repository=-oProxyCommand=x:/srv/app",
            SpookyUrlError::InvalidRepositoryLocation,
        ),
        (
            "spooky://open?repository=/tmp/app&repositoryKind=bogus",
            SpookyUrlError::InvalidRepositoryLocation,
        ),
        (
            "spooky://open?repository=/tmp/app&view=nothing",
            SpookyUrlError::InvalidDestination,
        ),
        (
            "spooky://open?repository=/tmp/app&branch=",
            SpookyUrlError::InvalidDestination,
        ),
        (
            "spooky://open?repository=/tmp/app&commit=",
            SpookyUrlError::InvalidDestination,
        ),
        ("spooky://clone", SpookyUrlError::InvalidCloneUrl),
        (
            "spooky://clone?url=--upload-pack=touch%20/tmp/x",
            SpookyUrlError::InvalidCloneUrl,
        ),
        (
            "x-github-client://openRepo/https://example.com/rakuyoMo/Spooky",
            SpookyUrlError::InvalidGitHubRepository,
        ),
        (
            "x-github-client://openRepo/http://github.com/rakuyoMo/Spooky",
            SpookyUrlError::InvalidGitHubRepository,
        ),
        (
            "x-github-client://openRepo/https://github.com/rakuyoMo/Spooky/tree/main",
            SpookyUrlError::InvalidGitHubRepository,
        ),
        (
            "x-github-client://openRepo/https://github.com/-x/Spooky",
            SpookyUrlError::InvalidGitHubRepository,
        ),
        (
            "x-github-client://openRepo/https://github.com/../Spooky",
            SpookyUrlError::InvalidGitHubRepository,
        ),
        (
            "x-github-client://openRepo/https://user@github.com/rakuyoMo/Spooky",
            SpookyUrlError::InvalidGitHubRepository,
        ),
    ];

    for (raw, expected) in cases {
        assert_eq!(
            SpookyUrl::parse(raw),
            Err(expected),
            "expected {expected:?} for {raw}"
        );
    }
}

#[test]
fn spooky_url_rejects_relative_remote_path_and_nul_byte_in_repository() {
    assert!(
        SpookyUrl::parse("spooky://open?repository=prod:relative/repo").is_err(),
        "remote repository path without leading '/' must be rejected"
    );
    assert!(
        SpookyUrl::parse("spooky://open?repository=/tmp/repo%00evil").is_err(),
        "repository path containing percent-encoded NUL byte must be rejected"
    );
}

#[test]
fn spooky_url_parses_windows_drive_with_forward_slash_and_single_letter_remote() {
    // 无 `repositoryKind` 时，单字母盘符加正斜杠、反斜杠与 UNC 均应识别为本机仓库。
    assert_eq!(
        SpookyUrl::parse("spooky://open?repository=C:/Work/Repo"),
        Ok(SpookyUrl::Open {
            location: NavRepositoryLocation::Local {
                path: "C:/Work/Repo".to_owned(),
            },
            destination: None,
        })
    );

    assert_eq!(
        SpookyUrl::parse("spooky://open?repository=C%3A%5CWork%5CRepo"),
        Ok(SpookyUrl::Open {
            location: NavRepositoryLocation::Local {
                path: r"C:\Work\Repo".to_owned(),
            },
            destination: None,
        })
    );

    assert_eq!(
        SpookyUrl::parse("spooky://open?repository=%5C%5Cserver%5Cshare%5Crepo"),
        Ok(SpookyUrl::Open {
            location: NavRepositoryLocation::Local {
                path: r"\\server\share\repo".to_owned(),
            },
            destination: None,
        })
    );

    // 显式指定 `repositoryKind=remote` 或使用多字母主机别名时，仍应解析为远端仓库。
    let explicit_single_char_remote = SpookyUrl::parse(
        "spooky://open?repository=b:/srv/repo&repositoryKind=remote&commit=abc123",
    )
    .expect("explicit remote single-char host");
    assert_eq!(
        explicit_single_char_remote,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Remote {
                host: "b".to_owned(),
                path: "/srv/repo".to_owned(),
            },
            destination: Some(NavRepositoryDestination::Commit("abc123".to_owned())),
        }
    );

    // 单字母远端主机经 `encode` 再 `parse` 必须无损往返，不退化为盘符本机路径。
    let encoded_single_char_remote = explicit_single_char_remote.encode();
    assert!(encoded_single_char_remote.contains("repositoryKind=remote"));
    assert_eq!(
        SpookyUrl::parse(&encoded_single_char_remote),
        Ok(explicit_single_char_remote)
    );

    assert_eq!(
        SpookyUrl::parse("spooky://open?repository=dev:/srv/repo"),
        Ok(SpookyUrl::Open {
            location: NavRepositoryLocation::Remote {
                host: "dev".to_owned(),
                path: "/srv/repo".to_owned(),
            },
            destination: None,
        })
    );
}

#[test]
fn nav_location_and_worktree_destination_apply_windows_path_equivalence() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let hash_of = |value: &dyn HashableForTest| value.compute_hash();

    trait HashableForTest {
        fn compute_hash(&self) -> u64;
    }

    impl<T: Hash> HashableForTest for T {
        fn compute_hash(&self) -> u64 {
            let mut hasher = DefaultHasher::new();
            self.hash(&mut hasher);
            hasher.finish()
        }
    }

    // Windows 盘符、斜杠、末尾分隔符与逐字前缀在 `PartialEq`、`Hash` 与 `matches_canonical` 上等价。
    let win_backslash = NavRepositoryLocation::Local {
        path: r"C:\Work\Repo".to_owned(),
    };
    let win_forward = NavRepositoryLocation::Local {
        path: "c:/work/repo/".to_owned(),
    };
    let win_verbatim = NavRepositoryLocation::Local {
        path: r"\\?\C:\Work\Repo".to_owned(),
    };

    assert_eq!(win_backslash, win_forward);
    assert_eq!(win_backslash, win_verbatim);
    assert_eq!(hash_of(&win_backslash), hash_of(&win_forward));
    assert_eq!(hash_of(&win_backslash), hash_of(&win_verbatim));
    assert!(win_backslash.matches_canonical(&win_forward));
    assert!(win_backslash.matches_canonical(&win_verbatim));

    // Windows UNC 共享路径与逐字 UNC 路径同样等价。
    let unc_a = NavRepositoryLocation::Local {
        path: r"\\Server\Share\Repo\".to_owned(),
    };
    let unc_b = NavRepositoryLocation::Local {
        path: "//server/share/repo".to_owned(),
    };
    let unc_verbatim = NavRepositoryLocation::Local {
        path: r"\\?\UNC\SERVER\Share\Repo".to_owned(),
    };

    assert_eq!(unc_a, unc_b);
    assert_eq!(unc_a, unc_verbatim);
    assert_eq!(hash_of(&unc_a), hash_of(&unc_b));
    assert_eq!(hash_of(&unc_a), hash_of(&unc_verbatim));
    assert!(unc_a.matches_canonical(&unc_b));
    assert!(unc_a.matches_canonical(&unc_verbatim));

    // Windows NTFS 区分 NFC 与 NFD，同规范形态下的大小写变体在 `PartialEq`、`Hash` 与 `matches_canonical` 上一致。
    let win_nfc = NavRepositoryLocation::Local {
        path: "C:\\Users\\Caf\u{00e9}\\Repo".to_owned(),
    };
    let win_nfc_upper = NavRepositoryLocation::Local {
        path: "c:/users/CAF\u{00c9}/repo/".to_owned(),
    };
    let win_nfd = NavRepositoryLocation::Local {
        path: "c:/users/CAFE\u{0301}/repo/".to_owned(),
    };

    assert_eq!(win_nfc, win_nfc_upper);
    assert_eq!(hash_of(&win_nfc), hash_of(&win_nfc_upper));
    assert!(win_nfc.matches_canonical(&win_nfc_upper));
    assert_ne!(win_nfc, win_nfd);
    assert!(!win_nfc.matches_canonical(&win_nfd));

    // 非 POSIX 反斜杠路径统一按 Windows 形态判等与哈希。
    let win_rel_a = NavRepositoryLocation::Local {
        path: r"\Work\Repo".to_owned(),
    };
    let win_rel_b = NavRepositoryLocation::Local {
        path: r"\work\repo\".to_owned(),
    };

    assert_eq!(win_rel_a, win_rel_b);
    assert_eq!(hash_of(&win_rel_a), hash_of(&win_rel_b));
    assert!(win_rel_a.matches_canonical(&win_rel_b));

    // POSIX 本机路径与远端路径在 `PartialEq` 中保持精确大小写区分。
    let posix_upper = NavRepositoryLocation::Local {
        path: "/tmp/Work/Repo".to_owned(),
    };
    let posix_lower = NavRepositoryLocation::Local {
        path: "/tmp/work/repo".to_owned(),
    };
    assert_ne!(posix_upper, posix_lower);

    let remote_upper = NavRepositoryLocation::Remote {
        host: "dev".to_owned(),
        path: "/srv/Repo".to_owned(),
    };
    let remote_lower = NavRepositoryLocation::Remote {
        host: "dev".to_owned(),
        path: "/srv/repo".to_owned(),
    };
    assert_ne!(remote_upper, remote_lower);

    // `NavRepositoryDestination::Worktree` 对 Windows 工作树路径同样按等价键判等与哈希。
    let wt_backslash = NavRepositoryDestination::Worktree {
        path: r"C:\Work\wt-1".to_owned(),
    };
    let wt_forward = NavRepositoryDestination::Worktree {
        path: "c:/work/wt-1/".to_owned(),
    };
    let wt_verbatim = NavRepositoryDestination::Worktree {
        path: r"\\?\C:\Work\wt-1".to_owned(),
    };

    assert_eq!(wt_backslash, wt_forward);
    assert_eq!(wt_backslash, wt_verbatim);
    assert_eq!(hash_of(&wt_backslash), hash_of(&wt_forward));
    assert_eq!(hash_of(&wt_backslash), hash_of(&wt_verbatim));
    assert!(wt_backslash.matches_canonical(&wt_forward));
    assert!(wt_backslash.matches_canonical(&wt_verbatim));

    let wt_posix_upper = NavRepositoryDestination::Worktree {
        path: "/tmp/Wt-1".to_owned(),
    };
    let wt_posix_lower = NavRepositoryDestination::Worktree {
        path: "/tmp/wt-1".to_owned(),
    };
    assert_ne!(wt_posix_upper, wt_posix_lower);

    let wt_posix_nfc = NavRepositoryDestination::Worktree {
        path: "/tmp/wt-\u{00e9}".to_owned(),
    };
    let wt_posix_nfd = NavRepositoryDestination::Worktree {
        path: "/tmp/wt-e\u{0301}".to_owned(),
    };
    assert!(wt_posix_nfc.matches_canonical(&wt_posix_nfd));

    let wt_win_nfc = NavRepositoryDestination::Worktree {
        path: "C:\\Users\\Caf\u{00e9}\\wt".to_owned(),
    };
    let wt_win_nfd = NavRepositoryDestination::Worktree {
        path: "c:/users/CAFE\u{0301}/wt/".to_owned(),
    };
    assert_ne!(wt_win_nfc, wt_win_nfd);
    assert!(!wt_win_nfc.matches_canonical(&wt_win_nfd));

    // `NavigationHistory` 对等价 Windows 仓库与工作树视图必须自动相邻去重。
    let mut history = NavigationHistory::new();
    history.record(ViewReference::Repository {
        location: win_backslash,
        destination: wt_backslash,
    });
    history.record(ViewReference::Repository {
        location: win_forward,
        destination: wt_forward,
    });
    assert_eq!(history.entries().len(), 1);
}

#[test]
fn nested_repository_destination_round_trips_spooky_url_and_hashes_distinctly() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let hash_of = |destination: &NavRepositoryDestination| {
        let mut hasher = DefaultHasher::new();
        destination.hash(&mut hasher);
        hasher.finish()
    };

    // 验证 `ViewReference` 对含空格、Unicode、特殊字符的嵌套仓库路径无损往返。
    let special_nested = "packages/dir space/中文 & a+b";
    let local_ref = ViewReference::Repository {
        location: NavRepositoryLocation::Local {
            path: "/tmp/app".to_owned(),
        },
        destination: NavRepositoryDestination::NestedRepository {
            path: special_nested.to_owned(),
        },
    };
    let encoded_ref = local_ref.encode();
    assert!(encoded_ref.contains("&view=nestedRepository&path="));
    assert_eq!(ViewReference::parse(&encoded_ref), Ok(local_ref));

    // 验证 `from_parameters` 与 `parameters` 往返一致。
    let destination = NavRepositoryDestination::NestedRepository {
        path: "packages/tool".to_owned(),
    };
    let param_pairs: Vec<(String, Vec<String>)> = destination
        .parameters()
        .into_iter()
        .map(|(key, value)| (key.to_owned(), vec![value]))
        .collect();
    assert_eq!(
        NavRepositoryDestination::from_parameters(&param_pairs),
        Some(destination.clone())
    );

    // 验证 `spooky://open` 解析本机与远端 `<host>:<path>` 嵌套仓库目标及百分号编码特殊字符。
    let local_url = SpookyUrl::parse(
        "spooky://open?repository=/tmp/app&view=nestedRepository&path=packages%2Fdir%20space%2F%E4%B8%AD%E6%96%87%20%26%20a%2Bb",
    )
    .expect("parse local nestedRepository spooky url");
    assert_eq!(
        local_url,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Local {
                path: "/tmp/app".to_owned(),
            },
            destination: Some(NavRepositoryDestination::NestedRepository {
                path: special_nested.to_owned(),
            }),
        }
    );
    assert_eq!(SpookyUrl::parse(&local_url.encode()), Ok(local_url));

    let remote_url = SpookyUrl::parse(
        "spooky://open?repository=dev:/srv/app&view=nestedRepository&path=sub/repo",
    )
    .expect("parse remote nestedRepository spooky url");
    assert_eq!(
        remote_url,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Remote {
                host: "dev".to_owned(),
                path: "/srv/app".to_owned(),
            },
            destination: Some(NavRepositoryDestination::NestedRepository {
                path: "sub/repo".to_owned(),
            }),
        }
    );
    assert_eq!(SpookyUrl::parse(&remote_url.encode()), Ok(remote_url));

    // 缺少 `path` 参数时必须返回 `InvalidDestination`。
    assert_eq!(
        SpookyUrl::parse("spooky://open?repository=/tmp/app&view=nestedRepository"),
        Err(SpookyUrlError::InvalidDestination)
    );
    assert_eq!(
        SpookyUrl::parse("spooky://open?repository=/tmp/app&view=nestedRepository&path="),
        Err(SpookyUrlError::InvalidDestination)
    );

    // `PartialEq`、`Hash` 与 `matches_canonical`：区分相同路径的 `Submodule` 与 `NestedRepository`，并支持 NFC 等价。
    let nested_a = NavRepositoryDestination::NestedRepository {
        path: "packages/tool".to_owned(),
    };
    let nested_b = NavRepositoryDestination::NestedRepository {
        path: "packages/tool".to_owned(),
    };
    let submodule_same_path = NavRepositoryDestination::Submodule {
        path: "packages/tool".to_owned(),
    };

    assert_eq!(nested_a, nested_b);
    assert_eq!(hash_of(&nested_a), hash_of(&nested_b));
    assert_ne!(nested_a, submodule_same_path);
    assert_ne!(hash_of(&nested_a), hash_of(&submodule_same_path));

    let nested_nfc = NavRepositoryDestination::NestedRepository {
        path: "dir/\u{00e9}".to_owned(),
    };
    let nested_nfd = NavRepositoryDestination::NestedRepository {
        path: "dir/e\u{0301}".to_owned(),
    };
    assert!(nested_nfc.matches_canonical(&nested_nfd));
}
