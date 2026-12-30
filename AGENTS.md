# AGENTS.md

本文件是协作 Agent（Claude Code、Codex 等）在本仓库工作时的指引，同时也是人类阅读的协作规范源。

## 项目概述

Spooky 是一个原生 macOS Git 客户端：既能打开本机仓库，也能经 SSH 直接操作另一台机器上的仓库。

- `SpookyDomain` 是纯领域层、`SpookyServices` 是跨平台薄桥接层（含 `Engine/` 无头核心引擎薄桥接）、`SpookyMacAdapters` 是 macOS 平台适配层，`Spooky` 是可运行的桌面 App
- 远端仓库的工作区留在远端机器，客户端经系统 SSH、用 `~/.ssh/config` 中的主机别名访问
- 纯开源的个人工具，只在 GitHub 分发
- 许可证为 [GPL-3.0](LICENSE)
  - 引入外部代码前先确认许可证与 GPL-3.0 兼容，并保留所需的版权与许可声明

## 文档

| 文档 | 内容 |
|---|---|
| [README.md](README.md)、[README-ZH.md](README-ZH.md) | 写给开发者：简介、环境要求、构建与运行、架构概览、测试、调试、本地化、代码规范、发布与贡献 |
| [docs/architecture.md](docs/architecture.md) | 模块划分与跨模块的设计 |
| [docs/testing.md](docs/testing.md) | 自动测试、CI 测试事件与显式开启的测试 |
| [docs/releasing.md](docs/releasing.md) | 版本号、发布流程与更新说明的写法 |
| [docs/windows-roadmap.md](docs/windows-roadmap.md) | 支持 Windows 的跨平台演进路线、各阶段改动与当前进度 |
| [docs/gerrit-roadmap.md](docs/gerrit-roadmap.md) | 支持 Gerrit 工作流与代码评审的演进路线、各阶段改动与当前进度 |

- 改动一个模块前，先读 `docs/architecture.md` 里相关的节
- 内容按归属写：
  - 本文件：协作与编码的规范，以及写代码时必须遵守的约束
  - `docs/`：模块与设计的变化写进 `architecture.md`，测试方式的变化写进 `testing.md`，发布方式的变化写进 `releasing.md`，Windows 与 Gerrit 的支持路线与进度变化分别写进 `windows-roadmap.md` 与 `gerrit-roadmap.md`
  - README：开发与运行环境，构建、测试、调试与发布的方式，贯穿全局的设计，Developer 菜单，数据存放的位置，支持的语言或第三方软件变化时修改，`README.md` 与 `README-ZH.md` 同步修改
  - 代码注释：Git 或其它工具在某处实现里的特殊行为与绕开的办法，写在处理它的代码旁，不写进文档
- README 写给开发者，不写功能介绍与使用方法：功能列表、快速上手、操作步骤、快捷键与权限说明都由项目的专门网站介绍
- 逐个文件的清单与说明这类读代码就能得到的内容，不抄进文档
- 仓库里不放 `CLAUDE.md`：Claude Code 默认只在项目没有 `CLAUDE.md` 时读取本文件
  - 发现仓库里出现了 `CLAUDE.md`，把其中的规范搬进本文件，再删掉它
- 文档正文不使用 `@路径` 语义（避免被 Claude Code 误展开），引用其它文件统一用 Markdown 链接

## 技术栈与环境

