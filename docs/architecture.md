# 架构

Spooky 采用 “Rust 跨平台核心 + Swift 平台与表现层” 结构：Rust workspace 通过本地生成的 `SpookyCoreFFI`（XCFramework）与 `SpookyCoreBindings` 接入包含五个产品 target 的 Swift Package。`Rust 核心` ← `SpookyCoreFFI` / `SpookyCoreBindings` ← `SpookyDomain` ← `SpookyServices` ← `SpookyMacAdapters` ← `Spooky` 构成 App 的单向依赖链（`SpookyMacAdapters` 通过 `@_exported import SpookyServices` 向 `Spooky` 与 `SpookyCLI` 透传跨平台服务与无头引擎桥接接口）；独立命令行 target `SpookyCLI` 依赖 `SpookyDomain` 与 `SpookyServices`：

- Rust 跨平台核心（`crates/`）：包含跨平台核心库 `crates/spooky-core`、Windows 平台适配层 `crates/spooky-windows`、UniFFI 静态库导出层 `crates/spooky-ffi`、轻量原生回调入口 `crates/spooky-callback` 与构建期绑定生成器 `crates/uniffi-bindgen`，其中 `spooky-core` 对 UI 框架与平台专属框架保持零耦合，`spooky-windows` 仅面向 Windows 桌面端而不打入 macOS XCFramework
- 领域层 `SpookyDomain`：不依赖 Apple 或 POSIX 专属框架的纯 Git 与协议模型、解析器、路径语义、纯值行排版算法与平台端口协议；通过 `SpookyCoreBindings` 桥接调用 Rust 核心能力
- 跨平台薄桥接层 `SpookyServices`：仅依赖 `SpookyCoreBindings` 与 `SpookyDomain`，零 AppKit / SwiftUI / Security / CryptoKit / os / 本地化文案依赖；负责把 Rust 核心提供的 Git 执行、SSH 复用连接、回调中继、文件与配置读写、本机工作区文件监听、全部跨平台 Git 仓库服务、托管服务客户端（含 Pull Request / Merge Request 与 CI/CD 检查）、结构化错误映射，以及 `Engine/` 子目录下的无头核心引擎薄桥接（应用级容器 `CoreEngine`、单窗口仓库句柄 `RepositoryEngineHandle`、跨窗口存储与运行配置、写队列、撤销栈、乐观暂存、Diff 分块行选、会话主干、自动获取、本机挂载与 Show in Finder 流程、命令执行计划 `HeadlessCommandPlan`、历史 / 搜索补全 / 签名 / 版本比较、文件视图、储藏 / Reflog / 子模块 / 工作树 / 嵌套仓库、分支整理 `HeadlessBranchesReviewStateEngine` 及 Pull Request / CI / 讨论 / 新建表单状态机，通过增量事件流 `AsyncStream` 发布变化并以显式 `close()` 释放资源）桥接为 Swift 公开接口
- macOS 适配层 `SpookyMacAdapters`：仅承载面向 macOS 的系统端口实现（本机 Git 程序与登录 shell 环境发现、SSH agent、`NWPathMonitor`、卷挂载观察与本地挂载、桌面交互面板与系统通知、`URLSessionHTTPTransport`、`UserDefaults` 与 Keychain）
- App `Spooky`：薄 `@MainActor @Observable` 绑定桥与原生界面，AppKit 管理窗口、分栏、工具栏和菜单，SwiftUI 承载内容
- CLI `SpookyCLI`：解析终端参数、验证仓库路径，并将 `spooky://open` 链接交给 App；不承载仓库界面

下文的 A 指运行 Spooky 的 Mac，B 指服务器仓库所在的机器。

本文只写模块的划分与跨模块的设计；单个功能的实现细节写在对应代码的注释里。

## 模块

### Rust 跨平台核心

