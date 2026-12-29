# Windows 支持路线图

本文档规划 Spooky 支持 Windows 平台的完整技术路线、各阶段改动清单与当前进展，供跨会话持续推进与进度追踪使用。

## 目标架构

为在支持 Windows（并顺带覆盖 Linux）的同时保留 macOS 的原生体验，项目采用 **“Rust 跨平台核心 + 分平台表现层”** 的厚核薄壳（Headless Core）架构：

- **Rust 跨平台核心**：统一承载纯领域解析、Git 与 SSH 传输执行、托管服务协议、无头仓库会话状态机、写队列、撤销栈、文件监听、语法高亮与持久化存储。
- **macOS 表现层**：保留现有原生 AppKit + SwiftUI + TextKit 1 界面，通过 UniFFI 对接 Rust 核心。
- **Windows 表现层**：采用 Tauri（Web 前端 + 同进程直连 Rust 核心），降低复杂 Diff 排版、多语言与桌面打包的长期维护成本，并自然兼容 Linux。

```mermaid
flowchart LR
    S1["Stage 1: Swift 四层解耦 (已完成)"] --> S2["Stage 2: Rust 工具链与首个 PoC (已完成)"]
    S2 --> S3["Stage 3: 跨平台进程 / 回调 / SSH 复用 (已完成)"]
    S3 --> S4["Stage 4: 仓库服务与托管客户端迁入 Rust (已完成)"]
    S4 --> S5["Stage 5: 无头引擎与运行时迁入 Rust (已完成)"]
    S5 --> S6["Stage 6: Windows 平台适配层 (已完成)"]
    S6 --> S7["Stage 7: Windows 桌面 UI (Tauri)"]
    S7 --> S8["Stage 8: CI / 打包签名 / 更新 / 官网"]
```

## 当前进度总览

> 每次完成一个阶段并合入 `main` 后，同步更新下表状态与对应 PR 编号。

