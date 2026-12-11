# Gerrit 支持路线图

本文档规划 Spooky 完整支持 Gerrit 工作流与代码评审的技术路线、各阶段改动清单与当前进展（关联 Issue [#220](https://github.com/rakuyoMo/Spooky/issues/220)），供跨会话持续推进与进度追踪使用。

## 目标架构

Gerrit 以 “虚拟接收引用推送（`refs/for/<branch>`）、单提交 / 提交链（Change 与 Patch Set）与动态 Label 打分门禁” 为核心，与现有面向 “源分支 → 目标分支” 的 Pull Request / Merge Request 模型存在结构差异。

为在保留现有 GitHub / GitLab 抽象简洁性的同时完整落地 Gerrit 能力，项目采用 **“独立领域模型 + 复用公共传输与比对基础设施”** 的设计，并严格沿用现有四层单向依赖（`SpookyDomain` ← `SpookyEngine` ← `SpookyMacAdapters` ← `Spooky`），兼容 [windows-roadmap.md](windows-roadmap.md) 的跨平台核心演进：

- **领域层（`SpookyDomain/Gerrit/`）**：承载 Gerrit 实例与项目路径解析、Change / Patch Set / Revision / Label 投票矩阵 / 行内评论线程与草稿 / Relation Chain、`refs/for/` 推送选项、`Change-Id` trailer 及推送回执解析，不依赖 Apple 或 UI 框架。
- **引擎层（`SpookyEngine/Gerrit/`）**：承载 Gerrit 账号与远端关联、Changes 列表筛选与偏移分页状态机、Patch Set 切换与比较协同、行内 Draft 评论编辑与批量提交状态机，以及结构化 `OperationDescriptor` 与 `CoreFailure`。
- **适配层（`SpookyMacAdapters/Gerrit/` 及 `Sync/` / `WorkingCopy/`）**：
  - 本机与 SSH 服务器仓库共用的 Git 工作流扩展（`commit-msg` 钩子检测与安装、Push for Review、按 `refs/changes/...` 拉取与检出）；
  - 基于 `HTTPTransportPort` 的 Gerrit REST 客户端（`/a/` 认证前缀、HTTP Basic / Digest 认证、`)]}'` 防 XSSI 前缀剥离、UTC 时间解码与偏移分页）；
  - 面向纯 SSH 环境的 Gerrit SSH 命令通道（29418 端口 `gerrit query` / `gerrit review`）。
- **表现层（`Spooky`）**：提供 `Change-Id` 提交辅助、Push for Review 表单、独立的 Gerrit Changes 主视图、Patch Set 切换与提交链浏览、单栏与两栏 Diff 的行内评论与草稿交互，以及导航、账号设置、Activity 与 8 种语言资源。

```mermaid
flowchart LR
    S1["Stage 1: Gerrit 基础 Git 工作流"] --> S2["Stage 2: 账号认证与 REST 协议层"]
    S2 --> S3["Stage 3: Changes 列表与核心评审"]
    S3 --> S4["Stage 4: 多 Patch Set 对比与提交链"]
    S4 --> S5["Stage 5: Diff 行内评论与草稿"]
    S5 --> S6["Stage 6: 纯 SSH 协议回退与进阶能力"]
    S6 --> S7["Stage 7: 测试矩阵、本地化与官网配套"]
```

## 当前进度总览

> 每次完成一个阶段并合入 `main` 后，同步更新下表状态与对应 PR 编号。

| 阶段 | 里程碑 | 当前状态 | 关联 PR / 进度说明 |
|---|---|---|---|
| **Stage 1** | Gerrit 远端识别与基础 Git 工作流 | 未开始 | `Change-Id` 钩子、Push for Review（`refs/for/`）与 `refs/changes/` 拉取检出 |
| **Stage 2** | Gerrit 账号管理、认证与 REST API 协议层 | 未开始 | 自建实例解析、HTTP Basic / Digest 质询、`)]}'` 前缀与偏移分页 |
| **Stage 3** | Changes 列表、详情与核心评审操作 | 未开始 | 独立 Changes 主视图、动态 Label 投票、Reply / Submit / Abandon 与复用现有 Diff |
| **Stage 4** | 多 Patch Set 切换、增量对比与提交链 | 未开始 | 任意 Patch Set 间增量 Diff 与 Relation Chain 上下游联动 |
| **Stage 5** | Diff 行内评论线程与 Draft 草稿批量发布 | 未开始 | 改造单栏 / 两栏 TextKit 1 Diff 视图承载行内线程与草稿 |
| **Stage 6** | 纯 SSH 协议回退与高级评审能力 | 未开始 | 29418 端口 `gerrit` SSH 命令通道、Checks 插件与 Change Edit |
| **Stage 7** | 测试矩阵、8 种语言本地化与官网配套 | 未开始 | 真实协议夹具、`SPOOKY_GERRIT_TESTS=1` 容器测试、8 语言与手册截图 |

## 固定架构约束

以下约束贯穿整个演进周期，各阶段均须遵守：

1. **守住四层单向依赖与跨平台兼容**：领域模型、解析器与状态机不引入 AppKit、SwiftUI、`UserDefaults` 或本地化文案依赖，确保后续随 [windows-roadmap.md](windows-roadmap.md) 迁入 Rust 核心时无额外清理债务。
2. **本机与 SSH 服务器仓库一视同仁**：所有 Git 命令经 `GitRunner`、仓库内文件与钩子经 `RepositoryFiles` 操作；REST API 经 `HTTPTransportPort` 从本机发起；SSH 29418 命令在服务器仓库场景下由远端机器 B 执行并遵守并发名额限制。
3. **不扭曲既有 Pull Request / Merge Request 模型**：复用 `HostingAccounts` 凭据机制、`RevisionComparisonState`、Diff 排版与 `Activity` 等公共底座，不把 Patch Set、动态 Label 矩阵与行内草稿强塞进仅针对分支 PR / MR 的字段。
4. **凭据与隐私保护**：HTTP 密码与令牌仅经 `SecretStorePort` 存入钥匙串，不进入日志、Activity 记录或错误对象。
5. **分层验证与小步合入**：日常离线单测采用 `HTTPTransportPort` 内存替身、本机裸仓库与真实协议夹具（`Fixtures/`）；真实端到端联调通过显式开启的 `SPOOKY_GERRIT_TESTS=1` 对接官方 `gerritcodereview/gerrit` Docker 容器。
6. **许可证兼容**：新增外部代码或依赖须与 [GPL-3.0](../LICENSE) 兼容并保留必要声明。

---

## 分阶段改动与实施步骤

### Stage 1：Gerrit 远端识别与基础 Git 工作流

**目标**：在不依赖服务端 REST API 的前提下，先解决日常使用 Spooky 向 Gerrit 提交代码、更新 Patch Set 与检出他人评审的核心痛点。

**主要改动：**

- **Gerrit 远端与项目路径识别**：
  - 兼容单段与多段项目名（如 `my-project`、`a/b/c`）、HTTPS 克隆路径中的 `/a/` 认证前缀以及 SSH 默认 29418 端口，调整远端网页地址换算与仓库级 Gerrit 识别（支持手动标记远端为 Gerrit）。
- **`Change-Id` 与 `commit-msg` 钩子管理**：
  - 经 `RepositoryFiles` 检测仓库（含工作树与 SSH 服务器仓库）是否已安装可执行的 `commit-msg` 钩子。
  - 在提交区与仓库设置中提供一键从对应 Gerrit 实例下载安装 `commit-msg` 钩子，或在缺失 `Change-Id` trailer 时给出明确提示与快捷补全。
- **Push for Review（`refs/for/<branch>`）**：
  - 在 `RepositorySync` 中扩展评审推送能力，支持显式拼接目标分支与 Gerrit 推送选项（`topic`、`r`、`cc`、`wip` / `ready`、`private`、`hashtag`、`l=<Label>` 等，兼顾 `%` 魔法分支后缀与 `--push-option`）。
  - 提供专门的 Push for Review 对话框与快捷入口，解析推送 `stderr` 返回的 Change 编号、状态（new / updated）与网页链接，展示在 Activity 记录中并支持直接打开。
- **按 Change / Patch Set 拉取与检出**：
  - 支持输入 Change 编号与 Patch Set 号（或粘贴 Gerrit Change 网址），从远端拉取 `refs/changes/xx/yyyy/zz` 至 `FETCH_HEAD`，并支持检出分支、分离头检出或 Cherry-Pick 到当前分支。

**验收标准：**

- 本机仓库与本机临时裸仓库测试覆盖远端路径识别、推送选项拼接、推送输出解析、`Change-Id` 校验与 `refs/changes/` 拉取检出。
- 服务器仓库（`SPOOKY_REMOTE_TESTS=1`）下的钩子检测与推送路径工作正常，不回退既有 GitHub / GitLab 推送与强推逻辑。

---

### Stage 2：Gerrit 账号管理、认证与 REST API 协议层

**目标**：建立完整的 Gerrit 实例账号管理、HTTP 认证机制与可离线测试的 REST API 协议底座。

**主要改动：**

- **实例与账号模型**：
  - 扩展托管服务实例与认证模型，支持任意私有部署 Gerrit 地址（协议、主机、端口与部署子路径）及 “用户名 + HTTP 密码” 认证模式。
  - 在 Settings → Accounts 中支持添加、重新认证、更新与删除 Gerrit 账号；添加时调用 `GET /a/accounts/self` 校验凭据并读取用户信息。
- **HTTP Basic / Digest 认证与 Git 凭据联动**：
  - 扩展 `HTTPTransportPort` / `URLSessionHTTPTransport` 支持 HTTP Basic 与 HTTP Digest 认证（正确处理 401 `WWW-Authenticate` 质询，不把凭据写进磁盘缓存或 Cookie）。
  - 接入 `AccountGitCredentials`，使关联到已登录 Gerrit 账号的 HTTPS 远端在拉取与推送时自动复用钥匙串中的用户名与 HTTP 密码。
- **Gerrit REST 协议客户端**：
  - 统一处理 `/a/` 认证前缀、自动剥离响应开头的 `)]}'\n` 防 XSSI 标记、解析 Gerrit UTC 时间戳（`yyyy-MM-dd HH:mm:ss.SSSSSSSSS`）、基于 `S` / `n` 与 `_more_changes` 实现偏移分页，并将纯文本错误响应映射到结构化 `CoreFailure`。
  - 支持与仓库远端的自动匹配、多账号选择与手动关联持久化。

**验收标准：**

- 基于 `HTTPTransportPort` 内存替身的单元测试完整覆盖 Basic / Digest 质询、XSSI 剥离、时间解码、偏移分页与 401 / 403 / 404 / 409 / 5xx 错误分类。
- 对接真实 Gerrit Docker 容器验证账号登录校验、多实例匹配与 HTTPS Git 凭据回调。

---

### Stage 3：Changes 列表、详情与核心评审操作

**目标**：在 Spooky 内提供面向 Gerrit 的 Changes 主视图与评审管理闭环（此阶段复用现有只读 Diff，不改造 Diff 引擎）。

**主要改动：**

- **无头状态机（`SpookyEngine/Gerrit/`）**：
  - 管理远端切换、内置常用筛选（Open / Incoming / Outgoing / WIP / Merged / Abandoned）与自定义 Gerrit 查询串、偏移分页加载、所选 Change 详情与投票刷新。
- **Changes 列表与详情界面**：
  - 侧边栏与紧凑导航栏在识别到 Gerrit 远端时呈现 Changes 入口，接入 `ViewReference`（后退 / 前进、窗口恢复、`spooky://` 链接）与常规 / 极窄（820 pt）双版式。
  - 详情页展示标题、完整提交信息、作者、项目与目标分支、Topic、WIP / Private 徽标、Submittable / Mergeable 状态、动态 Label 投票矩阵（按服务端返回的 `permitted_labels` 与分值范围渲染）以及评审消息时间线（含 CI 机器人验证结果）。
  - 复用 `RevisionComparisonState` 与按需拉取机制，在仓库所在机器上比较当前 Patch Set 与基准提交的改动。
- **核心评审写操作**：
  - 支持 Reply（总评消息 + 动态 Label 投票，含投票权限校验）、Submit（合入后自动获取目标远端）、Abandon / Restore、切换 WIP / Ready、编辑 Topic 与 Hashtags、添加或移除 Reviewer / CC、服务端 Rebase 与 Cherry-Pick。
  - 全部 API 读写操作以结构化 `OperationDescriptor` 记录进 Activity。

**验收标准：**

- `SpookyEngineTests` 与 `SpookyTests` 覆盖筛选切换、分页去重、权限驱动的按钮可用性、动态 Label 渲染与操作失败回滚。
- 在真实 Gerrit 容器中跑通 “推送 Change → 切换账号打 `Code-Review +2` 与 `Verified +1` → Submit 合入 → 本地刷新” 全闭环。

---

### Stage 4：多 Patch Set 切换、增量对比与提交链（Relation Chain）

**目标**：补齐 Gerrit 区别于 PR / MR 的核心版本迭代与堆叠提交浏览体验。

**主要改动：**

- **多 Patch Set 管理**：
  - 详情页提供 Patch Set 列表与选择器，展示每个 Patch Set 的类型（Rework / Trivial Rebase / No Code Change 等）、上传时间、提交哈希与修改文件摘要。
  - 支持将任意历史 Patch Set 拉取到仓库所在机器，并一键检出、摘取或打开查看。
- **Patch Set 间增量对比（Base vs. PS_N / PS_M vs. PS_N）**：
  - 在 Changeset 视图顶部增加对比基准选择器，支持对比 “基准提交 → 指定 Patch Set” 以及 “任意两个 Patch Set 之间” 的增量 Diff，清晰标识由 Rebase 引发的父提交变化。
- **提交链（Relation Chain）**：
  - 调用 `GET /a/changes/{id}/revisions/{rev}/related` 获取上下游依赖链，在详情侧栏或顶部展示链中全部 Change 的状态、当前所处位置与合并依赖顺序。
  - 支持在链内一键切换查看相邻 Change，并支持将整条提交链的末端一次检出到本地。

**验收标准：**

- 离线夹具与真实容器测试覆盖多轮 Amend 产生的多个 Patch Set 增量对比，以及 3 个以上串联提交构成的 Relation Chain 展示与跳转。

---

### Stage 5：Diff 行内评论线程与 Draft 草稿批量发布

**目标**：打通 Gerrit 最核心的代码级评审工作流，在单栏与两栏原生 Diff 视图中直接阅读、回复和起草行内评论。

**主要改动：**

- **行内评论与草稿状态机**：
  - 拉取并聚合 `comments`、`robot_comments` 与当前用户 `drafts`，按文件路径、比较侧（Parent / Base / 指定 Patch Set）、行号或字符选区归并为有序评论线程，维护 Resolved / Unresolved 状态。
  - 支持行内 Draft 的新建、编辑、保存、删除与快速回复（Done / Reply），实时同步未发布草稿数量。
- **原生 Diff 渲染层扩展（高风险核心改动）**：
  - 扩展基于 TextKit 1 的单栏分块 Diff 与两栏 Diff（`DiffSideBySideBlock` 与 `DiffScrollMap` 虚拟同步滚动），在目标代码行下方插入内联评论线程与草稿编辑卡片。
  - 确保评论卡片展开 / 收起时两栏行号与改动组虚拟坐标保持严格同步，不影响文本选择、复制、语法着色、不可见字符显示与大文件分块懒加载。
- **统一 Reply 批量发布面板**：
  - 在 Reply 面板中汇总当前 Change 的全部未发布 Draft，支持预览与勾选发布范围，并与总评消息、Label 投票通过单次 `POST /a/changes/{id}/revisions/{rev}/review` 原子提交。

**验收标准：**

- 覆盖单栏与两栏模式下行内线程挂载、滚动同步、草稿增删改、Resolved 状态切换与批量发布的自动化测试。
- Release 构建下核对 `SPOOKY_PERFORMANCE_TESTS=1` 与大 Diff 渲染性能，确认无明显掉帧或内存退化。

---

### Stage 6：纯 SSH 协议回退与高级评审能力

**目标**：覆盖仅开放 SSH 29418 端口的内网 Gerrit 部署，并补齐高阶代码评审特性。

**主要改动：**

- **Gerrit SSH 命令通道**：
  - 封装 `gerrit query --format=JSON --current-patch-set --patch-sets --comments`、`gerrit review`（打分、总评、Submit、Abandon / Restore）与 `gerrit set-reviewers` 等核心命令。
  - 严格复用 `~/.ssh/config` 主机别名、`ForwardAgent=no` 与非交互执行约束；本机仓库由本机发起 SSH 命令，服务器仓库经既有远端连接在服务器 B 上执行并遵守 `RepositoryOperationQueue` 并发名额。
  - 在账号与远端设置中支持选择传输方式（REST API / SSH）或在无 HTTP 权限时平滑降级。
- **进阶评审能力**：
  - 适配 Gerrit Checks 插件接口（存在时展示检查状态与外链；不存在时平滑回退至 `Verified` 等投票与机器人消息）。
  - 支持 Change Edit（在线修改提交信息与文件并发布为新 Patch Set）、冲突状态提示与 Gerrit 3.x 多版本字段兼容。

**验收标准：**

- 使用真实 `gerrit query --format=JSON`（逐行 JSON 流）输出夹具验证解析器与边界错误处理。
- 在 Gerrit Docker 容器禁用 HTTP 认证后，经 29418 端口 SSH 通道跑通列表、详情、投票与合入流程。

---

### Stage 7：测试矩阵、8 种语言本地化与官网配套

**目标**：补齐长期回归保障、多语言界面与用户文档，达到公开发布质量标准。

**主要改动：**

- **真实夹具与容器集成测试**：
  - 在 `Tests/SpookyKitTests/Fixtures/` 中补充真实 Gerrit REST 响应、SSH JSON 输出与 `git push` 回执夹具。
  - 新增默认跳过的显式测试套件 `SPOOKY_GERRIT_TESTS=1`，基于官方 `gerritcodereview/gerrit` Docker 镜像（`DEVELOPMENT_BECOME_ANY_ACCOUNT` 开发模式）自动化验证多账号推送、评审、行内草稿与合入，并在 [testing.md](testing.md) 中登记开启方式。
- **8 种语言本地化**：
  - 同步更新 `Sources/Spooky/Resources/` 下 `en`、`zh-Hans`、`zh-Hant`、`ja`、`ko`、`de`、`fr`、`es` 全部文案与错误本地化，确保 `LocalizationTests` 零缺键与参数一致。
- **文档与官网**：
  - 同步更新 [architecture.md](architecture.md)、[README.md](../README.md)、[README-ZH.md](../README-ZH.md)、`HelpArticle` 及 `website/` 8 语言用户手册与浅色 / 深色双外观截图，通过 `mise run website:build` 全量校验。

**验收标准：**

- `mise run swift:lint`、`mise run build`、`mise run test`、`SPOOKY_GERRIT_TESTS=1` 与 `mise run website:build` 全部通过。
- 本机仓库与 SSH 服务器仓库在浅色 / 深色外观、常规 / 极窄版式下完成实机界面操作与截图核对。

---

## 后续会话协作指引

- **开工前**：先核对本文档 “当前进度总览”、[architecture.md](architecture.md) 与 [windows-roadmap.md](windows-roadmap.md)；若开工时核心已进入 Rust 迁移阶段，按当时领域与协议层的所在位置选址实现，避免在旧层重复建设。
- **推进中**：按阶段顺序小步合入，先交付无侵扰的 Stage 1–3 核心闭环，再攻克高风险的 Stage 5 Diff 渲染层改造，避免跨阶段耦合导致回归面失控。
- **合入后**：每完成一个阶段或子里程碑，同步更新本文档 “当前进度总览”、关联 Issue [#220](https://github.com/rakuyoMo/Spooky/issues/220) 以及受影响的 [architecture.md](architecture.md) 与 [testing.md](testing.md)。