| 目录 | 职责 |
|---|---|
| `crates/spooky-core/` | 跨平台 Rust 核心库，零 UI 与 Apple 框架耦合；承载 WorkingCopy 状态解析、Diff / 组合 Diff / `DiffFileMetadata` / 补丁重组、行内 Diff、`PatchPreimage`、基础能力（`flate2` / `sha2` / `getrandom` / `tracing`）与 `foundation/redactor.rs`（`redact_diagnostic` 跨平台诊断脱敏）、共享 Tokio 运行时与取消令牌、跨平台本机进程执行器、跨平台回调中继（`CallbackCore` / `TcpCallbackRelay` 及参数与路径转义规则）、跨平台 SSH 单通道复用传输层（连接状态机、stdio 帧编解码与多路复用、RTT 探测与 `flate2` 流式压缩、并发配额与仓库写事务、体检 / 部署脚本及通道内回调复用）、`ssh/config_file.rs`（`~/.ssh/config` 解析与按行无损增删改、跟随符号链接的同目录原子替换及 `SshHostsState` 写入前重读核对）、Git 执行层（`GitRunner`、`GitRuntime`、命令与错误分类、本机并发队列、可重入写事务、`ImmutableReadCache`、流式写盘 `stream_to_file`、`LocalAuthSession`、URL 口令脱敏、`TrashLog` / `PushLog`）、仓库文件读写与路径检查（`RepositoryFiles`）、配置读写（`GlobalGitConfiguration`、`RepositorySettings`），以及 `markdown/`（零依赖跨平台 GFM / GLFM 解析器）、`navigation/`（`ViewReference`、`NavigationHistory` / `NavigationCursor`、`SpookyUrl` 与跨平台位置解析）、`history/`（历史分页与查询、纯 Rust POSIX BRE / ERE 正则校验、提交图、提交详情与版本比较、Reflog、签名校验）、`file_views/`（文件历史、Blame、原文与共用路径规则）、`export/`（版本归档、纯 Rust 安全 `tar` 解包、同卷原子替换与补丁保存）、`references/`（引用快照、分支操作与比较、标签、远端配置及工作树）、`working_copy/` 服务（工作区状态加载与快照、选区补丁、暂存 / 取消暂存 / 丢弃、单文件 Diff 范围、文件操作与删除、冲突处理与三方阶段内容、进行中操作进度、提交与身份配置、本机签名密钥列表、图片 Diff 数据源与 LFS 读取）、`stash/`（储藏列表 / 保存 / 快照 / 应用 / 弹出 / 删除与 Auto Stash）、`sync/`（获取 / 拉取 / 推送 / 安全强推 / 同步 / 合并 / 变基 / 更新分支与 Porcelain 解析）、`svn/`（Git SVN 获取 / 变基 / 发布计划 / 共用 Git 目录加锁与停止后逐笔核对）、`rewrite/`（反转、摘取、重置、检出版本、变基与交互式变基计划 / 执行，以及本机 `spooky-callback` 与远端 `spooky-remote.pl` 规格文件编辑器会话）、`undo/`（仓库对象库快照捕获与恢复、未跟踪文件规划与隐藏改动核对、废纸篓往返，以及引用 / 远端 / 标签 / 同步的反向操作与分支配置恢复）、`submodules/`（子模块清单、配置与状态解析、增删 / 移动 / 改名 / 修复 / 获取 / 更新 / 检出、本地设置与 `+Undo` 反向操作）、`lfs/`（`LFSPointer` 指针与 Diff 识别解析、启用及其撤销、跟踪 / 取消跟踪、对象获取 / 拉取 / 推送与进度）、`host/`（本机原生目录浏览 / 路径检查 / 仓库扫描、远端经 SSH 复用通道执行目录脚本、新建、Git 与 Git SVN 克隆、LFS 前置校验及进度解析）、`repository/`（本机仓库识别、`probe_git_program`、`local_git_version`、`absolute_git_dir`、`open_local_repository` Git 版本校验、仓库概况读取与工作区嵌套仓库发现 `nested::list_nested_repositories`）、`external_tools/`（`ExternalToolFiles`、`MergeToolFiles`、`EditingCopy` 与由平台提供根目录的 `RepositoryFileCache` 会话缓存）、`hosting/`（跨平台 HTTP 传输 `ReqwestHttpTransport` 与 `HttpTransport` 端口、`HostingRuntime`、`HostingClient` 客户端核心、`GitHubDeviceFlow` / `GitLabPasswordGrant` 账号认证、GitHub / GitLab Pull Request 与 Merge Request 列表 / 详情 / 新建 / 更新 / 关闭、时间线事件、代码 Review 评论线程［含 GitLab DiffNote 按需裁剪 `diff_hunk`］、跨平台冲突状态推导、打开中请求查重、评论与回复、合并选项与合并、标签与源分支可删除性查询、CI/CD 检查与作业步骤、`PullRequestCheckLog` 清洗以及仓库侧 `RepositoryPullRequests`［含 `preview_merge`］），`watcher/`（基于 `notify` 的跨平台本机工作区递归文件监听、链接工作树外部 `.git` 与 `commondir` 路径折叠、纯读取访问事件过滤、250 ms 无分配滑动防抖与同步停止门禁）、`syntax/`（基于纯 Rust `syntect` + `two-face` 的跨平台语法识别、大小写无关语言名 / 别名 / 文件名 / 扩展名查找、`#!` 与无扩展名内容自动探测、推测状态收敛并行逐行 UTF-16 着色、33 种 `SyntaxStyle` 作用域映射、紧凑平面缓冲区编解码、经 `GitRuntime.immutable_cache` 与单次 `cat-file --batch` 直读双侧 Blob 的 `highlight_diff_blobs` 快路径，以及带指纹 256 条 / 32 MiB LRU 去重与非阻塞作用域抢占的 `SyntaxHighlightCoordinator`）、`engine/`（应用级无头引擎容器 `CoreEngine`、无锁重入增量事件总线 `EngineEventBus`、结构化操作描述符 `OperationDescriptor`、单窗口仓库句柄与按需惰性挂载的无锁派发事件总线 `RepositoryEngineHandle` / `RepositoryEventBus`、跨窗口仓库写队列 `WriteQueueEngine`［支持紧凑整数槽位、双刷新后前置 `can…` 复核跳过与撤回、检出储藏轮次挂起询问、自动获取让路、失败与断线级联取消］、按仓库跨关窗保留的撤销栈与分步记录 `RepositoryUndoEngine` / `UndoHistoryRegistry` / `UndoSteps`［四类撤销策略、进行中操作阻塞与合并 / 反转冲突停顿豁免、`TrashLog` / `PushLog` 可撤销性确认与回调标识回收］、两段式乐观暂存 `WorkingCopyStagingEngine`、按完整补丁块原文字节指纹跨重载 FIFO 复用的行选区引擎 `DiffSelectionEngine` / `DiffLineSelectionModel`、仓库会话主干编排（`session_refresh` 工作区快照修订 / 刷新代次隔离 / `apply_refresh_porcelain` 原始 porcelain 快路径 / 远端自适应轮询与慢速退避 / `workspaceProgress` 与 `DiffViewState`、`session_connection` 中断写入登记与断线重连 `awaiting_recovery` 解锁门槛、`session_commit` 进行中操作与三模式提交草稿 / `pendingResolvedPaths` 冲突消解 / `CommitMessage` 文本与注释规则、`session_availability` 全套 `can…` 可用性规则）、自动获取调度（`auto_fetch::AutoFetchEngine`）、服务器本机位置持久化与挂载 / Show in Finder 四步流程状态机（`mount_state` 的 `ServerLocalLocation` / `MountStateEngine` / `ShowInFinderFlowEngine`）、历史 / 版本比较 / 文件视图与引用附属子状态机（`history_state/` 的 80 字节 `CompactHistoryStore` / 紧凑小端 `CommitGraphRow` / 历史分页与引用范围记忆 `HistoryStateEngine`、`history_suggestions` 的 `HistorySearchSuggestionsEngine`、`history_aux` 的 `CommitSignatureEngine` / `CommitSelectorEngine` / `CommitTreeEngine`、`revision_comparison` 的三层代次隔离双版本比较 `RevisionComparisonEngine`、`file_views_state/` 的 `FileHistoryStateEngine` / `FileHistoryDirectoryEngine` / `FileContentStateEngine` 及 `(bytes, line_lengths)` `CompactDisplayLines` 平面行缓冲、`extension_states/` 的 `StashStateEngine` / 104 字节 `CompactReflogStore` `ReflogStateEngine` / `SubmoduleStateEngine` / `WorktreeStateEngine` / `NestedRepositoryStateEngine`，统一采用后台只读 `prepare_*` 与主线程同步 `commit_*` / `fail_*` 两阶段协议）、协作与命令计划子引擎（`branches_review/` 的 `BranchesReviewStateEngine`［基准选择、本地与 `origin` 远端分支分组、8 种筛选与自然排序、归档建议、三类搜索范围联动与 `list_item_indices_packed` 紧凑纯下标协议］、`pull_requests/` 的 `RepositoryPullRequestStateEngine` / `PullRequestChecksStateEngine` / `PullRequestConversationStateEngine` / `CreatePullRequestFormEngine`［PR 追页、GitHub 冲突 4 并发 + 60 秒缓存、CI 4 并发 + 15 秒轮询 + Activity 记账边界与作业展开生命周期、时间线 5 秒标签聚合、评审线程锚定与 Diff 片段解析、提及补全与成员 60 秒缓存、新建表单预填 / `preview_merge` / 查重及紧凑二进制纯下标协议］，以及 `command_plan` 的 `RepositoryCommandPlan` 结构化写命令元数据规划）、跨平台结构化文件持久化与存量迁移（`file_persistence`：标准目录解析、7 个带 `schemaVersion` 分桶与同目录临时文件原子替换、单分桶损坏隔离与 `Private` 路径诊断、存量 `UserDefaults` 只读提取与磁盘回读校验迁移器、`reset_settings` / `clear_all`）、持久化与密钥库端口桥接、核心运行配置 `EngineSettings` / `EngineSettingsStore`、书签树与工作树后台协调 `BookmarkEngine` / `BookmarkWorktreesEngine`、身份档案 `UserProfilesEngine`、文本区主题存储 `ThemeEngine`［含旧版 `LegacyBuiltinThemes` 退役与 `modified` 色回退］、自定义工具栏按钮 `CustomToolbarButtonEngine`、活动归档 / 增减基准与跨窗口聚合 `ActivityArchive` / `ActivityBaselineArchive` / `ActivityEngine`、托管账号与同账号串行 OAuth 续期 `HostingAccountsEngine` / `HostingAccountAuthService`、Git 凭据作用域与拒绝降级 `AccountGitCredentialsEngine`、协作与自动维护存储 `PullRequestAssociations` / `PullRequestServices` / `BranchArchivingEngine` / `RemoteFetchTimesEngine` 及 SSH 主机别名跨存储迁移 `HostAliasRecordsEngine`），以及 `platform/`（跨平台宿主机端口契约：`SecretStorePort`、`HostEnvironmentPort`、`NetworkMonitorPort`、`HostInteractionPort`、`ScriptRunnerPort`、`MountPort`、`VolumeObserverPort`）、`files/trash.rs` 与 `ssh/trash.rs`（本机经 `LocalTrashPort` 移入 / 放回，远端文件与仓库废纸篓） |
| `crates/spooky-windows/` | Windows 平台宿主机能力适配层（仅面向 Windows 桌面客户端与跨平台纯规则单测，不链入 macOS `SpookyCoreFFI`）：承载 `credentials`（Win32 Credential Manager `SecretStorePort`、`%XX` 百分号无通配符碰撞目标名编码、跨进程互斥条件写删、超 `2,560` 字节分片存储与原生堆明文擦零）、`filesystem`（复用并重导出 `spooky-core` 的跨平台 Windows 路径等价键、`\\?\` 扩展长路径、符号链接权限诊断与瞬时锁退避重试工具）、`trash`（专用 STA 线程 `IFileOperation` 回收站移入、防静默物理删除守卫、`IFileOperationProgressSink` 回收路径记录、非覆盖原位 `put_back` 与 `$I` 元数据伴随清理）、`environment`（Git for Windows / OpenSSH Agent 命名管道 / Gpg4win 发现、`INetworkListManager` 联网探测与 `CoIncrementMTAUsage` 进程级 MTA 保活）、`interaction`（`SHOpenFolderAndSelectItems` Explorer 批量定位、有界剪贴板、`AssocQueryStringW` 默认程序、白名单 `ShellExecuteExW`、Remote SSH 编辑器直连 URL 与 WinRT Toast 通知）、`external_tools`（VS Code、Beyond Compare、WinMerge、KDiff3、P4Merge、Araxis Merge 发现与比较 / 合并调用）、`terminal`（Windows Terminal、PowerShell 7、Windows PowerShell、Command Prompt、Git Bash、WezTerm 及自定义终端启动）、`script_runner`（PowerShell / `cmd.exe` / Git Bash UTF-8 脚本运行器、64 KiB UTF-8 尾部缓冲与回环 `spooky` 命令中继）及 `mount`（SMB 445 探测、映射盘与无盘符 UNC 共享枚举、`.spooky-mount-<UUID>` 远端标记核验、`WNetUseConnectionW` 挂载、可选 WinFsp / SSHFS-Win 挂载与 `WM_DEVICECHANGE` 卷观察器） |
| `crates/spooky-ffi/` | UniFFI 静态库导出层：通过原输入字节偏移切片、36 字节定长 Little-Endian 平面行缓冲区、80 字节 `HistoryCommit` / 104 字节 `ReflogEntry` 平面描述符表、`FfiCommitGraph` 与 `FfiFileBlame` 紧凑行缓冲、引用快照的连续记录降低跨 FFI 拷贝开销；引用快照同时返回默认基准与整理状态，并导出基础能力、`foundation_redact_diagnostic`、协作取消令牌、本机进程执行接口、回调中继 / 转义接口、SSH 连接状态机与运行时注册表、`ssh_config`（`FfiSshHostsModel` 与配置增删改 / 原子读写导出）、`navigation`（视图引用、导航游标与外部链接编解码及结构化错误）、`watcher`（`FfiFileWatcher` 与 `FfiFileWatcherSink`）、`syntax`（`FfiSyntaxHighlightCoordinator` 与紧凑 Little-Endian 平面着色片段缓冲区导出）、`engine/`（`FfiCoreEngine`、`FfiEngineEvent`、`FfiPersistencePort` / `FfiSecretStorePort` 回调桥接、`FfiFilePersistence`、`ffi_default_application_support_directory` / `ffi_default_caches_directory` 及 `FfiCoreEngine::new_with_file_persistence` 零回调直连快路径，以及 `operation`［零 JSON 结构化 `FfiOperationDescriptor`］、`repository_handle`［`FfiRepositoryEngineHandle`］、`write_queue`［`FfiWriteQueueEngine` 及纯寄存器标量槽位接口］、`undo`［`FfiRepositoryUndoEngine` / `FfiUndoSteps` / `ffi_undo_state_resembles`］、`staging_diff`［`FfiWorkingCopyStagingEngine`、`FfiDiffSelectionStore`、`FfiDiffLineSelection` 及紧凑小端平面块二进制对齐协议 `reconcile_packed`］、`session` / `auto_fetch` / `mount_state`（会话主干与刷新轮询 / `AutoFetchEngine` / `MountStateEngine` 与 `ShowInFinderFlowEngine` 句柄与模型）、`history_states` / `history_state_engine` / `history_state_models`、`file_views_states` / `file_views_state_models`、`extension_states` / `extension_state_models`（导出 `FfiNestedRepositoryStateEngine` 等扩展状态机与两阶段 `prepare_*`［后台只读准备］+ `commit_*` / `fail_*`［主线程同步提交］协议、80 字节 `CompactHistoryStore` / 104 字节 `CompactReflogStore` / 紧凑小端 `CommitGraphRow` / `FfiFileBlame` 与 `FfiFlatTextLines` `(bytes, line_lengths)` 原文 / Blame 平面行缓冲的按需分页切片读取，以及只含标量修订号与条数的 `FfiRepositoryEngineEvent` 增量事件）、`branches_review`（`FfiBranchesReviewStateEngine` 与 `list_item_indices_packed` 紧凑纯下标导出）、`pull_requests_engine` / `pull_requests_models`（`FfiRepositoryPullRequestStateEngine`、`FfiPullRequestChecksStateEngine`、`FfiPullRequestConversationStateEngine`、`FfiCreatePullRequestFormEngine`、时间线 / 评论线程 / Diff 片段 / 提及补全紧凑二进制纯下标协议与 `FfiRepositoryCommandPlan`）、`settings_bookmarks`、`profiles_themes_toolbar`、`activity`、`hosting_credentials`、`storage_aliases` 导出句柄与类型）、Git 执行器（`FfiGitRunner` / `FfiGitRuntime` / `FfiGitWriteTransaction` / `FfiTrashLog` / `FfiPushLog` / `FfiGitOperationSink`）、文件与配置无状态导出函数、`markdown_parse_json`、`history` / `file_views` / `export` / `references` / `working_copy/` / `stash` / `sync` / `svn` / `rewrite` / `undo` / `submodules` / `lfs` / `host` / `repository` / `external_tools` / `hosting/`（`mod.rs` / `pull_requests.rs` / `repo_pull_requests.rs`）异步与同步导出函数、类型与错误枚举（含 `FfiSyncEventSink`、`FfiHostScanSink` / `FfiCloneOperationSink` 跨 FFI 事件回调、`FfiRepositoryFileCache`、`FfiProbedGitProgram` / `FfiGitVersion` / `FfiNestedRepository` / `ffi_probe_git_program` / `ffi_local_git_version` / `ffi_absolute_git_dir`，以及 `FfiHttpTransportPort` / `FfiTokenProvider` / `FfiDeviceFlowSleeper` / `FfiHostingRuntime` / `FfiHostingClient` / `FfiGitHubDeviceFlow` / `FfiGitLabPasswordGrant`、`FfiPullRequest*`、`hosting_clean_check_log`、`ffi_pr_*`），以及 `FfiLocalTrashPort` / `FfiTrashedItem` / `FfiRepositoryTrashResult` 与 `files` / `git` / `ssh` 的废纸篓导出 |
| `crates/spooky-callback/` | 轻量跨平台原生回调入口二进制 `spooky-callback`，随包分发于 `Contents/Helpers/spooky-callback`，覆盖 `credential` / `askpass` / `ssh-askpass` / `signing` / `editor` 5 类本机回调（经回环 TCP 与主程序通信）、`rewrite-sequence` 与 `rewrite-message` 两个本机交互式变基编辑器子命令（读取私有 JSON 规格文件核对并改写 todo、写入提交信息）、本机 GPG 离线验签包装入口（`SPOOKY_CALLBACK_MODE=gpg`，向仓库配置的 `gpg.program` 注入 `--no-auto-key-retrieve --no-auto-check-trustdb`），以及自定义工具栏脚本 `spooky` 命令回调模式（`toolbar` 子命令或可执行文件名 `spooky` / `spooky.exe` + `SPOOKY_TOOLBAR_SESSION_DIR`，向脚本中继回传 `notify`、`dialog`、`diff-view` 与 `sidebar` 四类指令） |
| `crates/uniffi-bindgen/` | 构建期 UniFFI Swift 6 绑定生成器，生成本地 `SpookyCoreBindings` 与 `SpookyCoreFFI` |
| `crates/licenses/` | 随包分发的 Rust 核心依赖第三方许可证，打包时拷入 App 的 `Contents/Resources/` 并在关于窗口展示 |

### SpookyDomain

| 目录 | 职责 |
|---|---|
| `Platform/` | 平台端口协议（进程与传输、文件、本机废纸篓［`LocalTrashPort` / `TrashedItem` / `RepositoryTrashResult` / `NoopLocalTrashPort`］、HTTP、摘要与随机、诊断日志、持久化（`PersistencePort` / `PersistencePortBridge` / `FilePersistenceStore`）、密钥库、文件监听、网络探测、卷观察、桌面交互、脚本运行）与内存 / 空实现 |
| `Activity/`、`Failure/`、`Engine/` | 与语言无关的结构化操作描述符、核心错误模型与增量引擎事件契约 |
| `Text/`、`Markdown/`、`Diff/`、`WorkingCopy/`、`History/`、`FileViews/`、`References/`、`Remote/`、`Host/`、`Hosting/`、`Execution/`、`ExternalTools/`、`Navigation/`、`Sidebar/`、`QuickActions/`、`Help/`、`Repository/`、`RepositoryManager/`、`ToolbarButtons/`、`Session/`、`App/`、`Configuration/`、`LFS/`、`Rewrite/`、`Stash/`、`Submodules/`、`Sync/`、`Undo/`、`Worktrees/`、`NestedRepositories/` | 纯领域模型、解析器（含经 `markdown_parse_json` 桥接的 `MarkdownDocument` AST 模型，以及经 `SpookyCoreBindings` 薄桥接 Rust 核心的 `SyntaxStyle` / `SyntaxSpan`、`SyntaxHighlightCoordinator`、`SSHConfigFile`、`ViewReference`、`NavigationHistory`、`SpookyURL`、`DiagnosticRedactor` 与 `UserProfile`、`CommitMessage`、`ServerLocalLocation`）、跨平台路径与位置编码、纯值行排版与模糊匹配算法 |

### SpookyServices

| 目录 | 职责 |
|---|---|
| `Engine/` | 跨平台无头核心引擎薄桥接层（零 AppKit / SwiftUI / Security / CryptoKit / os / 本地化文案依赖），按功能划分子目录：`Runtime/`（应用根容器 `CoreEngine`、`RustEngineBridge`、`OperationDescriptor` 零 JSON 互转与单窗口仓库句柄 `RepositoryEngineHandle` 及其会话 / 提交 / 可用性扩展）、`Settings/`（`EngineSettingsStore`）、`Bookmarks/`（`BookmarkEngine` / `BookmarkWorktreesEngine`）、`Profiles/`（`UserProfilesEngine`）、`Themes/`（`HeadlessThemeEngine`）、`ToolbarButtons/`（`CustomToolbarButtonEngine`）、`Activity/`（`ActivityArchive` / `HeadlessActivityEngine`）、`Hosting/`（`HeadlessHostingAccountsEngine` / `HeadlessHostingAccountAuthService` / `HeadlessAccountGitCredentialsEngine`）、`AutoFetch/`（`HeadlessAutoFetchEngine` / `RemoteFetchTimes`）、`HostAliases/`（`HostAliasRecordsEngine`）、`WriteQueue/`（`WriteQueueEngine`）、`Undo/`（`HeadlessRepositoryUndoEngine` / `HeadlessUndoSteps` / `UndoHistoryEngine`）、`Diff/`（`DiffSelectionStoreCore` / `DiffLineSelectionCore`）、`WorkingCopy/`（`WorkingCopyStagingEngine`）、`Session/`（`HeadlessMountStateEngine` / `HeadlessShowInFinderFlow` / `HeadlessCommandPlan`）、`History/`（`HeadlessHistoryStateEngine`、`HeadlessHistorySearchSuggestions`、`HeadlessCommitSignatureEngine`、`HeadlessCommitSelectorEngine`、`HeadlessCommitTreeEngine`、`HeadlessRevisionComparisonEngine`）、`FileViews/`（`HeadlessFileHistoryStateEngine`、`HeadlessFileHistoryDirectoryEngine`、`HeadlessFileContentStateEngine`）、`Stash/`、`Reflog/`、`Submodules/`、`Worktrees/`、`NestedRepositories/`、`BranchesReview/`（`BranchArchiving`、`HeadlessBranchesReviewStateEngine` 与紧凑二进制下标解码）及 `PullRequests/`（`PullRequestAssociations`、`PullRequestServices`、`HeadlessPullRequestStateEngine`、`HeadlessPullRequestChecksEngine`、`HeadlessPullRequestConversationEngine`、`HeadlessCreatePullRequestFormEngine` 与紧凑二进制下标解码） |
| `Execution/` | Git 执行与运行时薄桥接：`GitRunner`、`GitOperation`、`TransportRuntime`（挂载 `LocalTrashPort` 桥接）、`LocalExecutionSettings`、`CommandExecutor`、`ProcessEnvironment`、`RustCancellationBridge`、`RustCryptoAndRandom`、`RustDiagnostics`、`TrashLog` 与 `PushLog` |
| `Remote/` | `RemoteConnection`、`RemoteConnection+Trash`（远端文件与仓库废纸篓操作）、`RemoteHostEnvironment`、`SSHConfiguration`、`SSHConfigFile` 文件读写扩展与 `SSHHostsStore` 状态桥接 Rust SSH 单通道复用传输层、主机操作与主机配置状态机 |
| `Callback/` | `RustCallbackRelay`、`LocalCallbackExecutable` 与随包远端包装器读取 |
| `Configuration/` | `GlobalGitConfig`（封装 `GlobalGitConfiguration`）与 `RepositorySettings` 的跨平台配置读写桥接 |
| `Repository/` | `RepositoryFiles`、`RepositoryFiles+Trash`（跨平台废纸篓移入与放回）、`LocalRepository`、`RepositorySummary`、`RepositoryFileCache` 与 `RustFileWatcher`（实现 `FileWatcherPort` 的跨平台文件监听与主线程停止门禁桥接）的跨平台文件读写、路径检查、本机仓库识别、仓库概况与会话缓存桥接 |
| `Host/` | `HostDirectories`、`RepositoryScan`、`RepositoryCreation` 与 `RepositoryClone`（含 Git 与 Git SVN 克隆）的跨平台薄桥接 |
| `ExternalTools/` | `ExternalToolFiles`、`MergeToolFiles` 与 `EditingCopy` 的跨平台薄桥接 |
| `History/` | `RepositoryHistory`、`RevisionComparison`、`RepositoryReflog`、`RevisionExport` 与 `SignatureVerification` 的跨平台薄桥接 |
| `FileViews/` | `RepositoryFileViews` 的跨平台薄桥接 |
| `References/` | 引用快照、分支管理与比较、标签、远端配置、工作树及引用 / 远端 / 标签 `+Undo` 反向操作的跨平台薄桥接 |
| `WorkingCopy/` | 薄桥接 `WorkingCopyOperations`（状态、Diff 与快照、暂存 / 丢弃 / 补丁、文件操作与删除、冲突、序列继续 / 结束、身份与提交）、`OperationProgress`、`DiffImageSource`、`SigningKeys` 与 `WorkingCopyStatus` 仓库读取扩展 |
| `Stash/` | `RepositoryStashes` 储藏列表、保存、快照、应用 / 弹出 / 删除与 Auto Stash 的跨平台薄桥接 |
| `Sync/` | `RepositorySync` 获取、拉取、推送、安全强推、同步、合并、变基、更新分支、Porcelain 解析、`onRemote` / `onStep` 单流序回调及分支发布 `+Undo` 反向操作的跨平台薄桥接 |
| `SVN/` | `RepositorySVN`、`SVNCommand` 与 `SVNPublishPlan` 对本机 `git-svn` 配置、获取、变基与发布计划核对的跨平台薄桥接 |
| `Rewrite/` | `RepositoryRewrite` 反转、摘取、重置、检出版本、变基与交互式变基的跨平台薄桥接 |
| `Undo/` | `RepositoryUndo` 快照捕获与恢复（含未跟踪文件与废纸篓往返）的跨平台薄桥接 |
| `Submodules/` | `RepositorySubmodules` 及其 `+Undo` 反向操作的跨平台薄桥接 |
| `LFS/` | `RepositoryLFS` 的跨平台薄桥接 |
| `Hosting/` | `HostingClient`（含 Pull Request / Merge Request、评论、标签、合并、CI/CD 检查与日志）、`RepositoryPullRequests`、`HostingRuntime`、`GitHubDeviceFlow` 与 `GitLabPasswordGrant` 的跨平台薄桥接及 `HTTPTransportPort` 宿主回调桥接 |
| `Failure/` | `RustErrorMapping` 与 `ServiceErrors+CoreFailure`（将 Rust FFI 错误集中映射为领域与服务错误，并将服务层错误映射为 `CoreFailureClassification`） |
| `Resources/` | 远端包装器 `spooky-remote.pl`（同时承载远端交互式变基编辑器子命令 `rewrite-sequence` 与 `rewrite-message`，以及远端 GPG 预检、密钥导入与信任度补写子命令 `check-gpg`、`import-gpg-key`、`trust-gpg-key`） |

### SpookyMacAdapters

| 目录 | 职责 |
|---|---|
| `Adapters/` | macOS 平台端口实现：`UserDefaultsPersistence`、`SecurityKeychain`、`SystemNetworkMonitor`、`WorkspaceVolumeObserver`、`MacHostInteraction`、`MacLocalTrashPort`、`ExternalToolLauncher`、`RecentRepositoryDocuments`、`SystemNotifications` |
| `Remote/` | 本地挂载（`RemoteMount`、`RemoteMounter`、SMB / sshfs） |
| `Host/` | `HostEngine`（编排仓库打开前与本机工具查询，注入传输运行时与平台回调） |
| `Callback/` | 账号凭据作用域（`GitCredentialScopes`）与本机钥匙串交互回调会话（`LocalCallbackSession`） |
| `Environment/` | 本机执行 Git 时的 macOS 端口适配：`GitProgram`（Git 程序发现）、`LoginShellEnvironment`、`SSHAgent` 与桥接 Rust `tracing` 总线的 `OSLogDiagnostics` |
| `Repository/` | `RepositoryLocation` 本机路径扩展（`localURL`） |
| `WorkingCopy/` | macOS 签名密钥查找路径、本机 GPG 探测与新建密钥适配（`SigningKeys+macOS`，提供 macOS 的 `gpg` 查找路径、家目录 `~` 展开与 `/usr/bin/ssh-add`） |
| `Undo/` | `UndoEngineBridge`，衔接无头 `HeadlessRepositoryUndoEngine` / `HeadlessUndoSteps` 与 `GitRunner`、`TrashLog`、`PushLog` 的快照结算及反向操作确认 |
| `Hosting/` | `URLSessionHTTPTransport` 平台 HTTP 传输端口适配与 macOS `URLSession` 便捷构造器 |

### Spooky

| 目录 | 职责 |
|---|---|
| `App/` | 入口、窗口与菜单协调、跨平台配置薄 `@Observable` 桥接（`AppSettingsStore`）、本地化与错误说明、外观、命名色与文本区主题（`ThemeStore` 薄 `@Observable` 桥接层）、链接解析、系统通知 |
| `AppIcon/` | App 图标：图标组的选择，随图标样式、深浅与连接状态切换，写入 App 包的自定义图标；`Icons/` 下每组一个文件夹，放这一组的 icns |
| `Components/` | 对话框骨架与呈现它的 sheet 或模态窗口，空状态、错误详情、连接状态、头像等共用视图 |
| `RepositoryManager/`、`Launch/`、`Clone/` | 仓库管理与书签、工作树后台协调桥接（`BookmarkWorktrees`）、启动窗口，新建、克隆与扫描 |
| `RepositoryWindow/` | 仓库窗口与菜单动作、侧边栏、搜索、操作对话框与拖放 |
| `Navigation/` | 后退 / 前进记录、视图引用与窗口恢复 |
| `QuickActions/` | 快捷操作面板 |
| `Session/` | 仓库会话薄 `@MainActor @Observable` 绑定桥与平台执行协调：状态与刷新、操作可用性（委托无头 `RepositoryEngineHandle`）、命令执行计划（`RepositoryCommand` 委托 `HeadlessCommandPlan` / Rust `RepositoryCommandPlan`）、仓库写队列（`RepositoryWriteQueue` 委托无头 `WriteQueueEngine`）、提交草稿、视图状态、文件监听、自动获取（`RepositoryAutoFetch` 委托 `HeadlessAutoFetchEngine`）与本机位置挂载状态（`RepositoryMountState` 委托 `HeadlessMountStateEngine`） |
| `WorkingCopy/`、`Diff/`、`Text/` | 工作区与提交区、Diff（`DiffSelectionStore` 为委托无头 `DiffSelectionStoreCore` / `DiffLineSelectionCore` 的薄 `@Observable` UI 桥接层）、文本渲染与语法着色 |
| `History/`、`FileViews/` | 历史与提交详情（`RepositoryHistoryState`、`HistorySearchSuggestions`、`CommitSignatureStore`、`CommitSelectorState`、`CommitTreeState`、`RevisionComparisonState` 收敛为薄 `@MainActor @Observable` 桥接）、文件历史、Blame 与原文（`FileHistoryState`、`FileHistoryDirectoryState`、`FileContentState` 收敛为薄 `@MainActor @Observable` 桥接） |
| `Sidebar/`、`References/`、`BranchesReview/` | 侧边栏、分支 / 标签 / 远端的管理、分支整理（`BranchesReviewState` 收敛为委托无头 `HeadlessBranchesReviewStateEngine` 的薄 `@MainActor @Observable` 绑定桥与原生界面） |
| `Rewrite/`、`Reflog/`、`Undo/`、`Stash/` | 改写历史、Reflog（`RepositoryReflogState` 薄桥接）、撤销与重做（`RepositoryUndoHistory` / `UndoSteps` 为委托无头引擎的薄 `@Observable` UI 桥接层）、储藏（`RepositoryStashState` 薄桥接） |
| `Activity/` | Activity 窗口、按 Remote / Repository / Service 分页的操作与读取记录及增减计数薄 `@Observable` 桥接，委托给无头 `HeadlessActivityEngine` 归档与持久化 |
| `ExternalTools/` | 外部比较与合并工具、Open With 与远程编辑 |
| `Settings/`、`RepositorySettings/` | 设置窗口与仓库设置（含提交人身份档案薄 `@Observable` 桥接 `UserProfilesStore`） |
| `ToolbarButtons/` | 工具栏的自定义按钮：按钮保存薄 `@Observable` 桥接（`CustomToolbarButtonStore`）、设置页的按钮表与编辑对话框、符号面板、脚本的运行 |
| `LocalLocation/` | 服务器仓库的本机位置对话框与委托无头 `HeadlessShowInFinderFlow`（Rust `ShowInFinderFlowEngine`）的 `ShowInFinderFlow` 薄桥接 |
| `Accounts/`、`PullRequests/` | 托管账号与凭据薄桥接（`HostingAccounts`、`HostingAccountEngine`、`AccountGitCredentials`）、Pull Request 与 Merge Request（`RepositoryPullRequestState`、`PullRequestChecksState`、`PullRequestConversationState`、`MentionCompletion` 与 `PullRequestFormDialog` 收敛为委托无头引擎的薄 `@MainActor @Observable` 绑定桥与原生界面） |
| `Submodules/`、`Worktrees/`、`NestedRepositories/`、`LFS/` | 子模块（`RepositorySubmoduleState` 薄桥接）、工作树（`RepositoryWorktreeState` 薄桥接）、嵌套仓库（`RepositoryNestedRepositoryState` 薄桥接与只读详情 `NestedRepositoryDetailView`）与 Git LFS 的视图与对话框 |
| `Help/` | 关于窗口、Help 菜单、对话框帮助按钮指向的官网文章、What's New 与新功能卡片、诊断报告与崩溃报告 |
| `Updates/` | Sparkle 更新器与更新通道 |
| `Octicons/` | 随 App 打包的 Octicons 图标与它的许可证 |
| `Resources/` | 各语言文案、系统权限说明、命名色与内置主题 |

### SpookyCLI

| 目录 | 职责 |
|---|---|
| `Sources/SpookyCLI/` | 命令行参数解析、仓库路径验证与 `spooky://open` 链接交接 |

## Rust 核心服务桥接模式

### 目录划分与跨 FFI 契约

- `crates/spooky-core/src/<功能>/` 承载无 UI 核心实现与 Git 输出解析；`crates/spooky-ffi/src/<功能>.rs` 导出无状态 UniFFI 函数与 `Ffi*` 值类型，复用有状态的 `FfiGitRunner` / `FfiSshConnection` 句柄。
- 异步调用统一接收 `FfiCancelToken`，在 Rust 侧经 `spooky_core::runtime::spawn` 运行；Swift 侧以 `withRustCancellation` 将 `Task` 取消透传到 Rust 令牌，等待进程树清理或远端取消确认后再返回。
- 进度、流式输出与回调使用 `#[uniffi::export(with_foreign)]` 回调接口（如 `FfiGitOperationSink`、`FfiCallbackHandler`、`FfiDiagnosticsSink`），认证与输出脱敏均在 Rust 侧完成。
- 原始字节（可能含非 UTF-8 路径或内容）用 `Vec<u8>` / `Data` 传递；路径按目标机器语义传递，远端路径不交本机文件 API。

### 错误映射与本地化不变

- Rust 服务定义结构化错误枚举经 UniFFI 导出，Swift 侧在 `Sources/SpookyServices/Failure/RustErrorMapping.swift` 集中映射到既有 `GitError` 及各领域错误类型，保持 `CoreFailure` 分类与本地化文案键完全不变，Git 错误原文保持不变。

### Swift 薄桥接与 `SpookyDomain` 清理

- Swift 在 `SpookyServices` 保留既有公开服务接口作薄桥接，只做类型转换、取消桥接与调用转发，不拼 Git 参数、不解析输出。
- `SpookyDomain` 保留纯模型与纯算法；被迁入 Rust 的 Git 输出解析与旧 Swift 实现直接删除，必要时仅保留纯薄转发函数（如 `GitCommand`）维持公开 API。