| 阶段 | 里程碑 | 当前状态 | 关联 PR / 进度说明 |
|---|---|---|---|
| **Stage 1** | Swift 四层架构解耦与边界固化 | **已完成** | PR [#178](https://github.com/rakuyoMo/Spooky/pull/178)、[#179](https://github.com/rakuyoMo/Spooky/pull/179)、[#180](https://github.com/rakuyoMo/Spooky/pull/180)、[#181](https://github.com/rakuyoMo/Spooky/pull/181) 已合入 `main` |
| **Stage 2** | Rust 工具链集成与首个 UniFFI PoC | **已完成** | PR [#233](https://github.com/rakuyoMo/Spooky/pull/233)（Go / No-Go 门禁通过，10 万文件与大 Diff 性能优于 Swift 基线） |
| **Stage 3** | 跨平台进程执行、凭据回调与 SSH 复用传输层 | **已完成** | 采用 “单条系统 `ssh` 协议复用” 路线拆分为 3 个顺序 PR：PR 1（[#234](https://github.com/rakuyoMo/Spooky/pull/234)，基础能力替换与跨平台本机进程执行器）、PR 2（[#236](https://github.com/rakuyoMo/Spooky/pull/236)，跨平台回调中继与本机原生回调入口）与 PR 3（跨平台 SSH 单通道复用传输层）均已完成 |
| **Stage 4** | Git 仓库服务与托管客户端迁入 Rust | **已完成** | 10 个顺序 PR 全部合入 `main`：PR 1（[#246](https://github.com/rakuyoMo/Spooky/pull/246)）、PR 2（[#248](https://github.com/rakuyoMo/Spooky/pull/248)）、PR 3（[#250](https://github.com/rakuyoMo/Spooky/pull/250)）、PR 4（[#251](https://github.com/rakuyoMo/Spooky/pull/251)）、PR 5（[#252](https://github.com/rakuyoMo/Spooky/pull/252)）、PR 6（[#253](https://github.com/rakuyoMo/Spooky/pull/253)）、PR 7（[#254](https://github.com/rakuyoMo/Spooky/pull/254)）、PR 8（[#255](https://github.com/rakuyoMo/Spooky/pull/255)）、PR 9（[#256](https://github.com/rakuyoMo/Spooky/pull/256)）与 PR 10（[#257](https://github.com/rakuyoMo/Spooky/pull/257)，收尾验收） |
| **Stage 5** | 无头引擎与跨平台运行时迁入 Rust | **已完成** | 9 个顺序 PR 全部完成：PR 1（[#272](https://github.com/rakuyoMo/Spooky/pull/272)，SSH 主机配置、视图引用与诊断脱敏）、PR 2（[#273](https://github.com/rakuyoMo/Spooky/pull/273)，跨平台文件监听运行时）、PR 3（[#274](https://github.com/rakuyoMo/Spooky/pull/274)，跨平台语法高亮引擎与协调器）、PR 4（[#277](https://github.com/rakuyoMo/Spooky/pull/277)，应用级无头引擎容器）、PR 5（[#278](https://github.com/rakuyoMo/Spooky/pull/278)，仓库写队列、撤销栈、乐观暂存与 Diff 分块行选状态机）、PR 6（[#279](https://github.com/rakuyoMo/Spooky/pull/279)，仓库会话主干编排）、PR 7（[#280](https://github.com/rakuyoMo/Spooky/pull/280)，历史、版本比较、文件视图与引用附属子状态机）、PR 8（[#281](https://github.com/rakuyoMo/Spooky/pull/281)，分支整理、Pull Request / CI 状态机迁入 Rust、`SpookyEngine` 退役与 macOS 表现层收薄）与 PR 9（[#282](https://github.com/rakuyoMo/Spooky/pull/282)，统一跨平台文件存储、macOS 存量 `UserDefaults` 一次性平滑迁移器与 Stage 5 收尾验收） |
| **Stage 6** | Windows 平台适配层实现 | **已完成** | 6 个子轨道 PR 经集成分支并随 [#308](https://github.com/rakuyoMo/Spooky/pull/308) 合入 `main`：PR 0（[#300](https://github.com/rakuyoMo/Spooky/pull/300)，跨平台宿主机端口契约、`spooky-windows` crate 与 Windows CI）、Track A（[#301](https://github.com/rakuyoMo/Spooky/pull/301)，Windows Credential Manager 凭据存储）、Track C（[#302](https://github.com/rakuyoMo/Spooky/pull/302)，宿主机环境探测、桌面交互、外部工具与终端适配器）、Track B（[#303](https://github.com/rakuyoMo/Spooky/pull/303)，路径 / 文件系统语义收敛与 Windows 回收站原位还原）、Track E（[#304](https://github.com/rakuyoMo/Spooky/pull/304)，服务器本机位置探测、SMB / SSHFS-Win 挂载与 `WM_DEVICECHANGE` 卷监听）与 Track D（[#305](https://github.com/rakuyoMo/Spooky/pull/305)，自定义工具栏脚本运行器、`spooky-callback` `toolbar` 模式与跨模块 COM 线程隔离加固） |
| **Stage 7** | Windows 桌面前端（Tauri）建设 | 未开始 | 复用 8 语言文案与主题配色，按模块对齐核心功能 |
| **Stage 8** | Windows 测试、CI、打包签名、自动更新与官网 | 未开始 | 补齐持续交付与用户文档 |
| **扩展（可选）** | SSH 直连原生 Windows 服务器（远端主机 B） | 未开始 | 以跨平台 Rust 远端代理替代 `spooky-remote.pl`（WSL 可优先兼容） |

## 固定架构约束

以下约束贯穿整个演进周期，各阶段均须遵守：

1. **编译期单向依赖守护**：保持领域层与无头引擎层对 UI 框架、Apple 专属框架、本地化文案与隐式全局态零依赖，通过包依赖图而非口头约定守住边界。
2. **架构重构与数据迁移分离**：接口解耦阶段不顺带搬迁存量用户数据；待 Rust 统一存储格式定型后，再提供独立的一次性平滑迁移器。
3. **验证驱动与小步合入**：每个阶段拆分为可独立编译、通过自动测试并合入 `main` 的 PR，保证 macOS 现有功能与 10 万文件仓库性能基线不回退。
4. **许可证兼容**：所有新增 Rust crate 与前端依赖须与 [GPL-3.0](../LICENSE) 兼容，并按仓库既有规范随包保留许可证声明。

---

## 分阶段改动与实施步骤

### Stage 1：Swift 四层架构解耦与边界固化（已完成）

**已达成状态（`main` 基线）：**

- 在 [Package.swift](../Package.swift) 中落地 4 个单向依赖的 SwiftPM target：`SpookyDomain` ← `SpookyEngine` ← `SpookyMacAdapters` ← `Spooky`，并建立不链接 AppKit 与窗口的纯无头契约测试 `Tests/SpookyEngineTests/`。
- `SpookyDomain` 完成纯领域模型、解析器、跨平台路径与位置编解码（兼容历史 `<host>:<path>` 并避免与 Windows 盘符冲突）、纯值行排版算法及 13 类平台端口协议（`Platform/`）的抽离。
- `SpookyEngine` 建立显式应用根容器 `CoreEngine` 与仓库句柄 `RepositoryEngineHandle`，收编写队列、乐观暂存、撤销栈、按块字节指纹复用的行选区、书签树、活动归档、运行配置存储与语法协调器，彻底清除业务层全局单例、`@TaskLocal`、`UserDefaults` 直读与本地化文案耦合。
- 表现层封闭命令边界，视图不再直接构造或透传 `GitRunner`、`HostingClient` 与 `RemoteConnection`，错误与操作记录统一由 `CoreFailure`、`OperationDescriptor` 等结构化模型驱动本地化器渲染。

**当前遗留边界（供后续阶段承接）：**

- `SpookyMacAdapters` 除 macOS 端口实现外，目前仍承载着依赖 `GitRunner` / `HostingClient` 的仓库业务服务与远端传输实现（Stage 3–4 迁入 Rust）。
- `Spooky/Session/` 仍保有衔接 SwiftUI 视图层的会话编排逻辑（Stage 5 进一步收敛进 Rust 引擎，仅留薄 `@Observable` 绑定桥）。

---

### Stage 2：Rust 工具链集成与首个 UniFFI PoC（已完成）

**已达成状态与 Go / No-Go 验证结论：**

- **工具链集成**：建立 Cargo workspace（`crates/spooky-core`、`crates/spooky-ffi`、`crates/uniffi-bindgen`），由 `mise.toml` 的 `[tools]` 在 macOS 上统一管理 Rust `1.100.1`，通过 UniFFI `0.33.0` 生成原生 Swift 6 绑定与 XCFramework 接入 [Package.swift](../Package.swift)，并适配 `scripts/bundle/build-app.sh`、`scripts/bundle/bundle.sh` 及 `.github/workflows/` 的编译缓存与检查流程。
- **首个迁移闭环**：`WorkingCopyStatus`、`RepositoryDiff`（含组合 Diff 与 `DiffFileMetadata`）、`InlineDiff`、`PatchPreimage` 与快照 SHA-256 指纹已迁入 Rust，跨 FFI 采用原输入字节偏移切片与 36 字节定长平面行缓冲区降低拷贝开销，保持 `SpookyEngine` 与上层 UI 零感知。
- **Go / No-Go 实测结论（Apple M4 / macOS 27.0.1 / Xcode 27.2 / Release）**：
  - **契约等价性**：Rust 30 项（含全量 9 份 WorkingCopy 真实 Git 夹具）+ Swift 624 项 = 654 项测试全数通过。
  - **性能与内存**：10 万文件首屏 `0.254 s → 0.169–0.283 s`、内存增长 `42 MiB → 30–31 MiB`；5 万行大 Diff 解析 `18.82 ms → 8.05–9.89 ms`、行内 Diff `47.39 ms → 19.62–26.89 ms`、Preimage 扫描 `21.82 ms → 1.73–2.18 ms`、补丁重组 `0.67 ms → 1.09–1.40 ms`（大 Diff 四项合计 `88.70 ms → 30.49–40.36 ms`，内存 `21 MiB → 22 MiB`）。
  - **工程与包体**：空增量 `mise run build` 约 `4.7 s`（`cargo` `0.03 s` + `swift build` `0.51 s`）；`Spooky.app` Release 总体积 `70M → 72M`（主可执行文件 `18.61 MB → 19.46 MB`，增加约 `848 KB`），全部 Mach-O 仅含 `arm64`。收益成立，准予进入 Stage 3。

---

### Stage 3：跨平台进程执行、凭据回调与 SSH 复用传输层（已完成）

**路线确立与分段规划：**

Stage 3 已确立 **“单条系统 `ssh` 协议复用”** 路线，整体按风险边界拆分为 3 个顺序 PR 推进：

- **PR 1 / 3（已完成）：基础能力替换与跨平台本机进程执行器**
  - **基础能力跨平台化**：在 `crates/spooky-core/src/foundation/` 与 `crates/spooky-ffi/src/foundation.rs` 中以 `flate2`、`sha2`、`getrandom` 与 `tracing` 实现原始 Deflate 分片解压、增量 SHA-256、安全随机字节生成及结构化诊断总线；Swift 侧以 `RustCryptoAndRandom` 替代 `AppleCryptoAndRandom`，以 `RustDiagnostics` 经 `tracing` 桥接至 `OSLogDiagnostics`，并由 `GitRunner.nullDevicePath` 提供跨平台空设备路径。
  - **共享运行时与跨平台本机进程执行器**：在 `crates/spooky-core/src/runtime.rs` 建立共享 Tokio 多线程运行时与 `CancelToken`，在 `crates/spooky-core/src/process/` 实现原生参数传递（零 shell 展开）、环境变量隔离、字节与文件路径标准输入、双管道并发排空、Buffered / Streamed 输出与精确限流、Unix 独立会话进程组（`setsid` / `-pid` 优雅退出与强杀及继承描述符 `FD_CLOEXEC` 清理）、Windows Job Object 进程树清理与平台路径辅助；Swift 侧通过 `RustCancellationBridge`、`ProcessEnvironment` 与 `CommandExecutor` 完成本机进程执行切换。
  - **许可证与测试**：补齐新增直接 Rust 运行时依赖的许可证文本与关于页清单，新增 Rust 运行时与进程执行器测试及 Swift `LocalProcessExecutorTests`。
- **PR 2 / 3（已完成）：跨平台回调中继与本机原生回调入口**
  - `crates/spooky-core/src/callback/`：与传输层解耦的回调中继核心 `CallbackCore`（256 位一次性随机会话令牌、常时比较、防重放、120 秒超时与敏感口令提取 / 脱敏，供 PR 3 在 SSH 复用通道内直接复用）与本地回环 TCP 监听 `TcpCallbackRelay`（`127.0.0.1` 随机端口、32 并发与 8 MiB 报文上限）及跨平台参数 / 路径转义规则（含 Windows `CommandLineToArgvW` 与 Git shell 路径规范化）。
  - `crates/spooky-callback/`：轻量跨平台原生回调入口二进制 `spooky-callback`，覆盖全部 5 类回调（`credential` / `askpass` / `ssh-askpass` / `signing`［含 GPG loopback 与 `ssh-keygen`］/ `editor`），彻底移除本机回调对系统 Perl 的依赖。
  - `crates/spooky-ffi/src/callback.rs`、macOS 接入与打包签名：通过 UniFFI 导出中继与转义接口，以 `RustCallbackRelay` 与 `LocalCallbackSession` 替换本机 `CallbackRelay` 与 Perl 包装器；同步更新 `scripts/rust/build-rust.sh`、`scripts/bundle/build-app.sh` 与 `scripts/bundle/bundle.sh`，将 `spooky-callback` 打包至 `Contents/Helpers/spooky-callback` 并完成去符号表与 ad-hoc 签名校验。
  - 许可证与测试：补齐 `serde` 与 `serde_json` 许可证文本及关于页清单，补齐 5 类回调、超时、伪造 / 重放令牌与口令脱敏测试。
- **PR 3 / 3（已完成）：单条系统 `ssh` 协议复用传输层**
  - `spooky-remote.pl` `serve` v3 协议：基于 Perl 标准库 `IO::Select` 支持按 `op_id` 并发命令多路复用、带 `STDIN_ACK` 滑动窗口的流式标准输入与大文件传输（`replace` / `read-file`）、`CANCEL` 控制帧远端取消与通道内 `CALLBACK_REQ` / `CALLBACK_RESP` 双向回调帧。
  - `crates/spooky-core/src/ssh/` 与 `crates/spooky-ffi/src/ssh.rs`：实现跨平台 SSH 连接状态机、单条系统 `ssh` stdio 通道多路复用、`flate2` 流式压缩与 RTT 探测、断线重连核对、`CallbackCore` 通道内回调复用及主机并发配额控制。
  - macOS 接入与依赖收敛：保持 `~/.ssh/config` 主机别名、`StrictHostKeyChecking=yes`、`ForwardAgent=no` 与既有错误分类语义不变，接入 `RemoteConnection` 与 `RepositoryFiles`，移除 `ControlMaster`、`/usr/bin/sftp` 子进程、`-R` 反向 Unix socket 转发及 `swift-subprocess` 依赖。

**阶段验收标准：**

- Rust 传输层可在 macOS 与 Windows 上均通过本机 Git 执行、取消、凭据回调与 SSH 连接 Linux / macOS 服务器的集成测试。
- macOS 端 `SPOOKY_REMOTE_TESTS=1` 全套 10 组服务器测试持续通过。

---

### Stage 4：Git 仓库服务与托管客户端迁入 Rust（已完成）

**已达成状态（10 个顺序 PR 全部合入）：**

- **PR 1（[#246](https://github.com/rakuyoMo/Spooky/pull/246)）**：Rust Git 执行层、仓库文件读写与配置读写（含 Windows CI）
- **PR 2（[#248](https://github.com/rakuyoMo/Spooky/pull/248)）**：历史、提交图、文件视图、版本导出与签名校验
- **PR 3（[#250](https://github.com/rakuyoMo/Spooky/pull/250)）**：引用、分支、标签、远端与工作树
- **PR 4（[#251](https://github.com/rakuyoMo/Spooky/pull/251)）**：工作区操作、冲突与提交
- **PR 5（[#252](https://github.com/rakuyoMo/Spooky/pull/252)）**：储藏、同步与 Git SVN
- **PR 6（[#253](https://github.com/rakuyoMo/Spooky/pull/253)）**：改写历史与撤销
- **PR 7（[#254](https://github.com/rakuyoMo/Spooky/pull/254)）**：子模块与 Git LFS
- **PR 8（[#255](https://github.com/rakuyoMo/Spooky/pull/255)）**：主机级操作、仓库识别与外部工具文件
- **PR 9（[#256](https://github.com/rakuyoMo/Spooky/pull/256)）**：HTTP 传输、托管客户端核心与账号认证
- **PR 10（[#257](https://github.com/rakuyoMo/Spooky/pull/257)）**：Pull Request / Merge Request、CI 检查与日志，Stage 4 收尾验收

**PR 1 性能基线（迁移前）：**

| 指标 | 迁移前基线 |
|---|---|
| 本机 10 万文件首屏 | `0.240 s` |
| 本机 10 万文件 6 万条历史 | `8.560 s` |
| 本机 10 万文件内存增量 | `39 MiB` |
| 大 Diff 解析 | `6.85 ms` |
| 按行补丁 | `0.46 ms` |
| 行内比较 | `16.46 ms` |
| 前像提取 | `1.53 ms` |
| 四项合计 | `25.30 ms` |
| 大 Diff 内存增量 | `19 MiB` |

**PR 1 Release 实测（迁移后）：**

本轮测量环境为 Apple M5、macOS 27.3、Xcode 27.3（27C47）。迁移前基线的原始记录没有提供硬件与系统版本，以下数据不据此假定两次测量处于相同环境。首次构建后的首轮本机测量为首屏 `0.445866167 s`、历史 `9.359722792 s`；后续三轮安静运行的结果如下，首轮单独保留以识别启动与文件系统缓存方差。

| 指标 | 迁移前 | 安静运行结果（3 轮） | 中位数 | 对比 |
|---|---:|---:|---:|---:|
| 本机 10 万文件首屏 | `0.239547 s` | `0.127120–0.197688 s` | `0.192183 s` | `−19.77%` |
| 本机 10 万文件 6 万条历史 | `8.559683 s` | `8.551494–8.602169 s` | `8.587150 s` | `+0.32%` |
| 本机 10 万文件内存增量 | `39 MiB` | `37–38 MiB` | `37 MiB` | `−2 MiB` |
| 大 Diff 四项合计 | `25.295 ms` | `24.705–25.699 ms` | `25.205 ms` | `−0.36%` |
| 大 Diff 内存增量 | `19 MiB` | `19–20 MiB` | `19 MiB` | `持平` |

大 Diff 安静运行的四项中位数为：解析 `6.822 ms`、按行补丁 `0.449 ms`、行内比较 `16.390 ms`、前像提取 `1.544 ms`。首次构建后的首轮结果为 `6.772 / 0.438 / 17.537 / 1.688 ms`，四项合计 `26.435 ms`；它没有在后续安静运行中复现。

服务器大仓库首次 Release 实测首屏为 `0.560093 s`，测试通过；这是本次迁移后新增的远端参考值，迁移前没有可比的服务器性能记录。

三轮安静本机结果显示首屏中位数低于迁移前基线，历史加载与大 Diff 合计均在 `1%` 以内，内存增量不高于基线。首轮较慢结果作为单独样本保留，后续三轮用于汇总。

**PR 2 Release 实测（同机 A / B 对照）：**

本轮同机测量环境为 Apple M4、macOS 27.0.1、Xcode 27.2，以 PR 1（`main`）与 PR 2 的 Release 构建做同机对照：

| 指标 | PR 1（`main`） | PR 2 | 对比 |
|---|---:|---:|---:|
| 本机 10 万文件 + 6 万条历史内存增量中位数 | `38 MiB` | `30 MiB` | `−8 MiB` / `−21.1%` |
| 大 Diff 内存增量 | `19 MiB` | `19 MiB` | `持平` |
| 本机 10 万文件 6 万条历史耗时（含跨 FFI 解码与转换） | 中位数 `10.176 s`（`10.172–10.326 s`） | 安静运行 `10.294–11.191 s` | 噪声水平以内 |

说明：未改动的 10 万文件首屏与大 Diff 吞吐在同批连续运行中亦受机身热节流影响呈现同幅波动，纯解析与跨 FFI 开销已通过 80 字节定长描述符表与页内身份字符串复用压至噪声水平以下。

**PR 3 Release 实测（同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1、Xcode 27.2 上进行。基线为 `main`（`36c60732`），两组各跑 3 轮，首轮在 Release 构建结束后执行，后两轮复用构建。表中列出中位数与测量范围。

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.270 s`（`0.168–0.514 s`） | `0.336 s`（`0.168–0.342 s`） |
| 本机 6 万条历史 | `14.223 s`（`10.817–14.365 s`） | `10.722 s`（`10.325–13.986 s`） |
| 持有全部历史后的内存增量 | `34 MiB`（`31–34 MiB`） | `31 MiB`（`6–32 MiB`） |
| 大 Diff 四项合计 | `68.48 ms`（`41.72–267.49 ms`） | `30.91 ms`（`29.96–47.16 ms`） |
| 大 Diff 内存增量 | `20 MiB`（`19–21 MiB`） | `19 MiB`（`19–20 MiB`） |

本机大仓库与大 Diff 用例每轮通过，服务器性能用例未启用。首屏测量包含 Git 版本校验、工作区定位与状态读取。复用 Release 构建按 A / B / B / A 顺序再跑时，迁移前首屏为 `0.619 / 0.411 s`，迁移后为 `0.463 / 0.145 s`，首轮对照的中位数升高未复现。

同机另用 7,001 条引用复测最终的引用读取链路。按 A / B / B / A 顺序运行，每次预热 2 轮后采集 10 个样本，每组共 20 个样本。每轮依次读取快照、查询上游计数、在主线程读取整理状态和基准分支，再查询父分支计数。表中列出中位数与测量范围。

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 引用快照 | `226.638 ms`（`200.710–303.252 ms`） | `234.994 ms`（`194.100–369.442 ms`） |
| 上游双向计数 | `60.541 ms`（`55.256–73.259 ms`） | `8.040 ms`（`6.800–14.105 ms`） |
| 主线程读取整理状态 | `1.622 ms`（`1.414–2.074 ms`） | `1.520 µs`（`0.875–2.125 µs`） |
| 主线程读取基准分支 | `0.513 ms`（`0.441–0.636 ms`） | `0.250 µs`（`0.125–0.292 µs`） |
| 父分支双向计数 | `49.105 ms`（`43.148–56.851 ms`） | `9.015 ms`（`7.181–23.141 ms`） |
| 完整链路总耗时 | `338.340 ms`（`300.969–434.929 ms`） | `251.667 ms`（`208.406–406.692 ms`） |

完整链路中位数下降 25.6%。快照单项在完整链路中升高 3.7%。反序按 B / A / A / B 单独交替测量快照与对应的 3 条 Git 命令时，每组采集 14 个样本，快照中位数从 `230.776 ms` 降至 `220.573 ms`（−4.4%），Git 命令中位数从 `216.444 ms` 升至 `222.305 ms`。引用集中指向 2 个对象，1,500 个能匹配的上游都指向同一条引用。双向计数结果反映大量引用在共享对象和缓存命中时的开销。

**PR 4 Release 实测（[#277](https://github.com/rakuyoMo/Spooky/pull/277)，同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1、Xcode 27.2 上进行。基线为 `main`（`976c14aa`），两组各跑 3 轮，首轮在 Release 构建结束后执行，后两轮复用构建。表中列出中位数与测量范围。

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.292 s`（`0.263–0.364 s`） | `0.248 s`（`0.244–0.348 s`） |
| 本机 6 万条历史 | `10.923 s`（`10.914–11.474 s`） | `10.822 s`（`10.786–11.615 s`） |
| 持有全部历史后的内存增量 | `30 MiB`（`30–30 MiB`） | `30 MiB`（`30–30 MiB`） |
| 大 Diff 四项合计 | `39.56 ms`（`37.32–40.07 ms`） | `37.59 ms`（`37.32–42.74 ms`） |
| 大 Diff 内存增量 | `19 MiB`（`19–19 MiB`） | `20 MiB`（`19–20 MiB`） |

本机大仓库与大 Diff 用例每轮通过，服务器性能用例未启用。首屏、历史加载与大 Diff 四项合计中位数均优于或持平迁移前基线，持有全部历史后的内存增量持平 `30 MiB`，大 Diff 内存增量中位数在 `19–20 MiB` 波动。

**PR 5 Release 实测（[#252](https://github.com/rakuyoMo/Spooky/pull/252)，同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1、Xcode 27.2（27B52）上进行。基线为 `main`（`bb77ae20`），两组各跑 3 轮。表中列出中位数与测量范围。

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.296 s`（`0.218–0.361 s`） | `0.370 s`（`0.343–0.372 s`） |
| 本机 6 万条历史 | `11.423 s`（`11.172–11.640 s`） | `11.252 s`（`11.250–11.278 s`） |
| 持有全部历史后的内存增量 | `30 MiB`（`−19–30 MiB`） | `30 MiB`（`30–30 MiB`） |
| 大 Diff 四项合计 | `38.32 ms`（`36.38–38.57 ms`） | `39.34 ms`（`36.70–40.36 ms`） |
| 大 Diff 内存增量 | `20 MiB`（`19–20 MiB`） | `20 MiB`（`19–20 MiB`） |

本机大仓库与大 Diff 用例每轮通过，服务器大仓库性能用例未启用。整体表现与基线持平，本机 6 万条历史略有提升（−1.5%）。

**PR 6 Release 实测（[#253](https://github.com/rakuyoMo/Spooky/pull/253)，同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1、Xcode 27.2（27B52）上进行。基线为 `main`（`930598e0`），标准 `PerformanceTests` 两组各跑 3 轮，改写历史与撤销核心热路径按 A / B / B / A 交替各采集 10 个样本。表中列出中位数与测量范围。

标准 `PerformanceTests`：

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.175 s`（`0.155–0.326 s`） | `0.313 s`（`0.170–0.332 s`） |
| 本机 6 万条历史 | `10.793 s`（`10.648–11.707 s`） | `11.106 s`（`11.098–11.762 s`） |
| 持有全部历史后的内存增量 | `30 MiB` | `30 MiB` |
| 大 Diff 四项合计 | `38.16 ms`（`35.53–39.23 ms`） | `36.87 ms`（`35.34–37.37 ms`） |
| 大 Diff 内存增量 | `20 MiB`（`19–20 MiB`） | `20 MiB`（`19–20 MiB`） |

改写历史与撤销核心热路径：

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| `autosquashCommitCount`（1,000 提交 × 100 次） | `97.43 ms`（`95.34–101.07 ms`） | `24.25 ms`（`22.98–25.77 ms`） | `−75.1%` |
| `RepositoryUndo.capture` | `58.76 ms`（`53.59–64.09 ms`） | `48.87 ms`（`43.61–53.29 ms`） | `−16.8%` |
| `RepositoryUndo.restore` | `96.01 ms`（`80.24–145.99 ms`） | `70.32 ms`（`68.02–79.00 ms`） | `−26.8%` |
| `RepositoryUndo.restore(..., stashing:)` | `221.42 ms`（`203.48–281.91 ms`） | `164.86 ms`（`150.36–171.51 ms`） | `−25.5%` |
| `RepositoryRewrite.plan` | `54.45 ms`（`49.89–58.82 ms`） | `41.13 ms`（`39.40–44.86 ms`） | `−24.5%` |
| `RepositoryRewrite.rebasePreview` | `38.72 ms`（`34.69–42.57 ms`） | `28.93 ms`（`27.92–31.84 ms`） | `−25.3%` |

本机大仓库与大 Diff 用例每轮通过，服务器大仓库性能用例未启用。改写历史与撤销全部 6 项核心热路径耗时均显著低于基线（`−16.8%` 至 `−75.1%`），持有全部历史后内存增量与大 Diff 内存增量均与基线持平。

**PR 7 Release 实测（[#254](https://github.com/rakuyoMo/Spooky/pull/254)，同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1、Xcode 27.2（27B52）上进行。基线为 `main`（`69b1a13a`），标准 `PerformanceTests` 两组各 3 轮交叉运行，子模块与 Git LFS 核心热路径按 A / B / B / A 交替每组采集 12 个样本。表中列出中位数与测量范围。

标准 `PerformanceTests`：

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.257 s`（`0.239–0.320 s`） | `0.288 s`（`0.255–0.315 s`） |
| 本机 6 万条历史 | `11.174 s`（`10.663–11.911 s`） | `11.491 s`（`10.529–15.648 s`） |
| 持有全部历史后的内存增量 | `30 MiB`（`12–31 MiB`） | `30 MiB`（`14–31 MiB`） |
| 大 Diff 四项合计 | `37.78 ms`（`36.07–44.89 ms`） | `40.88 ms`（`36.69–56.86 ms`） |
| 大 Diff 内存增量 | `20 MiB` | `20 MiB`（`20–21 MiB`） |

子模块与 Git LFS 核心热路径：

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| `RepositorySubmodules.list()`（5 个子模块含相对地址） | `114.74 ms`（`107.42–135.28 ms`） | `103.29 ms`（`98.27–109.19 ms`） | `−10.0%` |
| `RepositorySubmodules.summary(of:)`（`updated` + 改动 + 领先 / 落后） | `18.50 ms`（`17.54–20.06 ms`） | `9.36 ms`（`8.88–9.81 ms`） | `−49.4%` |
| `RepositorySubmodules.revisions(of:)`（50 分支 + 50 附注标签） | `15.62 ms`（`15.38–16.65 ms`） | `15.53 ms`（`14.88–16.19 ms`） | `−0.6%` |
| `SubmoduleUndo`（`removalRecord` + `delete` + `undoDelete`） | `250.20 ms`（`230.45–268.57 ms`） | `248.22 ms`（`235.20–326.19 ms`） | `−0.8%` |
| `LFSPointer.parse` × 200 | `0.74 ms` | `0.19 ms` | `−74.6%` |
| `DiffFile.isLFSPointerDiff` × 100（5 万行单块 Diff） | `34.05 ms` | `0.0002 ms` | `−100.0%` |
| `RepositoryLFS.status()` | `26.10 ms`（`23.94–32.67 ms`） | `26.38 ms`（`24.30–29.88 ms`） | `+1.1%`（进程启动噪声内） |

说明：`LFSPointer.parse` × 200 与 `DiffFile.isLFSPointerDiff` × 100 两项合并实测从 `34.82 ms`（`31.16–37.19 ms`）降至 `0.19 ms`（`0.19–0.20 ms`），降幅 `−99.5%`。本机大仓库与大 Diff 用例每轮通过，持有全部历史后内存增量与大 Diff 内存增量均与基线持平；子模块列表与摘要耗时分别下降 `10.0%` 与 `49.4%`，纯指针解析与单块 Diff 识别耗时下降 `74.6%–100.0%`。

**PR 8 Release 实测（[#255](https://github.com/rakuyoMo/Spooky/pull/255)，同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1、Xcode 27.2（27B52）上进行。基线为 `main`（`2e2e66cc`），标准 `PerformanceTests` 两组各 3 轮交叉运行，主机级操作、仓库识别与外部工具文件核心热路径按 A / B / B / A 交替对照。表中列出中位数与测量范围。

标准 `PerformanceTests`：

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.322 s`（`0.219–0.337 s`） | `0.287 s`（`0.282–0.363 s`） |
| 本机 6 万条历史 | `11.225 s`（`10.965–11.341 s`） | `11.088 s`（`11.044–11.225 s`） |
| 持有全部历史后的内存增量 | `30 MiB` | `30 MiB` |
| 大 Diff 四项合计 | `36.53 ms`（`36.30–42.28 ms`） | `38.67 ms`（`37.73–40.64 ms`） |
| 大 Diff 内存增量 | `19 MiB` | `20 MiB` |

核心热路径（A / B / B / A 对照）：

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| `HostDirectories.list`（100 子目录 × 20 次） | `115.32 ms` | `36.42 ms` | `−68.4%` |
| `HostDirectories.list` 复测（20 子目录 × 20 次） | `90.60–92.04 ms` | `12.54–12.82 ms` | `−86.1%` |
| `HostDirectories.status`（4 类路径 × 25 次，共 100 次） | `420.61 ms` | `24.59 ms` | `−94.2%` |
| `RepositoryScan.repositories`（30 个仓库 × 5 次） | `95.21 ms` | `4.54 ms` | `−95.2%` |
| `RepositoryFileCache.store` + `removeAll`（100 文件 × 10 次） | `290.39 ms` | `261.44 ms` | `−10.0%` |
| `ExternalToolFiles.prepareMerge`（× 20 次） | `21.77–22.31 ms` | `18.68–18.79 ms` | `−15.0%` |
| `ExternalToolFiles.directories`（× 20 次） | `788.70–790.89 ms` | `757.90–762.65 ms` | `−3.6%` |
| `GitRunner.openLocalRepository()`（× 20 次，冷机 / 稳态） | `174.20 ms` / `249.73–251.15 ms` | `172.54 ms` / `251.38–255.51 ms` | 持平 |
| `GitRunner.repositorySummary()`（× 20 次，冷机 / 稳态） | `291.00 ms` / `365.18–371.19 ms` | `301.50 ms` / `366.64–373.17 ms` | 持平 |

说明：标准 `PerformanceTests` 中 10 万文件首屏中位数下降 `10.9%`、6 万条历史中位数下降 `1.2%`、持有全部历史后内存增量持平 `30 MiB`、大 Diff 四项合计与内存增量位于噪声范围内。移除 `/usr/bin/perl` 与 BSD `find` 进程启动后，本机目录浏览、路径检查与仓库扫描耗时下降 `68.4%–95.2%`；会话缓存、外部工具目录对比与合并准备耗时下降 `3.6%–15.0%`；以真实 `git` 子进程为主导的 `openLocalRepository()` 与 `repositorySummary()` 耗时与基线持平。

**PR 9 Release 实测（[#256](https://github.com/rakuyoMo/Spooky/pull/256)，同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1（26A434）、Xcode 27.2（27B52）上以 Release 构建进行，基线为 `main`（`508449f4`）。标准 `PerformanceTests` 两组交替各跑 3 轮；托管客户端核心热路径按 A / B1 / B2 / B2 / B1 / A 交替共跑 10 轮，其中 A 为 `main` Swift `HostingClient` + `URLSession`，B1 为迁移后 Rust `HostingClient` + macOS `URLSessionHTTPTransport`，B2 为迁移后 Rust `HostingClient` + Rust 原生 `ReqwestHttpTransport`（已绕过本机回环代理查询并启用 `tcp_nodelay` 与响应体零拷贝转换）。表中列出中位数与测量范围。

标准 `PerformanceTests`：

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.316 s`（`0.152–0.379 s`） | `0.271 s`（`0.177–0.365 s`） |
| 本机 6 万条历史 | `11.240 s`（`11.193–11.297 s`） | `11.704 s`（`11.166–11.805 s`） |
| 持有全部历史后的内存增量 | `30 MiB`（`30–30 MiB`） | `30 MiB`（`30–30 MiB`） |
| 大 Diff 四项合计 | `39.89 ms`（`39.16–45.32 ms`） | `40.15 ms`（`36.84–42.44 ms`） |
| 大 Diff 内存增量 | `20 MiB`（`19–20 MiB`） | `19 MiB`（`19–20 MiB`） |

托管客户端核心热路径（单位 `ms`）：

| 指标 | A（`main`） | B1（macOS `URLSessionHTTPTransport`） | B2（Rust `ReqwestHttpTransport`） |
|---|---:|---:|---:|
| `owners()`（GitLab 100 命名空间 × 100） | `36.753`（`33.432–48.795`） | `32.024`（`26.648–45.883`，`−12.9%`） | `17.090`（`14.051–24.235`，`−53.5%`） |
| `openIssues(in:)`（GitHub 100 条含 30 PR × 200，`URLProtocol`） | `44.383`（`41.656–57.274`） | `33.833`（`32.892–46.116`，`−23.8%`） | `—` |
| `openIssues(in:)`（GitLab 100 条 × 100，回环 TCP） | `30.093`（`26.165–44.429`） | `28.918`（`25.413–39.529`，`−3.9%`） | `13.498`（`10.272–16.038`，`−55.1%`） |
| `members(of:)`（5 页 × 100 = 500 用户 × 40） | `91.834`（`86.286–120.076`） | `83.369`（`74.163–128.850`，`−9.2%`） | `48.165`（`41.522–66.646`，`−47.6%`） |
| `currentUser()` + 422 嵌套 JSON + 429 限流（× 100 组 = 300 请求） | `53.428`（`48.417–75.300`） | `64.982`（`56.905–86.354`，`+21.6%`） | `14.579`（`9.541–25.033`，`−72.7%`） |

说明：标准 `PerformanceTests` 内存增量持平或略低（`30 MiB` / `19 MiB`），首屏与大 Diff 位于噪声范围内。托管核心热路径上，Rust 原生 `ReqwestHttpTransport` 在全部 4 项回环路径较基线下降 `47.6%–72.7%`；macOS 注入 `URLSessionHTTPTransport` 在 `owners()`、`openIssues(in:)`、`members(of:)` 等多条目 JSON 解码路径下降 `3.9%–23.8%`，仅在 30 字节级极短正文空载往返存在约 `38 µs/req` 的跨 FFI 回调边界开销。

**PR 10 Release 实测（[#257](https://github.com/rakuyoMo/Spooky/pull/257)，同机 A / B 对照）**

测量在 Apple M4、macOS 27.0.1（`26A434`）、Xcode 27.2（`27B52`）上以 Release 构建进行，基线为 `main`（`bb57c0a6`）。标准 `PerformanceTests` 两组按 `A / B / B / A / A / B` 交替各跑 3 轮，PR 10 核心热路径按 `A / B / B / A` 交替各采集 10 个样本。表中列出中位数与测量范围。

标准 `PerformanceTests`：

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.355 s`（`0.262–0.367 s`） | `0.380 s`（`0.185–0.391 s`） |
| 本机 6 万条历史 | `11.802 s`（`10.925–12.557 s`） | `11.490 s`（`10.946–11.955 s`，`−2.6%`） |
| 持有全部历史后的内存增量 | `30 MiB`（`30–30 MiB`） | `30 MiB`（`30–31 MiB`，持平，低于 PR 1 基线 `39 MiB`） |
| 大 Diff 四项合计 | `40.07 ms`（`36.36–46.21 ms`） | `36.97 ms`（`36.75–39.68 ms`，`−7.7%`） |
| 大 Diff 内存增量 | `19 MiB`（`19–19 MiB`） | `19 MiB`（`19–20 MiB`，持平 PR 1 基线 `19 MiB`） |

PR 10 核心热路径（中位数与范围，单位 `ms`）：

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| `PullRequestCheckLog(.github)`（5,000 行 × 10） | `449.792`（`418.434–564.026`） | `20.210`（`17.437–23.368`） | `−95.5%` |
| `PullRequestCheckLog(.gitlab)`（5,000 行 × 10） | `3445.456`（`3053.338–4677.143`） | `14.859`（`13.058–18.752`） | `−99.6%` |
| `HostingClient.pullRequests(in:)`（GitHub 50 PRs × 50，`HostingStub`） | `67.409`（`62.844–99.902`） | `49.017`（`43.436–65.346`） | `−27.3%` |
| `HostingClient.pullRequests(in:)`（GitLab 50 MRs 含标签详情 × 50，`HostingStub`） | `80.308`（`74.299–108.342`） | `50.069`（`43.922–63.055`） | `−37.7%` |
| `HostingClient.pullRequests(in:)`（GitLab 50 MRs × 50，回环 TCP） | `88.765`（`81.512–115.252`） | macOS `URLSessionHTTPTransport` `61.407`（`52.208–90.240`）/ Rust `ReqwestHttpTransport` `47.754`（`41.196–63.626`） | `−30.8%` / `−46.2%` |
| `HostingClient.checks(for:)`（GitHub 50 runs + 10 statuses × 50，`HostingStub`） | `22.330`（`20.046–27.910`） | `19.654`（`16.860–31.381`） | `−12.0%` |
| `RepositoryPullRequests`（`hasCommit` + `comparisonBase` × 20） | `745.967`（`670.973–906.753`） | `734.353`（`644.908–955.724`） | `−1.6%` |

**主要改动：**

- **仓库服务迁移**：按领域分批迁移工作区操作、历史查询与提交图、文件视图（文件历史 / Blame / 原文）、引用 / 分支 / 标签 / 远端管理、Sync（Fetch / Pull / Push / Merge / Rebase）、Rewrite、Undo 快照与反向操作、Stash、Submodules、Worktrees、LFS、配置读写、外部工具文件准备与主机级操作（新建 / 克隆 / 扫描 / 目录浏览）。
- **清零残留的 POSIX 外部命令假设**：
  - 将交互式变基（`Rewrite`）依赖的内联 POSIX `awk` / `printf` 编辑器改为调用跨平台原生回调入口或 Rust 子命令。
  - 将 `RevisionExport` 对 `/usr/bin/tar` 的依赖改为纯 Rust `tar` 归档解包（ZIP 归档继续直接流式输出 `git archive --format=zip`）。
  - 将本机目录浏览与仓库扫描摆脱 `/usr/bin/perl` 与 BSD `find`，改为 Rust 原生文件系统遍历；将签名校验摆脱本机临时 Perl 包装器。
  - 将 `HistoryQuery` 的正则校验从 Darwin `regcomp` 改为零外部依赖的纯 Rust POSIX BRE / ERE 校验器。
- **托管服务客户端迁移**：将 GitHub / GitLab `HostingClient`、OAuth Device Flow、GitLab 密码换 Token、Pull Request / Merge Request 列表 / 详情 / 新建 / 更新 / 关闭、评论与回复、标签、合并选项与合并、CI/CD 检查与作业步骤、日志拉取与 `PullRequestCheckLog` 清洗以及 `RepositoryPullRequests` 迁入 Rust（基于 `reqwest` / `rustls`，保留内存会话、不落盘缓存与不携带令牌跟随跳转的安全约束）。

**阶段验收结论：**

- `SpookyMacAdapters` 仅保留 macOS 平台端口适配（以及按路线图归属 Stage 5 的 `Remote/SSHConfigFile.swift` 与 `HighlightRuntime.swift` / `HighlightJS/`），Swift 侧零 Git 参数拼装、零 Git 输出解析、零托管 HTTP 协议与 JSON 解码。
- 全量 Rust（468 项）、Swift（475 项）、`SPOOKY_SVN_TESTS=1`（9 项）、`SPOOKY_REMOTE_TESTS=1`（10 组服务器套件）、`SPOOKY_GITHUB_TESTS=1`、开发版 App 实测及 Release 性能基准全部通过，准予进入 Stage 5。

---

### Stage 5：无头引擎与跨平台运行时迁入 Rust（已完成）

**目标**：将全部无头应用状态机与跨平台后台运行时迁入 Rust，使 macOS 与未来 Windows 共享同一份完整的业务引擎。

**主要改动：**

- **引擎状态机迁移**：将 `SpookyEngine` 全部模块（`CoreEngine`、`RepositoryEngineHandle`、写队列、乐观暂存、撤销栈、Diff 分块行选、书签树、Activity 归档与基准、自动获取、托管账号与凭据匹配、分支整理、PR 状态缓存、主题与工具栏按钮存储）以及 `Spooky/Session/` 中的跨平台会话编排逻辑统一迁入 Rust。
- **引擎与会话之外的跨平台规则**：下列逻辑不在 `SpookyEngine` 与 `Spooky/Session/` 中，同样迁入 Rust：
  - SSH 主机配置：`SpookyDomain` 中 `~/.ssh/config` 的解析与按行编辑（`SSHConfigFile`、`SSHConfigLine`、`SSHHostAlias`）、`SpookyMacAdapters` 中这份文件的读写，以及 SSH Hosts 设置页的重新读取与写入前核对（`SSHHostsModel`）。
  - 诊断报告与崩溃报告离开本机前的脱敏（`DiagnosticRedactor`）。
  - 后退 / 前进、窗口恢复与 `spooky://` 链接共用的视图引用及其字符串编码（`ViewReference`）。
- **跨平台运行时替换**：
  - 文件监听使用 Rust `notify`（统一 macOS FSEvents、Windows `ReadDirectoryChangesW` 与 Linux `inotify`）。
  - 语法高亮使用纯 Rust `syntect` + `two-face` 与 `SyntaxHighlightCoordinator` 替代 Apple `JavaScriptCore` + highlight.js，保留主题颜色键 `SyntaxStyle` 兼容。
- **统一跨平台存储与 macOS 平滑迁移**：
  - 确立跨平台用户数据与配置目录布局（macOS `~/Library/Application Support/Spooky/`、Windows `%APPDATA%\Spooky\`、Linux `$XDG_CONFIG_HOME/spooky/`）。
  - 为 macOS 存量 `UserDefaults` 中的书签、身份档案、托管账号、PR 关联、服务器本机位置与自定义工具栏按钮编写独立的一次性迁移器，迁移前保留兜底可读性。
- **macOS 表现层收薄**：`Spooky` 仅保留 `@MainActor @Observable` 绑定桥（订阅 Rust 增量事件流与按需读取大对象句柄）、AppKit / SwiftUI / TextKit 1 视图及本地化渲染。

**分段规划与当前进展（9 个顺序 PR）：**

- **PR 1 / 9（[#272](https://github.com/rakuyoMo/Spooky/pull/272)，已完成）：SSH 主机配置、视图引用与诊断脱敏** — 先行迁入引擎与会话之外的三项跨平台纯规则：`crates/spooky-core/src/ssh/config_file.rs`（`~/.ssh/config` 解析与按行无损编辑、跟随符号链接的同目录临时文件原子替换、`0700` / `0600` 权限语义及 `SshHostsState` 写入前重读核对）、`crates/spooky-core/src/navigation/`（`ViewReference`、`NavigationHistory` 与 `SpookyUrl` 统一编解码，兼容 `<host>:<path>` 与 Windows 盘符路径，`Spooky` 与 `SpookyCLI` 共用薄桥接并返回结构化错误）及 `crates/spooky-core/src/foundation/redactor.rs`（`DiagnosticRedactor` 跨平台脱敏，覆盖 URL 口令、`gh[pousr]_*` / `glpat-*` 令牌、邮箱、IPv4、显式 `home`、macOS / Linux / Windows 用户目录与词边界用户名，核心层零隐式环境读取），彻底移除 `SpookyMacAdapters/Remote/SSHConfigFile.swift` 与 `SpookyDomain/Remote/SSHConfigLine.swift`。
- **PR 2 / 9（[#273](https://github.com/rakuyoMo/Spooky/pull/273)，已完成）：跨平台文件监听运行时（Rust `notify`）** — 引入 `GPL-3.0` 兼容的 `notify 8.2.2`（`CC0-1.0`）在 `crates/spooky-core/src/watcher/` 统一封装 macOS FSEvents、Windows `ReadDirectoryChangesW` 与 Linux `inotify`，递归覆盖工作区、运行期新建子目录及链接工作树的外部 `.git` / `commondir`（自动祖先折叠），实现纯读取事件过滤、250 ms 零分配相对纳秒滑动防抖、双层同步停止门禁（非 macOS 显式 `unwatch` 及 Windows 通道栅栏确保同步释放目录句柄、严格零迟到回调）与仅失败时上报 `Private` 路径的结构化中文错误诊断；经 UniFFI 导出 `FfiFileWatcher` 并在 `SpookyServices` 实现 `RustFileWatcher: FileWatcherPort`，彻底移除 `SpookyMacAdapters` 的 `FSEventsFileWatcher` / `RepositoryFileMonitor` 及 `CoreServices` 直调，保持 `DeveloperPreferences.autoReloadKey` 语义不变并补齐 `crates/licenses/notify-LICENSE.txt`、关于窗口（`AboutDocument`）与双语 README 清单。
- **PR 3 / 9（[#274](https://github.com/rakuyoMo/Spooky/pull/274)，已完成）：跨平台语法高亮引擎与协调器** — 引入与 `GPL-3.0` 兼容的 `syntect 5.3.0`（`MIT`，纯 Rust `fancy-regex 0.16.2` 后端）与 `two-face 0.5.3`（`MIT / Apache-2.0`，221 套扩展语法定义）落地 `crates/spooky-core/src/syntax/`，支持大小写无关语言名 / 别名 / 文件名 / 扩展名查找、`#!` 解释器行与 8 KiB 前缀多特征词法自动探测（`.h` C++ / Objective-C 判别、`20,000` 字符上限及严格 JSON 回退）、33 种 `SyntaxStyle` 作用域映射、512 行细粒度无锁工作窃取并行推测着色（64 行状态检查点收敛保证与单线程顺序解析逐 UTF-16 码元一致，保留 CRLF 末尾 CR）、紧凑 Little-Endian 平面缓冲区跨 FFI 导出，以及按快照指纹与规范语言做有界 LRU 去重、按视图作用域代际与 `FfiCancelToken` 实现非阻塞抢占取消的 `SyntaxHighlightCoordinator`；Swift 侧在 `SpookyDomain` 提供同名薄桥接与 `SyntaxStyle`，彻底移除 `SpookyMacAdapters` 的 `HighlightRuntime`、`HighlightSyntaxEngine`、`HighlightJS/` 与 `SpookyDomain` 的 `SyntaxEnginePort` / `HighlightMarkup` 及 `SpookyEngine/Syntax/`，并补齐 `crates/licenses/` 许可证文本（含 `two-face` 70 份上游语法声明）、关于窗口（`AboutDocument`）与双语 README 清单。
- **PR 4 / 9（[#277](https://github.com/rakuyoMo/Spooky/pull/277)，已完成）：应用级无头引擎容器** — 在 `crates/spooky-core/src/engine/` 与 `crates/spooky-ffi/src/engine/` 建立应用级无头核心容器 `CoreEngine`（`FfiCoreEngine`）与无锁重入增量事件总线 `EngineEventBus`（`FfiEngineEvent`），经 UniFFI 回调端口桥接 `PersistencePort`（`PersistencePortBridge`）与 `SecretStorePort`（`SecretStorePortBridge`），遵守架构重构与数据迁移分离原则，保持 macOS 既有 `UserDefaults` 键名、钥匙串服务名与 `Application Support` 磁盘文件格式不变；统一迁入 `EngineSettingsStore`、`BookmarkEngine` / `BookmarkWorktreesEngine`、`UserProfilesEngine`（在 `Spooky` 建立薄 `@Observable` 桥接 `UserProfilesStore`，彻底清除视图与快捷操作中的 `@AppStorage(UserProfiles.key)` 与 `UserDefaults` 直读）、`ThemeEngine`（保留本地预设表使 `TextTheme.current(dark:)` 零跨 FFI 开销并兼容旧版 `LegacyBuiltinThemes` 退役与 `modified` 色内存补齐）、`CustomToolbarButtonEngine`、`ActivityArchive` / `ActivityBaselineArchive` / `ActivityEngine`、`HostingAccountsEngine` / `HostingAccountAuthService`（同账号并发 OAuth 续期串行化、迟到写回隔离与旧版纯文本令牌兼容）、`AccountGitCredentialsEngine`（作用域同步与 `erase` 令牌拒绝内存标记降级）、`PullRequestAssociations` / `PullRequestServices`、`BranchArchivingEngine`、`RemoteFetchTimesEngine` 与 `HostAliasRecordsEngine`（含 Windows 盘符隔离），并补齐对应 Rust 核心与 `SpookyEngineTests` 无头契约测试。
- **PR 5 / 9（[#278](https://github.com/rakuyoMo/Spooky/pull/278)，已完成）：仓库写队列、撤销栈、乐观暂存与 Diff 分块行选状态机** — 在 `crates/spooky-core/src/engine/`、`crates/spooky-ffi/src/engine/` 与 `SpookyEngine` 落地仓库级核心状态机与桥接：`OperationDescriptor` 零 JSON 结构化描述符与 `RepositoryEngineHandle` / `RepositoryEventBus` 单窗口仓库句柄及惰性挂载无锁增量事件流、`WriteQueueEngine`（支持紧凑整数槽位纯寄存器标量 FFI 快路径、双刷新闸门后前置 `can…` 复核跳过与撤回、检出储藏 `AskingUser` 轮次挂起询问、自动获取让路、失败与断线级联取消及多窗口关闭隔离）、`RepositoryUndoEngine` / `UndoHistoryRegistry` / `UndoSteps`（四类撤销策略、进行中操作阻塞与合并 / 反转冲突停顿豁免、`TrashLog` / `PushLog` 可撤销性确认与回调标识回收，并经 `SpookyMacAdapters/Undo/UndoEngineBridge` 衔接快照结算与反向操作确认）、`WorkingCopyStagingEngine`（两段式乐观暂存、`Waiting` / `Running` 顺序合并、本会话暂存收尾窗口保持其余行可点与未刷新覆盖保留）及 `DiffSelectionEngine` / `DiffLineSelectionModel`（按完整补丁块原文字节指纹跨重载 FIFO 复用行选区与 `reconcile_packed` 紧凑小端平面二进制对齐协议）；`Spooky` 侧 `RepositoryWriteQueue`、`RepositoryUndoHistory` / `UndoSteps` 与 `DiffSelectionStore` 收口为薄 `@Observable` UI 桥接，并补齐 Rust 无延时门控测试与 `SpookyEngineTests` 桥接契约测试。
- **PR 6 / 9（[#279](https://github.com/rakuyoMo/Spooky/pull/279)，已完成）：仓库会话主干状态机与自动获取 / 本机挂载编排** — 在 `crates/spooky-core/src/engine/`、`crates/spooky-ffi/src/engine/` 与 `SpookyEngine` 落地仓库会话主干核心编排：`session_refresh`（在 `RepositoryEngineHandle` 承载工作区快照修订与刷新代次隔离、进行中请求合并、`apply_refresh_porcelain` 原始字节快路径与选区延续、`RemotePollingState` 远端自适应轮询［前台 2 秒 / 后台 10 秒与最短读时 5 倍慢速退避］、`ManualPollClock` / `SystemPollClock`、`WorkspaceProgressState` 与 `DiffViewState`）、`session_connection`（`InterruptedWriteRecord` 登记与重连后 `RemoteRecoveryRecord` 比对 `awaiting_recovery` 解锁门槛）、`session_commit`（进行中操作、三模式提交草稿 `CommitDraftSnapshot` / `CommitMessage` 文本与注释规则及 `pendingResolvedPaths` 冲突消解）、`session_availability`（全套 17 项 `can…` 操作可用性规则、`ReferenceAvailabilitySummary` 与 O(1) `EntryAvailabilityFlags`）、`auto_fetch`（`AutoFetchEngine` / `HeadlessAutoFetchEngine` 条件矩阵、定向单键读取与远程队列调度）及 `mount_state`（`ServerLocalLocation` 持久化模型、`MountStateEngine` / `HeadlessMountStateEngine` 与 `ShowInFinderFlowEngine` / `HeadlessShowInFinderFlow` 四步流程状态机）；`Spooky` 侧 `RepositorySession`、`RepositoryAutoFetch`、`RepositoryMountState` 与 `ShowInFinderFlow` 收口为薄 `@Observable` 桥接与平台端口执行器，并补齐 Rust 零延时单元测试与 `SpookyEngineTests`（`HeadlessSessionContractTests`）桥接契约测试。
- **PR 7 / 9（[#280](https://github.com/rakuyoMo/Spooky/pull/280)，已完成）：历史、版本比较、文件视图与引用附属子状态机** — 在 `crates/spooky-core/src/engine/`、`crates/spooky-ffi/src/engine/` 与 `SpookyEngine` 落地 12 套仓库视图子状态机并统一接入 `RepositoryEngineHandle`（新增 8 类只含标量修订号与条数的 `RepositoryEngineEvent` 增量事件与后台只读 `prepare_*` + 主线程同步 `commit_*` / `fail_*` 两阶段协议）：`history_state/`（80 字节 `CompactHistoryStore`、紧凑小端 `CommitGraphRow` 与位标记、历史分页、引用范围记忆、重读选区保留、无变化详情零替换与变更集内存过滤）、`history_suggestions`（搜索补全与按 `HEAD` 缓存贡献者 / 文件清单）、`history_aux`（提交签名批量校验、版本选择器与提交树）、`revision_comparison`（三层代次隔离的双版本比较状态机）、`file_views_state/`（文件历史、目录文件历史逐文件请求代次与 `identity` 隔离、原文与 Blame 平面行缓冲 `(bytes, line_lengths)` 按需切片读取）及 `extension_states/`（储藏重复哈希 Myers 选区迁移、104 字节 `CompactReflogStore` 紧凑切片与三元组选区找回、子模块单飞行状态机与工作树 `others_of` 过滤排序）；`Spooky` 侧历史、版本比较、文件视图及储藏 / Reflog / 子模块 / 工作树状态类统一收敛为薄 `@MainActor @Observable` 桥接，并补齐 Rust 零延时单元测试与 `SpookyEngineTests`（`HeadlessHistoryStatesTests`、`HeadlessFileViewsTests`、`HeadlessExtensionStatesTests`）无头契约测试。
- **PR 8 / 9（[#281](https://github.com/rakuyoMo/Spooky/pull/281)，已完成）：协作子状态收敛、macOS `@Observable` 薄绑定桥收口与 `SpookyEngine` 退役** — 在 `crates/spooky-core/src/engine/`、`crates/spooky-ffi/src/engine/` 与 `SpookyServices/Engine/` 落地 `BranchesReviewStateEngine`（基准选择、本地与 `origin` 远端分支分组、8 种表头筛选与自然排序、归档建议、三类搜索范围状态机与 `list_item_indices_packed` 紧凑纯下标协议）、`RepositoryPullRequestStateEngine` / `PullRequestChecksStateEngine` / `PullRequestConversationStateEngine` / `CreatePullRequestFormEngine`（PR 追页、GitHub 冲突 4 并发 + 60 秒缓存、CI 4 并发 / 60 秒跳过 / 15 秒轮询 / Activity 记账边界与作业展开生命周期、时间线 5 秒标签聚合、评审线程锚定与 Diff 片段解析、提及补全与成员 60 秒缓存、新建表单预填 / `preview_merge` / 查重及紧凑二进制纯下标协议）和 `RepositoryCommandPlan`（结构化写命令元数据规划）；退役过渡性的 Swift `SpookyEngine` target 并收敛至 `SpookyServices/Engine/`（零 UI / 平台依赖，`SpookyEngineTests` 仅依赖 `SpookyDomain` 与 `SpookyServices` 守住零 UI 契约边界）；将 `Spooky` 表现层进一步收薄为 `@MainActor @Observable` 绑定桥与原生界面，并在实机走查中修复 `PullRequestDiffSnippetView` 无界高度布局缺陷；补齐 Rust 单元测试（`branches_review_tests`、`pull_requests_tests`）与 `SpookyEngineTests` 无头桥接契约测试（`HeadlessBranchesReviewTests`、`HeadlessPullRequestsTests`）。
- **PR 9 / 9（[#282](https://github.com/rakuyoMo/Spooky/pull/282)，已完成）：统一跨平台文件存储、macOS 存量 `UserDefaults` 一次性平滑迁移器与 Stage 5 终验** — 在 `crates/spooky-core/src/engine/file_persistence/`、`crates/spooky-ffi/src/engine/file_persistence.rs` 与 `SpookyDomain/Platform/FilePersistenceStore.swift` 落地统一跨平台结构化文件存储（macOS `~/Library/Application Support/Spooky/`、Windows `%APPDATA%\Spooky\`、Linux `$XDG_CONFIG_HOME/spooky/`，7 个 `schemaVersion = 1` 结构化 JSON 分桶与同目录临时文件原子替换、单分桶损坏隔离与 `Private` 路径脱敏诊断，以及 `FfiCoreEngine::new_with_file_persistence` 零回调直连快路径）；提供独立幂等的存量 `UserDefaults` 只读提取与全分桶磁盘回读校验迁移器（兼容旧键 `serverLocalFolders`、历史 `<host>:<path>` 与 `recentRepositories` / `recentRepositoryPaths`，迁移前与写失败时保留旧源只读兜底，迁移后不删除 `UserDefaults` 原始键确保降级回滚可读）；落地 `AppSettingsStore` 固化三类数据边界并完成 `DeveloperPreferences` `Reset / Clear User Defaults` 双端协同，补齐 Rust 与 Swift 迁移 / 回滚 / 损坏恢复 / 重置清空测试。

**PR 1 Release 实测（[#272](https://github.com/rakuyoMo/Spooky/pull/272)，同机 A / B 对照）**

测量在 Apple M5、macOS 27.3（`26C62`）、Xcode 27.3（`27C47`）上以 Release 构建进行，基线为 `main`（`63436a4a`）。标准 `PerformanceTests` 两组按 `A / B / B / A / A / B` 交替各跑 3 轮，PR 1 核心热路径按 `A / B / B / A` 交替各采集 10 个样本。表中列出中位数与测量范围。

标准 `PerformanceTests`：

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.180 s`（`0.143–0.338 s`） | `0.297 s`（`0.257–0.373 s`） |
| 本机 6 万条历史 | `8.548 s`（`8.546–8.699 s`） | `8.584 s`（`8.552–8.596 s`，`+0.4%`） |
| 持有全部历史后的内存增量 | `18 MiB`（`18–18 MiB`） | `18 MiB`（`18–18 MiB`，持平） |
| 大 Diff 四项合计 | `25.41 ms`（`24.99–26.79 ms`） | `25.33 ms`（`25.01–25.48 ms`，`−0.3%`） |
| 大 Diff 内存增量 | `20 MiB`（`20–20 MiB`） | `20 MiB`（`20–20 MiB`，持平） |

大 Diff 单项中位数：解析 `7.01 ms → 6.95 ms`、按行补丁 `0.45 ms → 0.46 ms`、行内比较 `16.41 ms → 16.37 ms`、前像提取 `1.54 ms → 1.56 ms`。

PR 1 核心热路径（中位数与范围，单位 `ms`）：

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| `SSHConfigFile` 解析 / 查重 / 编辑 / 校验（50 主机段 × 500 轮） | `2034.093`（`2006.726–2085.634`） | `199.404`（`192.264–215.460`） | `−90.2%` |
| `SSHConfigFile` 同目录原子写盘与重读（50 主机段 × 100 轮） | `24.852`（`23.964–26.138`） | `17.541`（`16.798–18.052`） | `−29.4%` |
| `ViewReference` / `NavigationHistory` / `SpookyURL` 编解码（13 种主视图 × 1,000 轮） | `47.040`（`46.241–48.122`） | `42.869`（`42.083–43.117`） | `−8.9%` |
| `DiagnosticRedactor.redact`（500 行混合日志 × 100 轮） | `832.263`（`823.512–865.892`） | `20.332`（`20.045–20.649`） | `−97.6%` |

本机大仓库与大 Diff 用例每轮通过，服务器大仓库性能用例未启用。全部 4 项核心热路径耗时均显著低于基线（`−8.9%` 至 `−97.6%`），标准 `PerformanceTests` 的 6 万条历史、大 Diff 四项合计及两项内存增量均与基线持平（`±0.4%` 以内）。

**PR 2 Release 实测（[#273](https://github.com/rakuyoMo/Spooky/pull/273)，同机 A / B 对照）**

测量在 Apple M5、macOS 27.3（`26C62`）、Xcode 27.3（`27C47`）上以 Release 构建进行，基线为 `main`（`f40bfbd1`），按 `A / B / B / A / A / B` 交替运行 6 轮。表中列出中位数与测量范围。

标准 `PerformanceTests`：

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.234 s`（`0.193–0.249 s`） | `0.276 s`（`0.256–0.342 s`） |
| 本机 6 万条历史 | `8.376 s`（`8.365–8.402 s`） | `8.392 s`（`8.386–8.410 s`，`+0.2%`） |
| 持有全部历史后的内存增量 | `18 MiB`（`18–18 MiB`） | `18 MiB`（`18–19 MiB`，持平） |
| 大 Diff 四项合计 | `25.15 ms`（`25.10–25.27 ms`） | `25.26 ms`（`25.15–25.35 ms`，`+0.5%`） |
| 大 Diff 内存增量 | `20 MiB` | `20 MiB`（持平） |

10 万文件仓库文件监听专项（中位数与范围）：

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| 10 万文件活跃挂载下首屏总耗时 | `199.96 ms`（`147.84–233.94 ms`） | `244.96 ms`（`126.03–263.53 ms`） | 噪声波动内 |
| 10 万文件活跃挂载驻留内存增量 | `16 KiB`（`0–48 KiB`） | `48 KiB`（`32–48 KiB`） | 持平级 |
| 挂载 + 同步停止 × 20 轮 | `1.772 ms`（`1.768–1.786 ms`） | `5.376 ms`（`5.326–5.417 ms`） | 单次 `0.269 ms`（含独立 `CFRunLoop` 线程同步 `join` 回收） |
| 单次文件写入 → `@MainActor` 防抖通知端到端延迟（15 样本） | `277.25 ms`（`264.47–477.56 ms`） | `264.01 ms`（`262.06–265.35 ms`） | `−4.8%` |
| 单次文件写入首样本端到端延迟 | `474.75 ms`（`463.57–477.56 ms`） | `265.25 ms`（`264.26–265.31 ms`） | `−44.1%`（消除旧 FSEvents `0.2 s` 批处理延迟叠加尾刺） |

本机大仓库与大 Diff 用例每轮通过，服务器大仓库性能用例未启用。标准 `PerformanceTests` 的 6 万条历史、大 Diff 四项合计及两项内存增量均与基线持平（`±0.5%` 以内）；10 万文件仓库文件监听端到端延迟中位数下降 `4.8%`，首样本延迟下降 `44.1%`。

**PR 3 Release 实测（[#274](https://github.com/rakuyoMo/Spooky/pull/274)，同机 A / B 对照）**

1. **引擎选型评估与取舍（`syntect 5.3.0`［纯 Rust `fancy-regex 0.16.2` 后端］+ `two-face 0.5.3` 对比 `tree-sitter`）：**
   - **语言与别名覆盖度**：`two-face` 内置 221 套 `.sublime-syntax` 语法，配合大小写无关别名、完整文件名、扩展名及 `.h` C++ / Objective-C 内容判别表完整覆盖原随包 `highlight.js` 的语言与别名，而 `tree-sitter` 每门语言需独立 C / C++ 语法 crate，覆盖百余种语言的依赖与维护成本过高。
   - **无扩展名内容自动识别（`detectLanguage`）**：结合 `#!` 解释器、文档头前缀、43 套 `first_line_match` 与 8 KiB 前缀多特征词法打分，100 次 ~4 KB 识别耗时从 `highlight.js` 全语法 `highlightAuto` 的 `30,316.54 ms` 降至 `1.26 ms`（提速约 `24,109×`），5 类典型无扩展名样本准确率从 `2 / 5` 提升至 `5 / 5`，而 `tree-sitter` 无内置跨百种语言的自动探测机制。
   - **5 万行大文件与大 Diff 着色吞吐**：通过 512 行细粒度无锁工作窃取推测并行分块、64 行状态检查点收敛与线程局部无锁 `Scope` 分类缓存，保证输出与单线程顺序解析逐码元一致；5 万行双侧 Diff 着色从 `6,101.87 ms` 降至 `1,893.33 ms`（`3.22×`），7 类 5 万行单文件中 6 类提速 `1.17×–7.26×`（仅 `TypeScript` 因纯 Rust `fancy-regex` 执行复杂前瞻回溯为 `2,399.03 ms → 3,003.87 ms`，在默认 `512 KiB` 着色阈值内仍为亚秒级）。
   - **跨平台构建与 Release 包体积**：100% 纯 Rust、零 C / C++ 编译器与 `bindgen` 依赖，`windows-latest` 原生直编；移除 `Spooky_SpookyMacAdapters.bundle`（`HighlightJS` `1.4M` / `1,066,713` bytes）后，`Spooky` 主可执行文件 `35M → 38M`（`37,074,112 → 39,716,848` bytes，`+2.52 MiB` / `+7.13%`），`Spooky.app` 整包 `112M → 116M`（文件总字节数 `115,781,088 → 120,471,457` bytes，`+4.47 MiB` / `+4.05%`），避免静态链接百余套 `tree-sitter` C 状态表的数十 MiB 体积膨胀。
   - **GPL-3.0 许可证兼容**：`syntect`（MIT）、`fancy-regex`（MIT）、`two-face`（MIT / Apache-2.0）及其内置语法包（Sublime 宽松许可、MIT、Apache-2.0、BSD-2/3-Clause、Unlicense、WTFPL）均与 GPL-3.0 兼容，全部 70 份带许可证文本的上游语法声明已随 `crates/licenses/two-face-LICENSE.txt` 打包分发。

2. **标准 `PerformanceTests`（Apple M5、macOS 27.3［`26C62`］、Xcode 27.3［`27C47`］，基线 `main` `c205331f`，`A / B / B / A / A / B` 交替 6 轮）：**

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.234 s`（`0.222–0.245 s`） | `0.236 s`（`0.146–0.281 s`） |
| 本机 6 万条历史 | `8.887 s`（`8.790–8.978 s`） | `8.965 s`（`8.768–9.060 s`，`+0.9%`） |
| 持有全部历史后的内存增量 | `18 MiB`（`18–18 MiB`） | `18 MiB`（`18–18 MiB`，持平） |
| 大 Diff 四项合计 | `28.08 ms`（`26.15–29.22 ms`） | `27.10 ms`（`25.74–30.88 ms`，`−3.5%`） |
| 大 Diff 内存增量 | `20 MiB`（`20–20 MiB`） | `20 MiB`（`20–20 MiB`，持平） |

3. **语法高亮与协调器核心热路径（每方 16 样本，中位数与范围，单位 `ms`）：**

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| Swift 50,000 行 | `2230.526`（`2012.862–2803.295`） | `719.550`（`639.333–866.365`） | `−67.7%`（`3.10×`） |
| Rust 50,000 行 | `1322.516`（`1259.916–1425.391`） | `739.611`（`680.839–813.600`） | `−44.1%`（`1.79×`） |
| TypeScript 50,000 行 | `2399.031`（`2253.743–2525.416`） | `3003.871`（`2790.495–3374.423`） | `+25.2%`（`0.80×`） |
| JavaScript 50,000 行 | `1785.731`（`1741.491–1957.421`） | `701.551`（`671.277–760.239`） | `−60.7%`（`2.55×`） |
| Python 50,000 行 | `1520.325`（`1457.879–1689.467`） | `876.592`（`850.004–956.413`） | `−42.3%`（`1.73×`） |
| C++ 50,000 行 | `1403.232`（`1334.827–1562.208`） | `1199.142`（`1172.580–1309.900`） | `−14.5%`（`1.17×`） |
| JSON 50,000 行 | `769.997`（`742.752–797.015`） | `106.087`（`101.577–129.271`） | `−86.2%`（`7.26×`） |
| 5 万行双侧 Diff 着色（Swift） | `6101.874`（`5799.937–6334.675`） | `1893.325`（`1838.778–2035.474`） | `−69.0%`（`3.22×`） |
| 100 文件 × 500 行并发着色 | `3361.022`（`3130.598–3598.486`） | `1854.955`（`1798.168–2007.390`） | `−44.8%`（`1.81×`） |
| 无扩展名自动识别 × 100（~4 KB） | `30316.539`（`28838.439–67252.360`） | `1.257`（`1.212–1.302`） | `−99.996%`（`24,109×`，准确率 `2 / 5 → 5 / 5`） |
| 协调器指纹去重命中 × 100（5 万行双侧 Diff） | `—` | `768.535`（`718.479–906.794`） | 单次 `7.69 ms` 含跨 FFI 与 10 万行解码 |

本机大仓库与大 Diff 用例每轮通过，服务器大仓库性能用例未启用。标准 `PerformanceTests` 的 10 万文件首屏、6 万条历史、大 Diff 四项合计与两项内存增量均与基线持平，核心语法热路径中位数除 TypeScript 外全面显著提速，无扩展名自动识别提速约 `24,109×` 且准确率提升至 `5 / 5`。

**PR 4 Release 实测（[#277](https://github.com/rakuyoMo/Spooky/pull/277)，同机 A / B 对照）**

1. **标准 `PerformanceTests`（Apple M5、macOS 27.3［`26C62`］、Xcode 27.3［`27C47`］，基线 `main` `a4c3a71c`，`A / B / B / A / A / B` 交替 6 轮）：**

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.243 s`（`0.133–0.329 s`） | `0.158 s`（`0.125–0.242 s`，`−35.1%`） |
| 本机 6 万条历史 | `8.466 s`（`8.434–8.488 s`） | `8.477 s`（`8.451–9.217 s`，`+0.1%`） |
| 持有全部历史后的内存增量 | `18 MiB`（`18–18 MiB`） | `18 MiB`（`18–19 MiB`，持平） |
| 大 Diff 四项合计 | `29.18 ms`（`25.70–29.32 ms`） | `25.28 ms`（`24.97–27.45 ms`，`−13.4%`） |
| 大 Diff 内存增量 | `20 MiB`（`20–20 MiB`） | `20 MiB`（`20–20 MiB`，持平） |

大 Diff 单项中位数：解析 `8.03 ms → 7.05 ms`、按行补丁 `0.52 ms → 0.49 ms`、行内比较 `18.78 ms → 16.25 ms`、前像提取 `1.75 ms → 1.56 ms`。

2. **应用级 `CoreEngine` 四大核心热路径（`A1 → B1 → B2 → A2` 交替，每方 2 轮预热 + 16 样本，中位数与范围，单位 `ms`）：**

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| 书签树构建与改移（20 分组 × 10 仓库 + 40 `move` + 10 `rename` + 10 `relocate`） | `84.109`（`83.113–85.323`） | `15.655`（`15.332–16.098`） | `−81.4%`（`5.37×`） |
| 书签树 JSON 重载（210 节点 × 50 轮） | `29.009`（`28.480–29.782`） | `30.191`（`29.718–30.406`） | `+4.1%`（噪声范围内） |
| 书签树高频查询（200 仓库 × 500 轮） | `225.802`（`220.120–240.527`） | `2.112`（`2.018–2.214`） | `−99.1%`（`106.94×`） |
| 书签树热路径合计 | `338.488`（`333.426–353.677`） | `47.915`（`47.250–48.509`） | `−85.8%`（`7.06×`） |
| 活动归档 7 天加载与过期清理（120 现代 + 30 旧版 + 10 过期 × 30 轮） | `503.799`（`495.344–509.814`） | `438.225`（`427.883–465.294`） | `−13.0%`（`1.15×`） |
| 1,000 分支摘要与基准增减比较（`ActivityInventory.branches` + `changes` × 50 轮） | `93.616`（`87.827–97.602`） | `73.108`（`72.793–73.482`） | `−21.9%`（`1.28×`） |
| 主题预设安装与旧版退役（默认主题 + 改过的旧 `Default (Dark)`） | `3.416`（`3.260–3.520`） | `2.324`（`2.267–2.435`） | `−32.0%`（`1.47×`） |
| 主题冲突校验加载（含 2 套外部副本冲突，`reload()` × 30 轮） | `241.159`（`239.464–245.825`） | `38.292`（`37.504–38.638`） | `−84.1%`（`6.30×`） |
| `TextTheme.current` 读取（含 `displayed` 预设 `modified` 回退 × 20,000 次） | `50.398`（`49.263–56.535`） | `14.744`（`14.374–15.607`） | `−70.7%`（`3.42×`） |
| 托管凭据作用域与远端地址匹配（10 账号 + 40 关联，200 轮 / 8,000 次匹配） | `985.647`（`900.859–1032.164`） | `59.885`（`59.246–60.717`） | `−93.9%`（`16.46×`） |
| SSH 主机别名跨存储迁移（100 书签 + 6 项偏好字典 + 密钥库 × 100 轮） | `2182.260`（`1924.161–2281.052`） | `251.905`（`251.476–254.298`） | `−88.5%`（`8.66×`） |

3. **Release 包体积对比：**

- `Spooky` 主可执行文件（`Contents/MacOS/Spooky`）：`38M → 40M`（`39,716,848 → 41,549,680` bytes，`+1.75 MiB` / `+4.62%`）
- `Spooky.app` 整包：`116M → 120M`（文件总字节数 `120,464,938 → 125,323,504` bytes，`+4.63 MiB` / `+4.03%`）

本机大仓库与大 Diff 用例每轮通过，服务器大仓库性能用例未启用。标准 `PerformanceTests` 的 6 万条历史与两项内存增量均与基线持平，10 万文件首屏与大 Diff 四项合计中位数优于基线；四大核心热路径整体显著提速（除书签树 JSON 重载位于 `4.1%` 噪声范围外，其余项耗时下降 `13.0%–99.1%`）。

**PR 5 Release 实测（[#278](https://github.com/rakuyoMo/Spooky/pull/278)，同机 A / B 对照）**

1. **标准 `PerformanceTests`（Apple M5、macOS 27.3［`26C62`］、Xcode 27.3［`27C47`］，基线 `main` `a5e2d632`，`A / B / B / A / A / B` 交替 6 轮）：**

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.221 s`（`0.220–0.328 s`） | `0.187 s`（`0.154–0.291 s`，`−15.4%`） |
| 本机 6 万条历史 | `11.048 s`（`9.304–13.051 s`） | `9.710 s`（`9.205–9.908 s`，`−12.1%`） |
| 持有全部历史后的内存增量 | `21 MiB`（`21–26 MiB`） | `−11 MiB`（`−32–22 MiB`，不高于基线） |
| 大 Diff 四项合计 | `32.75 ms`（`26.35–42.71 ms`） | `31.97 ms`（`30.89–49.42 ms`，`−2.4%`） |
| 大 Diff 内存增量 | `20 MiB`（`20–20 MiB`） | `20 MiB`（`20–20 MiB`，持平） |

大 Diff 单项中位数：解析 `9.13 ms → 9.78 ms`、按行补丁 `0.60 ms → 0.89 ms`、行内比较 `21.01 ms → 19.54 ms`、前像提取 `2.01 ms → 1.76 ms`。

2. **仓库级四大状态机核心热路径（`A1 → B1 → B2 → A2` 交替，每方 2 轮预热 + 16 样本，中位数与范围，单位 `ms`）：**

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| 5 万行大 Diff 首次块选区绑定（100 文件 / 1,000 块 / 50,000 行，`DiffSelectionStore.reconcile` × 20 轮） | `376.281`（`372.313–415.437`） | `339.309`（`334.880–358.073`） | `−9.8%`（`1.11×`） |
| 5 万行大 Diff 块指纹重载复用（1,000 块中 50 块持活跃选区，999 块未改 + 1 块修改，`reconcile` 重载 × 50 轮） | `1137.159`（`1102.051–1188.373`） | `209.343`（`208.412–210.432`） | `−81.6%`（`5.43×`） |
| 跨窗口写队列调度与可用性查询（10 仓库 × 40 轮排队 / 让路 / 取消 / 跳过 / 询问恢复 + 24,000 次状态读取） | `2.365`（`2.341–2.527`） | `1.908`（`1.824–1.967`） | `−19.3%`（`1.24×`） |
| 3,000 变更列表乐观暂存勾选与三态渲染查询（× 50 轮） | `9.877`（`9.509–10.150`） | `9.174`（`8.940–9.509`） | `−7.1%`（`1.08×`） |
| 撤销栈记录、移栈与菜单可用性判定（`RepositoryUndoHistory`） | `3.280`（`2.967–3.652`） | `3.209`（`3.069–3.632`） | `−2.2%`（`1.02×`） |

3. **Release 包体积对比：**

- `Spooky` 主可执行文件（`Contents/MacOS/Spooky`）：`40M → 41M`（`41,549,680 → 42,930,896` bytes，`+1.32 MiB` / `+3.32%`）
- `Spooky.app` 整包：`120M → 124M`（文件总字节数 `125,316,168 → 129,069,299` bytes，`+3.58 MiB` / `+3.00%`）

本机大仓库与大 Diff 用例每轮通过，服务器大仓库性能用例未启用。标准 `PerformanceTests` 的大 Diff 内存增量与基线持平，10 万文件首屏、6 万条历史与大 Diff 四项合计中位数均优于基线；仓库级全部 5 项核心热路径耗时均低于基线（`−2.2%` 至 `−81.6%`，其中 5 万行大 Diff 块指纹重载复用提速 `5.43×`，写队列跨 FFI 调度与查询较纯 Swift 基线提速 `1.24×`）。

**PR 6 Release 实测（[#279](https://github.com/rakuyoMo/Spooky/pull/279)，同机 A / B 对照）**

1. **标准 `PerformanceTests`（Apple M5、macOS 27.3［`26C62`］、Xcode 27.3［`27C47`］，基线 `main` `8fc724af`，`A → B → B → A → A → B` 交替 6 轮）：**

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.295 s`（`0.281–0.349 s`） | `0.311 s`（`0.231–0.334 s`） |
| 本机 10 万文件首屏（优化前首轮 6 轮对照） | `0.226 s` | `0.218 s`（`−3.3%`） |
| 本机 6 万条历史 | `10.363 s` | `10.035 s`（`−3.2%`） |
| 持有全部历史后的内存增量 | `−31 MiB` | `−31 MiB`（持平，不高于基线） |
| 大 Diff 四项合计 | `33.21 ms` | `31.14 ms`（`−6.2%`） |
| 大 Diff 内存增量 | `20 MiB` | `20 MiB`（持平） |

2. **会话主干核心热路径（`A1 → B1 → B2 → A2` 交替，每方 2 轮预热 + 16 样本，中位数与范围，单位 `ms`）：**

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| 全套 `ActionAvailability`（17 项 `can…` 矩阵，3,000 状态 + 200 分支 / 5 远端 × 2,000 轮） | `204.366`（`196.546–208.491`） | `8.463`（`8.323–8.882`） | `−95.9%`（`24.15×`） |
| `AutoFetchEngine` `prepareCheck` / `check`（× 200 轮） | `5.719`（A1 `5.175` / A2 `6.262`） | `0.162`（B1 `0.143` / B2 `0.181`） | `−97.2%`（`35.3×`） |
| 提交草稿同步（× 200 轮）+ 单行无注释快检（× 5,000 轮） | `5.014`（A1 `4.425` / A2 `5.603`） | `2.313`（B1 `2.012` / B2 `2.614`） | `−53.9%`（`2.17×`） |
| 生产快路径 3,000 脏条目真仓轮询无变化快照判等（× 200 轮） | `4024.255`（A1 `3866.066` / A2 `4182.444`） | `3479.577`（B1 `3464.748` / B2 `3494.405`） | `−13.5%`（`−544.7 ms`） |
| `apply_refresh_porcelain` 3,000 脏条目快照应用与选区延续（× 20 轮） | `16.397` | `22.935` | 单轮 `1.15 ms`（在 Rust 内单块字节重解析并同步修订，消除 3,000 条 `FfiStatusEntry` 逐项序列化） |
| `RepositoryMountState` 20 工作树增量查找与重查（× 20 轮） | `2.363` | `3.141` | 单轮 `0.157 ms` / 单次完成回调约 `3.8 µs` |

3. **Release 包体积对比：**

- `Spooky` 主可执行文件（`Contents/MacOS/Spooky`）：`41M → 42M`（`42,930,896 → 44,187,568` bytes，`+1.20 MiB` / `+2.93%`）
- `Spooky.app` 整包：`124M → 127M`（文件总字节数 `129,069,299 → 132,527,840` bytes，`+3.30 MiB` / `+2.68%`）

**PR 7 Release 实测（[#280](https://github.com/rakuyoMo/Spooky/pull/280)，同机 A / B 对照）**

1. **标准 `PerformanceTests`（Apple M5、macOS 27.3［`26C62`］、Xcode 27.3［`27C47`］，基线 `main` `a5632074`，`A → B → B → A → A → B` 交替 6 轮）：**

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.194 s`（`0.163–0.266 s`） | `0.231 s`（`0.173–0.333 s`） |
| 本机 6 万条历史 | `8.353 s`（`8.342–8.404 s`） | `8.353 s`（`8.344–8.354 s`，`+0.0%`，持平） |
| 持有全部历史后的内存增量 | `18 MiB`（`18–18 MiB`） | `18 MiB`（`18–18 MiB`，持平，低于 `30 MiB` 基线） |
| 大 Diff 四项合计 | `24.99 ms`（`24.81–25.26 ms`） | `25.53 ms`（`25.18–26.31 ms`） |
| 大 Diff 内存增量 | `20 MiB`（`20–20 MiB`） | `20 MiB`（`20–20 MiB`，持平） |

2. **Stage 5 PR 7 核心热路径（`A1 → B1 → B2 → A2` 交替，每方 2 轮预热 + 16 样本，中位数与范围，单位 `ms`）：**

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| 60,000 提交图构建 + 平面解码 + 推拉 / 基准位标记（含 10% 双父合并） | `136.805`（`135.471–139.917`） | `43.970`（`42.297–44.949`） | `−67.9%`（`3.11×`） |
| 变更集内存过滤与排序（2,000 条含重命名，`.fileName` + `.path` + `pathOrderedChanges` × 100 轮） | `654.527`（`650.076–667.542`） | `111.998`（`111.394–115.191`） | `−82.9%`（`5.84×`） |
| 历史搜索补全匹配（500 贡献者 + 20,000 路径 × 20 轮） | `1137.242`（`1122.060–1149.678`） | `126.738`（`125.133–128.052`） | `−88.9%`（`8.97×`） |
| 50,000 行文件原文分行与非标准换行清洗（含 CRLF 与 `\u{2028}` × 20 轮） | `626.617`（`615.612–630.647`） | `274.202`（`270.537–275.990`） | `−56.2%`（`2.29×`） |
| 储藏重复哈希 Myers 选区迁移（100 条 × 500 轮）+ 工作树 `others(of:)` 过滤自然排序（50 项 × 1,000 轮） | `936.526`（`922.645–946.588`） | `133.043`（`130.894–134.419`） | `−85.8%`（`7.04×`） |

3. **Release 包体积对比：**

- `Spooky` 主可执行文件（`Contents/MacOS/Spooky`）：`42M → 46M`（`44,222,608 → 48,527,680` bytes，`+4.11 MiB` / `+9.74%`）
- `Spooky.app` 整包：`127M → 139M`（文件总字节数 `132,596,344 → 144,566,432` bytes，`+11.42 MiB` / `+9.03%`）

**PR 8 Release 实测（[#281](https://github.com/rakuyoMo/Spooky/pull/281)，同机 A / B 对照）**

1. **标准 `PerformanceTests`（Apple M5、macOS 27.3［`26C62`］、Xcode 27.3［`27C47`］，基线 `main` `f48b2746`，`A → B → B → A → A → B` 交替 6 轮）：**

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.307 s`（`0.269–0.310 s`） | `0.303 s`（`0.291–0.401 s`，`−1.3%`） |
| 本机 6 万条历史 | `8.945 s`（`8.422–9.020 s`） | `8.599 s`（`8.334–8.970 s`，`−3.9%`） |
| 持有全部历史后的内存增量 | `−26 MiB`（`−26–−16 MiB`） | `−16 MiB`（`−26–−8 MiB`，远低于 `512 MiB` 上限） |
| 大 Diff 四项合计 | `28.23 ms`（`25.42–29.23 ms`） | `28.78 ms`（`25.60–28.92 ms`，`+1.9%`） |
| 大 Diff 内存增量 | `20 MiB`（`20–20 MiB`） | `20 MiB`（`20–20 MiB`，持平） |

2. **PR 8 核心热路径微基准（`A1 → B1 → B2 → A2` 交替，每组 16 样本，校验和全部一致，中位数与范围，单位 `ms`）：**

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| `BranchesReviewState.items`（1,000 分支 × 8 筛选 / 排序 / 搜索） | `95.978`（`94.87–97.08`） | `14.275`（`14.04–14.76`） | `−85.1%`（`6.72×`） |
| `PullRequestTimelineEventGroup.group` + `PullRequestConversationItem.timeline`（500 事件 / 200 评论 / 100 线程 / 200 提交 × 50） | `35.385`（`34.59–35.86`） | `21.295`（`20.96–21.45`） | `−39.8%`（`1.66×`） |
| Changeset 评审评论计数 + 文件匹配 + Hunk 锚定（200 文件 / 100 线程 / 20 Hunk × 30） | `40.539`（`39.52–42.32`） | `13.602`（`13.47–13.92`） | `−66.4%`（`2.98×`） |
| `PullRequestDiffSnippetView.SnippetParser.parse`（200 片段 × 10） | `96.208`（`95.15–97.32`） | `35.296`（`33.46–36.83`） | `−63.3%`（`2.73×`） |
| `MentionCompletion`（2,000 触发检测 + 50 候选汇总 + 200 筛选） | `16.926`（`16.49–17.80`） | `16.996`（`16.61–17.25`） | `+0.4%`（持平） |
| `RepositoryPullRequestState.effectiveConflictStatus(for:)`（200 PR × 250 = 50,000 次） | `2.567`（`2.53–2.75`） | `3.077`（`2.79–3.33`） | 单次约 `61 ns`（零 FFI 同源投影） |

3. **Release 包体积对比（`mise run bundle`）：**

- `Spooky` 主可执行文件（`Contents/MacOS/Spooky`）：`46M → 48M`（`48,544,112 → 50,498,288` bytes，`+1.86 MiB` / `+4.03%`）
- `Spooky.app` 整包：`139M → 144M`（`144,575,066 → 149,912,272` bytes 级 / `147,436 KiB` / `143.98 MiB`）

**PR 9 Release 实测（[#282](https://github.com/rakuyoMo/Spooky/pull/282)，同机 A / B 对照）**

1. **标准 `PerformanceTests`（Apple M5、macOS 27.3［`26C62`］、Xcode 27.3［`27C47`］，基线 `main` `45258a74`，`A → B → B → A → A → B` 交替 6 轮）：**

| 指标 | 迁移前 | 迁移后 |
|---|---:|---:|
| 本机 10 万文件首屏 | `0.290 s`（`0.236–0.300 s`） | `0.148 s`（`0.129–0.285 s`，`−48.8%`） |
| 本机 6 万条历史 | `8.961 s`（`8.366–9.153 s`） | `8.347 s`（`8.347–9.386 s`，`−6.9%`） |
| 持有全部历史后的内存增量 | `−26 MiB`（`−26–−8 MiB`） | `−26 MiB`（`−26–−26 MiB`，持平，远低于 `512 MiB` 上限） |
| 大 Diff 四项合计 | `29.61 ms`（`25.20–31.04 ms`） | `25.38 ms`（`25.28–30.97 ms`，`−14.3%`） |
| 大 Diff 内存增量 | `20 MiB` | `20 MiB`（持平） |

大 Diff 单项中位数：解析 `7.93 ms → 6.97 ms`、按行补丁 `0.53 ms → 0.46 ms`、行内比较 `19.38 ms → 16.45 ms`、前像提取 `1.77 ms → 1.57 ms`。

2. **PR 9 核心持久化与配置热路径微基准（`A1 → B1 → B2 → A2` 交替，每方 16 样本，中位数与范围，单位 `ms`）：**

| 指标 | 迁移前 | 迁移后 | 对比 |
|---|---:|---:|---:|
| `EngineSettings.load(from:)` + `EngineSettingsStore.reload()`（36 项配置 × 500 轮） | `61.901`（`61.443–63.505`） | `7.921`（`7.591–11.513`） | `−87.2%`（`7.82×`） |
| 仓库级高频持久化查询（50 仓库 × 20 轮） | `111.094`（`109.665–111.881`） | `13.534`（`13.068–15.163`） | `−87.8%`（`8.21×`） |
| `HistoryStateEngine` / `RevisionComparisonEngine` 刷新读取持久化配置（× 2,000 轮） | `327.855`（`326.367–328.672`） | `11.857`（`11.516–12.161`） | `−96.4%`（`27.65×`） |
| 一次性存量全量迁移 + 磁盘回读校验（200 书签 + 10 档案 + 10 账号 + 40 PR 关联 + 50 服务器位置 + 20 工具栏按钮 + 55 设置键） | `—` | `40.555`（`36.145–53.275`） | 落盘 `36.322 ms`、无旧源磁盘重开全量加载 `4.154 ms` |

3. **Release 包体积对比（`mise run bundle`）：**

- `Spooky` 主可执行文件（`Contents/MacOS/Spooky`）：`48M → 49M`（`50,498,304 → 51,027,168` bytes，`+0.50 MiB` / `+1.05%`）
- `Spooky.app` 整包：`144M → 145M`（文件总字节数 `150,034,814 → 151,164,528` bytes，`+1.08 MiB` / `+0.75%`，磁盘占用 `147,428 → 148,532 KiB`）

**阶段验收结论：**

- 全部应用级无头引擎容器、仓库级状态机、跨平台文件监听（`notify`）、语法高亮引擎（`syntect` + `two-face`）、SSH 主机配置、视图引用编解码、诊断脱敏与统一跨平台结构化文件存储（`FilePersistence`）均已迁入 `crates/spooky-core`，`Spooky` 表现层收敛为 `@MainActor @Observable` 薄绑定桥与原生界面，三类数据边界完全固化。
- 全量自动测试（Rust 680 项 + Swift 547 项 = 1,227 项）、Windows 目标核心检查与测试、`SPOOKY_REMOTE_TESTS=1` 全套 10 组服务器套件（37 项测试）、`SPOOKY_GITHUB_TESTS=1`（`GitHubLiveTests` 实网 Pull Request 全流程）、`mise run bundle` 发布打包校验、隔离环境开发包实机存量升级 / 降级回滚 / Developer 菜单 `Reset / Clear` 走查及 Release 同机 A / B 性能基准全部通过且核心热路径显著提速（仅本机未安装 SVN 工具链跳过 `SPOOKY_SVN_TESTS=1`），准予进入 Stage 6。

---

### Stage 6：Windows 平台适配层实现（已完成）

**已达成状态（`main` 基线，6 个子轨道 PR 随 [#308](https://github.com/rakuyoMo/Spooky/pull/308) 全部合入）：**

- **跨平台宿主机端口契约与独立包边界（[#300](https://github.com/rakuyoMo/Spooky/pull/300)）**：在 `crates/spooky-core/src/platform/` 定义与平台解耦的 `SecretStorePort`、`HostEnvironmentPort`、`NetworkMonitorPort`、`HostInteractionPort`、`ScriptRunnerPort`、`MountPort` 与 `VolumeObserverPort` 契约；新建仅面向 Windows 桌面端（不打入 macOS XCFramework）的 `crates/spooky-windows`，补齐 `windows` / `windows-core` / `windows-sys` 许可证声明并接入 `.github/workflows/ci.yml` 的 `windows-latest` 门禁。
- **凭据存储（[#301](https://github.com/rakuyoMo/Spooky/pull/301)，`SecretStorePort`）**：基于 Win32 Credential Manager（`CredReadW` / `CredWriteW` / `CredDeleteW` / `CredEnumerateW`）实现 `WindowsCredentialStore`，提供 `%XX` 百分号无通配符碰撞目标名编码、不区分大小写命名空间前缀对齐、跨进程互斥条件写删（`expected` 快照基准校验）、超 `2,560` 字节分片存储以及原生堆明文擦零。
- **路径与文件系统语义及回收站（[#303](https://github.com/rakuyoMo/Spooky/pull/303)，`LocalTrashPort`）**：
  - 在 `spooky-core` 全量收敛 Windows 盘符路径（`C:\...`）、UNC 路径（`\\server\share`）与 `\\?\` 逐字前缀的不区分大小写及 `/` ↔ `\` 路径等价键（覆盖 `EngineRepositoryLocation`、持久化关联键、导航解析与 `LocalOperationQueue` 仓库串行锁），补齐超长路径（目录 `>= 248` / 文件 `>= 260`）转换、符号链接 `ERROR_PRIVILEGE_NOT_HELD (1314)` 诊断与文件占用锁退避重试。
  - 在 `spooky-windows` 基于专用 STA 线程 `IFileOperation`（`FOFX_RECYCLEONDELETE` + `PreDeleteItem` `TSF_DELETE_RECYCLE_IF_POSSIBLE` 防静默物理删除守卫）与 `IFileOperationProgressSink` 回收路径记录实现 `WindowsRecycleBin`，支持全有或全无原子预检、非覆盖原位 `put_back`（含跨卷回退）与 `$I` 元数据伴随清理。
- **宿主机环境、桌面交互、外部工具与终端（[#302](https://github.com/rakuyoMo/Spooky/pull/302)、[#305](https://github.com/rakuyoMo/Spooky/pull/305)，`HostEnvironmentPort` / `NetworkMonitorPort` / `HostInteractionPort`）**：实现 Git for Windows 多源发现与 `>= 2.41.0` 并发探测、OpenSSH Agent 命名管道探测、Gpg4win 搜索路径、`INetworkListManager` 联网状态查询、`SHOpenFolderAndSelectItems` 同父目录批量高亮、有界 `GlobalSize` 剪贴板读写、`AssocQueryStringW` 默认关联查询、严格协议白名单 `ShellExecuteExW`、Remote SSH 编辑器直连 URL、WinRT Toast 通知（未注册 AUMID 静默降级）、6 款主流外部 Diff / Merge 工具（VS Code、Beyond Compare、WinMerge、KDiff3、P4Merge、Araxis Merge）与 6 款内置终端 + 自定义终端无注入启动器，并通过 `CoIncrementMTAUsage` 固定进程级 MTA 引用计数与专用短生命周期 STA / MTA 线程隔离消除共享工作线程 COM 卸载竞争。
- **自定义工具栏脚本与回调扩展（[#305](https://github.com/rakuyoMo/Spooky/pull/305)，`ScriptRunnerPort`）**：为 `spooky-callback` 零额外依赖扩展 `toolbar` / `spooky` 模式（完整覆盖 `notify`、`dialog`、`diff-view`、`sidebar` 四类指令与退出码契约）；实现 `WindowsScriptRunner`，支持 PowerShell（无 BOM UTF-8 控制台编码引导 + `.ps1` UTF-8 BOM）、`cmd.exe`（`chcp 65001` + Phase 1 单次环境变量字面路径展开防注入）与 Git Bash（`Git\bin\*` 优先及 WSL 桩排除）路由、64 KiB UTF-8 字符边界尾部截断及 Job Object 进程树取消清理。
- **服务器本机位置与卷监听（[#304](https://github.com/rakuyoMo/Spooky/pull/304)，`MountPort` / `VolumeObserverPort`）**：扩展 `RemoteMount::local_path_for` 原生保持 Windows 盘符与 UNC 反斜杠分隔符；实现 SMB 445 端口可取消探测、已挂载映射盘（`DRIVE_REMOTE`）与无盘符 UNC 共享（`WNetOpenEnumW`）枚举、工作树 `gitdir:` 解析与 `.spooky-mount-<UUID>` 远端空标记同物理目录核验（取消后以全新令牌强制清理）、`WNetUseConnectionW` 挂载（口令零落盘脱敏）、可选 WinFsp / SSHFS-Win 挂载以及基于隐藏顶层窗口 `WM_DEVICECHANGE` 的幂等卷变更观察器。

**阶段验收结论：**

- `windows-latest` CI 上 `spooky-core`（746 项）、`spooky-callback`（39 项）与 `spooky-windows`（84 项，含真实 Windows Credential Manager、Windows 回收站、剪贴板、文件关联、网络探测、PowerShell / `cmd.exe` UTF-8 脚本回调及 `WM_DEVICECHANGE` 隐藏顶层窗口集成测试）全数通过；macOS 全套 Rust 与 Swift 回归测试及 Release 打包检查零回退，准予进入 Stage 7。

---

### Stage 7：Windows 桌面前端（Tauri）建设

**目标**：构建原生感强、交互与 macOS 版保持一致的 Windows（兼 Linux）桌面客户端。

**主要改动：**

- **工程骨架与资源复用**：
  - 建立 Tauri 应用壳，直接链接 Rust Core（零二次 FFI 拷贝），共享 8 种语言本地化资源（由 `Sources/Spooky/Resources/*.lproj/Localizable.strings` 统一转换与校验，保持单一文案源）及内置配色（`BuiltinThemes.json`、`NamedColors.json`）。
  - 适配 Windows 窗口边框、菜单 / 快捷键映射（`⌘` → `Ctrl`）、高 DPI 缩放、深浅色主题跟随系统与常规 / 极窄（820 px）双版式。
- **按使用频次分批落地核心界面**：
  1. 仓库管理、启动引导、新建 / 克隆 / 扫描、SSH 主机配置与连接体检。
  2. 工作区文件列表（乐观暂存勾选、右键菜单、拖放）、提交区（含补全与签名）、分块行选 Diff（含语法高亮、不可见字符与图片 Diff）。
  3. 历史列表（提交图、搜索补全、分支 / 标签徽标、签名校验）、提交详情、文件历史、Blame 与原文。
  4. 侧边栏、分支 / 标签 / 远端管理、合并 / 变基 / 冲突向导、储藏、Reflog、撤销 / 重做。
  5. Pull Request / Merge Request、Activity 活动窗口、子模块、工作树、Git LFS、自定义工具栏按钮与完整设置页。

**验收标准：**

- 在 Windows 11 真机上完成本机仓库与 SSH 服务器仓库全流程交互验收，10 万文件仓库列表滚动与大 Diff 交互流畅无卡顿。
- 8 种语言界面无缺键、无严重截断，浅色与深色外观一致。

---

### Stage 8：Windows 测试、CI、打包签名、自动更新与官网配套

**目标**：建立与 macOS 对等的自动化测试、发布与用户文档体系，达到公开发布标准。

**主要改动：**

- **CI 与自动化验证**：在 `.github/workflows/` 增加 `windows-latest` 工作流，运行 Rust 单元测试、Windows Git 集成测试、前端测试与安装包构建。
- **打包与签名**：生成 MSI / NSIS 安装包，明确 Windows 代码签名与 SmartScreen 策略。
- **自动更新**：配置 Tauri Updater（与 macOS Sparkle 平行，同样基于签名清单校验、支持稳定与公测更新通道），扩展发版脚本同步合成 Windows 更新清单并上传 GitHub Releases。
- **文档与官网**：同步更新 [README.md](../README.md)、[README-ZH.md](../README-ZH.md)、[testing.md](testing.md)、[releasing.md](releasing.md) 以及 `website/` 8 语言下载引导与 Windows 差异说明。

**验收标准：**

- 从标签触发的发布流水线可一键产出并校验 macOS 与 Windows 双端安装包及更新清单。

---

### 可选扩展：SSH 直连原生 Windows 服务器（远端主机 B）

完成 Stage 1–8 后，Windows 客户端已可操作本机 Windows 仓库，以及经 SSH 操作 Linux / macOS 服务器（或 Windows 上通过 WSL 暴露的 Linux 环境）仓库。

若需支持客户端经 SSH 直连 **原生 Windows OpenSSH 服务器**（非 WSL），需额外完成以下工作：

- 以单文件静态编译的跨平台 Rust 远端代理替代依赖 `/usr/bin/perl`、`IO::Socket::UNIX`、`POSIX::setsid` 与 `/dev/urandom` 的 `spooky-remote.pl`，按架构与内容摘要自动部署。
- 客户端与服务器间的回调已走 SSH 复用通道内的 `CALLBACK_REQ` / `CALLBACK_RESP` 帧，远端支持原生 Windows OpenSSH 服务器时只需将远端代理的本机回调 IPC（B 侧 `$session/relay.sock`）替换为回环 TCP 或命名管道，并适配 Windows 端进程树终止（Job Object）与回收站操作。

---

## 后续会话协作指引

- **开工前**：先核对本文档 “当前进度总览” 与 [architecture.md](architecture.md)，确认当前所在阶段的前置门禁均已满足，再针对该阶段编写细化需求或实施计划。
- **推进中**：严格遵守 “每次只引入一类高风险变更” 的分阶段顺序，避免在 Stage 2 工具链未稳固前过早展开大规模 Rust 重写。
- **合入后**：每完成一个阶段或关键子里程碑，同步更新本文档的 “当前进度总览” 与受影响的 [architecture.md](architecture.md)、[testing.md](testing.md)、[releasing.md](releasing.md)，确保下一位接手的维护者或会话能直接基于文档无缝续作。
