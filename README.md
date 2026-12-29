<h1 align="center">Spooky</h1>

<div align="center">

English | [简体中文](README-ZH.md)

A native Git client for macOS that works with repositories on your Mac and on your servers.

[![CI](https://github.com/rakuyoMo/Spooky/actions/workflows/ci.yml/badge.svg)](https://github.com/rakuyoMo/Spooky/actions/workflows/ci.yml)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-000000?logo=apple&logoColor=white)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust 1.100.1](https://img.shields.io/badge/Rust-1.100.1-000000?logo=rust&logoColor=white)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)

</div>

> [!NOTE]
> To use Spooky, download it from [GitHub Releases](https://github.com/rakuyoMo/Spooky/releases/latest). Before you open it for the first time, read [Install Spooky](https://spooky.rakuyo.dev/guide/start/install/) in the user guide.

## About

Spooky opens Git repositories on your Mac, and works directly with repositories on another machine over SSH.

A server repository's working tree stays on the server: Git commands and file reads and writes all run there, so the repository never has to be cloned to your Mac.

Connections use the system's SSH and the host aliases in `~/.ssh/config`. OpenSSH handles authentication and host keys, while command multiplexing, callbacks, and file transfers over a single SSH channel are carried by the Spooky protocol.

This README is for developers. It covers the tools you need, how to build, run, test, and debug Spooky, and how to contribute.

## Requirements

Spooky requires a Mac with Apple silicon or an Intel processor running macOS 15 or later.

### Development

- Xcode with Swift 6.2 or later, on a macOS version supported by that Xcode. GitHub-hosted CI and releases build with the Xcode set by `GITHUB_HOSTED_DEVELOPER_DIR` in [`ci.yml`](.github/workflows/ci.yml) (or the Xcode installed in the self-hosted Tart VM image when `SPOOKY_MACOS_SELF_HOSTED=true`). Use the same version to reproduce those builds

- [mise](https://mise.jdx.dev), which runs the build, test, code style, release, and website tasks defined in `mise.toml`, and automatically manages Rust `1.100.1` on macOS via `[tools]`

### Git and servers

Spooky runs Git on the machine where each repository is, so the machines you test with need:

- Git `2.41.0` or later on your Mac and on servers, as Spooky uses `git fetch --porcelain`
  - Local repositories use `/usr/bin/git` unless another Git program is chosen in Settings
  - Server repositories use the Git on that host

- On servers:
  - OpenSSH `8.4` or later, to enter SSH private key passphrases for Git on the server
  - `/usr/bin/perl` with the core modules `IO::Select`, `IO::Socket::UNIX`, `JSON::PP`, and `POSIX`
  - No root access or background services

- Git LFS `2.9.0` or later for repositories that use it, on the machine where the repository is and in the `PATH` that Git uses there

- sshfs with macFUSE or FUSE-T on your Mac, to mount server repositories with sshfs

- An account on github.com, GitLab.com, or a self-managed GitLab `9.0` or later, for pull requests and merge requests

## Building and running

Run commands from the repository root:

```sh
# Get the source code
git clone https://github.com/rakuyoMo/Spooky.git
cd Spooky

# Build the core libraries, app, and CLI
mise run build

# Launch the app
swift run Spooky

# Build the CLI executable
swift build --product SpookyCLI
```

`mise run build`, `./scripts/bundle/build-app.sh`, and `mise run bundle` build the Rust static library and UniFFI Swift bindings automatically first. Before running `swift build` or `swift run` directly, run `mise run rust:build` so the generated XCFramework and bindings are up to date.

`swift run` starts the bare executable, without the app icons, release notes, licenses, and localized permission prompts that come with an app bundle. Updates and system notifications are turned off as well.

Build a development app when you need any of these, or when you want to open Spooky from the Finder or set its language separately in System Settings. Development and release app bundles include the CLI (`Contents/Helpers/spooky`) and the local callback helper (`Contents/Helpers/spooky-callback`):

```sh
# Build .build/Spooky.app
./scripts/bundle/build-app.sh

# Launch the built app
open .build/Spooky.app
```

The release app is built as a single-architecture release bundle with stripped executables. It is ad-hoc signed and verified, and the debug symbols from the same build are saved next to it. By default it builds for the current Mac's architecture; pass `--arch arm64` or `--arch x86_64` with `--output-dir` to build a specific architecture separately:

```sh
# Build build/Spooky.app and build/Spooky.dSYM for the current Mac's architecture
mise run bundle

# Build architecture-specific release bundles separately
./scripts/bundle/bundle.sh --arch arm64 --output-dir build/arm64
./scripts/bundle/bundle.sh --arch x86_64 --output-dir build/x86_64
```

## Architecture

Spooky combines a Rust cross-platform core workspace (`crates/`) with a five-target Swift package (`SpookyDomain` ← `SpookyServices` ← `SpookyMacAdapters` ← `Spooky`, with `SpookyCLI` depending on `SpookyDomain` and `SpookyServices`):

- `crates/` (`spooky-core`, `spooky-ffi`, `spooky-callback`, `uniffi-bindgen`): the Rust cross-platform core workspace, bridged into SwiftPM via locally generated `SpookyCoreFFI` (XCFramework) and `SpookyCoreBindings`. Handles `WorkingCopy` pure parsing, diffing, inline diffing, patch reconstruction, `PatchPreimage`, snapshot verification, foundation utilities (`flate2`, `sha2`, `getrandom`, `tracing`), the local process executor, the cross-platform callback relay, the cross-platform single-channel multiplexed SSH transport, Git execution (`GitRunner`, queues, write transactions, immutable read cache, authentication, redaction), repository file access (`RepositoryFiles`), Git configuration reading and writing, history and file views, revision export, references, branches, tags, remotes, worktrees, working copy operations, conflicts, file operations and trash, operation progress, commits, signing keys, Diff image sources, stashes, sync, Git SVN, history rewriting (with interactive rebase editors), undo snapshots and inverse operations, submodules, Git LFS (`LFSPointer` and LFS operations), host-level operations (directory listing, repository scan, creation, and clone), repository identification and summary (`LocalRepository`, `RepositorySummary`), external tool files and session cache (`ExternalToolFiles`, `MergeToolFiles`, `EditingCopy`, `RepositoryFileCache`), the full hosting client (HTTP transport via `ReqwestHttpTransport`, `HostingClient`, `GitHubDeviceFlow`, `GitLabPasswordGrant`, Pull Requests / Merge Requests, comments, labels, merges, CI/CD checks, job steps, check log cleaning, and `RepositoryPullRequests`), SSH host configuration (`ssh::config_file`), navigation and URL coding (`ViewReference`, `NavigationHistory`, `SpookyUrl`), diagnostic redaction (`redact_diagnostic`), cross-platform local repository file watching (`notify`), cross-platform syntax detection, parallel UTF-16 line highlighting, and coordination (`syntect` + `two-face`, `SyntaxHighlightCoordinator`), the headless application engine and repository state machines (`CoreEngine`, `RepositoryEngineHandle`, write queue, optimistic staging, undo stacks, diff hunk selection, session orchestration, auto-fetch, mount state, command plan, history, revision comparison, file views, stash, reflog, submodules, worktrees, branches review, pull requests / CI / conversation / create form, bookmarks, themes, activity, hosting accounts, settings, and cross-platform structured file persistence with legacy migration (`FilePersistence` / `FilePersistenceStore`)), and the native `spooky-callback` binary

- `SpookyDomain`, in `Sources/SpookyDomain/`: pure Git and protocol models, parsers, cross-platform path semantics, line layout algorithms, and platform port protocols with no Apple or POSIX framework imports (bridging `WorkingCopy` core operations, `SyntaxHighlightCoordinator`, and `FilePersistenceStore` to `SpookyCoreBindings`)

- `SpookyServices`, in `Sources/SpookyServices/`: cross-platform thin Swift bridge layer depending only on `SpookyCoreBindings` and `SpookyDomain` (with no AppKit, SwiftUI, Security, CryptoKit, or os imports), exposing `GitRunner`, `RemoteConnection`, `RepositoryFiles`, `LocalRepository`, `RepositorySummary`, `RepositoryFileCache`, `RustFileWatcher`, `GlobalGitConfig`, `RepositorySettings`, `SSHConfigFile` / `SSHHostsStore`, callback relay, host-level and external tool services, history / file views / export, reference and worktree services, working copy / conflict / file and trash / operation progress / commit / signing key / Diff image services, stash / sync / SVN / rewrite / undo / submodule / LFS services, full hosting services (`HostingClient`, Pull Request / Merge Request, CI/CD checks and logs, `RepositoryPullRequests`, `HostingRuntime`, `GitHubDeviceFlow`, `GitLabPasswordGrant`), structured error and `CoreFailure` mapping, and thin headless engine bridges under `Engine/` (`CoreEngine`, `RepositoryEngineHandle`, and all cross-platform state machines publishing incremental `AsyncStream` events with explicit `close()` lifecycle)

- `SpookyMacAdapters`, in `Sources/SpookyMacAdapters/`: macOS platform adapters (local Git/shell/SSH agent discovery, network and volume monitors, `UserDefaults`, Keychain, desktop panels, local mounts, `URLSessionHTTPTransport`, `HostEngine`, and `LocalCallbackSession`)

- `Spooky`, in `Sources/Spooky/`: the macOS app with thin `@MainActor @Observable` bridges, where AppKit manages windows, split views, toolbars, and menus, and SwiftUI provides the content

- `SpookyCLI`, in `Sources/SpookyCLI/`: the command-line entry point that validates arguments and repository paths, then asks the app to open a `spooky://` URL

A few designs run through the whole codebase:

- **One way to run Git**: every Git call goes through `GitRunner` (implemented in `crates/spooky-core` and bridged through `SpookyServices`), which works the same way for local and server repositories. Local repositories run the Git program chosen in Settings, and server repositories run Git on the server through `/usr/bin/ssh`

- **One write at a time**: each repository has one write queue shared by all its windows. Writes run one at a time in the order they were started, and a write started while another is running waits its turn. Read-only Git commands are registered in `is_git_read_only` (forwarded by `GitCommand.isReadOnly`), and every other command is treated as a write

- **Server connections**: each server working tree multiplexes its sessions and commands over a single system SSH channel, exiting after 10 idle minutes. After the first connection check, the Perl helper `spooky-remote.pl` is installed in `~/.spooky/bin/` on the server, named after a digest of its contents, and speaks a binary framing protocol over the channel to run commands concurrently, stream file reads and writes, confirm remote cancellations, and adaptively compress output based on round-trip latency

- **Callbacks**: when Git asks for a password, a passphrase, or an editor, local repositories bring the request back through the Rust loopback TCP relay (`RustCallbackRelay`) and the native `spooky-callback` binary, while server repositories relay requests from the session Unix socket on the server into callback frames inside the multiplexed SSH channel back to the Rust `CallbackCore` on your Mac

- **Refreshing**: local repositories refresh when the cross-platform file watcher (`RustFileWatcher`, backed by `notify` / FSEvents on macOS) reports a change. Server repositories are polled every 2 seconds in the foreground and every 10 seconds in the background, and less often while the server stays slow to answer

- **Files for other apps**: Quick Look, external tools, and dragged-out files get their files through `RepositoryFileCache`, so server paths never reach local file APIs

- **Hosting services**: requests to GitHub and GitLab are made from the Mac through `HostingClient` (implemented in `crates/spooky-core` and bridged through `SpookyServices`, with `URLSessionHTTPTransport` injected on macOS)

[Architecture](docs/architecture.md) describes what each folder is for and the designs that span modules, and [AGENTS.md](AGENTS.md) lists the rules that code must follow. Both are in Chinese.

## Testing

```sh
# Run the tests that are on by default
mise run test

# Run a single suite
swift test --filter LocalizationTests
```

- `mise run test` builds the debug Rust static library and runs both the Rust workspace tests (`cargo test --workspace`) and the default Swift Testing suites. Tests that use Git run in temporary repositories and ignore the system and user Git configuration

- App tests make their windows transparent and turn off sheet animations, so nothing shows up on screen while they run

- Tests that read windows through the Accessibility API only run when the process running them has Accessibility access. In a terminal, that's the terminal app

- Git LFS tests only run when `git-lfs` is in `PATH` or in Homebrew's folders

- Tests have no time limits. If a run seems stuck, the test that started but never finished is the stuck one; CI stops the test job after 30 minutes

Tests that need a server, github.com, or a large repository are skipped unless you turn them on:

| Variable | Turns on |
|---|---|
| `SPOOKY_REMOTE_TESTS=1` | Server tests, run against the SSH host alias `spooky-test` |
| `SPOOKY_GITHUB_TESTS=1` | Pull request tests on a github.com test repository, together with `SPOOKY_GITHUB_TOKEN` and `SPOOKY_GITHUB_REPOSITORY` |
| `SPOOKY_PERFORMANCE_TESTS=1` | Performance tests on a generated repository with 100,000 files and 60,000 commits |

Run `mise run rust:build-release` before running Release performance tests (`SPOOKY_PERFORMANCE_TESTS=1`) so Swift links against the Release-optimized Rust static library.

[Testing](docs/testing.md) (in Chinese) explains how to set them up and how to inspect CI test events.

## Debugging

### Logs

Spooky logs under the `com.rakuyo.spooky` subsystem, with each type as its own category:

```sh
# Stream the logs live
/usr/bin/log stream --predicate 'subsystem == "com.rakuyo.spooky"' --level info

# Show the logs from the last 5 minutes
/usr/bin/log show --last 5m --predicate 'subsystem == "com.rakuyo.spooky"' --info
```

The logs record connection state changes, remote sessions, failed and cancelled Git commands, writes, and callback requests. They never contain command arguments or output, commit messages, or credentials.

Repository paths, host aliases, and other user data are marked private, so the logs show them as `<private>`. In zsh, `log` is a built-in command, so use the full path.

### Developer menu

Turn on **Show Developer menu** in **Settings › General** to add the **Developer** menu:

- **User Defaults**: log all preferences to standard output; reset core settings and macOS UI preferences while keeping all cross-platform user data (bookmarks, user profiles, hosting accounts and remote associations, the locations of server repositories on this Mac, and custom toolbar buttons), the custom terminal configuration, and the regular-layout sidebar presentation; or clear the entire preferences domain together with the settings and user data in `~/Library/Application Support/Spooky/` without asking

- **Test Crash Reporting**: crash with a fake exception or a bad access, to test crash reports

- **Auto-Archive Branches**: run auto-archive now, or reset the times each repository was last checked

- **Show What’s New Card**: show the What’s New card in the sidebar again

- **Auto-Reload Repository**: turn refreshing on file changes and polling on or off

### Where data is stored

On your Mac:

| Data | Location |
|---|---|
| Core and cross-platform settings, bookmarks, user profiles, hosting accounts and remote associations, locations of server repositories on this Mac, custom toolbar buttons, and repository runtime state (structured JSON files: `settings.json`, `bookmarks.json`, `user-profiles.json`, `hosting-accounts.json`, `server-locations.json`, `toolbar-buttons.json`, `repository-state.json`, `migration.json`) | `~/Library/Application Support/Spooky/` (migrated once on first launch from preferences domain `com.rakuyo.spooky`; original user-data keys remain in preferences for rollback) |
| macOS window layout and split sizes, sidebar expansion and presentation, appearance, app icon group, terminal selection, and Developer menu preferences | Preferences domain `com.rakuyo.spooky` |
| Themes, one `.spookytheme` file each | `~/Library/Application Support/Spooky/Themes/` |
| The `.spookyrepo` folders that list server repositories in recent documents | `~/Library/Application Support/Spooky/Locations/` |
| Remote operations in the Activity window, kept for 7 days | `~/Library/Application Support/Spooky/Activity/` |
| The previous lists that the Activity window compares against | `~/Library/Application Support/Spooky/Baselines/` |
| Credentials saved to the Keychain | Keychain service `com.rakuyo.spooky.remote.<host alias>` |
| Hosting account tokens | Keychain service `com.rakuyo.spooky.hosting.<instance address>` |
| Host aliases managed on the SSH Hosts page of Settings | `~/.ssh/config`, the file the system's SSH reads |
| Local callbacks and signature verification | Private `/tmp/spooky-local-*` and `/tmp/spooky-verify-*` directories, removed when finished |
| File copies for Quick Look and other apps | Private `spooky-files-*` temporary directories, removed when the repository closes |

On servers:

| Data | Location |
|---|---|
| The remote helper and its askpass, GPG, and ssh-keygen entry points | `~/.spooky/bin/`, kept for later connections |
| Session runtime files | `/tmp/spooky-*`, removed when the session closes |

In repositories, pins, archives, parent branches, and branch review marks are stored in the repository's own Git configuration as `branch.<name>.spooky-*`. Repository settings are written to the same configuration.

## Localization

Spooky is localized into English, Simplified Chinese, Traditional Chinese, Japanese, Korean, German, French, and Spanish. It follows the system language and falls back to English. Strings are in `Sources/Spooky/Resources/<language>.lproj/`.

When you add a string, add it to every language with the same format arguments. `LocalizationTests` fails when a language is missing a key, a translation is empty, format arguments don't match, or a key isn't used anywhere. Keys built at run time are registered in `LocalizationTests.dynamicKeys`.

## Website

The website at [spooky.rakuyo.dev](https://spooky.rakuyo.dev), with the home page and the user guide, is built from `website/` with [Astro](https://astro.build) and [Starlight](https://starlight.astro.build). It needs Node.js 24, which mise installs for the website tasks only:

```sh
# Install the dependencies and start the development server
mise run website:dev

# Run the website's tests, check types and internal links, and build the site into website/dist/
mise run website:build
```

Pages quote the app's labels from `Localizable.strings` by resource key, so renaming or removing a key that the website uses breaks its build. The simulated window on the home page also takes its colors from `BuiltinThemes.json` and `NamedColors.json`. The app icon and the ghosts on the home page and the 404 page are drawn at build time by the app icon scripts in `scripts/icons/make-icon/`. Screenshots are stored with [Git LFS](https://git-lfs.com); install it before cloning to get them.

When the home page is opened on your machine (the development server, or a preview of the built site), a numbered grid covers the page and the header reads out where the top of the viewport and the ghost's center are, in grid cells, so you can point at where the scrolling ghost should do what. The published site doesn't show the grid.

GitHub Actions builds the website on pull requests that change it, and deploys it to GitHub Pages when it changes on `main`.

## Code style

The Swift code style follows [RakuyoKit/swift](https://github.com/RakuyoKit/swift), and Rust code follows `rustfmt` and `clippy`:

```sh
# Format Swift code and fix what can be fixed automatically
mise run swift:format

# Check Swift code style
mise run swift:lint

# Format Rust code
mise run rust:fmt

# Check Rust formatting and Clippy warnings
mise run rust:lint
```

SwiftLint runs in strict mode, so warnings fail the check too. The other coding conventions are in [AGENTS.md](AGENTS.md) (in Chinese).

## Contributing

- Before opening a pull request, run `mise run swift:lint`, `mise run rust:lint`, `mise run build`, and `mise run test`, and make sure they all pass. CI runs the same checks on macOS on every pull request and push to `main`, bundles the app, and also checks and tests `spooky-core` and `spooky-callback` on `windows-latest`

- If you change the app, launch it and check that your change works

- [AGENTS.md](AGENTS.md) has the conventions for code, comments, logs, tests, branch names, commit messages, and pull requests. Coding agents such as Claude Code and Codex follow it too. It's in Chinese

- Before bringing in outside code, make sure its license is compatible with GPL-3.0

## Friends

[LINUX DO](https://linux.do)

## License

Spooky is licensed under the [GNU General Public License v3.0](LICENSE).

### Third-party software

- [Sparkle](https://sparkle-project.org) 2.10.0, used for updates. Licensed under the MIT License; the license ships with the app as `Contents/Resources/Sparkle-LICENSE.txt`
- [syntect](https://github.com/trishume/syntect) 5.3.0, used for cross-platform syntax highlighting in the Rust core. Licensed under the MIT License; the full license is in [`crates/licenses/syntect-LICENSE.txt`](crates/licenses/syntect-LICENSE.txt) and ships with the app
- [two-face](https://github.com/CosmicHorrorDev/two-face) 0.5.3, used for extended syntax definitions and language detection in the Rust core. Dual-licensed under MIT / Apache-2.0; the full license (including upstream syntax definition notices) is in [`crates/licenses/two-face-LICENSE.txt`](crates/licenses/two-face-LICENSE.txt) and ships with the app
- [fancy-regex](https://github.com/fancy-regex/fancy-regex) 0.16.2, used as the pure-Rust regex engine behind `syntect`. Licensed under the MIT License; the full license is in [`crates/licenses/fancy-regex-LICENSE.txt`](crates/licenses/fancy-regex-LICENSE.txt) and ships with the app
- [Octicons](https://primer.style/octicons) 19.43.0, used for the state icons of pull requests and merge requests. Copyright (c) 2026 GitHub Inc. Licensed under the MIT License; the full license is in [`Sources/Spooky/Octicons/LICENSE`](Sources/Spooky/Octicons/LICENSE) and ships with the app
- [Primer Primitives](https://github.com/primer/primitives) 11.10.0, used for the colors of the built-in GitHub themes. Copyright (c) 2018 GitHub Inc. Licensed under the MIT License; the full license is in [`Sources/Spooky/Resources/PrimerPrimitives-LICENSE.txt`](Sources/Spooky/Resources/PrimerPrimitives-LICENSE.txt) and ships with the app
- [One Dark Theme](https://github.com/one-dark/jetbrains-one-dark-theme), [Dracula for JetBrains](https://github.com/dracula/jetbrains), [Material Theme UI Lite](https://github.com/AtomMaterialUI/material-theme-ui-lite), and [Rakuyo’s Xcode themes](https://github.com/rakuyoMo/xcode-theme) provide built-in editor colors. The license notices ship with the app. [One Dark (ISC)](Sources/Spooky/Resources/OneDark-LICENSE.txt), [Dracula (MIT)](Sources/Spooky/Resources/Dracula-LICENSE.txt), [Material Theme UI Lite (MIT)](Sources/Spooky/Resources/MaterialThemeUILite-LICENSE.txt), [Mariana · Rakuyo (MIT)](Sources/Spooky/Resources/RakuyoXcodeTheme-LICENSE.txt)
- [intellij-community](https://github.com/JetBrains/intellij-community), used for the default color of modified lines in the side-by-side diff. Licensed under the Apache License 2.0
- [uniffi-rs](https://github.com/mozilla/uniffi-rs) 0.33.0, used to generate Rust / Swift FFI bindings. Licensed under the MPL-2.0; the full license is in [`crates/licenses/uniffi-LICENSE.txt`](crates/licenses/uniffi-LICENSE.txt) and ships with the app
- [flate2](https://github.com/rust-lang/flate2-rs) 1.1.11, used for raw deflate stream decompression in the Rust core (including multiplexed SSH channel output). Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/flate2-LICENSE.txt`](crates/licenses/flate2-LICENSE.txt) and ships with the app
- [tar](https://github.com/alexcrichton/tar-rs) 0.4.47, used for reading TAR archives in the Rust core. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/tar-LICENSE.txt`](crates/licenses/tar-LICENSE.txt) and ships with the app
- [getrandom](https://github.com/rust-random/getrandom) 0.4.4, used for cryptographically secure random byte generation in the Rust core. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/getrandom-LICENSE.txt`](crates/licenses/getrandom-LICENSE.txt) and ships with the app
- [sha2](https://github.com/RustCrypto/hashes) 0.11.3, used for snapshot SHA-256 verification in the Rust core. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/sha2-LICENSE.txt`](crates/licenses/sha2-LICENSE.txt) and ships with the app
- [tracing](https://github.com/tokio-rs/tracing) 0.1.45, used for structured diagnostics dispatch in the Rust core. Licensed under the MIT License; the full license is in [`crates/licenses/tracing-LICENSE.txt`](crates/licenses/tracing-LICENSE.txt) and ships with the app
- [tokio](https://tokio.rs) 1.54.2, used as the shared async runtime, local process executor, and multiplexed SSH transport in the Rust core. Licensed under the MIT License; the full license is in [`crates/licenses/tokio-LICENSE.txt`](crates/licenses/tokio-LICENSE.txt) and ships with the app
- [libc](https://github.com/rust-lang/libc) 0.2.191, used for Unix process group isolation and descriptor handling in the Rust core. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/libc-LICENSE.txt`](crates/licenses/libc-LICENSE.txt) and ships with the app
- [memchr](https://github.com/BurntSushi/memchr) 2.8.4 scans line boundaries during Diff parsing and patch reconstruction. The [MIT license](crates/licenses/memchr-LICENSE.txt) ships with the app.
- [serde](https://serde.rs) 1.0.230, used for structured serialization in the Rust callback relay and callback binary. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/serde-LICENSE.txt`](crates/licenses/serde-LICENSE.txt) and ships with the app
- [serde_json](https://github.com/serde-rs/json) 1.0.157, used for JSON message encoding and decoding in the Rust callback relay and callback binary. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/serde_json-LICENSE.txt`](crates/licenses/serde_json-LICENSE.txt) and ships with the app
- [notify](https://github.com/notify-rs/notify) 8.2.2, used for cross-platform local repository file event monitoring in the Rust core. Licensed under CC0-1.0; the full license is in [`crates/licenses/notify-LICENSE.txt`](crates/licenses/notify-LICENSE.txt) and ships with the app
- [windows-sys](https://github.com/microsoft/windows-rs) 0.61.2 (Windows target only), used for Windows Job Object process tree management and Win32 host platform adapters. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/windows-sys-LICENSE.txt`](crates/licenses/windows-sys-LICENSE.txt)
- [windows](https://github.com/microsoft/windows-rs) 0.61.3 and [windows-core](https://github.com/microsoft/windows-rs) 0.61.2 (Windows target only), used for COM, Shell, and WinRT integration in the Windows platform adapter layer (`spooky-windows`). Dual-licensed under MIT / Apache-2.0; the full licenses are in [`crates/licenses/windows-LICENSE.txt`](crates/licenses/windows-LICENSE.txt) and [`crates/licenses/windows-core-LICENSE.txt`](crates/licenses/windows-core-LICENSE.txt)
- [unicode-general-category](https://github.com/yeslogic/unicode-general-category) 1.1.0, used for Unicode character classification in inline diffing. Licensed under Apache-2.0; the full license is in [`crates/licenses/unicode-general-category-LICENSE.txt`](crates/licenses/unicode-general-category-LICENSE.txt) and ships with the app
- [unicode-normalization](https://github.com/unicode-rs/unicode-normalization) 0.1.26, used for Unicode normalization in inline diffing. Dual-licensed under MIT / Unicode-3.0; the full license is in [`crates/licenses/unicode-normalization-LICENSE.txt`](crates/licenses/unicode-normalization-LICENSE.txt) and ships with the app
- [unicode-segmentation](https://github.com/unicode-rs/unicode-segmentation) 1.14.0, used for grapheme and word segmentation in inline diffing. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/unicode-segmentation-LICENSE.txt`](crates/licenses/unicode-segmentation-LICENSE.txt) and ships with the app
- [reqwest](https://github.com/seanmonstar/reqwest) 0.13.5, used as the cross-platform HTTP transport for hosting service requests in the Rust core. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/reqwest-LICENSE.txt`](crates/licenses/reqwest-LICENSE.txt) and ships with the app
- [rustls](https://rustls.dev) 0.23.49, used for TLS in the Rust core HTTP transport. Multi-licensed under Apache-2.0 / ISC / MIT; the full license is in [`crates/licenses/rustls-LICENSE.txt`](crates/licenses/rustls-LICENSE.txt) and ships with the app
- [rustls-platform-verifier](https://github.com/rustls/rustls-platform-verifier) 0.7.1, used to verify TLS certificates against the system trust store in the Rust core HTTP transport. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/rustls-platform-verifier-LICENSE.txt`](crates/licenses/rustls-platform-verifier-LICENSE.txt) and ships with the app
- [rustls-graviola](https://github.com/ctz/graviola) 0.4.6, used as the `rustls` cryptographic provider in the Rust core HTTP transport. Multi-licensed under Apache-2.0 / ISC / MIT-0; the full license is in [`crates/licenses/rustls-graviola-LICENSE.txt`](crates/licenses/rustls-graviola-LICENSE.txt) and ships with the app
- [graviola](https://github.com/ctz/graviola) 0.4.6, used for cryptographic primitives behind `rustls-graviola` in the Rust core HTTP transport. Multi-licensed under Apache-2.0 / ISC / MIT-0; the full license is in [`crates/licenses/graviola-LICENSE.txt`](crates/licenses/graviola-LICENSE.txt) and ships with the app
- [url](https://github.com/servo/rust-url) 2.5.9, used for URL parsing and encoding in the Rust core HTTP and hosting modules. Dual-licensed under MIT / Apache-2.0; the full license is in [`crates/licenses/url-LICENSE.txt`](crates/licenses/url-LICENSE.txt) and ships with the app
- [Inter](https://rsms.me/inter/) 4.001 and [Noto Sans SC](https://fonts.google.com/noto/specimen/Noto+Sans+SC) 2.004, used for the text in the promo videos. Licensed under the SIL Open Font License 1.1; the full licenses are in [`artifacts/promo/fonts/`](artifacts/promo/fonts/)
