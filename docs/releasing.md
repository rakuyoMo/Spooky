# 发布

## 版本号

- 版本号写在 `Sources/Spooky/Info.plist`：`CFBundleShortVersionString` 是对外版本号，`CFBundleVersion` 是正整数构建号
  - 构建号每次发布由 `mise run release` 增加 `1`，跨版本持续递增、从不回退；更新按它比较新旧
- 对外版本号：稳定版为 `X.Y.Z`，公测版为 `X.Y.Z-beta.N`，内测版为 `X.Y.Z-alpha.N`，如 `1.2.0`、`1.2.0-beta.1`、`1.2.0-alpha.1`
  - `X.Y.Z` 三段与序号 `N` 都是不带前导零的整数，`N` 从 `1` 开始，不带 `v`
- 1.0.0 之前，完成里程碑 Mn 的 PR 把 `CFBundleShortVersionString` 改为 `0.n.0`，如 M5 为 `0.5.0`、M10 为 `0.10.0`
- 1.0.0 由维护者确认后手动发起发布，见 “发布流程”

## 发布流程

每个版本按版本号发往一个通道，对应 Settings → Updates 的三个选项：

- `stable`：稳定版，所有用户都会收到
- `beta`：公测版，选了公测版或内测版的用户会收到
- `development`：内测版，只有选了内测版的用户会收到

发布一个新版本：

1. 写这一版的更新说明，放在 `docs/release-notes/<版本号>/`，见 “更新说明”；可以先合并进 `main`，也可以留在工作区，由下一步带进发布提交
2. 在 `main` 上运行 `mise run release <版本号>`；脚本先检查以下各项，任一不满足就报错退出，不做任何改动：
   - 版本号符合 “版本号” 一节的写法
   - Info.plist 的当前构建号是正整数
   - 这一版的更新说明齐全：每种语言一份，都有内容
   - 标签 `v<版本号>` 在远端不存在
   - 当前在 `main` 分支，除 `docs/release-notes/<版本号>/` 下的新增或改动外工作区干净，本地 `main` 与 `origin/main` 一致
   - `gh` 已登录，`origin` 是本仓库而不是 fork：fork 的 PR 拿不到发布所需的写权限
   - 本地与远端都没有 `release/<版本号>` 分支
3. 检查通过后，脚本切出 `release/<版本号>` 分支，把 Info.plist 的版本号改成这一版、构建号增加 `1`，连同这一版的更新说明一起提交并推送，再向 `main` 开 release PR
   - PR 标题为 `release: <版本号>`
   - 推送或开 PR 失败时，脚本删掉本机与远端的发布分支，更新说明留在工作区
4. 标题以 `release:` 开头的 PR 由 “发布检查” workflow（运行在 `ubuntu-latest`）调用 `scripts/release/check-release.sh`（使用 Python 标准库 `plistlib` 解析 `Info.plist`）：核对标题格式、Info.plist 的版本号与标题一致、构建号比 `main` 增加 `1`、更新说明齐全、远端没有同名标签；改标题时也会重新检查
   - 仅改版本号 / 构建号与更新说明的 release PR，以及其合入 `main` 后的推送，在基准提交的 `main` CI 已通过时跳过重型 CI job
5. 检查通过后合并 PR；“发布” workflow（开启 `SPOOKY_MACOS_SELF_HOSTED=true` 时运行在本机 Tart 临时 VM 并以只读方式从宿主机本地共享目录恢复 SwiftPM 与 Cargo 依赖缓存，否则回退 GitHub 托管机 `xcode-27` 与云端依赖缓存）对合并提交再做一次同样的检查，不恢复任何编译产物并从空构建目录干净编译打包，然后：
   - 分别构建 `arm64`（Apple 芯片）与 `x86_64`（Intel）两份独立单架构发布包，压缩为 `Spooky-<版本号>-arm64.zip` 与 `Spooky-<版本号>-x86_64.zip`，并分别生成签名的更新清单 `appcast.xml` 与 `appcast-x86_64.xml`，每种语言的更新说明都嵌在对应清单里
   - 同一次编译的两份调试符号分别压缩为 `Spooky-arm64.dSYM.zip` 与 `Spooky-x86_64.dSYM.zip`：发布的 App 去掉了可执行文件的符号表，崩溃报告里 Spooky 的栈帧只有地址，用对应架构的 dSYM 还原成函数名
   - 在合并提交上打标签 `v<版本号>`，创建同名的 GitHub Release：正文是这一版的 `en.md`，附上全部 6 个资产（双架构更新包、双份更新清单与双份调试符号）；稳定版标为 latest，公测版与内测版标为 pre-release
   - 公测版与内测版的两份清单分别从最新稳定版附带的 `appcast.xml` 与 `appcast-x86_64.xml` 合成，带上更稳定的各通道里最新的条目（若最新稳定版尚未附带 `appcast-x86_64.xml`，则跳过 `x86_64` 的上一份清单）；Release 建好后，再一同换掉最新稳定版附带的 `appcast.xml` 与 `appcast-x86_64.xml`
   - 还没有稳定版时，公测版与内测版的清单无处可放，workflow 报错退出，不发布

