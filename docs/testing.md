# 测试

## 自动测试

`mise run test` 先构建 debug 版 Rust 静态库与绑定，再串联运行 Rust 测试与默认开启的 Swift 测试：

- `crates/`（`cargo test --workspace --exclude uniffi-bindgen`）：Rust 核心与 FFI 单元测试，含直接消费 `Tests/SpookyKitTests/Fixtures/` 真实 Git 夹具（包括 `log-*.bin`、`reflog-*.bin`、`refs.bin`、`stash-list*.bin`、`fetch.txt`、`push*.txt` 与 `clone-progress.txt`）的契约等价性测试，Git 执行、队列、写事务、缓存、脱敏、跨平台诊断脱敏（`foundation::redactor`）、文件读写与配置服务测试，SSH 配置文件按行无损编辑 / 符号链接原子替换 / 并发修改冲突核对（`ssh::config_file`）、视图引用 / 导航历史与外部链接编解码（`navigation`）、跨平台本机工作区文件监听（`watcher`，含工作区与运行期新建嵌套子目录变更、`.git` 引用与链接工作树外部 Git 目录折叠、高频写入防抖合并、`stop()` / `Drop` 同步停止静默与句柄释放，以及仅失败时上报 `Private` 路径的诊断隐私，全程经平行哨兵监听器事件栅栏同步）、跨平台语法识别 / 并行逐行 UTF-16 着色与协调器（`syntax`，含大小写无关语言名 / 别名 / 文件名 / 扩展名查找、`#!` 与无扩展名内容自动识别、多字节 UTF-8 / Emoji 代理对 / Tab / CRLF 码元切分、推测并行分块与顺序解析等价性、33 种 `SyntaxStyle` 映射与紧凑平面缓冲区编解码、指纹 LRU 去重及门禁同步的非阻塞取消抢占）、应用级无头引擎容器与跨窗口存储引擎（`engine`，含同账号并发 OAuth 续期串行化与迟到写回隔离、旧版纯文本令牌兼容、`erase` 令牌拒绝降级、书签树拖拽移动防环与自动加入规则、工作树后台非交互去重与取消、身份档案判重、旧版 `LegacyBuiltinThemes` 退役与 `modified` 色内存补齐、活动归档 7 天过期清理与旧版 `title` / `state` 兼容、SHA-256 基准增减计数、SSH 主机别名跨存储联动与 Windows 盘符隔离，以及单窗口仓库句柄与增量事件流 `repository_handle`、跨窗口写队列全路径无延时门控时序［双会话刷新闸门、前置可用性跳过与撤回、`AskingUser` 轮次挂起中止与迟到答复隔离、自动获取让路、失败与断线级联取消、多窗口关闭隔离与详情区无宿主占槽］、撤销栈与分步记录［四类策略、合并与反转冲突停顿豁免、`TrashLog` 未知位置与 `PushLog` 创建 / 最新 / 快进判定及回调标识回收］、两段式乐观暂存［`Waiting` / `Running` 顺序合并、撤销快照收尾窗口未刷新覆盖保留与同路径双记录行级锁定］及按块原文字节指纹复用的行选区［重复块 FIFO 复用、多块 `clear_target` 隔离与紧凑二进制对齐协议］、会话主干零延时单元测试［慢服务器轮询退避与 `ManualPollClock`、刷新代次丢弃与 `apply_refresh_porcelain` 原始 porcelain 快路径、重连核对 `awaiting_recovery` 解锁门槛、三模式提交草稿往返与 `pendingResolvedPaths` 消解、`can…` 可用性全矩阵、`AutoFetchEngine` 条件矩阵与定向单键读取，以及 `MountStateEngine` 与 `ShowInFinderFlowEngine` 四步状态流转］，历史重读选区保留与无变化详情零替换、变更集内存过滤、搜索补全 `HEAD` 缓存生命周期与立即取消、版本比较三层代次隔离、目录文件历史逐文件并发请求代次与 `identity` 隔离、储藏重复哈希 Myers 选区迁移、Reflog 104 字节紧凑切片与三元组选区找回、子模块与工作树状态机零延时单元测试、分支整理状态机（`branches_review_tests`：基准选择、本地与 `origin` 远端分支、8 种筛选与自然排序、归档建议、三类搜索范围状态机、真实仓库比较与分叉点、事件重入）与 Pull Request / CI / 讨论 / 新建表单状态机（`pull_requests_tests`：PR 追页、GitHub 冲突 4 并发 + 60 秒缓存、CI 4 并发 / 60 秒跳过 / 15 秒轮询 / Activity 记账边界 / 作业展开切日志与跳过收起 / 取消释放、5 秒标签聚合、评审线程锚定与 Diff 片段、提及补全与成员 60 秒缓存 / 失败不缓存、新建表单预填 / `preview_merge` / 查重拦截，以及全部紧凑二进制纯下标协议逐字段等价测试）与 `file_persistence`（跨平台目录解析、并发读写与同目录临时文件原子替换、单分桶损坏隔离与 `Private` 路径脱敏诊断、存量数据完整只读迁移与旧格式键映射、幂等重入、写入失败回退只读兜底、`reset_settings` / `clear_all`）），历史（纯 Rust POSIX BRE / ERE 正则校验、提交图与签名校验）、文件视图（含 Blame、NFD 路径与 pathspec）、引用 / 分支 / 标签 / 远端 / 工作树与版本导出（含安全 `tar` 解包、同卷原子替换与补丁保存）测试，工作区操作（含快照与单文件 Diff 范围）、冲突、文件操作与删除（含本机与远端废纸篓）、进行中的操作、提交、签名密钥与图片 Diff 测试，储藏（`stash`）、同步（`sync`）、Git SVN（`svn`）、改写历史（`rewrite`，含直接执行 `spooky-remote.pl` 的 Perl 编辑器测试）、撤销（`undo`，快照恢复、未跟踪与隐藏改动核对、模拟废纸篓与引用 / 远端 / 标签 / 同步反向操作）、子模块（`submodules`，含纯解析、跨平台相对路径与增删 / 改移 / 撤销集成测试）、Git LFS（`lfs`，含 `LFSPointer` 解析、能力缺失 / 伪造旧版与真实 `git-lfs` 启用 / 撤销 / 跟踪 / 推拉进度测试）、主机级操作（`host`，含原生目录浏览 / 路径状态 / 仓库扫描、新建、克隆进度解析、连接检查与清理）、仓库识别与概况（`repository`，含 `repository::local` 探测、`open_local_repository` 版本校验、简介读写与概况查询）及外部工具与会话缓存（`external_tools`，含 `RepositoryFileCache` 槽位与清理、`ExternalToolFiles` 单文件与目录对比、`MergeToolFiles` 准备 / 核对与 `EditingCopy` 写回冲突检测）及托管服务（`hosting`，基于本地 `127.0.0.1:0` HTTP 与 `rustls` HTTPS 替身服务器及桩传输，核对请求头、重定向剥离令牌、分页、限流重置、受信任 CA 与自签名证书分类、GitLab `%2F` 项目编号回退缓存、`GitHubDeviceFlow` / `GitLabPasswordGrant`、诊断脱敏、Pull Request / Merge Request CRUD、评论与回复、合并选项与旧版 GitLab 退化、标签与源分支可删除性、CI/CD 检查与作业步骤、`PullRequestCheckLog` 清洗及 `repo_pull_requests` 真实 Git 集成测试）单元测试，以及 `spooky-callback` 的本机 GPG / SSH 验签集成测试与 `rewrite_editor` 端到端交互式变基测试
- `Tests/SpookyEngineTests/`：纯无头核心引擎的契约测试，仅依赖 `SpookyDomain` 与 `SpookyServices`（不链接 `SpookyMacAdapters`、AppKit 或窗口），覆盖 `CoreEngine` 增量事件总线、端口回调、各子引擎经 UniFFI 桥接的往返验证、结构化 `OperationDescriptor` 零 JSON 往返、写队列异步推进与询问挂起及显式自定义 `UUID` 事件还原、活动侧边栏 4 秒等待结束留存筛选与状态粗略核对，以及无头会话刷新与选区延续、轮询退避与断线重连恢复门槛、三模式提交草稿与操作可用性矩阵、自动获取调度与本机挂载 / Show in Finder 桥接契约测试（`HeadlessSessionContractTests`），历史 / 补全 / 签名 / 版本比较（`HeadlessHistoryStatesTests`）、文件视图（`HeadlessFileViewsTests`）、储藏 / Reflog / 子模块 / 工作树（`HeadlessExtensionStatesTests`），以及分支整理（`HeadlessBranchesReviewTests`）、Pull Request / CI / 讨论 / 新建表单（`HeadlessPullRequestsTests`）与跨平台文件持久化（`FilePersistenceContractTests`：`FilePersistenceStore` 零回调直连、迁移前只读兜底、单分桶损坏隔离、重置与清空重载契约）无头桥接契约测试
- `Tests/SpookyCLITests/`：命令行参数校验与生成链接的测试，核对 `SpookyCLI` 与 App 共用 `SpookyURL` 薄桥接生成并校验链接
- `Tests/SpookyKitTests/`：领域解析、`SpookyServices` 与 `SpookyMacAdapters` 的单元测试，以及在临时仓库里运行的本机 Git 测试；解析器的固定输入在 `Fixtures/`
- `Tests/SpookyTests/`：App 的会话、窗口、导航、设置、本地化等测试，含在隔离 `UserDefaults` 域与临时目录中核对存量升级迁移零丢失、降级回滚可读性、跨存储 SSH 别名改名与 Developer 菜单 `Reset / Clear` 双端协同（`LegacyUserDefaultsMigrationTests`、`DeveloperMenuTests`）
- `Tests/ReleaseTests/`：发布检查、发版脚本与更新清单合成的测试，在临时仓库与临时目录里运行 `scripts/release/` 下的脚本

