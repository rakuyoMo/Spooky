<h1 align="center">Spooky</h1>

<div align="center">

[English](README.md) | 简体中文

macOS 原生 Git 客户端，本机仓库和服务器上的仓库都能直接操作。

[![CI](https://github.com/rakuyoMo/Spooky/actions/workflows/ci.yml/badge.svg)](https://github.com/rakuyoMo/Spooky/actions/workflows/ci.yml)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-000000?logo=apple&logoColor=white)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust 1.100.1](https://img.shields.io/badge/Rust-1.100.1-000000?logo=rust&logoColor=white)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)

</div>

> [!NOTE]
> 想直接使用 Spooky 的话，从 [GitHub Releases](https://github.com/rakuyoMo/Spooky/releases/latest) 下载；第一次打开前，先看使用手册里的 [安装 Spooky](https://spooky.rakuyo.dev/zh-cn/guide/start/install/)。

## 简介

Spooky 既能打开本机的 Git 仓库，也能经 SSH 直接操作另一台机器上的仓库。

服务器仓库的工作区始终留在服务器上：Git 命令与文件读写都在服务器上执行，不需要把仓库克隆到本机。

连接使用系统自带的 SSH 和 `~/.ssh/config` 里的主机别名，认证与主机指纹由 OpenSSH 处理，单条 SSH 通道内的命令复用、回调与文件传输由 Spooky 协议承载。

本文写给开发者：需要哪些工具，怎样构建、运行、测试与调试 Spooky，以及怎样参与贡献。

## 环境要求

Spooky 需要搭载 Apple 芯片或 Intel 处理器、运行 macOS 15 或更高版本的 Mac。

### 开发环境

- 带 Swift 6.2 或更高版本的 Xcode，开发机的 macOS 须满足所用 Xcode 的系统要求。GitHub 托管的 CI 与发布使用 [`ci.yml`](.github/workflows/ci.yml) 里 `GITHUB_HOSTED_DEVELOPER_DIR` 指定的 Xcode（开启 `SPOOKY_MACOS_SELF_HOSTED=true` 时使用自托管 Tart 虚拟机镜像内的 Xcode），复现这些构建时用同一版

- [mise](https://mise.jdx.dev)，用来执行 `mise.toml` 里定义的构建、测试、代码规范、发布与官网任务，并通过 `[tools]` 在 macOS 上自动管理 Rust `1.100.1`

### Git 与服务器

Spooky 在仓库所在的机器上执行 Git，用来测试的机器需要：

- 本机和服务器上的 Git 都需要 `2.41.0` 或更高版本，这个要求来自 Spooky 使用的 `git fetch --porcelain`
  - 本机仓库使用 `/usr/bin/git`，也可以在设置里换成别的 Git 程序
  - 服务器仓库使用该主机上的 Git

- 服务器上：
  - 在服务器上为 Git 输入 SSH 私钥口令时，OpenSSH 需要 `8.4` 或更高版本
  - `/usr/bin/perl`，以及核心模块 `IO::Select`、`IO::Socket::UNIX`、`JSON::PP`、`POSIX`
  - 不需要 root 权限，也不安装常驻服务

- 使用 Git LFS 的仓库，需要仓库所在的机器上有 Git LFS `2.9.0` 或更高版本，并在那里 Git 使用的 `PATH` 里

- 经 sshfs 挂载服务器仓库时，本机需要 sshfs 及 macFUSE 或 FUSE-T

- Pull Request 与 Merge Request 需要 github.com、GitLab.com 或私有部署 GitLab `9.0` 及以上版本的账号

## 构建与运行

命令都在仓库根目录执行：

```sh
# 获取源码
git clone https://github.com/rakuyoMo/Spooky.git
cd Spooky

# 编译核心库、App 与 CLI
mise run build

# 启动 App
swift run Spooky

# 编译 CLI 可执行文件
swift build --product SpookyCLI
```

`mise run build`、`./scripts/bundle/build-app.sh` 与 `mise run bundle` 会先自动构建 Rust 静态库与 UniFFI Swift 绑定；直接执行 `swift build` 或 `swift run` 前，需先运行 `mise run rust:build` 更新生成的 XCFramework 与绑定。

`swift run` 直接启动可执行文件，没有 App 包才带的应用图标、更新说明、许可证与本地化的权限说明，更新与系统通知也不启用。

需要这些，或者要从访达打开 Spooky、在系统设置里单独设置它的语言时，生成开发版 App。开发版与发布版 App 包都在 `Contents/Helpers/` 中包含 CLI 可执行文件（`spooky`）与本机回调入口（`spooky-callback`）：

```sh
# 生成 .build/Spooky.app
./scripts/bundle/build-app.sh

# 启动生成的 App
open .build/Spooky.app
```

发布版 App 采用分架构独立单架构 release 构建，可执行文件去掉了符号表，并做 ad-hoc 签名与架构校验；同一次构建的调试符号放在它旁边。默认构建本机架构，也可通过 `--arch arm64` / `--arch x86_64` 与 `--output-dir` 分别产出：

```sh
# 按本机架构生成 build/Spooky.app 与 build/Spooky.dSYM
mise run bundle

# 分别产出 Apple 芯片与 Intel 架构的独立发布包
./scripts/bundle/bundle.sh --arch arm64 --output-dir build/arm64
./scripts/bundle/bundle.sh --arch x86_64 --output-dir build/x86_64
```

## 架构

Spooky 由 Rust 跨平台核心 workspace（`crates/`）与包含五个产品 target 的 Swift Package 组成。`SpookyDomain` ← `SpookyServices` ← `SpookyMacAdapters` ← `Spooky` 构成主依赖链（`SpookyCLI` 依赖 `SpookyDomain` 与 `SpookyServices`）：

- `crates/`（`spooky-core`、`spooky-ffi`、`spooky-callback`、`uniffi-bindgen`）：Rust 跨平台核心 workspace，通过本地生成的 `SpookyCoreFFI`（XCFramework）与 `SpookyCoreBindings` 接入 SwiftPM；承载 `WorkingCopy` 的纯解析、Diff、行内比较、补丁重组、`PatchPreimage`、快照校验、基础能力（`flate2`、`sha2`、`getrandom`、`tracing`）、本机进程执行器、跨平台回调中继、跨平台 SSH 单通道复用传输层、Git 执行层（`GitRunner`、排队与写事务、不可变读取缓存、认证注入与脱敏）、仓库文件读写（`RepositoryFiles`）、Git 配置读写、历史与文件视图、版本导出、引用 / 分支 / 标签 / 远端 / 工作树、工作区操作、冲突、文件操作与废纸篓、进行中的操作、提交、签名密钥列表、图片 Diff 数据源、储藏、同步、Git SVN、改写历史（含交互式变基编辑器）、撤销快照与反向操作、子模块、Git LFS（`LFSPointer` 与 LFS 操作）、主机级操作（目录浏览、仓库扫描、新建与克隆）、仓库识别与概况（`LocalRepository`、`RepositorySummary`）、外部工具文件与会话缓存（`ExternalToolFiles`、`MergeToolFiles`、`EditingCopy`、`RepositoryFileCache`）、完整托管服务客户端（HTTP 传输 `ReqwestHttpTransport`、`HostingClient`、`GitHubDeviceFlow`、`GitLabPasswordGrant`、Pull Request / Merge Request、评论、标签、合并、CI/CD 检查、作业步骤、检查日志清洗与 `RepositoryPullRequests`）、SSH 主机配置（`ssh::config_file`）、视图引用与链接编解码（`ViewReference`、`NavigationHistory`、`SpookyUrl`）、诊断脱敏（`redact_diagnostic`）、跨平台本机工作区文件事件监听（`notify`）、跨平台语法识别 / 并行 UTF-16 逐行着色与协调器（`syntect` + `two-face`、`SyntaxHighlightCoordinator`）、无头应用引擎与仓库状态机（`CoreEngine`、`RepositoryEngineHandle`、写队列、乐观暂存、撤销栈、补丁行选区、会话主干、自动获取、本机挂载、命令执行计划、历史、版本比较、文件视图、储藏、Reflog、子模块、工作树、分支整理、Pull Request / CI / 讨论 / 新建表单、书签树、主题、活动归档、托管账号、运行配置及跨平台结构化文件持久化与存量迁移（`FilePersistence` / `FilePersistenceStore`））及原生 `spooky-callback` 二进制

- `SpookyDomain`（`Sources/SpookyDomain/`）：纯领域层，不导入 Apple 或 POSIX 专属框架，包含 Git 与协议模型、解析器、跨平台路径语义、纯值行排版算法与平台端口协议（`WorkingCopy` 核心运算、`SyntaxHighlightCoordinator` 与 `FilePersistenceStore` 经 `SpookyCoreBindings` 桥接调用）

- `SpookyServices`（`Sources/SpookyServices/`）：跨平台薄桥接层，仅依赖 `SpookyCoreBindings` 与 `SpookyDomain`（零 AppKit、SwiftUI、Security、CryptoKit 或 os 依赖），提供 `GitRunner`、`RemoteConnection`、`RepositoryFiles`、`LocalRepository`、`RepositorySummary`、`RepositoryFileCache`、`RustFileWatcher`、`GlobalGitConfig`、`RepositorySettings`、`SSHConfigFile` / `SSHHostsStore`、回调中继、主机级与外部工具服务、历史 / 文件视图 / 版本导出、引用与工作树服务、工作区操作 / 冲突 / 文件与废纸篓 / 进行中的操作 / 提交 / 签名密钥与图片 Diff 服务、储藏 / 同步 / SVN / 改写历史 / 撤销 / 子模块 / LFS 服务、完整托管服务（`HostingClient`、Pull Request / Merge Request、CI/CD 检查与日志、`RepositoryPullRequests`、`HostingRuntime`、`GitHubDeviceFlow`、`GitLabPasswordGrant`）、结构化错误与 `CoreFailure` 映射，以及 `Engine/` 子目录下的无头核心引擎薄桥接（`CoreEngine`、`RepositoryEngineHandle` 与全部跨平台状态机，经 `AsyncStream` 发布增量事件并通过显式 `close()` 释放资源）

- `SpookyMacAdapters`（`Sources/SpookyMacAdapters/`）：macOS 平台适配层（本机 Git / shell / SSH agent 发现、网络与卷监听、`UserDefaults`、钥匙串、桌面面板、本地挂载、`URLSessionHTTPTransport`、`HostEngine` 与 `LocalCallbackSession`）

- `Spooky`（`Sources/Spooky/`）：macOS 原生 App 与薄 `@MainActor @Observable` 绑定桥，AppKit 管理窗口、分栏、工具栏和菜单，SwiftUI 承载内容

- `SpookyCLI`（`Sources/SpookyCLI/`）：命令行入口，检查参数和仓库路径，再请求 App 打开 `spooky://` 链接

贯穿整个代码库的几项设计：

- **Git 一律经 `GitRunner` 执行**：由 `crates/spooky-core` 实现并经 `SpookyServices` 桥接，本机与服务器仓库共用一套接口。本机仓库执行设置里选的 Git 程序，服务器仓库经 `/usr/bin/ssh` 在服务器上执行

- **一次一个写操作**：每个仓库一条写队列，打开它的窗口共用；写操作按发起的先后一次执行一个，正有写操作时发起的排队等着轮到。纯读取的 Git 命令登记在 `is_git_read_only`（Swift 侧 `GitCommand.isReadOnly` 仅作转发），其余命令都按写操作处理

- **服务器连接**：每个服务器工作区在单条系统 SSH 通道上复用全部会话与命令，空闲 10 分钟后退出。首次连接检查通过后，Perl 写的远端包装器 `spooky-remote.pl` 按内容摘要命名，安装到服务器的 `~/.spooky/bin/`，在通道内以二进制帧协议并发执行命令、流式读写与传输文件、确认远端取消并按往返时延动态启用输出压缩

- **回调**：Git 需要密码、口令或编辑器时，本机仓库经 Rust 回环 TCP 中继（`RustCallbackRelay`）与原生 `spooky-callback` 二进制回到本机，服务器仓库经服务器会话目录里的 Unix socket 接入 SSH 复用通道内的回调帧回到本机 Rust `CallbackCore`

- **刷新**：本机仓库在跨平台文件监听器（`RustFileWatcher`，基于 `notify`，macOS 底层为 FSEvents）报告文件变化时刷新；服务器仓库在前台每 2 秒、后台每 10 秒轮询一次，服务器持续回得慢时间隔拉长

- **交给其它程序的文件**：Quick Look、外部工具与拖出的文件一律经 `RepositoryFileCache` 取得，服务器上的路径不会交给本机的文件 API

- **托管服务**：对 GitHub 与 GitLab 的请求都经 `HostingClient` 从本机发出（由 `crates/spooky-core` 实现并经 `SpookyServices` 桥接，macOS 通过 `URLSessionHTTPTransport` 注入平台 HTTP 传输）

各目录的职责与跨模块的设计见 [架构](docs/architecture.md)，写代码时必须遵守的约束见 [AGENTS.md](AGENTS.md)。

## 测试

```sh
# 运行默认开启的测试
mise run test

# 只运行一个测试套件
swift test --filter LocalizationTests
```

- `mise run test` 会先构建 debug 版 Rust 静态库，再串联运行 Rust workspace 测试（`cargo test --workspace`）与默认开启的 Swift Testing 测试；涉及 Git 的测试在临时仓库中运行，不读取系统和用户的全局 Git 配置

- App 测试里的窗口一律透明、sheet 不播动画，运行期间屏幕上不出现窗口

- 经辅助功能接口读取窗口的测试，只在运行测试的进程有辅助功能权限时运行；在终端里运行时，权限跟随终端程序

- Git LFS 的测试只在 `PATH` 或 Homebrew 的目录里找得到 `git-lfs` 时运行

- 测试不设时间上限。运行卡住时，输出里只有开始、没有结束的那一项就是卡住的测试；CI 的测试 job 在 30 分钟后结束

需要服务器、github.com 或大仓库的测试默认跳过，用环境变量开启：

| 环境变量 | 开启的测试 |
|---|---|
| `SPOOKY_REMOTE_TESTS=1` | 服务器测试，连接 SSH 主机别名 `spooky-test` |
| `SPOOKY_GITHUB_TESTS=1` | 在 github.com 测试仓库上进行的 Pull Request 测试，另需 `SPOOKY_GITHUB_TOKEN` 与 `SPOOKY_GITHUB_REPOSITORY` |
| `SPOOKY_PERFORMANCE_TESTS=1` | 在生成的 10 万个文件、6 万个提交的仓库上进行的性能测试 |

运行 Release 性能测试（`SPOOKY_PERFORMANCE_TESTS=1`）前，先执行 `mise run rust:build-release`，确保链接 Release 优化的 Rust 静态库。

准备方法与 CI 测试事件的排查见 [测试](docs/testing.md)。

## 调试

### 日志

Spooky 的日志写在 `com.rakuyo.spooky` 子系统下，category 是所在的类型名：

```sh
# 实时查看日志
/usr/bin/log stream --predicate 'subsystem == "com.rakuyo.spooky"' --level info

# 查看最近 5 分钟的日志
/usr/bin/log show --last 5m --predicate 'subsystem == "com.rakuyo.spooky"' --info
```

日志记录连接状态的切换、远端会话、Git 命令的失败与取消、写操作与回调请求，不记命令参数、命令输出、提交信息与凭据。

仓库路径、主机别名等用户数据标为私有，在日志里显示为 `<private>`。zsh 里的 `log` 是内建命令，所以要写完整路径。

### Developer 菜单

在设置的 “通用” 页勾选 “显示 Developer 菜单” 后，菜单栏多出 Developer 菜单：

- **User Defaults**：把全部偏好打印到标准输出；重置核心运行配置与 macOS UI 偏好，同时保留全部跨平台用户数据（书签、身份档案、托管账号与远端关联、服务器仓库的本机位置、自定义工具栏按钮）以及其他终端配置与常规版式侧边栏呈现方式；或者不经询问同时清空整个偏好域与 `~/Library/Application Support/Spooky/` 中的配置及用户数据

- **Test Crash Reporting**：用伪造的异常或非法内存访问让 App 崩溃，检查崩溃报告

- **Auto-Archive Branches**：立即运行自动归档，或清掉各仓库上次检查自动归档的时刻

- **Show What’s New Card**：在侧边栏重新显示新功能卡片

- **Auto-Reload Repository**：打开或关闭文件监听与轮询触发的刷新

### 数据存放的位置

本机：

| 数据 | 位置 |
|---|---|
| 核心与跨平台设置、书签、身份档案、账号列表与远端关联、服务器仓库的本机位置、自定义工具栏按钮及仓库运行状态（结构化 JSON 文件：`settings.json`、`bookmarks.json`、`user-profiles.json`、`hosting-accounts.json`、`server-locations.json`、`toolbar-buttons.json`、`repository-state.json`、`migration.json`） | `~/Library/Application Support/Spooky/`（首次启动从偏好设置域 `com.rakuyo.spooky` 平滑迁移，原域保留用户数据键供回滚） |
| macOS 窗口版式与分栏尺寸、侧边栏展开态与呈现方式、外观深浅、应用图标组、终端选择及 Developer 菜单偏好 | 偏好设置域 `com.rakuyo.spooky` |
| 主题，一个主题一个 `.spookytheme` 文件 | `~/Library/Application Support/Spooky/Themes/` |
| 把服务器仓库登记进最近文稿的 `.spookyrepo` 文件夹 | `~/Library/Application Support/Spooky/Locations/` |
| “活动” 窗口里的远程操作记录，保留 7 天 | `~/Library/Application Support/Spooky/Activity/` |
| “活动” 窗口用来计算增减的上一次清单 | `~/Library/Application Support/Spooky/Baselines/` |
| 存入钥匙串的凭据 | 钥匙串，服务名 `com.rakuyo.spooky.remote.<主机别名>` |
| 托管账号的令牌 | 钥匙串，服务名 `com.rakuyo.spooky.hosting.<实例地址>` |
| 在设置的 “SSH 主机” 页管理的主机别名 | `~/.ssh/config`，系统 SSH 读的那份配置 |
| 本机回调与签名校验 | 私有的 `/tmp/spooky-local-*` 与 `/tmp/spooky-verify-*` 目录，结束后清理 |
| 交给 Quick Look 和其它程序的文件副本 | 私有的 `spooky-files-*` 临时目录，关闭仓库后清理 |

服务器：

| 数据 | 位置 |
|---|---|
| 远端包装器及其 askpass、GPG 与 ssh-keygen 入口 | `~/.spooky/bin/`，会话结束后保留，供下次连接使用 |
| 会话期间的运行时文件 | `/tmp/spooky-*`，关闭会话后清理 |

仓库里，分支的置顶、归档、父分支与分支整理标记保存在仓库自己的 Git 配置里，键为 `branch.<名称>.spooky-*`；仓库设置同样写进这份配置。

## 本地化

Spooky 支持英文、简体中文、繁体中文、日文、韩文、德文、法文和西班牙文，跟随系统语言，其它语言环境下显示英文。文案在 `Sources/Spooky/Resources/<语言>.lproj/`。

新增文案时，所有语言一起加上，格式参数保持一致。任一语言缺少资源键、译文为空、格式参数对不上，或者资源键没有被界面用到时，`LocalizationTests` 都会失败；运行时拼出的资源键登记在 `LocalizationTests.dynamicKeys`。

## 官网

官网 [spooky.rakuyo.dev](https://spooky.rakuyo.dev) 有首页与使用手册，由 `website/` 用 [Astro](https://astro.build) 与 [Starlight](https://starlight.astro.build) 构建。构建需要 Node.js 24，由 mise 只为官网的任务安装：

```sh
# 安装依赖并启动开发服务器
mise run website:dev

# 运行官网的自测，检查类型与站内链接，构建到 website/dist/
mise run website:build
```

页面里的界面叫法按资源键取自 `Localizable.strings`，官网用到的资源键改名或删除时，官网的构建会失败。首页的模拟窗口还从 `BuiltinThemes.json` 与 `NamedColors.json` 取颜色。首页与 404 页上的应用图标和幽灵，构建时由 `scripts/icons/make-icon/` 里应用图标的绘制脚本画出。截图存在 [Git LFS](https://git-lfs.com) 里，克隆前先装好它才能取到截图。

在本机打开首页时（开发服务器或预览构建出的站点），页面上铺一层带序号的网格，页头读出视口顶边与幽灵中心所在的格，方便按坐标说明跟着滚动的小幽灵在哪里该做什么；发布的站点上不显示这层网格。

改到官网的 PR 由 GitHub Actions 构建一次，`main` 上官网有变化时再发布到 GitHub Pages。

## 代码规范

Swift 代码风格以 [RakuyoKit/swift](https://github.com/RakuyoKit/swift) 为准，Rust 代码遵循 `rustfmt` 与 `clippy`：

```sh
# 按代码规范格式化 Swift 代码，并自动修复可修复的问题
mise run swift:format

# 检查 Swift 代码规范
mise run swift:lint

# 格式化 Rust 代码
mise run rust:fmt

# 检查 Rust 代码格式与 Clippy 警告
mise run rust:lint
```

SwiftLint 以严格模式运行，警告同样算不通过。其余编码约定见 [AGENTS.md](AGENTS.md)。

## 参与贡献

- 提交 PR 前，请运行 `mise run swift:lint`、`mise run rust:lint`、`mise run build` 和 `mise run test`，确认都能通过；CI 会在每个 PR 与推送到 `main` 时在 macOS 上运行同样的检查并打包 App，同时在 `windows-latest` 上运行 `spooky-core` 与 `spooky-callback` 的 Clippy 检查与单元测试

- 改动 App 时，还要实际启动 App，确认改动的效果

- 代码、注释、日志、测试、分支命名、提交信息与 PR 的约定见 [AGENTS.md](AGENTS.md)，Claude Code、Codex 等编程 Agent 同样遵循它

- 引入外部代码前，请先确认它的许可证与 GPL-3.0 兼容

## 友链

[LINUX DO](https://linux.do)

## 许可证

Spooky 以 [GNU General Public License v3.0](LICENSE) 许可证发布。

### 第三方软件

- [Sparkle](https://sparkle-project.org) 2.10.0，用于更新，以 MIT 许可证发布；许可证随 App 附在 `Contents/Resources/Sparkle-LICENSE.txt`
- [syntect](https://github.com/trishume/syntect) 5.3.0，用于 Rust 核心的跨平台语法高亮，以 MIT 许可证发布；许可证全文见 [`crates/licenses/syntect-LICENSE.txt`](crates/licenses/syntect-LICENSE.txt)，并随 App 一同分发
- [two-face](https://github.com/CosmicHorrorDev/two-face) 0.5.3，用于 Rust 核心的扩展语法定义与语言识别，以 MIT / Apache-2.0 双许可发布；内置扩展语法定义及其上游许可证声明一并包含于 [`crates/licenses/two-face-LICENSE.txt`](crates/licenses/two-face-LICENSE.txt)，并随 App 一同分发
- [fancy-regex](https://github.com/fancy-regex/fancy-regex) 0.16.2，用作 `syntect` 的纯 Rust 正则后端，以 MIT 许可证发布；许可证全文见 [`crates/licenses/fancy-regex-LICENSE.txt`](crates/licenses/fancy-regex-LICENSE.txt)，并随 App 一同分发
- [Octicons](https://primer.style/octicons) 19.43.0，用于 Pull Request 与 Merge Request 的状态图标。Copyright (c) 2026 GitHub Inc.，以 MIT 许可证发布；许可证全文见 [`Sources/Spooky/Octicons/LICENSE`](Sources/Spooky/Octicons/LICENSE)，并随 App 一同分发
- [Primer Primitives](https://github.com/primer/primitives) 11.10.0，用于内置 GitHub 主题的配色。Copyright (c) 2018 GitHub Inc.，以 MIT 许可证发布；许可证全文见 [`Sources/Spooky/Resources/PrimerPrimitives-LICENSE.txt`](Sources/Spooky/Resources/PrimerPrimitives-LICENSE.txt)，并随 App 一同分发
- 内置编辑器的配色来自 [One Dark Theme](https://github.com/one-dark/jetbrains-one-dark-theme)、[Dracula for JetBrains](https://github.com/dracula/jetbrains)、[Material Theme UI Lite](https://github.com/AtomMaterialUI/material-theme-ui-lite) 与 [Rakuyo 的 Xcode 主题](https://github.com/rakuyoMo/xcode-theme)。各项目的许可证与版权声明随 App 分发，见 [One Dark](Sources/Spooky/Resources/OneDark-LICENSE.txt)、[Dracula](Sources/Spooky/Resources/Dracula-LICENSE.txt)、[Material Theme UI Lite](Sources/Spooky/Resources/MaterialThemeUILite-LICENSE.txt) 与 [Mariana · Rakuyo](Sources/Spooky/Resources/RakuyoXcodeTheme-LICENSE.txt)
- [intellij-community](https://github.com/JetBrains/intellij-community)，用于两栏 Diff 里修改行的默认颜色，以 Apache License 2.0 发布
- [uniffi-rs](https://github.com/mozilla/uniffi-rs) 0.33.0，用于生成 Rust / Swift FFI 绑定，以 MPL-2.0 发布；许可证全文见 [`crates/licenses/uniffi-LICENSE.txt`](crates/licenses/uniffi-LICENSE.txt)，并随 App 一同分发
- [flate2](https://github.com/rust-lang/flate2-rs) 1.1.11，用于 Rust 核心的原始 Deflate 流解压（含 SSH 复用通道输出解压），以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/flate2-LICENSE.txt`](crates/licenses/flate2-LICENSE.txt)，并随 App 一同分发
- [tar](https://github.com/alexcrichton/tar-rs) 0.4.47，用于 Rust 核心读取 TAR 归档，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/tar-LICENSE.txt`](crates/licenses/tar-LICENSE.txt)，并随 App 一同分发
- [getrandom](https://github.com/rust-random/getrandom) 0.4.4，用于 Rust 核心的安全随机字节生成，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/getrandom-LICENSE.txt`](crates/licenses/getrandom-LICENSE.txt)，并随 App 一同分发
- [sha2](https://github.com/RustCrypto/hashes) 0.11.3，用于 Rust 核心的快照 SHA-256 校验，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/sha2-LICENSE.txt`](crates/licenses/sha2-LICENSE.txt)，并随 App 一同分发
- [tracing](https://github.com/tokio-rs/tracing) 0.1.45，用于 Rust 核心的结构化诊断日志分发，以 MIT 许可证发布；许可证全文见 [`crates/licenses/tracing-LICENSE.txt`](crates/licenses/tracing-LICENSE.txt)，并随 App 一同分发
- [tokio](https://tokio.rs) 1.54.2，用于 Rust 核心的共享异步运行时、本机进程执行与 SSH 复用传输，以 MIT 许可证发布；许可证全文见 [`crates/licenses/tokio-LICENSE.txt`](crates/licenses/tokio-LICENSE.txt)，并随 App 一同分发
- [libc](https://github.com/rust-lang/libc) 0.2.191，用于 Rust 核心在类 Unix 平台的进程组隔离与描述符处理，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/libc-LICENSE.txt`](crates/licenses/libc-LICENSE.txt)，并随 App 一同分发
- [memchr](https://github.com/BurntSushi/memchr) 2.8.4，用于 Diff 解析和补丁重组时定位换行符，[MIT 许可证](crates/licenses/memchr-LICENSE.txt) 随 App 一同分发。
- [serde](https://serde.rs) 1.0.230，用于 Rust 回调中继与回调二进制的结构化序列化，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/serde-LICENSE.txt`](crates/licenses/serde-LICENSE.txt)，并随 App 一同分发
- [serde_json](https://github.com/serde-rs/json) 1.0.157，用于 Rust 回调中继与回调二进制的 JSON 报文编解码，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/serde_json-LICENSE.txt`](crates/licenses/serde_json-LICENSE.txt)，并随 App 一同分发
- [notify](https://github.com/notify-rs/notify) 8.2.2，用于 Rust 核心的跨平台本机工作区文件事件监听，以 CC0-1.0 发布；许可证全文见 [`crates/licenses/notify-LICENSE.txt`](crates/licenses/notify-LICENSE.txt)，并随 App 一同分发
- [windows-sys](https://github.com/microsoft/windows-rs) 0.61.2（仅 Windows 目标），用于 Rust 核心在 Windows 平台的 Job Object 进程树管理与 Win32 宿主机适配，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/windows-sys-LICENSE.txt`](crates/licenses/windows-sys-LICENSE.txt)
- [windows](https://github.com/microsoft/windows-rs) 0.61.3 与 [windows-core](https://github.com/microsoft/windows-rs) 0.61.2（仅 Windows 目标），用于 Windows 平台适配层（`spooky-windows`）的 COM、Shell 与 WinRT 集成，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/windows-LICENSE.txt`](crates/licenses/windows-LICENSE.txt) 与 [`crates/licenses/windows-core-LICENSE.txt`](crates/licenses/windows-core-LICENSE.txt)
- [unicode-general-category](https://github.com/yeslogic/unicode-general-category) 1.1.0，用于行内 Diff 的 Unicode 字符分类，以 Apache-2.0 发布；许可证全文见 [`crates/licenses/unicode-general-category-LICENSE.txt`](crates/licenses/unicode-general-category-LICENSE.txt)，并随 App 一同分发
- [unicode-normalization](https://github.com/unicode-rs/unicode-normalization) 0.1.26，用于行内 Diff 的 Unicode 规范化，以 MIT / Unicode-3.0 双许可发布；许可证全文见 [`crates/licenses/unicode-normalization-LICENSE.txt`](crates/licenses/unicode-normalization-LICENSE.txt)，并随 App 一同分发
- [unicode-segmentation](https://github.com/unicode-rs/unicode-segmentation) 1.14.0，用于行内 Diff 的字素与分词切分，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/unicode-segmentation-LICENSE.txt`](crates/licenses/unicode-segmentation-LICENSE.txt)，并随 App 一同分发
- [reqwest](https://github.com/seanmonstar/reqwest) 0.13.5，用于 Rust 核心托管服务请求的跨平台 HTTP 传输，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/reqwest-LICENSE.txt`](crates/licenses/reqwest-LICENSE.txt)，并随 App 一同分发
- [rustls](https://rustls.dev) 0.23.49，用于 Rust 核心 HTTP 传输的 TLS 支持，以 Apache-2.0 / ISC / MIT 多许可发布；许可证全文见 [`crates/licenses/rustls-LICENSE.txt`](crates/licenses/rustls-LICENSE.txt)，并随 App 一同分发
- [rustls-platform-verifier](https://github.com/rustls/rustls-platform-verifier) 0.7.1，用于 Rust 核心 HTTP 传输的系统证书校验，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/rustls-platform-verifier-LICENSE.txt`](crates/licenses/rustls-platform-verifier-LICENSE.txt)，并随 App 一同分发
- [rustls-graviola](https://github.com/ctz/graviola) 0.4.6，用于 Rust 核心 HTTP 传输的 `rustls` 密码学后端，以 Apache-2.0 / ISC / MIT-0 多许可发布；许可证全文见 [`crates/licenses/rustls-graviola-LICENSE.txt`](crates/licenses/rustls-graviola-LICENSE.txt)，并随 App 一同分发
- [graviola](https://github.com/ctz/graviola) 0.4.6，用于 Rust 核心 HTTP 传输中 `rustls-graviola` 的底层密码学原语，以 Apache-2.0 / ISC / MIT-0 多许可发布；许可证全文见 [`crates/licenses/graviola-LICENSE.txt`](crates/licenses/graviola-LICENSE.txt)，并随 App 一同分发
- [url](https://github.com/servo/rust-url) 2.5.9，用于 Rust 核心 HTTP 与托管模块的 URL 解析及编码，以 MIT / Apache-2.0 双许可发布；许可证全文见 [`crates/licenses/url-LICENSE.txt`](crates/licenses/url-LICENSE.txt)，并随 App 一同分发
- [Inter](https://rsms.me/inter/) 4.001 与 [Noto Sans SC](https://fonts.google.com/noto/specimen/Noto+Sans+SC) 2.004，用于宣传片的文字，以 SIL Open Font License 1.1 发布；许可证全文见 [`artifacts/promo/fonts/`](artifacts/promo/fonts/)
