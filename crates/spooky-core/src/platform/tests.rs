//! 跨平台宿主端口纯值契约与协议解析单元测试。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::engine::wire::EngineRepositoryLocation;
use crate::repository::GitVersion;

use super::*;

#[test]
fn custom_terminal_arguments_preserve_quotes_empty_segments_and_unsplit_values() {
    // 空引号生成独立空参数，相邻引号段拼接进同一参数，且替换进去的值含空格与引号不再二次切分。
    let expanded = expand_custom_terminal_arguments(
        r#"--dir "{directory}" '' "prefix:"'{directory}' --raw 'unclosed {directory}"#,
        DIRECTORY_PLACEHOLDER,
        r#"C:\Users\My Lord\Spooky 'Repo'"#,
    );

    assert_eq!(
        expanded,
        vec![
            "--dir".to_owned(),
            r#"C:\Users\My Lord\Spooky 'Repo'"#.to_owned(),
            String::new(),
            r#"prefix:C:\Users\My Lord\Spooky 'Repo'"#.to_owned(),
            "--raw".to_owned(),
            r#"unclosed C:\Users\My Lord\Spooky 'Repo'"#.to_owned(),
        ]
    );

    let ssh_cmd = "ssh -t -- prod 'cd -- /srv/app && exec \"$SHELL\" -l'";
    let remote_expanded =
        expand_custom_terminal_arguments("-e sh -c {command}", COMMAND_PLACEHOLDER, ssh_cmd);

    assert_eq!(
        remote_expanded,
        vec![
            "-e".to_owned(),
            "sh".to_owned(),
            "-c".to_owned(),
            ssh_cmd.to_owned(),
        ]
    );
}

#[test]
fn script_callback_command_cli_parser_matches_all_four_subcommands_and_rejects_invalid() {
    let args = |items: &[&str]| -> Vec<String> { items.iter().map(|s| (*s).to_owned()).collect() };

    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["notify", "Build Done"])),
        Some(ScriptCallbackCommand::Notify {
            title: "Build Done".to_owned(),
            body: String::new(),
        })
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["notify", "Build", "All green"])),
        Some(ScriptCallbackCommand::Notify {
            title: "Build".to_owned(),
            body: "All green".to_owned(),
        })
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["dialog", "Deploy", "Ready", "v1.8.0"])),
        Some(ScriptCallbackCommand::Dialog {
            title: "Deploy".to_owned(),
            message: "Ready".to_owned(),
            content: "v1.8.0".to_owned(),
        })
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["diff-view", "side-by-side"])),
        Some(ScriptCallbackCommand::DiffView {
            action: ScriptDiffViewAction::SideBySide,
        })
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["sidebar", "toggle-visibility"])),
        Some(ScriptCallbackCommand::Sidebar {
            action: ScriptSidebarAction::ToggleVisibility,
        })
    );

    // 非法情况：空标题、多余参数、未知动作或未知子命令均必须拒绝。
    assert_eq!(ScriptCallbackCommand::parse_cli_arguments(&[]), None);
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["notify", ""])),
        None
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["notify", "a", "b", "c"])),
        None
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["dialog", ""])),
        None
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["dialog", "a", "b", "c", "d"])),
        None
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["diff-view", "split"])),
        None
    );
    assert_eq!(
        ScriptCallbackCommand::parse_cli_arguments(&args(&["sidebar", "fixed", "extra"])),
        None
    );
}