## Git 命令执行

- Git 调用一律经 `crates/spooky-core/src/git/` 的 `GitRunner`（Swift 侧在 `SpookyServices` 保留同名薄桥接），本机进程执行与远端 SSH 复用连接共用一套接口：
  - `run` 只返回 stdout；`execute` 返回完整结果并提供流式数据块；`operation` 提供有界的进度事件流（`FfiGitOperationSink`）、完整结果与主动取消。
  - `stream(_:to:)` 经 Rust `GitRunner::stream_to_file`（远端走 `SshChannel::stream_to_file`）把导出、归档与补丁这类可能很大的输出边读边写进本机文件，不收进内存；失败或取消时先关闭句柄再删掉写了一半的文件。
    - 例外是快速保存补丁：在仓库所在的机器上用 `git format-patch -o` 直接写进仓库根目录，服务器仓库写在服务器上。
  - `immutableRun` / `immutable_run` 经 `ImmutableReadCache` 缓存仅由对象哈希决定、不受 `.gitattributes`、Git 配置与 `.git/shallow` 影响的读取，如 `cat-file` 读取对象、`ls-tree` 读取树条目与单提交消息原文。
  - 每条调用都由 Rust `global_git_options` 带上 `--no-pager`、`--no-optional-locks`、`color.ui=never` 与 `core.quotepath=off`。
  - 本机认证注入（`LocalAuthSession`）与命令行 / 输出中 URL 口令脱敏（替换为 `[REDACTED]`）在 `crates/spooky-core/src/git/` 完成；`TrashLog` 与 `PushLog` 跨派生执行器共享，由 `crates/spooky-core` 收集并经 FFI 同步到 Swift 侧。
- `/usr/bin/git`、`/usr/bin/ssh` 等路径不写死在 Rust 核心，而是由平台设置 `LocalGitSettings` 传入（空配置回退按 `PATH` 解析 `git` 或平台默认 `ssh`）：
  - 本机执行 Settings → Git Config 所选的 Git 程序（默认 `/usr/bin/git`）；本机 Git 程序发现（`GitProgram`）、登录 shell 环境（`LoginShellEnvironment`）与 SSH agent 发现（`SSHAgent`）留在 `SpookyMacAdapters/Environment/` 端口适配中。
  - `openLocalRepository()` 并行查询 Git 版本与工作区根目录，优先报告程序不可用或版本低于 `2.41.0` 等错误。
  - Git 程序、登录 shell 与自定义环境变量、SSH agent 集中在 `LocalExecutionSettings`，经 `TransportRuntime` 同步给底层 `FfiGitRuntime` 与 `FfiSshRuntime`，作用于本机的每条 Git 调用。
- 服务器仓库经所配置的 `ssh`（默认 `/usr/bin/ssh`）在 B 上执行，用 B 自己的环境，Settings → Environment 只能检查。
- 远端命令使用非交互模式：需要标准输入时（如 `commit -F -` 的提交信息）经 `input` 传入；交互式变基的提交序列与信息编辑器在仓库所在的机器上运行，本机仓库调用随包 `spooky-callback`（`rewrite-sequence` / `rewrite-message`）读取私有 `0600` JSON 规格文件（无需改信息时 `core.editor=:`），服务器仓库调用 B 上已部署的 `spooky-remote.pl` 同名 Perl 子命令读取会话目录内的 JSON 规格文件（执行后清理）。
- Git 失败与取消由 Rust 核心经 `spooky_core::foundation::emit_diagnostic` 上报 `tracing` 总线，在 macOS 上通过 `RustDiagnostics` / `DiagnosticsPortSinkBridge` 接入 `OSLogDiagnostics`（`os.Logger`）；记录只包含子命令（`git_command_name`）、退出码与错误类别，不包含命令参数。

### 写操作

- 写命令按仓库串行（本机由 `LocalOperationQueue` 排队，远端由 `SshQuotaPool` 排队）；纯读取命令登记在 `crates/spooky-core/src/git/command.rs` 的 `is_git_read_only`（Swift 侧 `GitCommand.isReadOnly` 仅作转发）。
- 组合操作用 `GitRunner.writeTransaction`（底层 `begin_write_transaction`）持有可重入仓库写事务锁；同一执行器上同仓库嵌套开启时重入，不重复排队。
- 工作区的写入经 `WorkingCopyOperations` 发起：补丁以原始字节生成并核对快照，文件级操作的路径列表经字面 NUL 输入传递
  - 状态解析、统一 Diff 与组合 Diff 解析、`DiffFileMetadata`、按行补丁重组、`InlineDiff`、`PatchPreimage` 与快照 SHA-256 指纹在 `crates/spooky-core` 中实现；`SpookyDomain/WorkingCopy/` 经 `SpookyCoreBindings` 桥接调用，`crates/spooky-ffi` 对状态记录与补丁块返回原输入字节偏移切片、对差异行写入 36 字节定长平面缓冲区，在降低跨 FFI 拷贝的同时保持上层零感知
  - 按行重组补丁时，Swift 将解析时保留的原始块与选中行号一起传给 Rust。Rust 按行扫描原始字节，无换行标记跟随前一行的取舍，不占行号
  - 单文件 Diff 用字面包含与子项排除，只比较真实新旧路径；新旧路径互为祖先时，从当前完整状态确定旁支排除范围，每轮重新计算，路径比较使用 UTF-8 字节
  - 状态展示与快照共用严格记录解析；先验证完整输出再过滤，保留原始字段、重命名双 NUL 路径、记录顺序及同路径重复条目。旧重命名条目须匹配当前新旧路径和同一暂存侧
  - 一轮采样中的两侧逐字节补丁和忽略空白的显示补丁共用范围。前后目标状态不同立即拒绝；仅排除范围改变时丢弃整轮结果，最多完整重读一次。指纹只包含选项、所选原始状态及补丁，不包含旁支状态或排除计划
  - 重命名后旧路径新建的独立未跟踪文件，其出现、消失或暂存使旧快照失效；只改内容不改变重命名指纹。按块 / 行写入只生成新路径补丁，不覆盖该独立文件
  - 按块 / 行写入在仓库锁内两次核对快照，并经 `git apply --check` 与正式写入检查。此锁只串行 App 内的写操作；外部 Git 和编辑器仍可改动仓库，因此属于乐观校验，不是跨进程原子快照
- 应用启动时创建 App 层启动容器 `SpookyEngine`，窗口共享引擎内的持久化端口（`PersistencePort`）、核心运行配置存储（`EngineSettingsStore`）、凭据存储端口（`SecretStorePort`）、写队列、按仓库登记的撤销栈、书签、主题、托管账号、账号认证服务（`HostingAccountEngine`）与 Activity 列表。Git 与 SSH 的设置、凭据范围、连接池、调度器和只读结果缓存归该引擎的运行环境。
- 表现层视图与对话框不直接构造或持有 `GitRunner`、`HostingClient` 与 `RemoteConnection`：仓库写入经 `RepositorySession.perform(_:)` 提交结构化 `RepositoryCommand`，只读查询经会话查询接口发起，仓库打开前与本机工具查询经 `HostEngine` 发起，托管账号认证与发布前查询经 `HostingAccountEngine` 与 `PublishRepositoryService` 发起。
- 引擎与状态机层以 `SpookyDomain` 中与语言无关的结构化模型表达业务状态与事件，由表现层本地化器按当前语言渲染：
  - 失败统一使用 `CoreFailure`（含 `FailureKind`、结构化原因与原始输出），由 `FailureLocalizer` 渲染为标题、说明与按钮文案
  - 写操作、队列原因、Activity 记录、工作区整页进度、撤销栈条目与阻塞原因分别使用 `OperationDescriptor`、`ActivityStatus`、`WorkspaceProgressDescriptor`、`UndoBlockedReason` 与 `PostUndoEffect`，由 `OperationLocalizer` 渲染；`ActivityArchive` 写入结构化 `OperationDescriptor` 与 `ActivityStatus`，读取时通过可选 `legacyTitle` 与旧状态键兼容升级前的归档记录
  - 确认请求与本机挂载 / 工作树校验提示使用 `ConfirmationPrompt`、`LocalLocationFailureReason`、`RevealFinderIssue` 与 `WorktreeRepairIssue`，由 `PromptLocalizer` 渲染
- App 内每个仓库一条写队列（`RepositoryWriteQueue`），全部窗口共用，只在内存里：同一时刻只执行一个写操作，其余的按提交的先后等待
  - `performGit` 在仓库空闲时立即执行；正有写操作时排进队列并返回真，调用方照 “已接受” 处理，排队期间在 Activity 列出等待中的记录，它的停止按钮把这一项移出队列
  - 等待中的记录不论哪一页都列在侧边栏底部的活动区（`SidebarActivityView.items`），接在进行中与刚结束的行下面，按排队的先后；Repository 页的记录开始执行后离开活动区，在队列里取消或跳过的记下 `endedWhileWaiting`，与结束的远程操作一样再列 4 s
  - 前一项结束后，等它与下一项的会话都刷新完，再用入口所用的同一条 `can…` 规则（`performGit(available:)`）按当时的状态核对：不通过的不执行 Git，记为已跳过并写明原因，撤回先显示的目标状态（`performGit(withdrawn:)`）
  - 点的时候就要确认的操作（删除、强推、检出到同名的本地分支等）确认后才排队，轮到时不再问；排进队列的检出不在点的时候询问储藏，轮到时按刷新后的状态判断，需要时带着轮次询问（`performGit(asksToStash:)`），询问期间不算执行中，后面的照样等着；答复后在这个轮次上执行（`performGit(turn:)`），中止时连同轮次一起取消
  - 对话框提交时排进队列与立即执行一样关闭表单；错误区的 `dialog.blocked` 只在服务器已断开时出现，主按钮随之不可用
  - 执行中的用户写操作失败时，后面排着的全部取消，记录写明是哪个操作失败；被停止的只停这一个，后面的照常轮到
  - 服务器仓库从已连上变为没连上，或执行中的写操作因断线中断时，排着的全部取消，记录写明连接断开，重连后不执行；执行中的照断线中断的规则等重连后核对
  - 窗口关闭或换仓库时取消这个会话排着的写操作，别的窗口提交的照常；App 退出时先取消全部排着的，再取消并等待各窗口执行中的
  - 仓库管理详情区的写入不排队：仓库有执行中或排队的写操作时不可用，执行时同样占着队列
- 入口的可用性分两层：`canWrite` 只看仓库能否接受写入（服务器仓库已连上且未处于 `awaiting_recovery` 恢复核对锁定期），其上的全套 `can…` 规则由 Rust `session_availability`（经 `RepositoryEngineHandle`）统一计算并只看各入口的前提，正在写入时入口照样可用，点了排队；`hasUserWrite` 表示有用户发起的写操作在执行或排队，撤销与重做据此禁用，只有自动获取在执行时照样可用；菜单、工具栏、右键菜单、拖放与写队列前置复核统一使用这些规则
- 文件列表勾选框的暂存与取消暂存只锁住受影响的行：排队与执行期间这些行按 `stagingOverrides` 显示目标状态并禁用，其它行仍可勾选（`canToggleStaging`），点下的请求排进 `queuedStaging`，在同一个写操作里依次执行，写入仍然串行
  - 会话的 `staging` 分排队与执行两段：排队期间刷新不撤回 `stagingOverrides`，轮到时（`performGit(started:)`）才算执行；在队列里取消或轮到时没有执行，撤回目标状态并丢弃 `queuedStaging`
  - 失败或取消时丢弃 `queuedStaging`，行按刷新后的真实索引恢复；改动工作区或索引的写操作执行期间（`isWorkingCopyLocked`，含别的窗口提交的）整个文件列表变灰，获取、推送这类写操作（`performGit(touchesWorkingCopy: false)`）执行或排队期间不变灰
  - 文件动作（勾选、丢弃、删除、忽略等）按 `canWriteFiles`：文件列表没有变灰、本会话的暂存又不在执行时可用，点了排队
- 提交被接受（立即执行或排队）就进入 `isCommitting`：信息与选项只读、不再接受提交，过了 `commitProgressDelay` 才转圈；开始执行后等写操作结束收起，在队列里取消或轮到时没有执行时恢复，草稿不变；别的写操作执行或排队时提交区照样可以编辑
- 检出、合并、拉取、变基、重置这类改动当前工作区的写操作经 `performGit(progress:)` 带上标题，会话委托 Rust `session_refresh`（`WorkspaceProgressState`）经事件总线发布 `workspaceProgress`：工作区视图整块换成 `WorkspaceProgressView`（标题、进度条、停止按钮与 Git 的最后一行输出，行里有百分比时按比例），侧边栏 Working Copy 行转圈；停止按钮取消 `writeTask`，写操作结束时清空
  - 同步只在拉取那一步显示，获取与推送开始时撤下
- 写操作经 `RepositorySession.performGit(target:)` 声明记在 Activity 的哪一页：传了连接的对象（`ActivityTarget`：传输方向、远端名与 refspec）就记在 Remote 页，记录的标题与图标由它写出；没传的记在 Repository 页
  - 一次写操作连接几个对象时分成几条记录，如获取全部远端时每个远端一条，同步的拉取与推送各一条：动作里经 task-local 的 `ActivityRecording` 另起记录，这些事件与 Git 输出走同一个流，先后不乱
  - 核心库不知道 Activity，只报出分界：`RepositorySync.fetch` 获取全部远端时在每个远端开始前经 `onRemote` 报出远端名，`RepositorySync.sync` 在每一步开始前经 `onStep` 报出步骤（由 Rust `sync` 模块经 `FfiSyncEventSink` 与 Git 输出同流保序回传）；App 据此为每个远端、为同步的推送另起记录
- 写操作经 `RepositorySession.performGit(undo:)` 声明与撤销记录的关系：
  - `.reversible`：只改仓库自己的引用、索引、工作区、储藏与 `branch.*` 配置
    - 操作经 task-local 的 `UndoSteps` 可以把先做完的部分单独记一步（新建并检出分支记成新建与检出两步），或按实际结果改写名称（多选删除只删掉一部分时按删掉的个数命名）
    - 操作前后有进行中的操作时不能撤销；合并与反转停在冲突上时除外，记成放弃它的反向操作，仓库停在这个操作上也可以撤销，重做再执行一次原操作
  - `.inverse`：快照记不住的改动，如远端设置、assume-unchanged 标记、Git LFS 的启用，发布的分支与标签、重命名的远端分支、连同远端分支一起删除的本地分支，以及子模块的增删、移动、改名、本地设置与子模块里检出的版本；操作前读出撤销要用的内容，撤销时执行反向操作、先核对前提，重做时再执行一次原操作（添加子模块的重做复用撤销时留下的 Git 目录）；要推送的撤销与重做记在 Activity 的 Remote 页
  - `.irreversible`（默认）：删除远端引用这类其余改动服务器的操作，以及提交身份、exclude 规则或其它配置
  - `.unrecorded`：获取、拉取、推送、强推与同步，子模块的获取与更新、LFS 对象的传输、取回 Pull Request 的提交，自动获取这类不由用户直接发起的操作，以及撤销、重做本身；更早的快照记录在执行前核对仓库状态，不需要这些操作挡住
- 撤销的快照建在仓库所在的机器上，写进仓库自己的对象库；恢复前核对仓库仍与记录一致
- 移进废纸篓的文件不进快照：写操作的执行器将移动结果交给 `TrashLog`，记下它们在废纸篓里的位置，撤销时移回原处，重做时重新移进废纸篓；废纸篓程序不报告位置时这次操作不能撤销
- 删除工作区文件同时暂存删除：写事务里先用 `ls-files -s -v -z` 记下要删除的路径下的已跟踪文件（目录展开成文件），移走后对它们执行 `update-index -z --force-remove --stdin`；未跟踪与被忽略的只移走
  - 撤销是反向操作（`UndoRecording.deletingFiles`）：先核对这些路径仍不在索引里，再移回文件（废纸篓经 `TrashLog`，永久删除从删除前工作区快照的树写回），经 `update-index -z --index-info` 恢复索引项（含已暂存的内容），最后补回 assume-unchanged 标记，`--index-info` 不保留它
  - 移走中途或索引更新失败时抛 `FileDeletionError`，错误框先列已移走的项，再接 Git 或废纸篓的原始错误
- 发布分支与标签只连接一次远端：写操作的执行器将推送结果交给 `PushLog`，记下 `push --porcelain` 的逐条结果，新建了远端引用才登记撤销，已是最新时不碰撤销记录，快进了远端已有的分支与推送一样不能撤销

- 本机与服务器的 Git 子进程都清除 `GIT_LITERAL_PATHSPECS`、`GIT_GLOB_PATHSPECS`、`GIT_NOGLOB_PATHSPECS`、`GIT_ICASE_PATHSPECS`；文件补丁通过字面包含与子项排除限定实际新旧路径，目录历史查询仍递归匹配。

### 获取与自动获取

- 不经对话框的获取（快速获取、Fetch All Remotes、自动获取、添加远端后的获取）共用 `SyncPreferences.fetchOptions(in:)` 给出的清理与子模块选项；获取对话框里入口带来的预选只作用于这一次，用户在对话框里切换的选项才写进偏好
- 自动获取由 `RepositoryAutoFetch` 薄桥接至无头 `HeadlessAutoFetchEngine`（Rust `AutoFetchEngine`）调度，核心状态机根据 `EngineSettingsStore` 订阅的间隔与进入开关变化维护条件矩阵、定向单键读取与待获取远端队列，Swift 侧负责定时器驱动、平台网络路径检查与写队列让路执行；每个远端各自计时：上次获取的时刻按仓库与远端名存在跨平台存储 `repository-state.json` 的 `remoteLastFetch` 下，跨重启保留；它是运行状态，不归为用户数据
  - 进入仓库视图与换仓库时，若 Settings → General 的 “每次进入仓库视图时获取远端”（`fetchOnEnterRepository`，默认打开）开启，则等仓库读出远端并可写后立即获取全部符合条件的远端，忽略距上次获取的间隔与周期设为 Never 的限制；关闭时与 sheet 结束、远端名单变化、改间隔一样重新计时，10 s 后检查，之后每 160 s 检查一次；显示仓库管理或挂着 sheet 时暂停
  - 周期检查只获取距上次获取已满设定间隔的远端，一个结束再开始下一个；各获取入口开始获取一个远端时都记下时刻，失败也记
  - 自动获取不排队，只在仓库空闲（没有执行中、也没有排队的写操作）时开始；执行期间有用户发起的写操作被接受时，自动获取停下让路，记录写明让给了哪个操作、记为取消，这次检查里还没开始的远端不再获取，用户的操作接着轮到
  - 跳过设了 `skipFetchAll` 的远端；本机仓库另跳过解析不出主机的地址（本机路径、`file://`），系统网络路径不可用时这次不获取；服务器仓库的地址交给 B 上的 Git，A 不判断主机与网络

### SVN 同步

- 本机的克隆与同步都经当前设置的 `GitRunner` 调用 `git svn`（克隆由 `crates/spooky-core/src/host/` 实现并经 `SpookyServices/Host/` 桥接，同步与发布计划核对由 `crates/spooky-core/src/svn/` 实现并经 `SpookyServices/SVN/` 桥接）。仓库侧边栏按 `svn-remote` 映射展示 SVN 跟踪引用；Git 远端继续使用原有的获取、拉取与推送。
- `svn fetch` 只更新跟踪引用；`svn rebase` 使用已有的工作区冲突界面处理继续与中止。SVN 使用本机客户端的认证缓存和证书信任设置，Activity 与错误说明只记录结构化结果。
- 发布前用 `svn dcommit --dry-run` 确认实际 URL 和线性提交范围。取得共用 Git 目录与工作区的写锁后，先刷新 SVN 跟踪引用，再比对确认过的计划。只有发布和回读指向同一个 SVN 路径时才允许执行。
- 开始发布前在共用 Git 目录登记计划。发布停止后按原路径获取修订，逐笔比较范围、树和提交信息。核对过的 SVN 修订与剩余提交数写入 Activity；当前分支从已发布修订继续，且剩余提交与计划相符时才清除登记。

## 进行中的操作与提交

- 进行中的操作由 `OperationProgress`（经 Rust `working_copy::progress` 实现并由 `SpookyServices` 桥接）一次读出：状态文件经同一次 `rev-parse --git-path` 定位、经 `RepositoryFiles` 读取，本机与服务器同一路径
  - 核心库给出分类：变基总是序列，摘取与反转以 `sequencer/` 是否存在为准；停在 `edit` 指令且有 `rebase-merge/amend` 时是 edit 步。另给出步数、edit 步的父提交、冲突时对方的提交与预填的提交信息
  - 横幅、提交区、Skip、空提交确认与冲突向导都读这份结果，不各自判断
