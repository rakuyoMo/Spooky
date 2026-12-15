# 测试

## 自动测试

`mise run test` 先构建 debug 版 Rust 静态库与绑定，再串联运行 Rust 测试与默认开启的 Swift 测试：

- `crates/`（`cargo test --workspace`）：Rust 核心与 FFI 单元测试，含直接消费 `Tests/SpookyKitTests/Fixtures/` 真实 Git 夹具的契约等价性测试
- `Tests/SpookyEngineTests/`：纯无头核心引擎的契约测试，仅依赖 `SpookyDomain` 与 `SpookyEngine`，不链接 AppKit 或窗口
- `Tests/SpookyCLITests/`：命令行参数校验与生成链接的测试，核对链接仍符合 App 的 `SpookyURL` 解析规则
- `Tests/SpookyKitTests/`：领域解析与 `SpookyMacAdapters` 的单元测试，以及在临时仓库里运行的本机 Git 测试；解析器的固定输入在 `Fixtures/`
- `Tests/SpookyTests/`：App 的会话、窗口、导航、设置、本地化等测试
- `Tests/ReleaseTests/`：发布检查、发版脚本与更新清单合成的测试，在临时仓库与临时目录里运行 `scripts/release/` 下的脚本

`Tests/TestSupport/` 是两个测试目标共用的工具：等待主线程状态的 `until`、让脚本里的命令停在闸门上的 `ProcessGate`、直接写出空仓库 `.git` 的 `RepositoryTemplate`。App 测试还链接 `Tests/InvisibleWindows/`：测试进程里的窗口一律透明、sheet 不播动画，运行期间屏幕上不出现窗口。

测试不给单项测试或等待设时间上限。某个测试卡住时，CI 的测试 job 在 30 min 后结束。本机运行时，先从输出里找出已经开始但尚未结束的测试。

原生应用图标的检查在独立子进程里串行运行，隔离 AppKit 的图像与资源状态；跨挂起点改动标准偏好的测试共用 `StandardPreferences` 的等待队列，恢复偏好后再交给下一项。

日志隐私检查直接捕获诊断端口收到的结构化消息与字段，不依赖系统日志的异步入库。

Git LFS 的测试只在 `PATH` 或 Homebrew 的目录里找得到 `git-lfs` 时运行，找不到时跳过。

经辅助功能接口读本进程窗口的测试（表单行的名称、确认对话框勾选框与按钮的操作、推送对话框与回调输入控件），只在运行测试的进程有辅助功能权限时运行，没有时跳过；在终端里运行时，权限跟随终端程序。

普通 PR 和推送到 `main` 的 CI 分别为编译、测试和打包缓存 Swift Build 产物。Xcode、SDK、包清单、锁文件或 App 的 `Info.plist` 变更时换一份缓存。测试每次都会运行。发版 PR 与发布 workflow 从空的构建目录编译。

CI 的编译、测试与打包步骤，以及发布的打包步骤，都会记录 runner 配置、命令耗时、CPU 时间和峰值内存。每 15 秒采样整台 runner 的 CPU、内存、交换和磁盘读写，在命令退出后按 UTC 时间打印。排查测试编译耗时时，用日志里的 `Build complete!` 区分编译与用例执行时段。

GitHub 的 macOS 机器不够时，job 排队约 15 分钟仍分配不到机器就被结束，这次运行记为失败。“重跑未分配到机器的 job” workflow 把 CI、“发布检查” 与 “发布” 里这样的运行重跑，同一次运行最多跑 5 次：

- 未成功的 job 全都一步没执行时才重跑；有 job 执行后失败的运行留给人看
- PR 已合并、已关闭或有了新提交时，PR 上的 CI 与 “发布检查” 不重跑；fork 的 PR 同样不重跑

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
- 另一项 `FileHistoryDirectoryLoadingTests.preferenceChanges()` 依次等三道 `ProcessGate` 报到，放行后还要等 Activity 记录达到三条且加载结束。具体停在哪一次等待仍待定位。

复现时保留 CI 的并行方式，并采集以下信息。

