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

    let open_commit = SpookyUrl::parse("spooky://open?repository=b:/srv/app&commit=deadbeef")
        .expect("parse commit shortcut");

    assert_eq!(
        open_commit,
        SpookyUrl::Open {
            location: NavRepositoryLocation::Remote {
                host: "b".to_owned(),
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