job 没分配到 macOS 机器而失败的运行会自动重跑，等它结束即可，见 [测试](testing.md)。其余的失败到仓库的 Actions 页面查看原因，修好后再运行一次 `mise run release <版本号>`。只有最后换清单的一步失败时，Release 已经建好：从它取下 `appcast.xml` 与 `appcast-x86_64.xml`，用如下命令换到最新的稳定版上：

```sh
gh release upload <最新稳定版标签> appcast.xml appcast-x86_64.xml --clobber
```

也可以对协作 Agent（Claude Code、Codex、Antigravity 等）说 “发布 1.2.0” “发布 1.2.0-beta.1”，由 [`release` skill](../.agents/skills/release/SKILL.md) 走完起草更新说明、开 PR、等检查、合并、等发布的全过程。

## 更新签名

- 更新包与更新清单都用 Sparkle 的 EdDSA 私钥签名；App 只接受签名的更新清单，下载的更新包先验证签名再解压安装，签名不符时不安装、保留当前版本
- 私钥须与 Info.plist 的 `SUPublicEDKey` 配对，由 Sparkle 的 `generate_keys` 管理；只存于仓库 secret `SPARKLE_PRIVATE_KEY` 与维护者本机钥匙串的 `com.rakuyo.spooky` 账户，不进仓库
- App 按架构从标为 latest 的 Release（即最新稳定版）读取对应更新清单：Apple 芯片（`arm64`）读取 `appcast.xml`，Intel（`x86_64`）读取 `appcast-x86_64.xml`；pre-release 不能标为 latest，所以公测版与内测版发布时一并换掉这两份清单
- 本机先按架构运行 `mise run bundle`（或 `./scripts/bundle/bundle.sh --arch <arm64|x86_64> --output-dir <目录>`），再运行 `scripts/release/appcast.sh [--arch <arm64|x86_64|native>] [--app <App 路径>] [--output-dir <输出目录>] [<上一份更新清单>]`（默认本机架构可通过 `mise run appcast [<上一份更新清单>]` 运行），生成对应架构的 `Spooky-<版本号>-<架构>.zip` 与签名更新清单；通道按 Info.plist 的版本号取

## 更新说明

每个版本的更新说明放在 `docs/release-notes/<版本号>/`，公测版与内测版也各有一份；每种语言一份：`en.md` `zh-Hans.md` `zh-Hant.md` `ja.md` `ko.md` `de.md` `fr.md` `es.md`，与 `Sources/Spooky/Resources/` 下的 `.lproj` 同名。

- `mise run appcast` 把每份说明嵌进签名的更新清单，App 的更新窗口按用户的语言显示其中一份
- 打包时 `docs/release-notes/` 下各版本的说明都放进 App，Help › What's New 按版本从新到旧列出，所以发过的版本的说明一直留在仓库里；同一个 `X.Y.Z` 的稳定版排在它的公测版与内测版之前
- `en.md` 同时是 GitHub Release 的正文
- `scripts/release/check-release.sh` 检查每份都存在且有内容：发版脚本、“发布检查” 与 “发布” 两个 workflow 都调用它

### 写法

- 写给用户看：只写用户能感知的改动
  - 不写 PR 编号与链接
  - 不写文档、CI、测试、重构这类与 App 行为无关的改动
- 写这一版的用户还没见过的改动：稳定版从上一个稳定版算起，公测版从上一个公测版或稳定版算起，内测版从上一个版本算起
- 不写顶层标题：更新窗口、What's New 与 GitHub 都会显示版本号
- 按类别分节，节标题用 `###`，取下表中该语言的叫法，只保留有内容的节；每条列表项写一个改动
- Markdown 只用 `###` 标题、无序列表、粗体、链接
- 界面上的叫法与该语言的 `Localizable.strings` 一致
- `zh-Hans` `zh-Hant` 按 [AGENTS.md](../AGENTS.md) 的 “中文行文” 一节；`ja` `ko` 的引号等写法照各自 `Localizable.strings` 的现有用法
- `de` `fr` `es` 与 `en` 一样用粗体标出界面上的叫法；`de` 的 `…` 之前，`fr` 的 `:` `;` `!` `?` 之前与 `« »` 之内，用不换行空格（U+00A0），免得它们被折到行首

| 语言 | 新增 | 改进 | 修复 |
|---|---|---|---|
| `en` | New | Improved | Fixed |
| `zh-Hans` | 新增 | 改进 | 修复 |
| `zh-Hant` | 新增 | 改進 | 修正 |
| `ja` | 新機能 | 改善 | 修正 |
| `ko` | 새 기능 | 개선 | 수정 |
| `de` | Neu | Verbessert | Behoben |
| `fr` | Nouveautés | Améliorations | Corrections |
| `es` | Novedades | Mejoras | Correcciones |