1. 在 `StandardPreferences` 记录用例请求、取得与释放标准偏好的时间。超时时看哪项仍持有标准偏好、哪几项在排队。
2. 在 `ProcessGate` 和相关的 `until` 调用处记录用例、源码位置、开始等待与等待结束。为三道闸门分别记录报到与放行，并记下被拦读取的结束或取消，方便核对最终的 Activity 计数。
3. 由 CI 在测试长时间没有新结束事件时运行 macOS 的 `sample`，在测试进程退出前采集线程栈。把线程栈与等待日志随测试事件一起上传，用时间戳与用例对齐。采样仅用于诊断，测试 job 继续以 30 min 超时兜底。

## macOS 15 回归

CI 与发布在 `xcode-27` 上使用同一版 Xcode，构建的 App 最低部署版本为 macOS 15。GitHub Actions 的 `macos-15` 镜像提供 Xcode 26.3 和 Swift 6.2，当前 CI 固定的 Xcode 27.2 需要 macOS 26.6 或更高版本。[GitHub Actions 镜像](https://github.com/actions/runner-images/blob/main/images/macos/macos-15-Readme.md#xcode) · [Xcode 系统要求](https://developer.apple.com/support/xcode/)

macOS 15 的运行期回归用发布构建，在真机或虚拟机上核对。用浅色和深色外观各走查启动窗口、仓库管理、仓库窗口两种版式的工具栏与侧边栏、快捷操作、代表性的 Git 对话框、设置各页及独立窗口，并截图核对。另检查 Dock 与 ⌘Tab 的换组和连接状态，以及系统 Git 版本过低时的提示。

## 显式开启的测试

以下测试默认跳过，用环境变量开启。

### Git SVN

需要安装可运行 `git svn --version` 的 Git，以及 `svn`、`svnadmin`、`svnlook` 和 `svnserve`。测试创建临时 SVN 仓库与独立工作副本，覆盖三种克隆布局、获取、冲突恢复、部分发布后的重试和本机缓存认证。认证测试由系统 Ruby 在回环地址监听。

```sh
SPOOKY_SVN_TESTS=1 mise run test --filter RepositorySVN
```

默认使用 `/opt/homebrew/bin`，也可分别用 `SPOOKY_SVN_GIT` 指定 Git 程序、用 `SPOOKY_SVN_BIN` 指定 SVN 工具目录。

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
| `RemoteConnectionTests` | 连接、连接体检、包装器的安装与复用、常驻通道、断线恢复与回调 |
| `RemoteWorkingCopyTests` | 服务器文件的读写与替换写入、服务器提交与服务器文件缓存 |
| `RemoteHistorySyncTests` | 历史、同步与取消，以及 Sync、变基、安全强推、Push To、不询问用户的获取与停在冲突上的合并 |
| `RemoteBranchSyncTests` | 分支的新建、跟踪、改名与删除，两种获取映射的清理，只有未跟踪文件的拉取与合并，租约拒绝，自动储藏，获取的取消与断线，自动获取的远端筛选 |
| `RemoteWorkingCopyFilesTests` | 文件操作与应用补丁 |
| `RemoteDiffTests` | Diff 选项与图片 |
| `RemoteStashTests` | 储藏与 Auto Stash 的断线 |
| `RemoteConflictTests` | 冲突向导、合并工具结果的写回、进行中操作的分类、用编辑后的信息继续、空提交与断线 |
| `RemoteFileViewsTests` | 文件历史、Blame、原文与 NFD 路径 |
| `RemoteCommitSigningTests` | 提交签名 |
| `RemoteHistorySearchTests` | 历史搜索、计数与可达性 |
| `RemoteHistoryDetailsTests` | 合并 Diff、文件树、比较、签名与导出 |
| `RemoteSidebarTests` | 标签说明、分支状态、置顶归档与标签检出 |
| `RemoteReferenceManagementTests` | 分支、标签与远端管理，同名分支的跟踪检出、父分支、归档与撤销、非 HEAD 分支的安全强推与单分支推送 |
| `RemoteRewriteTests` | 反转、摘取、重置、交互式变基与修补旧提交 |
| `RemoteBranchesReviewTests` | 分支比较、分叉点、归档标记与 Update Branch |
| `RemoteReflogUndoTests` | Reflog 与撤销、重做 |
| `RemoteHostOperationsTests` | 列目录、新建、扫描与克隆，以及带 LFS 的克隆 |
| `RemoteRepositoryExtensionsTests` | 子模块、工作树与 Git LFS |
| `RemotePullRequestsTests` | Pull Request 与 Merge Request 的取回与检出 |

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