### Rust Git 测试支撑与双侧测试分工

- `crates/spooky-core/src/git/test_support.rs` 的 `TempGitRepo` 提供跨平台 Git 测试支撑：隔离系统与用户全局 Git 配置（`GIT_CONFIG_NOSYSTEM=1`、将 `GIT_CONFIG_GLOBAL` 指向空设备）、写入固定提交者身份与时间戳、统一禁用行尾自动转换（`core.autocrlf=false`、`core.eol=lf`）并规范路径（在 Windows 上启用 `core.longpaths=true` 并剥离 `\\?\` 逐字前缀），保证 macOS 与 Windows 上输出与路径行为一致。
- Rust 核心与 Swift 表现层遵循明确的测试分工：Git 命令组装、输出解析、错误分类、排队 / 事务 / 缓存 / 脱敏、托管协议与核心服务行为核对由 Rust 单元测试承担；Swift 侧保留薄桥接往返、错误 / `CoreFailure` 映射、macOS 平台适配、App 会话 / 界面规则与 `SPOOKY_REMOTE_TESTS=1` 真实服务器测试，同一行为不在两侧重复核对。

`Tests/TestSupport/` 是两个测试目标共用的工具：等待主线程状态的 `until`、让脚本里的命令停在闸门上的 `ProcessGate`、直接写出空仓库 `.git` 的 `RepositoryTemplate`。App 测试还链接 `Tests/InvisibleWindows/`：测试进程里的窗口一律透明、sheet 不播动画，运行期间屏幕上不出现窗口。

测试不给单项测试或等待设时间上限。某个测试卡住时，CI 的测试 job 在 30 min 后结束。本机运行时，先从输出里找出已经开始但尚未结束的测试。

原生应用图标的检查在独立子进程里串行运行，隔离 AppKit 的图像与资源状态；跨挂起点改动标准偏好的测试共用 `StandardPreferences` 的等待队列，恢复偏好后再交给下一项。

日志隐私检查直接捕获诊断端口收到的结构化消息与字段，不依赖系统日志的异步入库。

Git LFS 的测试只在 `PATH` 或 Homebrew 的目录里找得到 `git-lfs` 时运行，找不到时跳过。

经辅助功能接口读本进程窗口的测试（表单行的名称、确认对话框勾选框与按钮的操作、推送对话框与回调输入控件），只在运行测试的进程有辅助功能权限时运行，没有时跳过；在终端里运行时，权限跟随终端程序。

CI（`.github/workflows/ci.yml`）在 `detect` job（`ubuntu-latest`）先根据变更路径分流、校验基线状态并决定 macOS runner 目标，再并行运行第一阶段的 `rust-lint` 与 `swift-lint` 门禁；`swift-lint` 通过或跳过后并行运行 `test` 与 `bundle`（与 `rust-lint` 并行），`rust-lint` 通过或跳过后运行 `windows`（共 6 个 job）：

- `detect`（`ubuntu-latest`）：按变更路径计算需要触发的检查、测试、打包与 Windows 任务、校验基准提交状态，并按仓库变量 `SPOOKY_MACOS_SELF_HOSTED` 路由 macOS 任务——开启 `SPOOKY_MACOS_SELF_HOSTED=true` 且事件来自本仓库（`push` 到 `main` 或非 Fork PR）时路由至本机 Tart 临时 VM（`["self-hosted", "macOS", "ARM64", "tart"]`），外部 Fork PR 或未开启开关时一律回退 GitHub 托管机（`swift-lint` 用 `macos-26`，`test` 与 `bundle` 用 `xcode-27` 并固定 `GITHUB_HOSTED_DEVELOPER_DIR`）
- `rust-lint`（`ubuntu-latest`）：在 `detect` 后执行，从 `mise.toml` 对齐 Rust 工具链并检查 `cargo fmt` 与 `cargo clippy`
- `swift-lint`（`检查 Swift 代码规范`，Tart 临时 VM 或 `macos-26`）：与 `rust-lint` 并行，以最小 `Generated/` 占位快速运行 `swift package format --lint`（不安装或编译 Rust），失败时提前拦截后续重型任务
- `test`（`测试`，Tart 临时 VM 或 `xcode-27`）：在 `swift-lint` 通过或跳过后执行（与 `rust-lint` 并行，job 上限 35 min），按需运行 `mise run rust:test` 或 `mise run rust:build`（开启 `CARGO_PROFILE_DEV_DEBUG=false` 省略冗余 Debug 行号表），随后执行 `swift test`（步骤单独限时 30 min）并上传测试事件
- `bundle`（`打包`，Tart 临时 VM 或 `xcode-27`）：在 `swift-lint` 通过或跳过后与 `test` 并行执行（与 `rust-lint` 并行，job 上限 45 min），在修改 FFI 桥接与辅助包（`crates/spooky-ffi`、`crates/spooky-callback`、`crates/uniffi-bindgen`、`crates/licenses`、`Cargo.toml`、`Cargo.lock`）、构建脚本、包清单、资源、图标、打包脚本、非纯版本号的 `Info.plist`、未知路径，或推送到 `main` 且包含 `crates/spooky-core` / `Sources/*.swift` 源码改动时串联执行 `arm64` 与 `x86_64` 双架构 release 打包；单次 CI 最多并发占用 2 台 macOS VM，贴合 Apple Virtualization.framework 单机 2 台 macOS 虚拟机上限
- `windows`（`windows-latest`）：仅依赖 `detect` 与 `rust-lint`（不等 `swift-lint`），通过 `.github/actions/setup-rust` 从 `mise.toml` 同步安装同版本 Rust 工具链并缓存 `target/`，对 `spooky-core`、`spooky-callback` 与 `spooky-windows` 运行 `cargo clippy -p spooky-core -p spooky-callback -p spooky-windows --all-targets -- -D warnings` 与 `cargo test -p spooky-core -p spooky-callback -p spooky-windows --lib --bins --tests`

纯文档或普通非 App 文件的 PR 直接跳过全部重型 job；仅改 `Info.plist` 版本号 / 构建号与 `docs/release-notes/` 更新说明的 release PR，以及合入 `main` 且无源码 / 构建变动的 `push`，会在确认基准提交的 `main` CI 已通过后跳过，未通过时回退全量运行。

普通 PR 和推送到 `main` 的 CI 分别为各 job 缓存 SwiftPM 依赖、Cargo 依赖、Rust `target/` 与 Swift Build 产物（`.build/out`）；`swift-lint` 独立缓存插件产物（`.build`），`test`（debug）与 `bundle`（release）各自拥有按 `$GITHUB_JOB`、macOS SDK 与工作目录隔离的 Rust `target/`、`Generated/` 与 Swift `.build/out` 缓存，既避免 debug / release 互相覆盖，也避免 Tart 临时 VM 与 GitHub 托管机跨环境混用编译产物。自托管 Tart 临时 VM 通过 `scripts/ci/local-cache.sh` 读写 Tartelet 挂载的宿主机本地共享目录（`/Volumes/My Shared Files/cache/spooky-ci/`，映射宿主机 `~/.tart/cache/spooky-ci/`），以原子 `.tar.zst` 归档与分桶 LRU 淘汰替代 GitHub 云端缓存上传下载；GitHub 托管机（含外部 Fork PR、Linux 与 Windows）继续使用云端 `actions/cache`。`scripts/rust/build-rust.sh` 在 `Generated/.profile` 记录当前产物的配置与架构标记，在 `SPOOKY_RUST_PREBUILT=1` 时仅当标记与目标配置一致才跳过 Rust 构建与绑定生成。Xcode、SDK、包清单、锁文件、`mise.toml`、`scripts/rust/build-rust.sh` 或 App 的 `Info.plist` 变更时按对应范围更换缓存。发版 PR 与发布 workflow 不恢复编译产物，始终从空构建目录编译。

CI 的 `test`（Swift 测试）与 `bundle`（打包）步骤，以及发布的打包步骤，都会通过 `scripts/ci/measure-build.sh` 记录 runner 配置、命令耗时、CPU 时间和峰值内存。每 15 秒采样整台 runner 的 CPU、内存、交换和磁盘读写，在命令退出后按 UTC 时间打印。排查测试编译耗时时，用日志里的 `Build complete!` 区分编译与用例执行时段。

回退到 GitHub 托管 macOS 机器时，若机器不足导致 job 排队约 15 分钟仍分配不到机器就被结束，这次运行记为失败。“重跑未分配到机器的 job” workflow 把 CI 与 “发布” 里这样的运行重跑，同一次运行最多跑 5 次：

- 未成功的 job 全都一步没执行时才重跑；有 job 执行后失败的运行留给人看
- PR 已合并、已关闭或有了新提交时，PR 上的 CI 不重跑；fork 的 PR 同样不重跑

CI 把测试的事件流存成产物 `test-events-<第几次运行>`，测试失败或超时被取消时同样存下：

```sh
gh run download <运行编号> -n test-events-1
```

- 测试跑完时，产物里是合并好的一份 `test-events.jsonl`；超时被取消时 `swift test` 来不及合并，产物里是 `test-events-unmerged/` 下每个测试目标各自的一份
- 每个测试开始与结束的事件都带着发生的时间（`instant.since1970`）。超时后，按 `testID` 配对 `testStarted` 与 `testEnded`，找出仍在等待的用例
- CI 日志里每行的时间是这行输出写出的时间，测试的输出会攒成整块再写，看先后与停顿以事件流为准

### 排查 CI 测试间歇性卡住

`main` 有一轮测试超时，7 项 App 测试没有结束。PR #219 的首轮有 6 项没有结束，两轮有 5 项重合。PR 用同一提交重跑后，测试 job 在 10 min 58 s 内通过。[main 测试](https://github.com/rakuyoMo/Spooky/actions/runs/48665876242/job/149578738502) · [PR 首轮](https://github.com/rakuyoMo/Spooky/actions/runs/48744977810/job/149846227720) · [PR 重跑](https://github.com/rakuyoMo/Spooky/actions/runs/48744977810/job/149861925912)

- 重合的 5 项里，`arrowKeysFollowFocus()`、`presentationAndRestoration()`、`narrowLayout()` 与 `syntaxReload()` 共用 `StandardPreferences` 的等待队列。两轮超时中，`syntaxReload()` 都比其余三项晚约 3 min 39 s 开始，可能也在排队。超时时由哪项持有标准偏好仍待确认。
- 另一项 `FileHistoryDirectoryLoadingTests.preferenceChanges()` 原先在临时目录的路径偏好域上跨挂起点连续覆盖同一偏好键，并行测试触发系统重读来源后可能读回旧值、命中错误的 `--unified=` 分支而卡在 `ProcessGate` 等待；已改用 `InMemoryPersistence` 修复。

复现时保留 CI 的并行方式，并采集以下信息。

1. 在 `StandardPreferences` 记录用例请求、取得与释放标准偏好的时间。超时时看哪项仍持有标准偏好、哪几项在排队。
2. 在 `ProcessGate` 和相关的 `until` 调用处记录用例、源码位置、开始等待与等待结束，确认持有 `StandardPreferences` 的用例停在哪一次等待。
3. 由 CI 在测试长时间没有新结束事件时运行 macOS 的 `sample`，在测试进程退出前采集线程栈。把线程栈与等待日志随测试事件一起上传，用时间戳与用例对齐。采样仅用于诊断，测试 job 继续以 30 min 超时兜底。

## macOS 15 回归

CI 与发布始终使用同一版 Xcode（开启 `SPOOKY_MACOS_SELF_HOSTED=true` 时共用自托管 Tart 临时 VM 镜像内的 Xcode；回退 GitHub 托管机时共用 `xcode-27` 上的 `GITHUB_HOSTED_DEVELOPER_DIR`），构建的 App 最低部署版本为 macOS 15。GitHub Actions 的 `macos-15` 镜像提供 Xcode 26.3 和 Swift 6.2，当前 GitHub 托管 CI 固定的 Xcode 27.2 需要 macOS 26.6 或更高版本。[GitHub Actions 镜像](https://github.com/actions/runner-images/blob/main/images/macos/macos-15-Readme.md#xcode) · [Xcode 系统要求](https://developer.apple.com/support/xcode/)

macOS 15 的运行期回归用发布构建，在真机或虚拟机上核对。用浅色和深色外观各走查启动窗口、仓库管理、仓库窗口两种版式的工具栏与侧边栏、快捷操作、代表性的 Git 对话框、设置各页及独立窗口，并截图核对。另检查 Dock 与 ⌘Tab 的换组和连接状态，以及系统 Git 版本过低时的提示。

## 显式开启的测试

以下测试默认跳过，用环境变量开启。

### Git SVN

需要安装可运行 `git svn --version` 的 Git，以及 `svn`、`svnadmin`、`svnlook` 和 `svnserve`。测试创建临时 SVN 仓库与独立工作副本，覆盖三种克隆布局、获取、冲突恢复、部分发布后的重试和本机缓存认证。认证测试由系统 Ruby 在回环地址监听。

```sh
SPOOKY_SVN_TESTS=1 mise run test --filter RepositorySVN
```

默认自动依次查找 `/opt/homebrew/bin` 与 `/usr/local/bin`，也可分别用 `SPOOKY_SVN_GIT` 指定 Git 程序、用 `SPOOKY_SVN_BIN` 指定 SVN 工具目录。

### 服务器

需要一台测试专用的服务器：

- `~/.ssh/config` 中有主机别名 `spooky-test`
- 使用测试专用的密钥 `~/.ssh/spooky-test_ed25519` 认证
- 可以读写服务器上的 `/Users/wgy/spooky-test/`
- 服务器的非交互 shell 的 `PATH` 或 Homebrew 的默认位置（`/opt/homebrew/bin`、`/usr/local/bin`）里有 `git-lfs`，LFS 的测试要用

每次运行只在这个目录下新建并清理自己的子目录，不修改双方的 SSH 配置、`known_hosts` 与全局 Git 配置。

也可用 `SPOOKY_TEST_SSH_CONFIG` 指向单独的 SSH 配置文件，在其中定义同一个 `spooky-test` 别名。服务器测试和指纹失败用例都从这份配置解析测试主机。

`SPOOKY_REMOTE_TESTS=1 swift test` 运行全部测试，包括服务器测试；只运行其中一组时加上 `--filter`：

```sh
SPOOKY_REMOTE_TESTS=1 swift test --filter RemoteConnectionTests
```

服务器测试会同时新建多条 SSH 连接；服务器往返延迟高时，这些连接可能超出 sshd 默认的 `MaxStartups` 而被断开，这时加 `--no-parallel` 串行运行。

| 测试套件 | 覆盖 |
|---|---|
| `RemoteConnectionTests` | 连接、体检与错误分类、包装器安装与复用、常驻通道与并发配额、大文件流式传输、断线重连核对、远端取消与通道内回调 |
| `RemoteWorkingCopyTests` | 服务器文件的读写与替换写入（权限、符号链接与 umask）、本机文件缓存、按行暂存、提交、Amend、丢弃与断线拒绝 |
| `RemoteHistorySyncTests` | 服务器历史、变更集与 Diff、分支、Fetch / Pull / Push、推送取消与主连接中断、合并冲突与断线、服务器交互式变基、过期计划与远端撤销恢复 |
| `RemoteWorkingCopyFilesTests` | 忽略与排除规则、停止跟踪、文件移动与永久删除、应用补丁与前像核对 |
| `RemoteDiffTests` | 服务器单文件补丁边界、旁支隔离与快照过期核对 |
| `RemoteStashTests` | 自动储藏的断线中断与重连状态核对 |
| `RemoteConflictTests` | 冲突向导（三方内容、恢复与采用一侧）、本机合并工具缓存副本与写回核对、断线保护 |
| `RemoteCommitSigningTests` | 服务器 SSH 提交签名回调与签名失败诊断 |
| `RemoteHostOperationsTests` | 主机级列目录、新建、扫描、克隆与带 LFS 的克隆 |
| `RemoteRepositoryExtensionsTests` | 服务器子模块、工作树与 Git LFS |

### github.com

在测试仓库里推送临时分支，新建、评论、修改、检出、合并与关闭 Pull Request，结束后删掉这些分支：

```sh
SPOOKY_GITHUB_TESTS=1 SPOOKY_GITHUB_TOKEN=<令牌> SPOOKY_GITHUB_REPOSITORY=<owner/repo> swift test --filter GitHubLiveTests
```

### 性能

`PerformanceTests` 包含两类测量：一是生成包含 10 万个文件、6 万个提交的临时仓库，检查首屏与历史分页的耗时与内存占用（服务器场景另需 `SPOOKY_REMOTE_TESTS=1`）；二是 `largeDiffThroughput()`，测量 100 个文件约 5 万行大 Diff 的解析、按行补丁重组、行内词级 Diff 与 `PatchPreimage` 提取的吞吐与内存增量。

须使用发布构建测量（调试构建的数字不能作为验收结果）；运行前先执行 `mise run rust:build-release`，确保链接 Release 优化的 Rust 静态库：

```sh
mise run rust:build-release
SPOOKY_PERFORMANCE_TESTS=1 swift test -c release -Xswiftc -enable-testing --filter PerformanceTests
```

客户端基线在 Apple M4、macOS 27.0.1、Xcode 27.2 上测量。10 万文件与 6 万提交仓库基线：

| 场景 | 首屏 | 加载 6 万条历史 | 持有全部历史后的内存增量 |
|---|---:|---:|---:|
| 本机（解耦前 `119f0669`） | 0.191 s | 14.561 s | 29 MiB |
| SSH 服务器（解耦前 `119f0669`） | 1.588 s | — | — |
| 本机（四层 target 解耦后） | 0.336 s | 11.307 s | 31 MiB |
| SSH 服务器（四层 target 解耦后） | 1.340 s | — | — |
| 本机（Stage 2 Rust 迁移前基线） | 0.254 s | — | 42 MiB |
| 本机（Stage 2 Rust 迁移后） | 0.169–0.283 s | — | 30–31 MiB |

`largeDiffThroughput()`（100 文件约 5 万行大 Diff）Stage 2 迁移前后对比：

| 阶段 | 解析 Diff | 按行补丁重组 | 行内词级 Diff | `PatchPreimage` 提取 | 四项合计 | 内存增量 |
|---|---:|---:|---:|---:|---:|---:|
| Swift 基线（Stage 2 迁移前） | 18.82 ms | 0.67 ms | 47.39 ms | 21.82 ms | 88.70 ms | 21 MiB |
| Rust 核心（Stage 2 迁移后） | 8.05–9.89 ms | 1.09–1.40 ms | 19.62–26.89 ms | 1.73–2.18 ms | 30.49–40.36 ms | 22 MiB |