- 提交信息有普通、修补与合并三种编辑模式，共用一份草稿；`CommitDraftSnapshot` 与 `CommitMessage` 文本切分 / 拼接 / 注释处理规则由 Rust `session_commit` 托管，进入修补前记下草稿，取消或修补成功后恢复；进入合并或序列的下一步时换成预填的信息
  - 操作结束时（含在 App 外中止或提交），信息仍是预填的就清空，用户改过的保留
- 提交与继续都经 `commit -F -` 传入信息，并加 `--cleanup=whitespace`，注释行先按设置处理；继续序列时先用编辑后的信息提交这一步，再让 Git 继续剩下的步骤
  - 提交、修补与序列推进在询问弹窗挂起、写队列排队与 Git 写事务执行三处共用三层基准门禁：核对由 `status --porcelain=v2 -z` 计算的规范暂存索引指纹、目标 `HEAD`（修补与序列推进）以及进行中操作上下文（操作种类与 `theirs`），任意基准漂移时拒绝写入并报 `staleSnapshot` 保留用户草稿与最新索引
- 合并以 `RepositorySync.merge` 的结果区分是否停在冲突上：退出码为 1 时在同一写事务里核对 `MERGE_HEAD`（压缩合并为 `SQUASH_MSG`）与冲突条目，其余失败照原样抛出
  - 序列的继续与跳过用同一种核对（变基为 `REBASE_HEAD`，摘取与反转为 `CHERRY_PICK_HEAD`、`REVERT_HEAD`）：停在下一步的冲突上时正常返回，由刷新显示这一步
- 已解决的冲突以索引的 resolve-undo 记录为准；状态先于上下文读到，Rust `session_commit` 在会话中维护刚不再冲突的 `pendingResolvedPaths` 集合，直到读到覆盖它们的上下文时消解，横幅计数与只看冲突的列表都用这份合起来的结果
- 冲突向导的两侧版本取自索引的 stage，对方的提交在变基时取 `REBASE_HEAD`；选择只在视图里，不写仓库；交给本机程序的版本先写进 `RepositoryFileCache`
- 旧提交的 Amend 与 Edit 用同一份 todo（目标为 edit、其余为 pick），Amend 停在目标本身；有本地改动时先询问是否储藏，储藏不自动恢复

## 服务器仓库

- 只通过 `~/.ssh/config` 中的主机别名访问；连接、认证与主机指纹交给系统 SSH，单条通道内的命令复用由 Spooky 协议承载
  - 设置窗口的 SSH Hosts 页经 `SSHConfigFile` 增删改这份文件里的别名（`SSHConfigFile`、`SSHHostAlias`、跟随符号链接并保留权限位的同目录临时文件原子替换［新建目录 `0700`、新建文件 `0600`］与 `SSHHostsModel` 的写入前重读核对由 Rust `ssh::config_file` 实现并经 `SpookyDomain` / `SpookyServices` 薄桥接）：按行修改，只动涉及的行，其它主机、注释与没有列出的选项逐字保留
    - 只列出 `Host` 行有且只有一个名称、名称不带通配符的段；几个名称共用的段、带通配符的段与 `Match` 段不列出、不改动，查重名时算在内
    - 新别名写在第一个带通配符的 `Host` 段或 `Match` 段之前，没有这样的段时写在文件末尾：SSH 的每个选项取先读到的值，写在这些段后面会被它们盖过
    - 写进文件的值先经 `SSHHostAlias.invalidField` 核对，含空格或引号的值加引号写出：写错的端口或没有闭合的引号会让 SSH 拒绝整份配置
    - 文件也由 SSH 与别的程序读写：页面出现与 App 回到前台时重新读取；写入前再读一遍，文件已经不是修改所依据的内容时不写入，列表换成新的内容（`SSHHostsModel`）
    - 改了别名并写入后，按原来的别名记下的内容一起换到新别名（`HostAliasRecords`）：书签里这台主机上的仓库，以仓库的显示路径为键的跨平台记录与表现层偏好（本机位置、文件列表的显示模式、各远端上次获取的时刻、认出的托管服务、上次检查自动归档的时刻，以及侧边栏的展开状态），以及钥匙串里保存的凭据；跨介质迁移以应用支持目录下独立加锁（`.host-alias-migrations.lock`）且不含任何凭据原文的 `host-alias-migrations.json` 为唯一进度锚点，通过 `Active` / `Cancelling` 双生命周期与版本号 CAS 隔离并发推进和取消、经外层 `.host-alias-credentials.lock` 协调删源与取消清理、凭据步骤以加盐 SHA-256 摘要校验归属与非覆盖写入 / 条件删源、六类字典按发起时刻冻结值快照整批核验直落盘、侧边栏展开态按冻结键计划在主流程完成后收尾（领取计划即登记已开始以便中断摘要准确提示部分完成），且全量清空保留半途未收敛凭据锚点时同步撤销其推进授权，仅允许显式取消清理
- `RemoteConnection` 桥接底层的 Rust `FfiSshConnection`（`SshConnection`），由 `SshRuntime` 按主机别名与工作区路径的 UTF-8 字节管理单条系统 `ssh` stdio 复用通道：空闲无活跃命令超过 10 分钟（`idleTimeoutSecs = 600`）后自动关闭
  - 工作区按别名与路径的 UTF-8 字节区分：规范等价、字节不同的两个目录是两个仓库，各用各的连接与写队列；本机仓库的路径按字符串比较
  - 传输层默认调用系统 `/usr/bin/ssh`，开启 `BatchMode=yes`、`StrictHostKeyChecking=yes`、`ForwardAgent=no` 与 `ClearAllForwardings=yes`（`ServerAliveInterval=5`、`ServerAliveCountMax=2`、`Compression=no`），不启用多路控制 socket，也不触碰用户的其它 SSH 连接
  - B 上的会话目录为 `0700` 的 `/tmp/spooky-<16 位 hex>`，A 上不创建会话目录或控制 socket
  - 连接体检由一次往返脚本执行（工作区连接 10 步 `REPOSITORY_STEPS`、主机连接 4 步 `HOST_STEPS`），遇到第一个失败的检查（`Session` 与 `Environment` 除外）就停下，每步的输出按分隔标记切开并归入对应的错误类别
    - 分隔标记由脚本读取 B 的 `/dev/urandom` 生成 32 位小写 hex 随机串，只放在不导出的变量里，不进参数与环境变量；stdout 与 stderr 开头各写一次 `\x1E<marker>\x1F` 宣告帧，每步结尾写 `\x1E<marker>:<code>\x1F` 分隔帧，宣告之前的字节是登录 shell 自己打印的内容，不算进任何一步
    - 两路的标记对不上或格式损坏时按 `ProtocolFailure` 处理；没有宣告时按脚本没有执行完处理，保留输出里的诊断
    - `Session` 步骤在 B 上已经装好同版本包装器及其 4 个回调入口（`askpass`、`git-askpass`、`gpg`、`ssh-keygen`）且字节数一致时，直接调用 `create-session` 新建会话；这一步失败时不停下，体检后走原子部署通道
    - 找到 Git 的那一步解析 Git 的绝对路径（并展开 macOS `/usr/bin/git` shim）：之后的只读命令直接执行它，其余命令按 PATH 执行 `git`
  - 建立连接的顺序（流程 A / 流程 B 引导）：
    - **流程 A（复用已有包装器）**：体检通过且 `Session` 步骤已建好会话目录后，脚本在 stdout / stderr 写出 `:channel` 标记并直接 `exec` 进入包装器的 `serve` 模式，在同一条 `ssh` stdio 上转入常驻通道
    - **流程 B（原子部署包装器）**：体检未复用已有包装器时，关闭体检通道后启动原子部署脚本，通过 `initial_raw_stdin` 在同一条流里先后写入包装器源码与后续通道帧流，将包装器及 4 个硬链接原子安装到 `~/.spooky/bin/`、清理旧版本、新建会话目录、写出 `:channel` 标记并直接 `exec` 进入 `serve`
    - 收到 `READY` 帧（就绪超时 10 秒）后，A 经通道发出 `start-session` 请求写入 64 字符十六进制会话令牌，B 上随后分出会话看守；之后清理此前断线未关掉的旧会话（`unclosed_sessions`），若上次断线发生在写操作期间或取消未确认则执行恢复核对，最后转入 `Connected` 状态
    - 从子目录打开、工作区根已经有规范连接时，经 `close` 关掉体检新建的冗余会话与通道，改用已有规范连接并镜像其状态
- 远端包装器由资源 `spooky-remote.pl` 按内容摘要版本化（`spooky-remote-v1-*`），原子安装到 B 的 `~/.spooky/bin`
  - 旧版本按访问时间清理：新建会话时与会话看守每轮定期清理时，都把包装器的访问时间更新为当时、修改时间保持不变；部署脚本安装完成后删掉 `~/.spooky/bin` 里超过 30 天（`WRAPPER_RETENTION_DAYS = 30`）未更新访问时间的 `spooky-remote-v1-*` 普通文件，清理失败不影响部署
    - 别的 Mac 上还没升级的 Spooky 可能仍在用旧版本，所以按最后一次使用的时间判断，不按安装时间
    - 挂载选项可能让读取文件不更新访问时间，经常驻通道执行的命令也不会重新读取包装器，所以由新建会话与看守明确更新
    - 4 个回调入口是指向同一文件的硬链接，访问时间相同，随包装器一起删掉
  - 依赖 B 的系统 `/usr/bin/perl` 核心模块（`IO::Select`、`IO::Socket::UNIX`、`JSON::PP`、`POSIX`），不安装常驻服务
  - 包装器自己的会话文件按 umask `0077` 建立；`run` 启动的命令按登录时的 umask 运行，Git 新建的文件与直接登录执行时权限相同
  - `run` 要执行的是包装器自己的模式（`replace`、`delete`、`move`、`mkdir` 等）时，在分出的子进程里直接分派执行，不再另起 Perl 进程：umask 回到 `0077`、忽略 SIGPIPE、进程标题写成命令行，环境照样清洗
- 常驻通道（`SshChannel` 与 `serve` v3 协议）：所有远端 Git 命令、包装器文件操作、取消控制与回调均在单条系统 `ssh` 进程的 stdio 上以二进制帧多路复用；B 端主循环基于 `IO::Select` 非阻塞复用标准输入帧、各请求子进程管道、自唤醒信号管道与 `$session/relay.sock` 回调连接
  - 帧格式：每帧以 9 字节大端帧头开头（4 字节负载总长［含 1 字节类型、4 字节标识与负载字节，即 `5 + payload_len`］、1 字节类型、4 字节请求 / 回调 / 取消标识），A 端 `FrameDecoder` 按任意分片边界流式解码
    - A → B：`EXEC_START`（1，含压缩、流式 stdin 与标准输出流控标志、参数列表及内联标准输入）、`ABORT`（2）、`PROBE`（3）、`STDIN_DATA`（4）、`STDIN_EOF`（5）、`CANCEL`（6，携带目标请求 ID、宽限毫秒与操作 UUID）、`CALLBACK_RESP`（7）、`STDOUT_ACK`（8，4 字节确认消费的原始标准输出字节数）
    - B → A：`READY`（0，标识为协议版本 `3`，负载为 1 字节能力位：第 0 位为压缩能力、第 1 位为标准输出滑动窗口流控能力）、`STDOUT`（1，每块不超过 64 KiB）、`STDERR`（2，每块不超过 64 KiB）、`EXIT`（3，1 字节退出码，信号终止为 `128 + signal`）、`STDOUT_COMPRESSED`（4，每块不超过 65 KiB）、`PROBE_REPLY`（5）、`STDIN_ACK`（6，4 字节写入子进程管道字节数）、`CALLBACK_REQ`（7，最大 8 MiB）、`CANCEL_RESULT`（8，1 字节确认状态）
  - 流式标准输入：编码后不超过 1 MiB（`FRAME_INLINE_REQUEST_LIMIT`）的内存输入随 `EXEC_START` 内联发送；超出 1 MiB 的内存输入或来自本机文件的标准输入启用流式传输，遵循 1 MiB 滑动窗口（`STDIN_WINDOW_BYTES`），B 端每向子进程管道写入累计 256 KiB 发回 `STDIN_ACK` 归还信用，写任务始终优先发出高优先级控制帧
  - 流式标准输出背压：B 在 `READY` 宣告能力第 1 位、A 在 `EXEC_START` 置位标准输出流控标志（`FLAG_FLOW_CONTROL_STDOUT`）后，单请求遵循 2 MiB 标准输出滑动窗口（`STDOUT_WINDOW_BYTES`，按未压缩原始字节计）；A 在请求消费端完成 `append_output` 并累计 512 KiB（`STDOUT_ACK_THRESHOLD`）原始字节后经高优先级控制队列发回 `STDOUT_ACK` 归还信用；信用耗尽时 B 暂停监听并读取该请求的标准输出管道（标准错误不受阻塞），主进程退出后若信用耗尽则暂不发 `EXIT`，待后续 `STDOUT_ACK` 补足信用后再排空尾段并收尾
  - 通道内回调复用：A 侧 `SshChannel` 持有 `CallbackCore`；B 侧子进程连接 `$session/relay.sock` 后，由 `serve` 转为 `CALLBACK_REQ` 帧经通道发往 A，A 侧 `CallbackCore` 校验 256 位会话令牌并经 `RustCallbackRelay` 处理器（`CallbackHandler`）应答后发回 `CALLBACK_RESP` 帧，B 侧写回对应回调 socket 并关闭连接
  - 输出压缩与 RTT 探测：B 能加载 `Compress::Raw::Zlib` 时在 `READY` 帧报告压缩能力；`SSHConfiguration.outputCompression` 默认 `.automatic`，通道就绪后在后台发 3 次 `PROBE` 探测帧，最短 RTT 不短于 3 ms 时才对后续请求要求压缩（回环与有线局域网上压缩只会更慢）；要求压缩时 B 对不短于 512 字节的输出块以 raw deflate 压缩并做 `Z_SYNC_FLUSH`（某块压完不小于原文 90% 时，该请求之后的块改发未压缩帧），A 由各自请求任务用 `flate2`（`RawDeflateInflater`）流式解压并按解压后字节计输出上限；解压失败或收到非法帧时立即中止通道
  - 子进程与排空：B 为每个请求另起独立会话与进程组子进程（`setsid`），主命令退出后每个输出管道最多再排空 1 MiB 即发出 `EXIT` 帧，不等脱离进程组的后代关掉输出管道
  - 通道断线与检查：通道意外断开时，尚未写出的请求返回未执行、已写出的请求按退出码 255 结束，连接随即记录未关闭会话并转为 `Unavailable`；`RemoteConnection.check()` 直接核对当前 `SshChannel` 是否就绪且未关闭
- 文件读写经 `crates/spooky-core/src/files/` 的 `RepositoryFiles`（Swift 侧在 `SpookyServices` 保留薄桥接）与 `RemoteConnection` 在同一常驻通道内由包装器模式完成；`read` 与 `read-file` 按只读命令占主机并发槽位，其余写入模式（`replace`、`delete`、`move`、`mkdir`、`rm -rf`）排进仓库写队列
  - `read`：一次往返读多个文件，逐个写出记录（不存在、带内容，或超出预算只带修改时间）；前面已带上的内容加上这个文件不超过 16 MiB（`RepositoryFiles.inlineReadBudget`）时内容随记录取回
  - `read-file`：超出 16 MiB 内联预算的大文件（及 `download`）经通道调用包装器 `read-file` 模式流式读取，并由 `SshChannel::stream_to_file` 直接流式落盘（或读入 `maxReadBytes = 256 MiB` 上限内存）；缺失以专用退出码 `2` 区分
  - `replace`：先写进目标所在目录里独占的临时文件（`.spooky-*`），读满声明的字节数才改名替换；出错、断线或取消时原文件不变，临时文件随之删掉；目标是符号链接时替换它最终指向的文件，已有文件要可写且权限位照旧，新文件按登录时的 umask；大文件或超出内联上限的写入通过 `STDIN_DATA` / `STDIN_ACK` 1 MiB 滑动窗口流式传输
  - `delete` 按顺序删文件，遇到第一个失败就停下，不删目录；`move` 的目标已存在时不覆盖，以专用退出码 `3` 结束；`mkdir` 从根目录起逐级建出目录，新目录按登录时的 umask
- 删除文件与丢弃未跟踪文件移进 B 的废纸篓：连接体检找出 B 上的程序，macOS 用系统自带的 `/usr/bin/trash`，Linux 依次找 `gio` 与 `trash-put`；都找不到时界面先确认，再永久删除
- 服务器仓库里删除或覆盖文件前的确认都可以勾选不再提醒，Settings → General 逐项列出
- 本机位置：服务器仓库目录在这台 Mac 上的位置，用于 Show in Finder；位置模型与持久化编解码（`ServerLocalLocation`）、挂载状态机（`MountStateEngine`）及四步流程状态机（`ShowInFinderFlowEngine`）由 Rust `engine::mount_state` 承载并经 `HeadlessMountStateEngine` / `HeadlessShowInFinderFlow` 桥接，Swift 侧保留 `RemoteMountLocator`、`RemoteMounter` 与 sheet 宿主等平台端口执行器
  - 方式（`ServerLocalLocation`）：自动查找、SMB 挂载、sshfs 挂载与指定文件夹；按仓库记在跨平台存储 `server-locations.json` 的 `serverLocalLocations` 里，以 `<别名>:<路径>` 为键，不写进 B 的 Git 配置
    - 存量 `UserDefaults` 旧键 `serverLocalFolders` 里手动指定的文件夹，首次迁移或兜底读取时合并迁成指定文件夹
    - 仓库目录以外的工作树不论方式，都各自自动查找
  - 自动查找：`RemoteMountLocator` 在这台 Mac 已挂载的网络卷里找 B 的目录，不论卷由谁、经哪种协议挂载
    - 找卷：比较 `ssh -G <别名>` 得到的主机与网络卷重新挂载地址里的主机解析出的地址
    - 找目录：按远端路径从最长的后缀试起，在卷里找带 `.git` 的目录
  - 核对：经 SSH 在 B 的 Git 目录里临时写一个随机命名的空文件，本机看得到才算同一个目录，随后删掉；自动查找、sshfs 挂载与指定文件夹都这样核对
  - 挂载经 `RemoteMounter`，检测与两种挂载各是一个可替换的闭包，测试注入替身，不做真实挂载
    - 可用条件：`ssh -G` 的主机解析出的任一地址 2 秒内连得上 445 端口时可以用 SMB；在 Homebrew 的目录与 `PATH` 里找得到 `sshfs` 时可以用 sshfs
    - SMB 经 NetFS 挂载记下的共享（重新挂载地址，去掉密码），没有时挂主机的根地址、从共享列表选；账号与密码交给系统的登录框与钥匙串；同一个共享已经挂着时直接沿用；挂上后按自动查找的办法在卷里找仓库
    - sshfs 挂到用户选定的空文件夹，远端写 `<别名>:<仓库路径>`，参数逐个传进进程、不经 shell，严格核对主机密钥；挂上后核对
    - 用户发起的挂载允许系统的登录框、共享列表与口令询问；不由用户发起的不允许任何询问
    - Spooky 不卸载卷：关闭仓库、退出 App 与改换本机位置时都不卸载
  - `RepositoryMountState` 是会话里的薄 `@Observable` 桥接，委托无头 `HeadlessMountStateEngine` 管理方式、查找结果、正在挂载、上次失败的原因与方式带的文件夹能否用；结果只在本次运行里保留
    - 读到工作树清单、这台 Mac 挂载或卸载卷时查找；重新连上 B 后，没有挂载的目录一律重查
    - 重新挂载：每次打开仓库只在后台试一次，SMB 要有记下的共享且没挂着，sshfs 要文件夹没挂着，都要这台 Mac 上可用；不询问，失败只记原因