- Swift 6.2，工程由 Swift Package Manager 管理
- Rust 1.100.1（Cargo workspace，由 `mise.toml` 的 `[tools]` 在 macOS 上统一管理）与 UniFFI 0.33.0（生成 Swift 6 绑定与 XCFramework）
- 测试与发布始终用同一版 Xcode：改 GitHub 托管机版本时，`ci.yml` 与 `release.yml` 的托管机 `runs-on` 和 `GITHUB_HOSTED_DEVELOPER_DIR` 一起改；开启自托管 Tart 临时 VM（`SPOOKY_MACOS_SELF_HOSTED=true`）时，保持基础镜像内 Xcode 版本一致
- 包的最低平台为 macOS 15，定义于 `Package.swift`
- 本机子进程执行器、SSH 单通道复用传输层、Git 执行层、文件读写、配置读写、历史查询 / 提交图 / 签名校验、文件视图、版本导出、引用 / 分支 / 标签 / 远端管理与工作树、工作区操作、冲突、文件操作与废纸篓、进行中的操作、提交、签名密钥列表、图片 Diff 数据源、储藏、同步、Git SVN、改写历史（含跨平台交互式变基编辑器）、撤销快照与引用 / 远端 / 标签 / 同步反向操作、子模块（含解析与 `+Undo` 反向操作）、Git LFS 与 `LFSPointer` 解析、主机级操作（本机原生目录浏览 / 路径检查 / 仓库扫描、新建、Git 与 Git SVN 克隆及进度解析）、仓库识别与概况（`LocalRepository`、`RepositorySummary`）、外部工具文件与会话缓存（`ExternalToolFiles`、`MergeToolFiles`、`EditingCopy`、`RepositoryFileCache`）、托管服务 HTTP 传输、`HostingClient` 核心、账号认证（`GitHubDeviceFlow`、`GitLabPasswordGrant`）、Pull Request / Merge Request（含评论与回复、合并、标签）、CI/CD 检查与作业步骤、`PullRequestCheckLog` 清洗和 `RepositoryPullRequests`，SSH 主机配置解析与按行编辑 / 原子写盘 / 重读核对（`SSHConfigFile`、`SSHHostsStore`）、视图引用 / 导航历史与外部链接编解码（`ViewReference`、`NavigationHistory`、`SpookyURL`）、诊断与崩溃报告跨平台脱敏（`DiagnosticRedactor`）、跨平台本机工作区文件事件监听（`FileWatcher` / `RustFileWatcher`）、跨平台语法识别 / 逐行着色与语法协调器（`syntect` + `two-face`、`SyntaxHighlightCoordinator`），以及应用级无头引擎容器与增量事件总线（`CoreEngine`）、跨平台结构化文件持久化与 macOS 存量 `UserDefaults` 一次性平滑迁移（`FilePersistence` / `FilePersistenceStore`）及密钥库回调端口桥接、核心运行配置存储（`EngineSettings` / `EngineSettingsStore`）、书签树与工作树后台协调（`BookmarkEngine` / `BookmarkWorktreesEngine`）、身份档案（`UserProfilesEngine`）、文本区主题存储（`ThemeEngine`）、自定义工具栏按钮存储（`CustomToolbarButtonEngine`）、活动归档 / 增减基准与跨窗口聚合（`ActivityArchive` / `ActivityBaselineArchive` / `ActivityEngine`）、托管账号与同账号串行 OAuth 续期（`HostingAccountsEngine` / `HostingAccountAuthService`）、Git 凭据作用域与拒绝降级（`AccountGitCredentialsEngine`）、协作与自动维护存储（`PullRequestAssociations` / `PullRequestServices` / `BranchArchiving` / `RemoteFetchTimes`）、SSH 主机别名跨存储迁移（`HostAliasRecordsEngine`）、单窗口仓库引擎句柄与增量事件总线（`RepositoryEngineHandle` / `RepositoryEventBus`）、结构化操作描述符（`OperationDescriptor`）、跨窗口仓库写队列（`WriteQueueEngine`）、按仓库跨关窗保留的撤销栈与分步记录（`RepositoryUndoEngine` / `UndoHistoryRegistry` / `UndoSteps`）、两段式工作区乐观暂存（`WorkingCopyStagingEngine`）、按补丁块原文字节指纹复用的行选区引擎（`DiffSelectionEngine` / `DiffLineSelectionModel`）、仓库会话主干状态机（工作区快照修订与刷新代次隔离、远端自适应轮询［前台 2 秒 / 后台 10 秒与慢速退避］、断线中断写入登记与重连恢复解锁门槛、进行中操作与三模式提交草稿 / `pendingResolvedPaths` 冲突消解、`CommitMessage` 文本与注释规则及全套 `can…` 动作可用性规则）、自动获取调度（`AutoFetchEngine`）、服务器本机位置持久化与挂载 / Show in Finder 四步流程状态机（`ServerLocalLocation`、`MountStateEngine`、`ShowInFinderFlowEngine`）、迁入 `RepositoryEngineHandle` 的历史分页 / 引用范围记忆 / 紧凑提交图与位标记状态机（`HistoryStateEngine`）、搜索补全与按 `HEAD` 缓存的贡献者 / 文件清单引擎（`HistorySearchSuggestionsEngine`）、提交签名批量校验 / 版本选择器 / 提交树与三层代次隔离的双版本比较状态机（`CommitSignatureEngine`、`CommitSelectorEngine`、`CommitTreeEngine`、`RevisionComparisonEngine`）、文件视图状态机（`FileHistoryStateEngine`、`FileHistoryDirectoryEngine`、`FileContentStateEngine`）、储藏 / Reflog / 子模块 / 工作树 / 嵌套仓库状态机（`StashStateEngine`、`ReflogStateEngine`、`SubmoduleStateEngine`、`WorktreeStateEngine`、`NestedRepositoryStateEngine`）、分支整理状态机（`BranchesReviewStateEngine`）、Pull Request / CI / 讨论 / 新建表单状态机（`RepositoryPullRequestStateEngine`、`PullRequestChecksStateEngine`、`PullRequestConversationStateEngine`、`CreatePullRequestFormEngine`）及结构化命令执行计划（`RepositoryCommandPlan`），由 Rust 跨平台核心（`crates/spooky-core`）实现并经 UniFFI 桥接至 `SpookyDomain`、`SpookyServices` 与 `SpookyMacAdapters`（`UndoEngineBridge`）
- 自动更新使用 [Sparkle 2](https://github.com/sparkle-project/Sparkle)
- 单元测试使用 Swift Testing（`import Testing`），不使用 XCTest
- `Spooky` executable target 使用 AppKit 管理窗口、分栏、工具栏和菜单，SwiftUI 承载内容
- App 的 Bundle Identifier 为 `com.rakuyo.spooky`；`Info.plist` 嵌入可执行文件，开发 Bundle 由 `scripts/bundle/build-app.sh` 生成，发布 Bundle 由 `scripts/bundle/bundle.sh` 生成
- 界面资源位于 `Sources/Spooky/Resources/`，支持 `en`、`zh-Hans`、`zh-Hant`、`ja`、`ko`、`de`、`fr`、`es`，默认跟随系统并以英文回退

### `mise`

根目录的 `mise.toml` 定义构建、测试、打包、代码规范检查与官网的 task，这些操作优先经 `mise run` 执行。

- 没有对应 task 的 Swift 命令直接执行
- 纯 shell 命令不经 `mise` 执行
- 本机专用的配置写进 `mise.local.toml`（已列入 `.gitignore`）

## 常用命令

命令都在仓库根目录执行，不切换工作目录。

| 命令 | 作用 |
|---|---|
| `mise run build` | 编译核心库与 App |
| `mise run test` | 运行默认开启的测试 |
| `mise run rust:build` | 编译 debug 版 Rust FFI 静态库并按需更新 Swift 绑定 |
| `mise run rust:build-release` | 编译 release 版 Rust FFI 静态库并按需更新 Swift 绑定 |
| `mise run rust:test` | 运行 Rust workspace 单元测试 |
| `mise run rust:fmt` | 格式化 Rust 代码 |
| `mise run rust:lint` | 检查 Rust 代码格式与 Clippy 警告 |
| `mise run swift:lint` | 检查代码规范 |
| `mise run swift:format` | 按代码规范格式化，并自动修复可修复的问题 |
| `swift build --product Spooky` | 编译可执行 App product |
| `swift run Spooky` | 启动 App 的仓库管理窗口 |
| `./scripts/bundle/build-app.sh` | 生成开发用 `.build/Spooky.app` |
| `mise run bundle` | 按目标架构（默认本机，支持 `--arch arm64`、`--arch x86_64` 与 `--output-dir <目录>`）构建单架构 release 版本，生成 `build/Spooky.app` 与调试符号 `build/Spooky.dSYM`；按架构写入并核验 `SUFeedURL`，去掉可执行文件符号表，拷贝资源、图标与裁剪为单架构的更新框架后由内向外 ad-hoc 签名；校验签名、UUID 与各程序只含目标架构，并打印体积 |
| `swift scripts/icons/make-icon.swift Sources/Spooky/AppIcon/Icons` | 重新生成探身、身前、藏身、显形、午夜、栖枝、采撷与满怀八组、共三十二份应用图标 |
| `swift scripts/icons/make-transfer-icons.swift Sources/Spooky/Resources` | 重新生成工具栏 Fetch、Pull、Push、Push To 与 Force Push 的模板图，Activity 里获取、拉取、推送的记录共用前三张 |
| `mise run website:dev` | 安装官网的依赖并启动开发服务器 |
| `mise run website:build` | 按锁文件安装官网的依赖，运行官网的自测，检查类型与站内链接并构建到 `website/dist/` |

需要服务器、github.com 或大仓库的测试默认跳过，开启方式见 [测试](docs/testing.md)；`mise run release` 与 `mise run appcast` 见 [发布](docs/releasing.md)。

## 目录结构

```
Package.swift              Swift Package 定义与平台、依赖配置
Cargo.toml                 Rust workspace 清单与共享依赖版本
Cargo.lock                 Rust 依赖锁文件
crates/                    Rust 核心、UniFFI 桥接、绑定生成器与依赖许可证
Sources/SpookyDomain/      纯领域模型、解析器与平台端口协议
Sources/SpookyServices/    跨平台薄桥接层，桥接 Rust 核心服务与无头核心引擎（Engine/）
Sources/SpookyMacAdapters/ macOS 平台适配，按功能分目录
Sources/Spooky/            App，薄 @MainActor @Observable 绑定桥与原生 UI，按功能分目录
Tests/SpookyEngineTests/   纯无头引擎契约测试，仅依赖 SpookyDomain 与 SpookyServices，不链接 AppKit 与窗口
Tests/SpookyKitTests/      核心与适配层测试，Fixtures/ 是固定的 Git 输出夹具
Tests/SpookyTests/         App 的会话、窗口、导航、设置与本地化等测试
Tests/ReleaseTests/      发布检查、发版脚本与更新清单合成的测试
Tests/TestSupport/       测试共用的等待、进程闸门与空仓库模板
Tests/InvisibleWindows/  App 测试进程里的窗口透明、sheet 不播动画
scripts/                 按功能分目录：bundle/ 打包、icons/ 图标生成、release/ 发布与更新清单、rust/ Rust 静态库与绑定生成
docs/                    架构、测试、发布、Windows 与 Gerrit 路线图的文档
website/                 官网：首页与写给使用者的手册
artifacts/promo/         宣传片：分镜、画面与渲染脚本，fonts/ 是共用的字体
.agents/skills/          通用 Agent skills（Claude Code 经 .claude/skills/ 软链接复用）
.github/workflows/       CI、发布检查、发布、官网与重跑未分配到机器的 job
```

各功能目录的职责见 [架构](docs/architecture.md) 的 “模块” 一节。

## 开发注意事项

### 实现约束

写代码时必须遵守；背后的设计见 [架构](docs/architecture.md)。

- Git 调用一律经 `crates/spooky-core/src/git/` 的 `GitRunner`（Swift 侧经 `SpookyServices` 的 `GitRunner` 薄桥接）；UI 不组装进程参数
- 只用 Git 2.41 已有的选项；要解析输出的子命令能用 `-z` 就用
- 远端仓库只通过 `~/.ssh/config` 中的主机别名访问，不把主机名、用户、路径或网络地址写死在库代码里
- 远端命令使用非交互模式；需要标准输入时（如 `commit -F -` 的提交信息）通过 `input` 参数传入
- 新增纯读取命令时在 `crates/spooky-core/src/git/command.rs` 的 `is_git_read_only` 明确登记（Swift 侧 `GitCommand.isReadOnly` 仅作转发），其余命令都按写操作排队
- 写操作经 `RepositorySession.performGit(undo:)` 声明与撤销记录的关系
- 菜单、工具栏、右键菜单与拖放统一使用 `RepositorySession` 的 `can…` 可用性规则
- `GitRunner::immutable_run`（`crates/spooky-core/src/git/runner.rs`，Swift 侧经 `SpookyServices` 的 `GitRunner.immutableRun` 桥接）只用于只由对象哈希决定的读取；结果会随工作区、索引或配置变化的命令不能使用它
- 文件读写使用 `crates/spooky-core/src/files/` 的 `RepositoryFiles`（Swift 侧经 `SpookyServices` 的 `RepositoryFiles` 桥接）；交给本机程序的文件一律经 `RepositoryFileCache`（由 `crates/spooky-core/src/external_tools/` 实现并经 `SpookyServices` 桥接，缓存根目录由平台提供），远端路径不交给本机文件 API
- 凭据不进入记录、日志或错误对象
- 不由用户直接发起的操作用 `GitRunner::allowing_interaction(false)`（Swift 侧经 `SpookyServices` 的 `GitRunner.allowingInteraction(false)` 桥接）执行
- 托管服务的接口一律经 `HostingClient` 发起；其核心协议与账号认证由 `crates/spooky-core/src/hosting/` 实现并经 `SpookyServices` 桥接（macOS 经 `URLSessionHTTPTransport` 注入平台端口），令牌与密码不进入日志、错误与诊断
- 新增主视图时，`ViewReference` 的后退 / 前进、窗口恢复与 `spooky://` 链接三处一起覆盖
- 新增跨平台用户数据归入 `FilePersistence` 的用户数据分桶（`reset_settings` 自动保留）；留在 macOS `UserDefaults` 且需在 Reset User Defaults 时保留的纯 UI 用户数据键登记进 `DeveloperPreferences.dataKeys`
- 文本区取主题用 `TextTheme.current(dark:)`，在 SwiftUI 的 `body` 里调用
- 本地化新增资源键时同步全部支持语言，并保持格式参数一致；动态拼接的资源键登记在 `LocalizationTests.dynamicKeys`；错误标题和恢复说明本地化，Git 原文保持不变

### 日志

- Swift 侧使用 `os.Logger`，subsystem 为 `com.rakuyo.spooky`，category 为所在类型名；每个类型声明一个 `private static let logger`，`@MainActor` 类型再加 `nonisolated`。Rust 侧通过 `spooky_core::foundation::emit_diagnostic` 上报（经 `tracing` 接入 macOS `OSLogDiagnostics` / `os.Logger`），沿用以下相同规则
- 日志用中文，只记连接状态切换、远端会话的建立与关闭、Git 命令的失败与取消、写操作的起止与失败、回调请求、文件监听失败和退出超时；成功的读取不记
- 退出码、错误类别、状态名、Git 子命令名与操作名用 `privacy: .public`（Rust 侧对应 `DiagnosticField::Public`）；仓库路径、主机别名等用户数据用 `privacy: .private`（Rust 侧对应 `DiagnosticField::Private`）
- 不记命令参数、命令输出、提交信息、凭据、口令与环境变量；Git 命令只记 `crates/spooky-core/src/git/command.rs` 的 `git_command_name` 取出的子命令名（Swift 侧经 `GitCommand.command(in:)` 转发）
- 实时查看：`log stream --predicate 'subsystem == "com.rakuyo.spooky"' --level info`

### 测试

- 新增或修改 Git 输出解析时，测试覆盖成功输出、路径特殊字符和格式错误
- 解析器的固定输入放在 `Tests/SpookyKitTests/Fixtures/`，由真实 Git 在隔离配置、固定身份与时间的临时仓库中生成
- 涉及本机 Git 的测试使用临时目录，并在测试结束后清理
- Git 测试通过隔离环境忽略系统和用户全局配置，提交身份只写入临时仓库的本地配置
- Git 或 SSH 的失败路径检查 `GitError` 的退出码与错误信息
- 核对对话框的标题、说明与按钮时，直接调用构建对话框内容的入口（如 `RepositoryWindowController.recoveryNotice`），不挂 sheet；只有核对挂上、排队与尺寸这类窗口上的行为时才挂
- 能不建窗口就不建：整套 App 测试受主线程限制，建仓库窗口、挂 sheet 与排版都占用主线程
  - App 测试链接 `InvisibleWindows`，测试进程里的窗口透明、sheet 不播动画，运行期间屏幕上看不到窗口
- 等待只等事件，不靠时间：整套测试并行时主线程、CPU 与 Git 的执行槽都要排队，耗时取决于同时运行的其它测试
  - 主线程上的状态用 `TestSupport` 的 `until { }` 等；能直接等的任务直接 `await`，如 `writeTask`、`waitForRefresh()`
  - 等某个值变化时，旧值在触发动作之前记下：触发之后才记，那次读取可能已经结束，等待不会结束
  - 要让脚本里的命令停在中途时用 `ProcessGate`：等它报到，再放行
  - 拦读取的闸门不放在会话打开着的仓库里：那里的文件变化会触发刷新，刷新时取消正在进行的读取
  - 脚本只拦一次时先 `arm()` 武装，脚本用 `claim` 认领、`hold` 停住：认领即报到，认领后被结束的进程不会让等待卡住；会被取消打断的工作放在认领之前，被取消的进程不占用武装
  - 不用 `Task.sleep`、`RunLoop.run(until:)` 等延时，不给等待设上限，不加 `.timeLimit`；卡死由 CI 测试 job 的超时兜底
  - 不断言墙钟耗时
- 测试只验证有判断的行为，同一现场的核对写在一个测试里
  - 用同一个临时仓库、会话、窗口或对话框核对的几件事合成一个测试，按核对的内容分段注释
  - 参数化测试只取边界与典型的参数，不做全排列；对象格式只在与 SHA-256 相关的行为上同时测两种
  - 不写只核对常量、文案拼接或简单映射的测试；核心库已验证的 Git 结果，App 测试不再核对，只核对会话状态与界面规则
- 新建空仓库用 `TemporaryRepository.initialize` 或 `FileViewsTests.initializeRepository`，它们由 `RepositoryTemplate` 直接写出 `.git`，不逐个执行 `git init` 与 `git config`
- 改动 App 时还须运行 `swift build --product Spooky`（需要 App 包能力时运行 `./scripts/bundle/build-app.sh`），实际启动、操作相关界面并截图；未执行的检查明确记录为未验证
- 远端实测只使用 `spooky-test` 和测试专用密钥，写入仅限 `/Users/wgy/spooky-test/`、`~/.spooky/` 与会话临时目录；不分配 PTY，不转发 agent，不修改双方 SSH 和全局 Git 配置

### 官网

`website/` 是 Spooky 的官网，有首页与写给使用者的手册，用 Astro 与 Starlight 构建，推送到 `main` 后发布到 `https://spooky.rakuyo.dev`。

- 界面叫法按资源键取，文字来自 App 的 `Localizable.strings`，不手抄
  - `.md` 与 `.mdx` 里写 `:ui[资源键]`；菜单路径写 `:ui[键 > 键]`；有占位符时写 `:ui[键]{1="参数" 2="参数"}`
  - `.astro` 里用 `UiLabel` 组件
- 截图按名字取：`::screenshot[替代文本]{name="名字" frame="window"}`，`frame` 取 `window`、`dialog` 或 `closeup`
  - 每个画面都要有 8 种语言 × 2 种外观，放在 `website/src/assets/screenshots/<语言>/<light|dark>/<名字>.webp`，缺一张构建就失败
  - 要在图上标出位置时加 `markers="x,y x,y"`：每个点是占图宽、图高的百分比，按顺序显示成 1、2、3… 的编号，图的后面跟一个同样顺序的编号列表
  - 截图存进 Git LFS
- 8 种语言的页面一一对应：`website/src/content/docs/` 下英文在根目录，其余语言在各自的目录里，路径与英文相同
  - 站内链接写英文页的根路径并以 `/` 结尾，如 `/guide/work/commit/#amend`，各语言照抄；要被链接的标题用 `{#锚点}` 写明锚点
  - App 里对话框的帮助按钮链到的页面与锚点列在 `HelpArticle`，改了页面路径或锚点时同时改它，`HelpArticleTests` 会核对
- 首页的演示窗口是照 App 的界面写的模拟窗口，能在网页里操作，代码在 `website/src/demo/`
  - 窗口里的文字同样按资源键取自 `Localizable.strings`，用到的键列在 `text.ts`；颜色取自 App 的 `BuiltinThemes.json` 与 `NamedColors.json`
  - 暂存、提交、推送等规则是不碰页面的纯函数，由 `demo.test.ts` 核对；改了之后在 `website/` 下运行 `npm test`
  - App 里它演示到的界面变了，演示窗口跟着改
  - 演示窗口与 App 一样有常规与极窄两种版式，界线同为 820；工具栏各项收进 » 的宽度（`data-regular`、`data-narrow`）量自 App，App 的工具栏排布或可见优先级变了要重新量
- 首页与 404 页上的应用图标、幽灵等几幅画是构建时画出的 SVG：执行 `scripts/icons/make-icon/` 里应用图标的绘制脚本，取出 SVG 片段写进页面，代码在 `website/src/art/`
  - 绘制脚本改了，这几幅画跟着变；脚本里的函数或常量改名、拼画面的方式变了，官网的构建会失败，这时改 `website/src/art/kit.ts`
  - 拆层、收短数字等处理由 `art.test.ts` 核对，同样用 `npm test` 运行
- 首页有一只跟着滚动的小幽灵：从顶部图标的机架身后飘出来，一路停在演示窗口边、示意图的服务器身前与冲突向导旁那台服务器投出的光里，再藏到两种 Diff 视图的画框背后、把它掰开探出身子，等它换了面合拢，最后摘到樱桃、落在收尾的标语上方，代码在 `website/src/trail/`
  - 路线按页面上各块内容的位置排出，是不碰页面的纯函数（`path.ts`），由 `trail.test.ts` 核对
  - 路线经过两种 Diff 视图的画框时，掰开画框的一段里页面定格：整页内容（`.main-frame`）用 `position: sticky` 粘在视口上，滚动只推进这场戏
    - `.main-frame` 到视口之间的祖先不加 `overflow`，否则粘不住
    - 这一段里视口顶边不跟着滚动的距离走：量页面上的位置时相对小幽灵的容器量，不加 `scrollY`
  - 一路上用到的画构建时写成 `trail.json`，页面的脚本启动后再取；脚本没有运行或系统开了 “减弱动态效果” 时，页面是静止的
  - 首页的版式变了（增删段落、改演示窗口或示意图的位置）之后，在两种外观、宽屏与手机宽度下从头滚到底看一遍这一路
- App 改了或删了资源键时，引用它的页面会让官网的构建失败：同时改官网，再运行 `mise run website:build`
- 文案行文简洁但不生硬，描述清晰、重点准确，少用连词、转折词与修辞手法，稍微口语化；各语言都一样

## 协作约定

- 对用户的每一次发言，都先 **ultrathink** 再回答
- 实现需求时，拿不准或靠推测写下的地方，用 `#warning("TODO: ...")` 标记，并在修改完成后汇报

## 编码规范

### 通用

- 尽可能使用模块化思想，组件、文件、类型都要符合 “**高内聚低耦合**”
- 使用**提前返回**优化执行逻辑
- 私有方法放在文件最后面，越是工具性质的方法越靠后
- 每个文件末尾保留**一个**空行：不能让代码成为最后一行，也不能有多个连续空行

### Swift

- 按功能组织类型；相关模型可以像当前的 `WorkingCopyStatus.swift` 一样放在同一个文件中，不为满足 “每个文件一个类型” 而机械拆分
  - 源文件放进所属 target 下对应功能的子目录，如 `Sources/SpookyDomain/WorkingCopy/` 或 `Sources/SpookyMacAdapters/WorkingCopy/`；现有目录都不合适时，按功能新建目录
- 文件名与主要类型名保持一致
- 访问级别按 API 边界取：
  - 对外 API 用 `public`
  - 模块内共享或供测试访问的用默认的 `internal`，不显式写出
  - 只在本文件、本类型内用的用 `fileprivate`、`private`
- 闭包里尽量用 `$0`、`$1` 等简写参数
  - 参数超过 2 个时写完整参数名
  - 嵌套闭包中，内层要引用外层的参数时，外层必须用命名参数

### 中文行文

- 日志、代码注释、文档使用中文；git、ssh 等外部工具原样输出的错误信息保留原文
- 中文与英文之间、中文与数字之间、符号和文本之间留一个空格，如 `2 × 2`、`100 / 1024`、`A → B`、`——`
  - 引号的外侧同样留空格，连着的几个引号之间也留，如 `仓库放在 “文稿” “桌面” “下载” 等位置时`
  - 紧贴不留空格的：
    - 范围号 `–`（`01–08`）与负号（`−5 pt`）
    - 数字后的单位符号（`5.5%`、`45°`）
    - 英文词内的连字符（`ad-hoc`）
    - 快捷键（`⌘⇧.`）
    - 与数字连写的记号（`#22`、`@2x`）
    - 括号与引号的内侧
    - 全角括号的外侧（`项目（Spooky）中`）
    - 挨着中文标点或位于行首、行尾的一侧（`见 “常用命令”。`）
- 使用中文弯引号（`“”`），不使用直引号（`""`）
- 照抄系统原生文案的界面文字保持原样，不按本节的空格规则改动
- `// MARK:` 的分节名：
  - 顶层的 `// MARK: -` 用英文，如类型名、`Private`、`Helpers`
  - 类型体内的用中文

### 注释

- 每个类型、属性、函数（特别是构造函数）的声明都要有完整注释
- 函数实现内部按功能块补充必要说明，帮助读者快速理解意图；**禁止逐行翻译代码**
- **禁止行尾注释**

### 简洁性

- 不为只用一次的逻辑创建抽象层
- 除非逻辑会复用、能显著提升可读性，或有明确的业务边界，否则不新增只调用另一个函数的 wrapper
- 优先使用项目已有的工具和组件，不新造轮子

### 代码规范验证流程

代码风格以 [RakuyoKit/swift](https://github.com/RakuyoKit/swift) 为准；运行过任一 `mise run` task 后，规则原文位于 `.build/checkouts/swift/Sources/RakuyoSwiftFormatTool/`。

- 新建或编辑 `.swift` 文件后，运行 `mise run swift:lint`；不通过时先运行 `mise run swift:format` 自动修复，再运行 `mise run swift:lint`
- SwiftLint 以 `--strict` 运行，警告同样算不通过；长度上限为类型体 250 行、函数体 80 行、闭包体 30 行、文件 600 行（不计纯注释行）
  - 类型体超限时，按功能把成员移到 `类型名+功能.swift` 的扩展文件，如 `RepositorySession+Stash.swift`
- 新建或编辑 `.rs` 文件后，运行 `mise run rust:lint`；不通过时运行 `mise run rust:fmt` 自动修复，再重新运行 `mise run rust:lint`
- `mise run swift:lint`、`mise run rust:lint`、`mise run build` 与 `mise run test` 都通过才算完成；CI 在每个 PR 与推送到 main 时运行同样的检查

## 产物可追溯性（番茄炒蛋原则）

> 名字来自一个段子：让 AI 做番茄炒蛋，它加了东坡肉；删掉之后，它又把菜名改成 “番茄炒蛋（无东坡肉）”。东坡肉和它的影子都不该存在。

本节管的不是代码风格，是**产物里能出现什么**。

**产物** = 代码、注释、命名、commit message、PR 文案、文档。

**产物只有两个输入：需求与仓库现状。** 模型自己的想法、多轮讨论里出现过又被否掉的东西、上一版草稿，都不是输入。

判据一句话：**产物里的每一个元素，都要能指出它来自需求的哪一句、或仓库的哪个既有模式；指不出来的，不写。** 追溯不到的就是 dead code：删除，不在代码里解释。

讨论、试错、被否掉的方案、认错与解释，都只留在对话里；产物只装最终状态，不装任何相对中间稿、相对对话的描述。

### 铁律

1. **歧义取最小。** 需求没说清的地方按最小解释做，不按最丰富的；“以防以后要” 不是理由。
2. **想加的，说，不做。** 觉得需求之外还该有什么，在回复末尾用一句话列出，交给用户；不实现、不写进注释，也不为它留 TODO。
3. **注释只写 “是什么、为什么这样”。** “为什么” 只写结论，不复述论证，不指向自己考虑过的其它做法；不写 “暂不” “无需” “后续可” “也可以”。
4. **纠错无痕。** 被指出 “不该有” 的东西是**错误**，不是被否决的**方案**：抹平，不解释它曾经存在，并把为它而存在的参数、导入、辅助方法、测试、文档提及一并清掉。
5. **按身份命名。** 名字说它是什么，不说它比上一版少了什么；“无 XX” “不含 XX” 这类靠 “没有什么” 定义的名字不用。
6. **最小改动的基准是仓库原状，不是自己的上一版草稿。** 理解错了就从纠正后的理解重写，草稿没有任何需要保留的价值。
7. **为没看过对话的人写。** 产物的读者是未来维护者与 reviewer，他们看不到会话；删掉对话记录后说不通、没价值的句子，一律不写。
8. **上下文被压缩或恢复之后，以仓库现状为准，不以摘要为准。** 摘要会保留 “否决了什么”，而那正是不该进产物的东西；续做前重读相关的代码与文档。

**唯一允许写 “为什么不” 的情形**：一个没看过对话的未来维护者也很可能自己走到那条错路上。此时只留**一句**警示，不复述论证。“自己刚想到 / 刚犯过” 不构成理由。

### 交付前自检（必做，放在每次产出的最后一步）

对本次新增的每个元素 —— 代码、注释、名字、commit / PR 文案、文档 —— 问两个问题：

- 指得出它来自需求的哪一句、或仓库的哪个既有模式吗？指不出 → 删
- 删掉对话记录后，这句话还说得通、还有价值吗？说不通 → 删

命中了即改，不必征询。本节的违反是**规范违反**，不是 “代码风格偏好”，review 时不得以后者为由过滤。

## 工作纪律

- **以验证为目标。** 先定义成功标准，循环到验证通过为止，而不是把步骤走完就算完成
- **冲突要摆出来，不要折中。** 两种写法互相矛盾时，选一种（更新的、验证更充分的），在回复里说明理由并指出另一种待清理；不要混用
- **测试验证意图。** 测试要表达 “为什么这个行为重要”；业务逻辑改了还不会失败的测试是错的
- **失败要大声说。** 有步骤被静默跳过，就不能说 “完成”；有测试被跳过，就不能说 “测试通过”；默认把不确定说出来，而不是藏起来

## 分支命名

- 只用两种前缀，后接 `rakuyo/<简述>`：
  - `fix/`：修缺陷
  - `feature/`：其它改动，包括新功能、文档、排版整改等
- `<简述>` 用小写英文单词，以连字符连接，如 `feature/rakuyo/working-copy-status`
- 前缀不随提交类型变化：提交类型是 `feat`、`docs`、`style` 等时，分支前缀仍是 `feature/`

## commit message

- 格式为 `<type>: <简述>`，代码标识用反引号，默认不带正文
- type 取值：
  - `feat`：新增或改变行为
  - `fix`：修缺陷
  - `refactor`：行为不变的结构调整
  - `docs`：只动文档
  - `chore`：构建、依赖、流程工具
  - `style`：行为不变的排版、注释措辞、命名整改
  - `test`：只动测试
- 简述用中文写成一句 “改动结果”
- 标题不超过 50 个字符，中文一字算一，可用 `printf '%s' '<标题>' | wc -m` 核对
- 不含任何 AI 署名：`Co-Authored-By`、`Generated with`、🤖 之类的行与尾注一律不写
- 例外：merge commit 保留默认生成的提交信息，如 `Merge pull request #12 from …`，不按本节格式改写

## PR 标题与描述

PR 文案与 commit message 一样是产物，受 “产物可追溯性” 一节约束：为没看过对话的人写，只在对话里成立的说法不写。

### 标题

- 与 commit message 同一格式：`<type>: <简述>`，type 取值、反引号、50 字上限都相同
- 简述是一句 “改动结果”，不带主语；一个 PR 做了几件事就并列写出，如 `feat: 支持经 SSH 执行 git，解析 porcelain v2 工作区状态`
- type 按 PR 的主要改动取

### 描述

按下面的顺序写，哪一节没有内容就整节不写：

1. 开头一两句说清做了什么、为什么；承接上一个 PR 的写 “承接 #编号”，对应需求文档时写出文档名
2. `## 改动`：按关注点分条，每条说清行为上的结果；关键的新类型顺带点到即可，不罗列改动的文件，diff 本身就有
3. `## 验证`：构建、单元测试数量、远端或本机实测的场景与数据、审查结论
4. `## 未验证`：没验到的项与原因
5. `## 注意`：平台限制、与需求仍有的差别、留下的 `#warning`

口吻是作者向 reviewer 说明：自然的中文，不带 “我”，不刻板也不俏皮；事实与数字照实写，不含任何 AI 署名。

## PR 合并方式

- 合并 PR 一律使用 merge commit，不使用 squash 把整个 PR 压成一个普通提交