#[test]
fn toolbar_script_variables_match_longest_remote_prefix_and_scrub_inherited_stale_keys() {
    // 远端名带 `/` 时优先匹配最长前缀；继承环境中的旧 `SPOOKY_SSH_HOST` 在本机仓库下必须被清除。
    let vars = CustomToolbarScriptVariables {
        location: EngineRepositoryLocation::local(r"C:\Work\Spooky"),
        head_branch: Some("main".to_owned()),
        head_oid: Some("634428c9".to_owned()),
        upstream: Some("corp/upstream/main".to_owned()),
        remotes: vec![
            RemoteUrlEntry {
                name: "origin".to_owned(),
                url: "https://github.com/example/origin.git".to_owned(),
            },
            RemoteUrlEntry {
                name: "corp".to_owned(),
                url: "https://github.com/example/corp.git".to_owned(),
            },
            RemoteUrlEntry {
                name: "corp/upstream".to_owned(),
                url: "https://github.com/example/corp-upstream.git".to_owned(),
            },
        ],
        diff_view: Some("unified".to_owned()),
        sidebar_mode: Some("fixed".to_owned()),
        sidebar_visible: Some(true),
    };

    let computed = vars.to_map();
    assert_eq!(
        computed.get(&CustomToolbarScriptVariable::RepositoryName),
        Some(&"Spooky".to_owned())
    );
    assert_eq!(
        computed.get(&CustomToolbarScriptVariable::Remote),
        Some(&"corp/upstream".to_owned())
    );
    assert_eq!(
        computed.get(&CustomToolbarScriptVariable::RemoteUrl),
        Some(&"https://github.com/example/corp-upstream.git".to_owned())
    );
    assert!(!computed.contains_key(&CustomToolbarScriptVariable::SshHost));

    let mut inherited = HashMap::new();
    inherited.insert("PATH".to_owned(), r"C:\Windows\System32".to_owned());
    inherited.insert("SPOOKY_SSH_HOST".to_owned(), "stale-host".to_owned());

    let mut local_git = HashMap::new();
    local_git.insert("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned());

    let merged = build_script_environment(&inherited, &local_git, &computed);
    assert!(!merged.contains_key("SPOOKY_SSH_HOST"));
    assert_eq!(
        merged.get("SPOOKY_REPOSITORY_PATH"),
        Some(&r"C:\Work\Spooky".to_owned())
    );
    assert_eq!(merged.get("SPOOKY_SIDEBAR_VISIBLE"), Some(&"1".to_owned()));
    assert_eq!(merged.get("GIT_OPTIONAL_LOCKS"), Some(&"0".to_owned()));

    // 无上游时回退名为 `origin` 的远端。
    let fallback_vars = CustomToolbarScriptVariables {
        location: EngineRepositoryLocation::remote("devbox", "/srv/spooky"),
        head_branch: None,
        head_oid: None,
        upstream: None,
        remotes: vars.remotes,
        diff_view: None,
        sidebar_mode: None,
        sidebar_visible: Some(false),
    };
    let fallback_map = fallback_vars.to_map();
    assert_eq!(
        fallback_map.get(&CustomToolbarScriptVariable::SshHost),
        Some(&"devbox".to_owned())
    );
    assert_eq!(
        fallback_map.get(&CustomToolbarScriptVariable::Remote),
        Some(&"origin".to_owned())
    );
    assert_eq!(
        fallback_map.get(&CustomToolbarScriptVariable::SidebarVisible),
        Some(&"0".to_owned())
    );
}

#[tokio::test]
async fn default_noop_ports_and_discovered_git_version_threshold_behave_deterministically() {
    let supported = DiscoveredGitProgram {
        path: r"C:\Program Files\Git\cmd\git.exe".to_owned(),
        version_text: Some("2.47.1.windows.1".to_owned()),
        version: Some(GitVersion {
            major: 2,
            minor: 47,
            patch: 1,
        }),
        is_default_system: true,
    };
    let outdated = DiscoveredGitProgram {
        path: r"C:\OldGit\git.exe".to_owned(),
        version_text: Some("2.39.0".to_owned()),
        version: Some(GitVersion {
            major: 2,
            minor: 39,
            patch: 0,
        }),
        is_default_system: false,
    };
    assert!(supported.is_supported());
    assert!(!outdated.is_supported());

    let monitor = AlwaysSatisfiedNetworkMonitor::new();
    assert!(!monitor.is_started());
    assert!(monitor.is_satisfied());
    monitor.start();
    assert!(monitor.is_started());
    monitor.stop();
    assert!(!monitor.is_started());

    let interaction = NoopHostInteraction::new();
    interaction.beep();
    assert!(interaction.copy_text("ok").is_ok());
    assert!(interaction.open_url("https://example.com").is_ok());
    assert!(
        interaction
            .open_files(&[PathBuf::from("a.txt")], None)
            .is_ok()
    );
    assert!(interaction.reveal_in_file_manager(&[]).is_ok());
    assert!(
        interaction
            .choose_destination(SavePanelKind::SavePatchDirectory)
            .await
            .is_none()
    );
    assert!(interaction.choose_application().await.is_none());
    assert!(
        interaction
            .default_application_for_file_name("a.rs")
            .is_none()
    );
    assert!(
        interaction
            .application_identifier(&PathBuf::from("Code.exe"))
            .is_none()
    );
    assert!(interaction.post_notification("t", "s", None).is_ok());

    let observer = NoopVolumeObserver::new();
    let token = observer.observe_volume_changes(Arc::new(|| {}));
    token.stop();

    for kind in [
        ExternalToolKind::VisualStudioCode,
        ExternalToolKind::BeyondCompare,
        ExternalToolKind::WinMerge,
        ExternalToolKind::KDiff3,
        ExternalToolKind::P4Merge,
        ExternalToolKind::AraxisMerge,
    ] {
        assert_eq!(
            ExternalToolKind::from_identifier(kind.identifier()),
            Some(kind)
        );
        assert!(!kind.display_name().is_empty());
        assert!(kind.supports_merge());
    }
}