- Show in Finder：服务器仓库的入口一直可用，不能直接打开时提示写原因
  - 已知本机位置且这个路径在时直接打开，不需要连着 B
  - 否则 `ShowInFinderFlow` 薄桥接无头 `HeadlessShowInFinderFlow` 在 sheet 里依次进行四步流转，取消只关闭 sheet，已开始的连接、查找与挂载照常结束、结果不采用：
    1. 没连上 B 时连接；会话在等两次重连之间的间隔时，提前再连一次
    2. 重新查找一次，不沿用之前 “没有挂载” 的结果；查找或后台挂载已在进行时等它的结果
    3. 方式是 SMB 或 sshfs 挂载时，允许询问地挂载一次
    4. 仍然没有时换成本机位置表单（`LocalLocationForm`），与仓库设置里的对话框相同
  - 仓库管理与最近克隆：有窗口开着这个仓库时，交给那个会话的流程；没有时临时读入已保存的本机位置，需要连接时按添加服务器仓库的体检建立，不打开仓库
    - 流程进行期间在 `SpookyApplicationController` 登记这个仓库，`releaseConnection` 不关登记中的连接；流程结束后撤销登记再交还
- 刷新：会话主干的刷新代次隔离（`RefreshTicket`）、`apply_refresh_porcelain` 原始 porcelain 快路径与远端自适应轮询（`RemotePollingState`）均由 Rust `session_refresh`（经 `RepositoryEngineHandle`）托管
  - 服务器仓库按 `RemoteConnection` 的常量轮询，前台 2 秒、后台 10 秒；只读 status 与所选文件的内容哈希，有变化才读取身份、引用、历史与 Diff
    - 轮询任务记下最近 3 次读取用时，每次从轮询开始算到它发起的刷新结束；记满之后，两次轮询开始之间还至少隔其中最短一次的 5 倍，服务器持续地慢时轮询跟着变稀
  - 本机仓库由 `RustFileWatcher`（底层经 `crates/spooky-core/src/watcher/` 封装 `notify`，统一承载 macOS FSEvents、Windows `ReadDirectoryChangesW` 与 Linux `inotify`，递归覆盖工作区、新建子目录及链接工作树外部 `.git` / `commondir`，并以 250 ms 滑动窗口防抖合并）触发刷新
  - 写入完成、重连、窗口重新激活与手动刷新执行完整刷新
  - 刷新引起的重读不先清空已显示的内容，读取在后台进行、不显示进度：
    - 历史从头重读时至少读回已加载的条数，读完一次替换；选中的提交仍在列表里就保留选择
    - 同一提交的变更集，以及展开与选中文件的补丁，读到的与已显示的相同时不替换；不在新变更集里的文件移出展开与选中
    - 文件历史在 HEAD 移动后同样处理时间线与所选提交的详情
    - 选中的提交不在新的列表里时，选择与详情照常清空
- 断线：保留上次读取的状态并在后台重连；写入中途断线时不重试，由 Rust `session_connection` 将中断写入登记为 `InterruptedWriteRecord` 并在会话句柄锁定 `awaiting_recovery` 门槛，底层将未关闭的会话记入 `unclosed_sessions`，重连后先经新通道发出 `close` 关掉旧会话，再在通道上执行恢复核对（`reconcile_on_channel`：采集分支与工作区状态、`index.lock` / `MERGE_HEAD` / `rebase-merge` / `rebase-apply` 存在性以及 `refs/remotes` 引用快照）并由 `session_connection` 比对 `RemoteRecoveryRecord` 时间戳不早于中断时刻后才解除 `awaiting_recovery`、允许写入；旧会话清理只在连接本身失败时让重连失败，会话留到下次再关，包装器确认不了其中的命令已结束时记下错误、不再重试
  - 包装器在 B 上为每个会话留一个看守，经 `$session/relay.sock` 向通道内 `CallbackCore` 发心跳：连不上 `$session/relay.sock`、通道被关闭或请求被拒绝时立即结束会话并清理其中的命令；心跳没有回应算网络停顿，连续 20 秒（`SSHConfiguration.heartbeatTolerance`）没有回应才结束
- 取消：若请求仍在 A 端写队列排队未发出，直接移除并返回未执行；已发出后，A 通过高优先级控制队列发送 `ABORT` 与 `CANCEL` 帧（携带目标请求标识、宽限期［默认 2 秒，上限 30 秒］与操作 UUID），B 派生轻量取消子进程写入 `cancel-<op_uuid>` 标记并连接 `$session/$op_uuid/control.sock` 结束远端的整组进程，发 TERM、宽限期后发 KILL，回收后发回 `CANCEL_RESULT` 确认帧；没能确认时标记 `requiresReconciliation`，重连核对之前不能写入
  - 命令结束后，包装器在会话目录里留着它的结束标记（`done`）5 分钟（`SSHConfiguration.operationRetention` = 300 秒），这期间对它的取消直接得到确认；看守连上后先清理一遍，之后每过保留期的五分之一（默认 1 分钟）清理一遍，删掉过期命令的目录与取消标记，没开始执行的命令留下的取消标记同样过期删掉，并同步更新包装器访问时间
  - 并发配额（`SshQuotaPool` / `RepositoryOperationQueue`）：同一主机同时执行的远端命令最多 16 条（`RepositoryOperationQueue.maximumHostCommands = 16` / `DEFAULT_MAX_HOST_COMMANDS = 16`），同一仓库写操作严格串行（写事务内嵌套写命令可重入）；所有命令、文件传输、取消与回调均复用同一条系统 `ssh` 通道的 stdio，连接上只占 1 个 SSH 会话
- 新建、克隆、扫描与目录浏览在仓库存在之前进行：
  - 服务器经 `RemoteConnection.host(_:)` 的主机连接在 B 上执行，App 先用 `RemoteConnection.presentingHost(_:)` 装上询问凭据的处理器
  - 本机目录浏览、路径检查与仓库扫描改用 `crates/spooky-core/src/host/` 的 Rust 原生文件系统遍历（不再依赖 Perl 与 BSD `find`），服务器侧照旧在 B 上执行现有脚本；扫描只在用户选定的目录里进行
  - 克隆先在目标机器上用 `ls-remote` 确认能连上远端，连上之后才关闭对话框、加入书签并开始克隆
  - 克隆到服务器时不再记忆各主机上次使用的目录，并提供与添加服务器仓库一致的本机挂载选项，克隆完成后保存并立即挂载

## 凭据、签名与回调

- 口令、密码、签名口令与编辑器的请求回到 A：本机仓库经 Rust 跨平台回环 TCP 中继（`RustCallbackRelay`，绑定 `127.0.0.1` 随机端口，采用 256 位一次性随机会话令牌、常时比较、防重放与 120 秒超时）与随包分发的原生 `spooky-callback`（`Contents/Helpers/spooky-callback`）回传请求；服务器仓库经 B 端 `$session/relay.sock` 与 SSH 复用通道内 `CALLBACK_REQ` / `CALLBACK_RESP` 帧接入 Rust `CallbackCore` 回到 A
  - 每个请求带会话令牌，只能应答一次，120 秒后超时
  - 凭据不进入记录、日志或错误对象；用户选择保存时只写 A 的钥匙串，服务名 `com.rakuyo.spooky.remote.<主机别名>`，本机仓库是 `com.rakuyo.spooky.remote.<仓库路径>`
  - 钥匙串里的条目经系统的 `security` 命令读写（`SecurityKeychain`），托管账号的令牌也一样：钥匙串按代码签名辨认能读条目的程序，而 Spooky 的签名每个版本都不同，由 `security` 创建与读取的条目在更新后不用再输钥匙串密码
    - 内容存成 Base64，经标准输入交给 `security -i`，不出现在进程参数里
    - 存下的条目带创建者代码 `spky`；没有它的是旧版本在本进程里存的条目，读到时由本进程读出内容，再由 `security` 删掉重建
    - 读过的条目留在内存里，之后的读取不再启动进程
  - 命令参数里地址带的口令（`scheme://user:password@host`）在结果与错误的参数里换成 `[REDACTED]`，输出里原样或解码后的同一口令一并替换；执行的参数不变
- 不由用户直接发起的操作（如自动获取）用 `GitRunner.allowingInteraction(false)` 执行：回调只用账号令牌与钥匙串里已存的凭据，取不到按取消处理，不弹出输入框
- HTTPS 远端属于已登录的托管账号时，Git 用账号的令牌认证：
  - `GitCredentialScopes` 记着交给 Spooky 回答的地址前缀：账号实例的 HTTPS 网页地址，与关联到已登录账号的 HTTPS 远端（去掉用户名）；App 在启动与账号、关联变化时写入
  - 本机与服务器上的每条 Git 命令为每个前缀先清空已有的凭据助手，再加上包装器的 `credential` 入口，并打开 `credential.useHttpPath`，助手与 askpass 都拿到带路径的地址
  - 包装器只把 `get` 与 `erase` 的地址经中继交给 App，`store` 不交；`AccountGitCredentials` 委托给无头 `HeadlessAccountGitCredentialsEngine`（Rust `AccountGitCredentialsEngine`）按手动关联、账号实例的顺序找账号，回答 `username` 与 `password`，用户名与密码登录换来的令牌配用户名 `oauth2`；服务器仓库的令牌只经中继回到 B 上助手的标准输出
  - 回答的顺序：账号令牌、钥匙串里存过的凭据、弹框询问。对不上账号、账号需要重新认证或令牌被 Git 拒绝过时，助手不输出，Git 接着问 askpass
  - 同一操作对刚回答过的地址发来 `erase`，说明 Git 拒绝了令牌：由 Rust `AccountGitCredentialsEngine` 只在内存里标记这个账号，重新认证或移除后清掉；之后这个账号的地址回到询问，说明里写明账号的令牌没能通过
  - 中继只把应答里 `password=` 行的值记进脱敏集合
- 签名：
  - 本机会生成提交的命令（`commit`、`merge`、`rebase`、`cherry-pick`、`revert`）经 `LocalGitAuthentication` 执行：SSH 签名的私钥口令经回调询问，GPG 交给本机的 pinentry
  - 服务器仓库在 B 上签名：经包装器的 `-gpg`、`-ssh-keygen` 入口接入中继，仍执行仓库配置的签名程序；gpg 以 loopback 模式运行，只在确实需要口令时询问
  - 身份档案、全局 Git 配置与仓库设置的签名密钥由 `SigningKeys.local` 从 A 的 gpg 钥匙环与 SSH agent 列出（核心列举逻辑在 Rust `working_copy::commit` 与 `working_copy::gpg` 中实现，macOS 程序路径由 `SpookyMacAdapters` 传入）；服务器仓库要在 B 上有同一把密钥
  - 新建 GPG 签名密钥：3 处共用 `SigningKeyPopUp` 的签名密钥菜单均支持新建签名专用主密钥（`Key-Usage: sign`）。本机探测、纯内存批处理生成、私钥导出与远端预检 / 导入 / 信任度恢复统一在 Rust `working_copy::gpg` 实现，批处理脚本、口令与导出私钥经 `SecretBytes` 承载并在析构时擦零，结构化错误绝不透传外部原始 stderr；本机经匿名管道 `ProcessStdin::PipedSecret` 传输、远端经 SSH 单通道复用帧 `SshStdin::SecretBytes` 传输，全程零临时文件、零命令行参数与环境变量泄露；服务器仓库先调用 `spooky-remote.pl check-gpg` 预检远端生效的 `gpg`（要求 `>= 2.1.0`）再在本机生成，随后经 `spooky-remote.pl import-gpg-key` 以双匿名管道向远端 `gpg --import` 送入私钥与口令，核对远端钥匙环实际持有目标完整指纹的可用签名私钥后才写入 `ultimate` 信任度（`--import-ownertrust`）；若仅信任度写入失败则穿透为两阶段信任恢复态，立即清空口令并经 `spooky-remote.pl trust-gpg-key` 单独重试信任度配置，仅在全部成功且配置回写校验通过后才关闭对话框
- 提交与标签签名校验由 Rust 核心统一执行：本机仓库经随包原生 `spooky-callback` 的 `gpg` 模式调用仓库配置的 `gpg.program` 并注入 `--no-auto-key-retrieve --no-auto-check-trustdb`（不访问网络），服务器仓库继续使用远端包装器的 `-gpg` 入口

## 文件与外部工具

- 外部工具文件与会话缓存（`RepositoryFileCache`、`ExternalToolFiles`、`MergeToolFiles`、`EditingCopy`）由 `crates/spooky-core/src/external_tools/` 实现并经 `SpookyServices` 桥接，`RepositoryFileCache` 的缓存根目录由平台提供
- 交给 Quick Look、默认程序、比较工具或拖出的文件一律经 `RepositoryFileCache`
  - 本机工作区文件用原路径；服务器文件与历史版本写进会话专属的 `0700` 缓存目录，只保留文件名，关闭仓库时删除
  - 远端路径不交给本机文件 API
- 服务器仓库不在 B 上运行 difftool / mergetool：两侧内容经 `ExternalToolFiles` 取到缓存目录，在 A 上启动工具；合并结果写回 B 后再 `git add`；冲突合并由 `MergeToolFiles` 准备三方版本并按结果文件修改时间与内容核对写回
- 编辑器副本（`EditingCopy`）写回前核对 B 上的版本，不一致时询问是否覆盖

## 托管服务

- 接口一律经 `HostingClient` 从 A 发起；全部 GitHub / GitLab 协议、账号认证与仓库侧协作均由 Rust `crates/spooky-core/src/hosting/` 实现并经 `SpookyServices/Hosting/`（及 `SpookyDomain/Hosting/PullRequestCheckLog.swift`）薄桥接
  - 托管服务核心统一承载请求构造、认证头注入、分页解析、限流重置时间（`X-RateLimit-Reset` / `RateLimit-Reset` / `Retry-After`）、`HostingError` 分类、当前用户 / 所有者 / 仓库存在性 / 新建仓库 / 成员 / Issue、GitLab 项目 ID 回退缓存（按项目路径将 `%2F` 编码失败后的数字 ID 记入 `HostingRuntime`）、`text` 不跟随跳转与剥离令牌重取、`GitHubDeviceFlow` / `GitLabPasswordGrant` 与刷新令牌请求，以及 Pull Request / Merge Request 列表 / 详情 / 新建 / 更新 / 关闭、时间线事件、代码 Review 评论线程（含 GitLab DiffNote 按需裁剪 `diff_hunk`）、跨平台冲突状态推导、打开中请求查重、评论与回复、标签增删（含 GitLab `with_labels_details`）、合并选项与旧版 GitLab 退化 / 合并、源分支可删除性查询、CI/CD 检查与作业步骤、日志拉取与 `PullRequestCheckLog` 清洗和仓库侧 `RepositoryPullRequests`（`hasCommit`、`comparisonBase`、`fetchHead`、`checkout` 与 `preview_merge`）
  - 令牌只放在请求头：GitHub 与用户名和密码登录的 GitLab 账号用 `Authorization: Bearer`，其余 GitLab 账号用 `PRIVATE-TOKEN`；失败按 `HostingError` 分类并保留服务端原文，令牌与密码不进入日志、错误消息与诊断事件
  - 跨平台默认 HTTP 传输由 Rust `ReqwestHttpTransport`（`reqwest` + `rustls` + `rustls-graviola` + `rustls-platform-verifier`，纯内存会话、响应与 Cookie 不落盘、自动绕过本机回环代理）提供，供 Windows / Linux 与核心单元测试使用；macOS 通过 `HTTPTransportPort` 注入 `URLSessionHTTPTransport`（`URLSession(configuration: .ephemeral)`），在保持内存会话不落盘的同时完整兼容 macOS 系统 PAC / WPAD / SOCKS / 动态代理切换与钥匙串受信任私有 CA
- 令牌只存在钥匙串（通过 `SecretStorePortBridge` 桥接至 `SecurityKeychain`），服务名 `com.rakuyo.spooky.hosting.<实例网页地址>`，账户名是账号 UUID
  - 个人访问令牌存原文
  - github.com 的浏览器授权（`GitHubDeviceFlow`）与私有部署 GitLab 的用户名和密码登录（`GitLabPasswordGrant`）换来 `OAuthToken`，钥匙串存访问令牌、刷新令牌与到期时间的 JSON，密码不保存；github.com 浏览器授权兼容旧版存进钥匙串的纯文本令牌
  - 这两类账号的客户端在每次请求前经 `HostingAccounts.token(for:)`（委托给无头 `HeadlessHostingAccountsEngine` / Rust `HostingAccountsEngine`）取令牌：距到期不到 60 秒时先用刷新令牌续期并写回轮换后的新令牌，同一账号的续期串行进行，并发更新下隔离迟到写回；刷新令牌被拒时账号标为需要重新认证
- Pull Request 与 Merge Request 的叫法按选中远端对应的服务取（`RepositorySession.usesMergeRequests`）；认出的服务按仓库记在跨平台存储 `repository-state.json` 的 `hostingServices` 里（`PullRequestServices`），再打开这个仓库时，远端读出之前先按它取
- 请求的提交与改动在仓库所在的机器上比较：源分支提交不在仓库里时，从目标远端的 `refs/pull/<编号>/head`（GitLab 是 `refs/merge-requests/<编号>/head`）取到 `FETCH_HEAD`；合并时带上源分支提交让服务端核对，合并后在仓库所在的机器上获取目标远端
  - 取不回来而远端已没有这个引用时（`ls-remote --exit-code` 以 2 退出），报 `PullRequestFetchError.headUnavailable`：GitLab 在请求关闭或合并 14 天后删掉引用，GitHub 一直保留
  - 检出时遇到这种失败，源分支提交已在仓库里就照常检出
- Pull Request / Merge Request 列表、详情、冲突缓存、CI/CD 状态与日志展开、讨论时间线与代码评审线程、提及补全及新建表单状态机均已迁入 Rust 核心（`crates/spooky-core/src/engine/pull_requests/`：`RepositoryPullRequestStateEngine`、`PullRequestChecksStateEngine`、`PullRequestConversationStateEngine`、`CreatePullRequestFormEngine`），经 `SpookyServices/Engine/PullRequests/` 薄桥接（热点聚合与锚定路径采用紧凑二进制纯下标协议），`Spooky/PullRequests/` 仅保留薄 `@MainActor @Observable` 绑定桥与原生界面
- 新建请求表单由 `CreatePullRequestFormEngine` 托管：源分支相对目标分支恰有一个独有提交时，用该提交的标题与正文预填，提交差集读取失败或数量不同不改变表单，用户编辑过的字段不被覆盖；同时监听分支组合变化，在本地通过 `RepositoryPullRequests.previewMerge` 提示冲突文件预览，并向托管服务查重相同方向的打开中请求，存在重复时阻止重复创建
- 合并请求时，删除源分支默认值同时受项目设置与源分支可删除性约束：GitHub 核对仓库推送权限、默认分支与保护状态，GitLab 核对分支的 `can_push`、默认与保护状态；查询失败时不默认勾选，也不阻止合并
- 请求列表由 `RepositoryPullRequestStateEngine` 托管，默认只列打开着的，状态筛选换成全部后关闭与已合并的也列出；筛选只记在内存里
- 请求不随仓库的刷新读取：进入请求视图、同一个窗口里切回停在请求视图的仓库、在请求视图里刷新，以及托管服务上的写操作结束后读取
  - 重读从第一页读起；所选的请求排在后面时接着读到它所在的那一页，读回原有的个数还没读到就停下
- 请求的 CI/CD 状态由 `PullRequestChecksStateEngine` 托管，按请求各读一次，列表接口不带
  - GitHub 读源分支提交上的检查运行与提交状态，整体状态由各项合成，按 `PullRequestCheckState` 声明的先后取最靠前的一种
  - GitLab 读请求最新的流水线（`head_pipeline`，响应里没有这个键时是 `pipeline`）：列表各行只读它的状态，所选请求再读其中的作业
  - 列表同时最多读 4 个请求；一分钟内读过、源分支提交没变、也不在等待或运行中的请求不重读
  - 所选请求的 CI/CD 段在还有等待中或运行中的项时每 15 秒重读一次，只有第一次读取记进 Activity
  - GitHub Actions 的检查运行按同号的作业读取：等待中或运行中展开查看步骤与耗时，作业结束后保持展开并自动读取完整日志，被跳过时收起。GitLab 流水线中的作业可展开查看日志
  - 检查项带有有效的 HTTP(S) 网页地址时，可从行内按钮或右键菜单打开；GitHub Actions 的步骤提示里也有入口，实时控制台日志在 GitHub 网页上查看
  - 日志的接口以跳转给出短时有效的地址时，`HostingClient.text` 不跟随跳转，另取那个地址时不带令牌
  - `PullRequestCheckLog` 去掉时间戳、终端控制码与分组标记，只留各行的文字；界面按 100 行一段逐段排版
  - 用户展开时读取并记进 Activity，自动刷新步骤、更新 GitLab 作业日志与作业结束后自动读取完整日志不记进 Activity。收起、切换请求或离开 CI/CD 段时取消读取并释放展开内容
- GitLab 的标签在列表里经 `with_labels_details` 带上颜色与说明；单个请求的接口只给名称，有标签时按编号再列一次这个请求
- 请求的标签在讨论的标签行里增删：有可用的账号就能操作（`RepositorySession.canEditLabels`），账号在项目里的权限由托管服务核对
  - GitHub 经同号 Issue 的接口，GitLab 经请求的 `add_labels` 与 `remove_labels`；新建标签先在项目里建，再加到请求上
  - 一次增删从开始到重新读取开始记在 `RepositoryPullRequestState.isEditingLabels`，期间与重新读取详情期间标签行不可用
- 评论、回复与修改评论的输入框（`PullRequestCommentEditor`）在输入 `@` 时补全能提及的用户，检测、候选合并与成员缓存由 Rust `PullRequestConversationStateEngine`（薄桥接 `MentionCompletion`）托管，候选弹窗与提交信息的补全共用 `CommitCompletionPanel`
  - `@` 在词首或前面不是字母、数字与下划线时才算提及（`MentionCompletion.detect`）；候选先列请求的作者、评论的作者与指派人，再列项目成员，按用户名或显示名筛选
  - 成员经 `HostingClient.members(of:)` 逐页读完：GitHub 取能被指派的用户，GitLab 取能访问项目的用户；一分钟内复用上次的读取，读取失败时只列参与者，失败的结果不缓存
- 请求列表各行的状态图标取自 `Octicons/` 里的 SVG，按模板图着色；四种状态的颜色是 `NamedColors.json` 里的 `repository_pullrequests_state_*`
- 讨论、冲突与 Markdown 渲染按分层协作：
  - 讨论与代码评审聚合由 Rust `PullRequestConversationStateEngine` 托管：将连续 5 秒内的标签变更为一组聚合事件（`PullRequestTimelineEventGroup`）与常规时间线事件、提交、评论按时间穿插展示，并将行级与文件级代码 Review 评论线程锚定至文件与 Hunk、解析代码 Diff 片段（`PullRequestDiffSnippetView` 展示代码片段、行号范围、已过时 / 已解决徽标并支持回复、编辑与删除）；Changeset 页的文件行显示对应评审评论数，只读 Diff 内联展示关联的代码评审线程
  - 请求列表与详情顶栏展示跨平台推导的合并冲突状态：GitLab 在列表结果直接带回，GitHub 列表项状态未知时由 `RepositoryPullRequestStateEngine` 按并发上限 4 后台按需查询并缓存 60 秒；冲突状态派生与列表投影由核心状态机同源维护
  - 描述与评论内容由 Rust `markdown/` 零依赖跨平台 GFM / GLFM 解析器经 `markdown_parse_json` 解析为 `SpookyDomain` 的 `MarkdownDocument`，App 侧按块级原生渲染（任务列表、折叠块、提示框、表格、数学公式、目录、脚注、Emoji 与图片），其中代码块接入 `SyntaxHighlighter` 与 `TextTheme` 实现异步语法高亮与 Diff 增删底色

## 持久化与配置边界

- 数据与配置按归属分为三类：
  - **跨平台用户数据与运行状态**：统一由 Rust `FilePersistence`（Swift 侧经 `FilePersistenceStore` 零回调直连 `FfiCoreEngine` 及各子引擎）保存在各平台标准应用数据目录（macOS `~/Library/Application Support/Spooky/`、Windows `%APPDATA%\Spooky\`、Linux `$XDG_CONFIG_HOME/spooky/`［未设置或非绝对路径时回退 `~/.config/spooky/`］）下带 `schemaVersion`（当前为 `1`）的结构化 JSON 分桶文件中：5 个用户数据分桶（`bookmarks.json`、`user-profiles.json`、`hosting-accounts.json`、`server-locations.json`、`toolbar-buttons.json`）与仓库级运行状态分桶（`repository-state.json`，保存工作树展开状态、托管服务识别缓存、自动归档检查时刻、远端上次获取时刻与工作区文件列表视图模式），连同 `Themes/*.spookytheme`、`Activity/<UUID>.json` 与 `Baselines/<sha256>.json` 均通过同目录唯一临时文件、`sync_all` 与句柄关闭后原子 `rename` 落盘，并经目录排他文件锁（`.storage.lock`）在写前重读合并以协调多实例跨键、主题目录（`Themes/.storage.lock`）与全量集合引擎（书签、身份档案、托管账号、自定义工具栏按钮、PR 关联）的原子合并写入；书签删除经 `BookmarkDeleteTarget` 快照校验与废纸篓持久化门禁（`RepositoryFolderTrash` 仅在删除成功落盘后移动目录，锁阻塞或冲突不入队也不触发目录移动），书签打开时间与最近打开清空时间戳按单调不倒退语义推进（损坏分桶拒绝伪造推进），身份档案与自定义工具栏按钮通过显式 `create` / `update` 基准校验防静默覆盖或复活已删项，托管账号删除绑定单调递增的凭据修订号以防误删他例刚轮换的令牌并持久化无凭据清理墓碑，PR 手动关联按 `remote_url` 粒度隔离离线重放冲突并强制校验目标账号仍活跃；全量清空对 `hosting-accounts.json` 与 `host-alias-migrations.json` 均执行无盲删回退的四态核查，仅保留待收敛的凭据墓碑或半途凭据迁移恢复项、对损坏或不可读文件严格保护原盘不删；临时落盘失败时将集合变更按结构化操作入队并返回 `PersistenceDisposition` 同步至待保存状态（仓库管理与设置窗口统一展示 `PendingPersistenceBanner`，支持关窗 / 回到前台自动冲刷与退出前保护，其中冲突重载清空后以取消退出 / 仍要退出两按钮确认），将挂起清理绑定发起时刻磁盘时间线基准并按三阶段保留清理前待写队列（含尚未落盘分桶的排队操作），恢复后经 `flush_pending_writes` 自动补交无冲突变更、对并发偏离显式标记冲突（支持 `has_pending_conflict` / `clear_pending_for_key` / `cancel_pending_clears`）且绝不静默吞并或误删他例新写；单文件缺失时按默认初始化，单分桶读取失败、损坏或 `schemaVersion` 不兼容时仅该分桶安全回退默认、禁止自动覆盖或删除磁盘原文件并向上层返回明确错误（待修复或显式重置后解除保护），同时经 `emit_diagnostic` 上报结构化中文错误（路径标为 `Private`，诊断不含任何文件内容或令牌字面量），不阻塞启动
  - **核心运行配置（`EngineSettings`）与跨平台视图配置**：汇总历史分页大小、Diff 选项与阈值、自动获取间隔与进入开关、同步与提交选项、浅深色主题选择（`lightTheme` / `darkTheme`）、本机执行配置与服务器确认项，统一存于 `settings.json`，由 Rust `EngineSettingsStore` 加载并经 `CoreEngine` 增量事件总线广播；macOS 表现层通过薄 `@MainActor @Observable` 桥接 `AppSettingsStore`（经 SwiftUI `@Environment` 注入）统一读写，核心与跨平台配置不再经 `@AppStorage` 直写 `UserDefaults`；`AccountGitCredentials` 经无头引擎同步凭据作用域并通过显式订阅、`reload()` 与仅重算作用域的 `reload_scopes_only` 刷新，托管关联按 `remote_url` 逐远端隔离离线冲突，核心业务层不依赖 `UserDefaults.didChangeNotification`
  - **敏感凭据与令牌及 macOS UI 偏好**：凭据与托管令牌继续只经 `SecretStorePort`（macOS `SecurityKeychain`）保存，绝不写入 `FilePersistence` JSON 文件；凭据端口提供 `read_password` / `try_remove_password` 严格区分条目缺失与钥匙串错误（错误路径不写入负缓存），托管账号增删在同一持久化写锁边界内通过 `hostingAccounts` 与 `hostingPendingCredentialRemovals` 轻量凭据清理墓碑双键协调钥匙串——元数据落盘失败时回滚凭据，删除中账号的凭据清理失败时以墓碑阻断认证与在途 OAuth 续期写回并在后续登录 / 重试时顺带清理（始终跳过活跃账号），避免产生孤立令牌或误报钥匙串错误；窗口尺寸与版式、分栏宽度、侧边栏展开态（`sidebarExpansion`）与常规呈现方式（`regularSidebarPresentation`）、外观深浅、App 图标组、其他终端配置（`customTerminal`）、Developer 菜单开关等纯 macOS UI 偏好留在 `Spooky` 的 `UserDefaults` / `@AppStorage`（`HostAliasRecords` 改名时同步迁移 `FilePersistenceStore`、钥匙串与 `UserDefaults` 中的 `sidebarExpansion`）
- macOS 存量 `UserDefaults` 一次性平滑迁移与 Developer 菜单协同：
  - 独立幂等的迁移器在首次启动时从 `com.rakuyo.spooky` 偏好域只读提取全部存量跨平台用户数据与核心配置（含旧键 `serverLocalFolders` 合并进 `serverLocalLocations`、历史 `<host>:<path>` 字符串及旧版 `recentRepositories` / `recentRepositoryPaths` 规范化），旧源书签解码失败或目标分桶存在异常文件时中止迁移，全部分桶原子落盘并通过磁盘重读核对后才原子写出 `migration.json`（含 v1 到 v2 对 `workingCopyDoubleClickAction` 的补偿回填）；迁移完成前（或磁盘不可写导致失败时）保留从旧 `UserDefaults` 只读兜底的能力并将期间的删除 / 重置与已删分桶屏蔽状态持久化至 `.migration-pending.json` 防止重启后复活——直写、入队、冲刷、顺带重放、取消挂起清理与初始迁移合并全部经统一有效账号解析器核验活跃托管账号，且 `.migration-pending.json` 损坏或不可读时按损坏门禁拒绝回退旧源、严禁覆盖原文件或复活已删账号；迁移完成后**不删除** `UserDefaults` 中的原始用户数据键，保障降级回滚到旧版 App 时原数据立即可读
  - `DeveloperPreferences` 的 `Reset User Defaults` 与 `Clear User Defaults` 均先执行 `FilePersistenceStore.resetSettingsOutcome()` / `clearAllOutcome()`（返回 `ClearExecutionOutcome` 精确区分全部成功、完全未执行与部分完成），仅在底层文件存储彻底清理成功时才过滤或清空 `UserDefaults`（`Reset` 保留 `dataKeys` 与全部 5 个跨平台用户数据分桶、`Themes/` 与 `migration.json`；`Clear` 清空偏好域、全部 7 个分桶［存在待清理钥匙串凭据时保留 `hosting-accounts.json` 中非空 `hostingPendingCredentialRemovals` 墓碑］与 `Activity/` / `Baselines/` 归档并解绑旧源回退，且仅在全部落盘完成后才移除 `.migration-pending.json`），随后统一 `reload` 各引擎立即生效；若底层清理失败，保留 `UserDefaults` 并在恢复确认弹窗期间阻断后台自动冲刷，进入可恢复的重试 / 取消闭环——重试经 `retryPendingClears(keepingData:)`（返回 `ClearRetryOutcome`）复用时间线基准保护，取消则调用 `cancelPendingClears()` 恢复清理前待写队列、保留已删分桶的旧源屏蔽并按磁盘现状重加载（同步收敛恢复出的并发冲突）
- `RepositoryLocation` 采用带 `kind`（`local` / `remote`）字段的结构化持久化编码，同时向后兼容旧版 `<host>:<path>` 字符串并在解析时避免与 Windows 盘符（`^[A-Za-z]:[\\/]`）冲突；本机路径语义由 `LocalPath`（可配置等价性策略）描述，远端路径语义由纯 POSIX 规则的 `RemotePosixPath` 描述

## 仓库管理与系统集成

- 仓库书签由 `RepositoryBookmarks`（薄桥接至无头 `BookmarkEngine` / Rust `engine::bookmarks`）存在跨平台存储 `bookmarks.json` 里，全部窗口共用；打开成功的仓库自动加入书签，失效只做标记，从不自动删除
  - General 页关着列出工作树时，打开主工作树之外的工作树不自动加入；它已有书签时照常记下打开时间
- 详情的 Location 一行可以编辑书签的位置（`EditLocationDialog`）：本机仓库选文件夹，服务器仓库填主机别名与路径
  - 新位置经与打开仓库相同的验证（`SpookyApplicationController.verifiedLocation`），通过后 `RepositoryManagerController.relocate` 让书签改指向验证出的工作区根目录，名称、所在的文件夹与打开时间保留；验证没通过或新位置已有别的书签时对话框不关，写出原因
- 删除书签时可以勾选连同仓库文件夹移进废纸篓，经 `RepositoryFolderTrash` 在书签删除后于后台逐个移动，不永久删除
  - 本机仓库经 `MacLocalTrashPort` 实现 `LocalTrashPort` 并注入 `TransportRuntime`，进这台 Mac 的废纸篓（`FileManager.trashItem`）；服务器仓库经 Rust `ssh/trash.rs` 与它的连接在服务器上移进那台服务器的废纸篓，程序与 Discard 的相同
  - 家目录、它的上级目录与卷或挂载点的顶层不移走：本机按解析后的路径与卷信息判断，服务器在服务器上按它的 `$HOME` 与 `df` 判断
  - 克隆中的仓库先停止克隆、等它结束，再移走还在的目录；没能移走的全部处理完后在一个错误框里列出
  - 选中或打开服务器仓库时连接体检报出路径不存在的，记进 `RepositoryBookmarks.directoryGone`：这样的仓库没有文件夹可移，不算进勾选框的个数，要问的都是这样的仓库时勾选框置灰
- 书签的名称平时不能编辑（`BookmarkNameField`），点已选中的行不进入改名；回车、右键 Rename 与新建分组经 `beginRename` 设成可以编辑再开始，提交或取消后复原
- General 页打开列出工作树时，`BookmarkWorktrees` 委托给无头 `BookmarkWorktreesEngine`（Rust `engine::bookmarks::BookmarkWorktreesEngine`）在后台读取列表里看得到的仓库的工作树，执行去重、非交互读取与取消，列出的与仓库窗口侧边栏的 Worktrees 分组共用同一 Rust `others_of` 过滤与自然排序规则（`RepositoryWorktreeState.others(of:)` 亦委托 `HeadlessWorktreeStateEngine.others(of:)`）
  - 本机仓库直接读；服务器仓库经它的主连接不交互地读，读完交还连接；连不上或读取失败时那一行不能展开，不弹框
  - 展开了工作树的仓库记在跨平台存储 `repository-state.json` 的 `repositoryListExpandedWorktrees` 里，下次读到后照样展开
- 仓库配置与全局配置读写（`GlobalGitConfiguration`、`RepositorySettings` 及 `set_local_config`）在 `crates/spooky-core/src/configuration/` 实现，Swift 侧经 `SpookyServices/Configuration/` 薄桥接；仓库设置只写仓库本地配置（`setLocalConfig`）
- 本地分支的置顶、归档、父分支与分支整理标记由 `BranchMetadata` 写在 `branch.<名称>.spooky-*`，改名时随段移动，删除分支时随段清除
- 引用的公共顺序由 `ReferenceOrder` 定义：侧边栏、恢复版本的候选、Reflog 的引用菜单、合并与拉取的下拉共用，当前分支不提前
- 侧边栏行的拖放落点是 `RepositoryDropView` 承载的 AppKit 视图，只登记拖放类型、点击穿透给所在的行；`ReferenceDropAction` 按来源、落点与 ⌥ 解析出动作，拖动中把动作名作为徽标加到拖动影像上，落下时执行同一个动作
- 侧边栏的展开状态由 `SidebarExpansion` 按仓库记在偏好 `sidebarExpansion` 里，以仓库的显示路径为键：收起的分组与展开的远端、文件夹；过滤时的展开与拖动悬停的临时展开不记下
  - 本地分支的文件夹收起时，当前分支在它里面（含更深的文件夹）就由文件夹行带 HEAD 徽标
- `ViewReference` 是窗口里一个可以回到的视图，同时用于后退 / 前进、窗口恢复与 `spooky://` 链接；新增主视图时三处一起覆盖
  - `ViewReference`、`NavigationHistory` 与 `SpookyURL` 由 Rust `navigation` 模块统一实现并经 `SpookyDomain` 供 `Spooky` 与 `SpookyCLI` 共用薄桥接，兼容 `<主机别名>:<远端路径>` 且不与 Windows 盘符路径冲突；无法解析的链接返回结构化错误，界面只显示错误提示
- 链接：
  - `spooky://open?repository=<位置>` 可带 `view`、`branch` 或 `commit`；服务器仓库的位置写 `<主机别名>:<远端路径>`
  - `spooky://clone?url=<地址>`
  - github.com 的 “Open with Desktop” 链接只接受 github.com 的 https 仓库网址
  - 解析不了的链接只显示错误，不执行任何动作
- “在终端中打开” 的入口都经 `RepositoryWindowController.openLocationInTerminal`，由 `TerminalLauncher` 交给 General 页选中的终端；本机仓库给目录，服务器仓库给交互式 SSH 命令（`RepositoryLocation.terminalCommand`）
  - 其他终端（`CustomTerminal`）是不在内置列表里的终端 App，以 JSON 存在偏好 `customTerminal` 里，同一时间只有一个，Reset User Defaults 时保留；偏好 `terminalApplication` 取标记值 `custom` 时选中它，配置读不出时沿用内置终端
  - 本机与服务器仓库各选一种启动方式：交给 App 打开目录（只用于本机）、运行程序、只启动
  - 运行程序时，参数模板先按空白与引号切分，再在各个参数里把 `{directory}` 换成本机目录、`{command}` 换成交互式 SSH 命令；换进去的值不切分、不解析引号、不转义，总是一个完整的参数
    - 单引号或双引号括起的内容连空白算同一个参数，引号本身去掉；引号与相邻的文字连成一个参数，括起空内容是一个空参数
    - 两种引号行为相同，没有反斜杠转义：要写某种引号字符，就用另一种引号括起来；没闭合的引号延续到模板末尾
  - 程序的输入输出接空设备，不等它退出：它可能就是终端本身；只有起不来时才报错
  - 只启动时先在发起操作的窗口上挂 `TerminalLaunchNotice`，给出要粘贴的目录路径或 SSH 命令与复制按钮，选打开后才启动 App
- 诊断报告与崩溃报告离开本机前经 `DiagnosticRedactor` 脱敏（由 Rust `foundation::redactor` 实现，依次脱敏 URL 口令、`gh[pousr]_*` / `glpat-*` 令牌、邮箱、IPv4、显式传入的 `home`、macOS `/Users/<user>` / Linux `/home/<user>` / Windows `C:\Users\<user>` 用户目录与长度不少于 3 的词边界用户名，核心层不隐式直读宿主机环境）；崩溃报告只打开预填的 GitHub 新问题页，由用户自己提交
- `UpdateController` 按当前编译架构从 `SUFeedURL` 的父目录派生对应更新清单（`arm64` 读 `appcast.xml`，`x86_64` 读 `appcast-x86_64.xml`），再按 Settings → Updates 的通道接收条目，只接受 EdDSA 签名的清单与更新包；`swift run` 时更新器不启动

## 仓库窗口的版式

- 仓库窗口有两种版式（`RepositoryWindowLayout`），仓库视图与仓库管理都按它排
- 取版式的方式（`RepositoryWindowLayoutMode`）由 View › Window Layout 选择，记在偏好 `windowLayoutMode` 里，所有仓库窗口共用：
  - Automatic 按内容区的宽度取：不窄于 820 pt 是常规版式，窄于 820 pt 是极窄版式
  - Narrow 与 Wide 不看宽度，固定用极窄版式或常规版式
  - 窗口尺寸变化或选择变了之后，该用的版式与现在排成的不同时，各窗口重排仓库视图或仓库管理
- 常规版式的主视图中，列表与详情左右排列；侧边栏由应用级偏好 `regularSidebarPresentation` 决定呈现方式，设置、View › Sidebar 与侧边栏底部的显示设置共用：
  - Fixed 默认使用独立外层分栏；Floating 覆盖在主内容左侧，不占用布局宽度，工具栏也不保留固定侧边栏的占位与分隔符
  - 切换呈现方式时各窗口保持各自的显隐，主视图与侧边栏实例直接迁移，保留选择、草稿、展开态与滚动位置
  - 仓库管理始终沿用原有的书签列表分栏
  - 仓库视图的外层侧边栏可收起，仓库管理的侧边栏不可收起
  - 工具栏的侧边栏开关在常规版式的仓库视图显示，在极窄版式、仓库管理以及未打开仓库的页面隐藏；View › Hide / Show Sidebar（⌃⌘S）按当前呈现方式切换显隐，隐藏不改变呈现方式；极窄版式改用顶部导航行开头的显隐按钮
- 极窄版式的仓库管理仍是一层分栏，改成书签列表在上、详情在下，内容区最窄 480 pt；换版式时沿用同一份书签列表与详情，选中、展开与读到的仓库概况都留着
- 极窄版式的工具栏里，仓库管理与 Clone 随后退 / 前进排在标题之前；排不下时仓库管理与后退 / 前进最后才进 » 菜单，标题之后的各项里 Fetch | Pull | Push 最后才进
- 仓库窗口的工具栏项在三栏、两栏与极窄版式下统一贴右排布：后退 / 前进与标题之后仅保留一段伸缩空白，右侧各操作组以固定空白隔开，详情区宽度不限制工具栏空间（不在内层分栏上挂跟随分隔符）；搜索框由 `NSSearchToolbarItem` 按可用宽度自动在输入框与按钮之间切换
- macOS 15 的内置与自定义单项工具栏按钮用 AppKit 边框，与同栏的按钮组一致。工具栏与自定义面板的按钮图标在 18 × 18 pt 的模板图中等比居中，Finder 使用自绘模板图
- macOS 26 起，AppKit 绘制工具栏的 Liquid Glass 底衬并排版图标，Finder 使用系统符号
- 极窄版式的仓库视图没有外层分栏，窗口内容是 `RepositoryOverlayViewController`，与常规版式的悬浮模式共用容器：
  - 顶上一行视图导航（`CompactNavigationBar`）列出侧边栏 Workspace 分组里的各个视图，排不下时横向滚动，所在视图的一项总在可见范围里；开头的按钮显示或收起侧边栏
  - 侧边栏仍是 `RepositorySidebarView`，浮层宽 280 pt，盖在导航下面的主视图上；常规版式从工具栏下方开始。下面垫一层遮罩，点遮罩、按 Esc 或对话框出现时收起；侧边栏内切换主视图时保持显示
  - 展开后焦点进入侧边栏，Tab 与辅助功能避开遮罩下的主内容；编辑器与输入法先处理自己的 Esc，收起时焦点回到仍有效的原位置，失效时回到显隐按钮
  - 内层分栏改成上下排列
  - 内容区最窄 480 pt
- 进入极窄版式时记下常规版式的显隐，浮层初始隐藏；返回常规版式时按最新偏好恢复：固定模式恢复该窗口的显隐，悬浮模式初始隐藏。新建与恢复的悬浮模式窗口也初始隐藏
- 上下排列的分栏把分隔线的位置记在带 `.Narrow` 后缀的 autosave 名下，不与常规版式的宽度混用
- 仓库视图换版式只换容器：视图、选中与提交草稿都在 `RepositorySession` 里，重建后原样显示
- 窗口收窄时先把各分栏挤窄、之后才跨过界线，所以回到常规版式时要恢复的是使用者定下的宽度：
  - 使用者拖动分隔线定下的宽度记在 `settledSplitWidths`，窗口变宽变窄引起的挤压不记，已收起的首栏也不记
  - 换成极窄版式时把它们存进 `regularSplitWidths`；回到常规版式后随窗口变宽逐个放回，使用者再拖动分隔线的那一栏不再放回，已收起的首栏跳过放回

## 工具栏的自定义按钮

- 按钮由 `CustomToolbarButtonStore` 存在跨平台存储 `toolbar-buttons.json` 的 `customToolbarButtons` 里，所有仓库窗口共用；工具栏项的标识是 `customButton.<按钮的 UUID>`，自定义面板在内置项之后按添加的先后列出
- 同一标识的工具栏同步增删：删除按钮后，各窗口只移除自己工具栏里还在的那一项；以前保存的排布里已删除的按钮由系统跳过
- 脚本一律在本机运行（`CustomToolbarScript`），服务器仓库的脚本经 `SPOOKY_SSH_HOST` 与 `SPOOKY_REPOSITORY_PATH` 自己连到服务器
  - 脚本写进 `0700` 的临时目录再执行：第一行以 `#!` 开头时由系统按这一行选解释器，否则交给 `/bin/zsh`
  - 本机仓库在仓库根目录运行，服务器仓库在家目录运行；环境是继承的环境加上本机执行 Git 时设置的变量（`LocalExecutionSettings.variables`），再写入描述仓库与当前界面状态的 `SPOOKY_*` 变量（含 `SPOOKY_DIFF_VIEW`、`SPOOKY_SIDEBAR_MODE`、`SPOOKY_SIDEBAR_VISIBLE`）
  - 标准输出与标准错误合在一起，只留最后 64 KiB，只在失败时连同结束的状态显示在错误框里
- 脚本经 `spooky` 命令要 Spooky 发通知（`spooky notify`）、弹出对话框（`spooky dialog`），或切换全局 Diff 视图（`spooky diff-view`）与侧边栏呈现方式及当前窗口显隐（`spooky sidebar`）
  - 命令是每次运行时写进临时目录 `bin/` 的 shell 脚本，这个目录排在 `PATH` 的最前面；它核对参数，把参数以 NUL 分隔写进临时目录里的一个请求文件，再把文件路径写成一行，写进同一目录里的命名管道
  - 命令与 `SPOOKY_*` 变量一样只在脚本的环境里：只改交给脚本的 `PATH`，Spooky 自己的环境不变，脚本结束后命令随临时目录删掉；终端等别的环境里找不到它
  - 一行远短于管道一次原子写入的上限，同时运行的几个命令不会交错；Spooky 在脚本运行期间于后台逐行读取，按到达的先后在主线程上处理
  - 通知经 `SystemNotifications` 发出，Diff 视图与侧边栏呈现方式分别写入偏好 `diffViewMode` 与 `regularSidebarPresentation`（支持按当前偏好 `toggle`），点按按钮的窗口已经关掉也照常生效，其中侧边栏呈现方式同时立即同步点按按钮的窗口；对话框与侧边栏显隐（`show`、`hide`、`toggle-visibility`）作用于点按按钮的窗口，对话框复用 Git 错误框，头部是应用图标，没有内容时没有原文区
  - 脚本结束后先删掉管道，再写一个空行作结束的标记，读完排在它前面的请求才删掉临时目录；之后才运行的命令找不到管道，不会停在打开管道上

## 仓库窗口的键盘焦点

- 键盘焦点只在点击、Tab 与程序化定位时移动：点选侧边栏、历史列表的行或右侧变更文件的行后，焦点移到被点的列表，↑ ↓ 移动的是它的选中，其它列表的选中不变
  - 侧边栏与历史列表的行是不接受第一响应者的 SwiftUI 视图，窗口不会因为点击把焦点交给列表；`RepositoryWindow` 在分发鼠标左键按下之前，把焦点交给点中的、还没有焦点的列表
- 刷新、选中变化与读取完成的代码路径不调用 `makeFirstResponder`，也不改侧边栏列表的焦点状态，焦点不会被拉回侧边栏；打开或切换仓库时焦点默认在侧边栏
- 历史列表与变更文件行的选中底色随焦点与窗口状态变化：有焦点用强调色，窗口是 key 而列表没有焦点用不强调的选中色，窗口不活跃时再与列表底色混合
- 变更文件行的点选、⇧ / ⌘ 多选、↑ ↓ 与选中底由 `ChangesetFileList` 统一处理，提交详情（含 Reflog）、储藏、比较（比较两个版本、Branches Review、Pull Request）与目录的文件历史共用

## 点选之后的读取

- 点选后界面先响应，读取在后台进行，不等数据读完再更新界面：
  - 列表行的双击用 `onDoubleClick`，与列表的单击选中同时识别；`onTapGesture(count: 2)` 会让列表等过系统的双击间隔才选中单击的行
  - 历史里只换范围时，窗口沿用装好的提交列表与详情，不重建分栏；换主视图、整页提交详情或版式时才装上新的
- 换范围、换引用或换选一项引起的读取，先撤下上一次的内容，读出之前显示读取中（`LoadingStateView`，历史列表由首屏加载行接上），读完换上内容，失败时显示原因
- 刷新引起的重读不先清空已显示的内容，见 “服务器仓库” 一节的刷新

## 右键菜单的作用对象

- 工作区文件列表、历史列表与变更集的右键菜单在构建时算出实际作用的条目：点在选区里作用于整个选区，点在选区外只作用于被点的一行，选区与右侧详情不变
  - 标题、计数、可用性与执行都用这一份，动作闭包捕获条目本身，不在执行时回读选区；目录算一项，执行时再展开成文件
  - 入口：工作区的 `buildMenu(_:clickedRow:)`、历史列表 `Coordinator.buildMenu(_:clickedRow:)`、变更集的 `ChangesetFileSelection.affected(clicked:order:)`
- 文件列表空白处：有选择时作用于原选区，没有时作用于空目标，写操作与单文件视图禁用，Show in Finder 与 Open in Terminal 指向仓库根
- 要另读 Git 才能判断的菜单项（assume-unchanged 标记、Git LFS 是否启用）先禁用，打开菜单时对作用条目读一次再启用；这些读取不进状态轮询

## 历史与比较的搜索补全

- `HistorySearchSuggestions` 随仓库会话保存（薄桥接 Rust `HistorySearchSuggestionsEngine`），历史与文件历史的搜索框共用；版本比较由 `RevisionComparisonState`（薄桥接 Rust `RevisionComparisonEngine`）单独按当前比较范围提供补全：作者与提交人取比较范围内的提交，文件取当前已读出的变更集路径（含重命名前路径）
- 作者与提交人：会话每次读出新的 HEAD 时在后台非交互地读一次整个仓库的作者与提交人（`RepositoryFileViews.contributors(at:)`，按首次出现的顺序），同一仓库与 HEAD 只读一次；换 HEAD 时取消旧的读取，关闭仓库时取消并丢弃
  - 结果随 HEAD 变化，不进 `immutableRun`；输入时还在读就等这一次读取，读取失败时没有人员建议，失败的结果不缓存
- HEAD 中的文件清单在第一次输入文件条件时读取，同样按仓库与 HEAD 缓存
- 人员建议对 “姓名 <邮箱>” 做不区分大小写的子序列匹配，同名不同邮箱各成一项
- 历史工具栏的变更集筛选区段（`history.changeset`）按文件名或父目录筛选当前提交已读出的变更集；切换范围沿用当前输入，只过滤内存中的文件列表，不改变提交查询或启动 Git 读取
- 整页提交详情的卡片展示完整提交正文，工具栏搜索菜单只保留 “变更集” 区段（`history.changeset`），不显示提交搜索组
- 分支整理与 Pull Request / Merge Request 共用 `RevisionComparison` 的 “提交 + 变更集” 搜索：输入非空内容时按搜索范围自动切到对应的 `Commits` 或 `Changeset` 显示页；在放大镜菜单中切换搜索范围只改变搜索条件，不切换当前显示页
  - 分支整理的菜单最前面另有 “分支” 区段（`branch.group`），每次进入视图默认按分支名搜索：不区分大小写，输入的字符按顺序出现在分支名里即算匹配，本地与 `origin` 远端分支都参与，与表头的筛选叠加；这一范围下搜索框始终可用，不挂补全
  - 分支名的搜索范围与文本由 Rust `BranchesReviewStateEngine`（薄桥接 `BranchesReviewState`）托管，切换选区时详情比较关闭也不会清掉它们
  - 恰好选中一个分支时才能换到提交或变更集范围，分支名搜索文本保留并继续过滤列表；选区不再是一个分支时回到分支名范围

## 分支整理

- `BranchesReviewState` 收敛为委托无头 `HeadlessBranchesReviewStateEngine`（Rust `BranchesReviewStateEngine`）的薄 `@MainActor @Observable` 绑定桥：基准分支选择、本地与 `origin` 远端分支（不含符号引用）分组、8 种表头筛选与自然排序、归档建议、三类搜索范围联动及 `list_item_indices_packed` 紧凑纯下标读取均由 Rust 核心托管，无需检出即可查看远端分支与基准的比较并参与评审
- 列表同时存在两类分支时按本地分支与远端分支分组：归档建议、自动归档、解决冲突与轻扫 / 快捷键删除只作用于本地分支，远端分支提供对应的远端右键菜单操作
- 右侧详情共用 `RevisionComparison`（薄桥接 Rust `RevisionComparisonEngine`）比较从分叉点到分支顶端的提交与变更集，并与工具栏搜索联动

## 对话框的尺寸与动画

- 打开后高度会变的弹窗都经 `DialogWindow` 呈现，设置页的账号、身份档案、主机别名与应用图标也是；高度固定的服务器目录浏览与服务器环境提醒仍是 SwiftUI 的 sheet
  - 克隆对话框不论从哪里发起都是应用级的模态窗口，不挂在发起的窗口上
- 经 `DialogWindow` 呈现的对话框，窗口尺寸由骨架报上的理想尺寸驱动：`DialogLayout` 量出上面一段的高度加上底栏，交给 `DialogSizing.fit(_:)`，窗口不随约束自动变化；挂上之前先排成理想尺寸
- 显示期间的变化是一段 0.2 s ease-out 的动画，窗口与内容同时开始、同时结束：骨架自己的输入（说明、错误区文字、底栏的进度）变化时由骨架带上 `DialogAnimation`；内容区里会改变高度的状态经 `DialogAnimation.perform(_:)` 或 `Binding.animation(DialogAnimation.current)` 修改，同一次修改里的几处变化合成一段
- 动画期间窗口高于或矮于内容时，上面一段按理想高度贴顶，底栏贴着窗口底边；挂成 sheet 时系统把 sheet 摆在父窗口的竖直中线上，变高时上下两边各动一半
- 应用级模态窗口里内容与窗口都一次到位
- 骨架各段的间距由骨架给出，各对话框不另留：头部的说明至少高 38、下方留 12，错误区至少高 52；`DialogForm` 默认上下各留 20，版式不同的表单（只有勾选框的删除确认、储藏、摘取与反转，推送版本与 Push HEAD 的内容区，显示核对状态的安全强推，以父分支下拉开头、顶边留 16 的设置父分支与新建分支的选项区）经 `insets` 另定，没有行时整个表单区不占位置；表单末尾随结果出现的状态行（合并可行性预览、强推的核对状态）标上 `isDialogFormStatus`，排在网格之后，没有内容时不占高度，也不多出一份行距
- 表单的输入列默认从 116 开始，标签列更宽的对话框经 `DialogLayout` 的 `inputColumn` 另给起点，内容区与选项区的表单都按它排；标签比起点前的位置长时输入列随之右移，头部与错误文字跟着输入列
- Fetch 对话框的远端下拉框在 macOS 15 由系统决定高度，macOS 26 起将布局高度限定为 20 pt，让控件边框伸入行间的留白
- 可以拉大的对话框（Git 错误框）尺寸由使用者决定，以内容的最小尺寸为下限，头部的说明按整段文字的高度计入：打开时照记住的尺寸，排不下内容时放大到最小尺寸；之后只在切换选项区时变化：收起时减去选项区的高度，再展开时回到收起前的高度；切换期间暂停按内容的最小尺寸约束窗口
- 输入停顿后才校验或读取的对话框，等待期间保留上一次的错误或结果，新结果出来后一次替换；结果决定能否提交时（Checkout Revision、Reset、Rebase Onto），`RevisionPreview` 把结果与读取时的输入记在一起，主按钮与提交只认与当前输入对应的结果

## 最近打开的仓库

- 打开的仓库经 `RecentRepositoryDocuments` 登记进系统的最近文稿，Dock 图标的右键菜单在 App 没运行时也能列出：本机仓库登记仓库文件夹
- 服务器仓库没有本机路径，登记的是 `~/Library/Application Support/Spooky/Locations/<带主机前缀的位置的 SHA-256>/<远端路径最后一段>.spookyrepo` 文件夹，里面的 `.spookylocation` 是只记主机别名与远端路径的 JSON；文件夹的导出类型遵从 `public.folder`，在菜单里显示文件夹图标，登记前隐藏扩展名
- 点选这一项时系统把文件夹交给 Spooky，`openFiles(_:)` 读出里面的位置再打开服务器仓库；直接打开位置文件同样如此
- Clear Menu 清空系统的最近文稿与书签的最近列表，位置文件夹保留，再次打开同一个服务器仓库时沿用
- 测试把登记换成记录器，不碰系统真实的最近文稿

## App 图标

- 图标组：
  - `AppIconGroup` 有探身、身前、藏身、显形、午夜、栖枝、采撷与满怀八组，前四组属于 `AppIconSeries` 的躲猫猫系列，后四组属于 cherry-pick 系列；系列与组声明的先后就是设置页里自上而下、从左到右的顺序，默认的一组（`AppIconGroup.defaultGroup`）是探身；所选的组存在偏好 `appIconGroup`，键不存在或值不认识时为默认的一组，Reset / Clear User Defaults 之后随之回到默认的一组
  - 每组四个 icns：默认、连接、深色、深色连接，文件名是 `AppIcon<组名>` 加上 `Dark`、`Connected`；连接版与灭灯版只差亮起来的部分，运行时的合成依赖这一点
  - 默认的一组的默认图标是包里的默认图标（`CFBundleIconFile`）
  - 三十二份 icns 都由 `scripts/icons/make-icon.swift` 在无窗口的 WebKit 里执行 `scripts/icons/make-icon/` 下的绘制脚本画出，放在 `Sources/Spooky/AppIcon/Icons/` 下各组的文件夹里，文件夹名是这一组的文件名前缀去掉 `AppIcon`，如 `Rise/`；打包时摊平拷进 `Contents/Resources/`；`kit.js` 是各组共用的底板与入口，`sticker.js` 是各组共用的贴纸画法，每组另有一个文件，躲猫猫的四组共用 `hide-and-seek.js`；柔边与投影要用模糊与蒙版，画面先拼成 SVG 再画进 Canvas
  - 重新生成时，1024 px 一张每次可能有几个像素差一个色阶（WebKit 画 SVG 滤镜时的舍入不固定，macOS 27 实测），看不出差别，没改画法时不必提交这种变化
- 深浅：macOS 26 起，系统外观设置提供图标与小组件样式。App 读全局偏好 `AppleIconAppearanceTheme`，值以 `Dark` 结尾为深色，以 `Automatic` 结尾时跟随 App 的外观，其余为浅色。macOS 15 没有这项系统设置，偏好缺失时使用浅色图标
- 设置里的图标预览记住最近一次指向的组，指针离开后继续显示该组
- 壳 App：
  - 每组各有一个只装该组默认图标的壳 App，放在 `Contents/Resources/<资源名>.app`，由 `scripts/bundle/make-icon-shells.sh` 在打包时写出
  - 系统画包内图标时会裁成圆角形状、缩到标准大小并加上亮边；`AppIconController` 取壳 App 的系统图标作为该组的底；默认的一组也取壳 App 的，Spooky.app 挂着别的组的自定义图标时，系统给出的包图标是那一张
- 运行中的 Dock：`AppIconController` 按组、图标样式、深浅与连接状态挑出一版，由 `AppIconRenderer` 叠在该组的底上，设为 `NSApp.applicationIconImage`
  - 运行时图标用 1.0125 倍缩放补偿在 macOS 27 上实测到的 Dock 缩小效果。写入包内的自定义图标使用原尺寸
  - 默认与深色样式下，连着服务器仓库时只有指示灯不同
  - 透明与色调样式下指示灯不亮：默认的一组交还包里的默认图标，其它组用系统按样式处理过的壳 App 图标
  - 设置页 “App Icon:” 一行的预览显示同样画法、指示灯灭着的一版，指针或键盘指着列表里另一组时换成那一组的；点一行立即换组，没有确认的一步
  - 启动窗口、对话框头部与关于窗口经 `AppIconController.displayedIcon(of:)` 显示 `applicationIcon`，随它更新：设了运行时图标时就是它，交还默认图标时是系统给出的包图标；启动时包上有自定义图标的话，`NSApp.applicationIconImage` 设回 nil 之后仍是启动时的那一张
- 自定义图标：
  - 选中其它组时，把当前样式下指示灯灭着的一版以 `NSWorkspace.setIcon(_:forFile:options:)` 写成 Spooky.app 的自定义图标，App 没运行时的 Dock、⌘Tab 与 Finder 都显示所选的组；选回默认的一组时清除
    - 透明样式与色调浅色下写该组默认图标的原图，由 Dock 按样式处理：Dock 在这几种样式下也处理自定义图标，写进系统已处理过的壳 App 图标会被处理第二遍，没运行时的格子发暗、发黑
    - 色调深色下 Dock 不处理自定义图标，与默认、深色样式一样写合成的一版
  - 写入会在包的根目录加上 `Icon\r` 与 Finder 信息，此时 `codesign --verify --strict` 不通过，不带 `--strict` 时仍通过
  - 启动、换组、图标样式或深浅变化时重写，Sparkle 更新换掉整个包后由此写回；只有连接状态变化时不写
  - Dock 自己缓存固定格子的图标，写完只有重启 Dock 才换：换组与重新套用偏好（启动、Reset / Clear）各算一次请求，写完后包上有没有自定义图标变了时，向 Dock 进程发 SIGTERM，launchd 随即拉起新的 Dock，运行时图标跨重启保留
    - 换组、更新后第一次启动写了进去、Reset / Clear 清掉了时重启；选的就是当前的组、包上已是所选的组的平常启动，包上没变，不重启
    - 几次请求先后排队时，等全部写完再结算：这期间包上有没有自定义图标变了奇数次才重启一次，如换组还没写完时做了 Reset / Clear；换走又换回时不重启
    - 样式与深浅变化的重写只换同一组的另一版，不算请求，不重启 Dock
    - 重启由 `AppIconController.init` 的 `restartDock` 注入，测试传入记录调用的闭包
  - 写入与清除在进程共用的一条串行队列上执行，主线程不等；换组时写成功才存偏好，失败时抛出 `AppIconWriteError`，偏好与图标都不动；其余时机的失败不提示

## 文本区

- 主题：
  - `ThemeStore` 作为薄 `@Observable` 桥接层委托给无头 `HeadlessThemeEngine`（Rust `ThemeEngine`），并在本地保留预设映射使 SwiftUI `body` 中的 `TextTheme.current(dark:)` 零跨 FFI 开销；一个主题一个 `.spookytheme` JSON，放在 `~/Library/Application Support/Spooky/Themes`。右键可以复制主题或在访达中定位它的实际文件
  - App 重新激活时在目录锁保护下重读主题文件（锁阻塞时不改盘，恢复后绕过指纹短路完成去重修复）。原件优先保留名称与标识，新放入的同名或同标识文件写回独立的名称或标识，供列表分别显示和编辑；导入覆盖同名主题采用两阶段确认协议，阶段 1 冻结导入内容与目标主题基准快照，阶段 2 核对目标未被并发编辑、改名或删除后才原子替换
  - 随 App 分发的主题存于 `BuiltinThemes.json`，前两套 GitHub Light Default 与 GitHub Dark Default 是两种外观的默认主题。GitHub 配色取自 Primer Primitives，语法类别按 highlight.js 的 `github.css` 对应，修改色取 `bgColor-accent-muted`；Colorblind 与 Tritanopia 各套的新增色是蓝色，修改色取中性灰 `bgColor-neutral-muted`
  - 编辑器配色取自 [One Dark](https://github.com/one-dark/jetbrains-one-dark-theme/blob/1bd06dbd827bd78c97b9662c19e5c1fd64469ec9/src/main/resources/one_dark.xml)、[Dracula](https://github.com/dracula/jetbrains/blob/718eb13e3b9879b4ed8f4a89a9eed3823c946efa/src/main/resources/themes/Dracula.xml)、[Material Oceanic](https://github.com/AtomMaterialUI/material-theme-ui-lite/blob/177403842fdea09d38e0c30a9f2d4e655456ef3d/src/main/resources/colors/Material%20Oceanic.xml)、[Material Lighter](https://github.com/AtomMaterialUI/material-theme-ui-lite/blob/177403842fdea09d38e0c30a9f2d4e655456ef3d/src/main/resources/colors/Material%20Lighter.xml) 和 [Mariana · Rakuyo](https://github.com/rakuyoMo/xcode-theme/blob/3969f96d28361821ffedd39e880e93edc1892bc1/Themes/Mariana2.xccolortheme)。IDEA 配色从 sRGB 转成 Generic RGB，并使用上游提供的 Diff 增删色，修改色取配色文件里 `DIFF_MODIFIED` 的背景
  - Mariana 在编辑器配色的基础上调整了正文、背景、注释、文档标签与引用的颜色，文本使用 Cascadia Code Regular。Diff 增删色与修改色取自 GitHub Dark Default
  - `XcodeTextThemes` 通过 Launch Services 定位本机 Xcode，读取 App 包中编辑器的 `.xccolortheme` 预设。转换时将语法颜色与字形映射到 Spooky 的类别，Diff 使用同外观的默认配色
  - App 启动时由 `ThemeStore.installDefaultThemes()` 写入内置主题和可用的 Xcode 预设：只在文件缺少或无法加载、且名称没被别的主题占用时写
    - 较早版本写入的 Default 与 Default (Dark) 与 `LegacyBuiltinThemes.json` 里当时的某一版相同时删掉，外观的选择随资源里的标识落到两套默认主题上；改过的留作普通主题，所在外观还没选过主题时选中它
  - 可用预设按名称认出，可以编辑，不能改名、删除
  - 浅色与深色外观各选一个主题；找不到时按名称回退到 GitHub Light Default 或 GitHub Dark Default，再退到 `BuiltinThemes.json` 里的版本
  - 主题文件必须有 `TextTheme.requiredColors` 列出的颜色；后来加入的语法色缺少时按 `TextTheme.colorFallbacks` 改用较早版本归入的那一类的颜色，行内增删高亮缺少时用对应的命名色，较早的主题文件照旧显示
  - 修改色 `modified` 是两栏 Diff 里修改组的底色，在 Themes 页与增删色一起编辑。主题文件缺少它时：
    - 预设由 `ThemeStore.displayed(_:)` 在内存里补上这套预设现在的值，不写文件；内置主题取 `BuiltinThemes.json` 里的值，Xcode 预设取它沿用的同外观 GitHub 默认主题的值。复制主题时，补上的颜色一并写进副本
    - 其余主题用命名色 `diff_modified_background_color`，取自 [JetBrains/intellij-community](https://github.com/JetBrains/intellij-community/tree/679d365c02e93867ed07eab503353a4ef41b642a) 自带配色里 `DIFF_MODIFIED` 的背景：浅色取 IntelliJ Light，深色取 Darcula
  - 各语法类别的粗体、斜体记在主题的 `fontStyles` 里；`TextLineRenderer` 把它记成行内意图，转成 AppKit 属性时换成主题字体的对应字形
  - Diff、原文、Blame 与 Themes 页的 Diff 预览取主题一律用 `TextTheme.current(dark:)`；在 SwiftUI 的 `body` 里调用，即随主题的编辑、切换与外观变化刷新
  - 主题文件的 RGB 分量按 calibrated RGB（Generic RGB）直接构色，正文、背景、选区、语法记号、增删行底色、改动组底色与 Themes 页共用；颜色面板也先转到 Generic RGB 再保存，避免编辑往返改变颜色
  - 行号、描边与原文 / Blame 的次要文字、段高亮、分隔线从文件的原始分量按 sRGB 推导；`NamedColors.json` 的命名色同样保持 sRGB
- 语法着色、Tab 宽度与不可见字符的偏好集中在 `TextPreferences`；一行文本按 `TextStyle` 经 `TextLineRenderer` 渲染
- Tab 与源空格的可见符号附在原空格位置，LF 标记附在实际换行字符上，由 Diff、原文与 Blame 共用的 AppKit 布局管理器绘制；符号不参与正文推进和折行。CR 保留到行渲染器，CRLF 只标 CR。
- 原文与 Blame 的末行 LF 都由已读 blob 决定，复制使用 blob 的完整解码源串与 UTF-16 显示映射；显示层对其它 Unicode 分隔符的替代不改变复制内容。Themes 预览跟随既有不可见字符偏好。
- Diff 外层按块懒加载，每块正文是独立的 TextKit 1 文本区，原生字符选择只在块内跨行。行号栏与正文共享实际折行矩形，写入选区仍使用逻辑补丁行标识。
- 每个显示行记录显示 UTF-16 范围、源范围与所属补丁行；无换行提示单独成行但指向所属行。复制从源映射取字符，保留原始 Tab、CR 与已有的末尾 LF，不复制显示替换标记。
- 每块的行选择由独立模型管理，鼠标按下与拖动立即更新正文和行号，块头计数在松开时发布；键盘和辅助功能动作立即完成。范围使用显示行位置，写入只传逻辑行标识，无换行提示不增加选择单位；⇧ 点选只增不减，紧接的拖动沿用增选。正文字符选区不受行选择影响。
- 工作区行选择由仓库会话持有，只保存当前文件条目与暂存侧；成功重载时按完整块原文字节复用模型，块序号仅用于当前快照寻址。块头、前缀、内容或无换行标记改变即退役旧模型，文件扩展头和其它块的变化不影响未变块。
- 换文件 / 侧、关闭、阈值变化，以及开启着色时当前主题变化会清空选择；按行写入被接受后只清发起块，取消确认或拒绝入队不清。视图复用同时重绑行号、正文与计数，迟到读取和旧范围事件不能回写新范围。
- 普通重载不按整个快照指纹重建视图；语法任务仍以安全指纹和有效着色开关为身份，并在发布前检查取消。核心补丁写入的快照校验独立于显示选择。
- 开启着色时，工作区与只读 Diff 等语法片段和行内高亮一起就绪再显示新正文；原文与 Blame 在着色任务结束后显示正文。语言无法识别或超过着色阈值时，用同一主题的正文色。
- 选中行号取系统选中色；正文按有效 Diff 语法着色开关选择字色或底色，不能用语法片段是否已读完代替。整块跟踪悬停，只有可操作行号格使用手形光标。
- Diff 有单栏与两栏两种视图，由 View › Diff View 或 Settings → Text 选择，记在表现层偏好 `diffViewMode`（`DiffViewMode`）里，没有设置或值无法识别时是单栏。工作区与只读 Diff 的宿主观察这个偏好，变化后各块立即换成新的视图，工作区的 Diff 区重建滚动区、从顶部排起；组合 Diff 与 Themes 页的预览始终单栏
  - 结构：两栏视图里一个文件是外层懒加载栈里的一块 `DiffSideBySideBlock`：左栏旧版、右栏新版，两栏等宽，中间是中缝。块里不显示各补丁块的块头，相邻两个补丁块之间是折叠行
    - 每栏从上到下连续排出各补丁块在本侧的显示行，不垫空行；改动组在两栏的高度可以不同，由同步滚动对应
    - 一个补丁块在每栏是一个 `DiffHunkTextContainer`，有自己的行号栏与文本区，字符选择与复制只在其中。上下文行在两栏是同一批显示行，共用一份渲染结果，只渲染一次
    - 两栏的行号栏都贴着中缝，左栏镜像。各栏只画本侧的行号，列宽按本栏最大的行号取，一栏里的各补丁块共用，上下对齐
  - 分段：`DiffHunkSegment` 把一个补丁块分成未改动的段与改动组。被上下文行隔开的每段连续增删是一组，分组与 `InlineDiff` 相同，无换行提示随所属的行；改动组按两侧有没有行分成纯删除、纯新增与修改。两栏的排版、配色与同步滚动都以段为单位
  - 同步滚动：外层只有一条滚动条，两栏的位置由块里同一个虚拟坐标经 `DiffScrollMap` 换算
    - 每段在虚拟坐标里的高度取两栏较高者，各段之和是块高。未改动的段与折叠行两栏等高，与虚拟坐标 1:1 前进；改动组里较短的一栏走完这一组就停住，等另一栏走完，任何一栏都不逆着滚动的方向移动
    - 两栏在锚线上对齐。锚线平时在视口顶部往下三分之一处，靠近块的两端时移到端点：块顶在视口顶时在块顶，块底在视口底时在块底，两栏因此一起从首行开始、到末行结束。锚线只在两栏都前进的地方移动，块不比视口高时两栏都不平移
    - 两栏都裁在块内，按换算出的距离经 `setBoundsOrigin` 各自平移；外层滚动或块在文档里挪了位置时，当场重新对齐
  - 排版：各补丁块先按各段的显示行数乘行高估高，看得见的先排，其余在之后的运行循环里分批排，每批有用时上限，让出主线程。排好的高度与估高不同时重建对应关系，并把排版前锚线处的内容滚回锚线；宽度变了时各补丁块回到估高，锚线所在的补丁块当场按变化后的栏宽排好
  - 配色：纯删除组铺删除色，纯新增组铺新增色，修改组铺主题的修改色
    - 改动行不画上下边线，组色铺满行号栏，行号栏靠正文的边线在改动组处让开；一侧没有行时，在对应的行界画一条同色细线
    - 中缝里每个改动组一条色带，上下沿是两端水平的 S 形三次曲线，连起左右两栏这一组的上下沿。中缝与较短一栏下方的空白铺主题背景
  - 逐词比较：`DiffWordFragment` 照 JetBrains IDE 默认的逐词比较（Highlight words）切词与比较，在修改组里分出删除、新增与修改片段；与行内高亮一样在后台算，每份补丁只算一次
    - 有片段的组在两栏的正文里淡化底色，行号栏铺整色；片段按种类铺删除、新增或修改的整色，选中的行在淡化色上加浓
    - 整组都变了的组没有片段；任一侧的段数超过上限时，整组按整行着色
    - 单栏用 `InlineDiff` 的行内高亮，两栏用词级片段
  - 折叠行：相邻两个补丁块之间未改动的行显示成 “⋯ N 行未改动”（`diff.unchangedLines`）的折叠行，两栏各一行、等高，文件首尾没有。一条波浪线横贯两栏的折叠行与中缝，指针在任一栏的折叠行上时整条加粗
    - 点开时从 `DiffEntireFile` 取这一段未改动的行，补成只有上下文行的一块，插在两个补丁块之间，点击处在屏幕上的位置不变。补出的块不参与按行选择；补丁里的块变了时，展开过的段都收起
    - `DiffEntireFile` 从显示整个文件的补丁里按行号取行，这份补丁只取几行显示，不受大 Diff 警告阈值约束。语法着色已经读到它时直接用，否则第一次展开时才读，同一个文件复用
  - 按行选择：每个补丁块两栏的行号栏共用这一块的行选择模型，各栏只操作本侧的增删行，写入与单栏一样只传逻辑行标识。删除行在左栏，新增行在右栏，上下文行两栏都有
    - 拖动只作用于按下的一栏
    - ⇧ 点选的起点与终点同栏时，只取这一栏里两者之间的增删行；跨栏时两栏的都取，即按补丁顺序取两者之间的全部改动行。以上下文行为起点时，算作终点所在的一栏
  - 改动组图标：可写的 Diff 里，每个改动组在首行放一个图标，位于行号栏里行号外侧、靠正文的一列。左栏丢弃，右栏暂存；显示已暂存的改动时右栏取消暂存，左栏没有图标。一侧没有行时，放在细线下面那一行
    - 组里有选中的行时只写入选中的行，否则写入整组，悬停提示与辅助功能标签随之取行或整组的文案；确认、命令与写入后清掉行选择都由会话处理
    - 不能写入时图标取停用控件的文字色；只读 Diff 没有图标，也不留这一列
  - 键盘焦点与辅助功能：Tab 按画面顺序走，各补丁块从上到下，一块之内依次是旧版文字区、旧版行号栏、新版行号栏、新版文字区；走出块后接外层的焦点顺序。焦点行不在视口里时，滚到锚线上
    - 各栏的键盘焦点与辅助功能按钮只含本侧的增删行，改动组图标排在各行之后
    - 两栏的文本区与行号栏各带旧版、新版的辅助功能标签，文案取自 `diff.old` 与 `diff.new`；折叠行是按钮，按下即展开；中缝不参与辅助功能
- 组合 Diff 在核心保留全部父范围、逐父前缀与行号向量，App 按父顺序及最后的结果列显示；第一父 / 结果的双侧投影仍供语法着色使用。组合块只读，不能生成按行补丁或匹配可写行。
- 提交详情、储藏详情与文件历史的只读 Diff 共用 `ReadOnlyFileDiffView`
  - 工作区、文件历史和整页提交的独立单文件块头吸顶（`.standalone` 保留 `LazyVStack`）；变更集内嵌（`.embedded`）采用普通 `VStack` 消除内外嵌套懒栈，块头随内容滚动
  - 块头高 32 pt，使用不透明的系统底色，分隔线绘制在高度内部；每个文件的首块无顶线，后续块仅在正常位置显示顶线，底线始终保留。吸顶状态从正文的自然位置判断，不依赖已浮动块头的位置
  - `ReadOnlyDiffCache` 由 `RepositorySession` 按会话持有（关闭会话时清空），经 `@Environment(\.readOnlyDiffCache)` 注入只读文本与图片 Diff 视图；缓存键覆盖提交、可选基准、路径、合并模式、补丁 SHA-256 摘要（`CommitDiff.contentDigest`）与生效 Diff 选项，文本桶与图片桶分别实施有界 LRU，按当前 `DiffViewMode` 增量补齐单栏行内高亮与两栏逐词片段，并在 `DiffEntireFile` 延迟加载更新全文占用时实时重算单条与总字节淘汰预算；缓存命中时在屏视图同步保留局部渲染快照以隔离在屏驱逐，未完成、失败、取消及尚未下载的 Git LFS 图片占位不入缓存
  - 多文件变更集列表（`ChangesetFileList`）底层采用原生 AppKit `NSScrollView` 与翻转文档视图 `ChangesetDocumentView`：每条路径独立托管 `SizeObservingHostingView`，保留滚出后的行高记忆并实施三区迟滞挂载（Zone 1 同步可见、Zone 2 按 4 ms 预算分批预载、Zone 3 迟滞保留与 24 展开行软上限，并锁定含第一响应者的行不卸载）；当视口上方或跨顶边行发生高度变化时，`ChangesetScrollAnchor` 在同一布局帧内原子补偿 `NSClipView` 滚动原点，单超高文件跨满视口时与 `DiffSideBySideBlock` 内部锚线互斥协同
  - 历史、版本比较与储藏变更集的批量补丁读取统一由泛型调度器 `ChangesetDiffScheduler<Request>` 内聚待排请求载荷与合并规则，以有界并发（默认 4 槽）按 “单点高优 → 视口可见 → 近邻预载 → 距视口中心最近” 派发，在途路径重复入队直接跳过且不留待排载荷，折叠未开始项直接移出队列，无视口上报的无头场景按原序排空；切换变更集身份或关闭重置时同步清空上一变更集的视口与文件顺序优先级，仅在同一变更集写入挂起或重载 Diff 选项时保留当前视口优先级
- 图片 Diff 同时支持二进制图片对象与 Git LFS 指针变更：`LFSPointer` 由 Rust `lfs::pointer` 校验 v1 指针文本并经 `SpookyDomain` 桥接，`DiffImageSource`（核心逻辑在 Rust `working_copy::commit` 中实现并经 `SpookyServices` 薄桥接）经 `git rev-parse --git-common-dir` 与 `lfs.storage` 定位 LFS 对象目录（兼容主仓库、链接工作树与自定义存储路径），再通过 `RepositoryFiles` 批量读取本机或远端图片字节；对象尚未下载时保留单侧或整页提示，不回退到原始指针文本。
- 目录文件历史由 Rust `FileHistoryDirectoryEngine`（Swift 侧 `FileHistoryDirectoryState` 薄桥接无头 `HeadlessFileHistoryDirectoryEngine`）承载，按完整变更集筛选真实新旧路径，每文件独立读取、放行与重试；当前提交和第一父提交的树条目决定目录范围与内容能力，不从 HEAD 推断历史类型。逐文件请求与可见登记有独立身份（`identity`），换目标、关闭或重读时旧结果不能覆盖新状态。
- 语法识别与逐行着色由 Rust `crates/spooky-core/src/syntax/`（`syntect` + `two-face`，纯 Rust `fancy-regex` 后端）与 `SyntaxHighlightCoordinator` 执行，Swift 侧经 `SpookyDomain` 同名薄桥接与 `SyntaxHighlighter` 调用
  - 按不区分大小写的语言名、常见别名、文件名、扩展名、`#!` 解释器行与未知扩展名内容特征（不超过 `20,000` 个字符）识别语言；严格 JSON 遇到非法语法、未知语言或超出字节阈值时退回纯文本正文色
  - TextMate / Sublime 作用域栈映射到 `SyntaxStyle` 的 33 种主题颜色键；片段长度按 UTF-16 码元计数并保留 CRLF 末尾 CR，经紧凑 Little-Endian 平面缓冲区跨 FFI 返回；大文件按细粒度行分块并行推测解析，并沿检查点收敛至与顺序解析一致的状态
  - 协调器按快照指纹与规范语言做有界 LRU 去重，并按视图作用域代际与 `FfiCancelToken` 协作取消：同作用域新请求立即取消旧任务并在后台并行启动，不被尚未退出的旧长任务阻塞，结果发布前核对取消状态与代际
