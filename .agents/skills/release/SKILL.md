---
name: release
description: >-
  发布 Spooky 的新版本：检查发布前置条件、按规范起草八种语言的更新说明、用 mise run release 开 release PR、等待检查通过后合并，再等待 GitHub Actions 创建 GitHub Release。
  当用户要求发布新版本时使用，例如 “发布 1.2.0” “发布 1.2.0-beta.1” “发个 1.2.0 公测版” “release 1.2.0”。
---

# 发布新版本

## 总则

- 全程用中文与用户沟通；命令输出与报错原文保持原样
- 所有命令都在仓库根目录执行
- 严格按步骤顺序执行：不跳过检查，不在检查失败或未完成时合并，不自行修改 `Sources/Spooky/Info.plist` 或手动建分支、打标签、创建 Release 来绕过 `mise run release` 与 workflow
- 每一步的结果都如实报告：失败就附带报错原文或链接并停止，不略过，不把失败或超时说成成功
- 等 CI 与发布 workflow 通常耗时数分钟，可能超过单条命令的超时上限：
  - 当前环境支持后台任务或异步通知时，把等待类命令放到后台运行并等待完成，不空转轮询
  - 命令超时不代表检查或发布失败：重新查询状态或继续监听，直到有明确结论
- 检查或发布的 job 没分配到 macOS 机器时，GitHub 约 15 分钟后把它取消，这次运行记为失败；“重跑未分配到机器的 job” workflow 随后自动重跑它，同一次运行最多跑 5 次。运行失败时先用下面的命令判断，输出 `true` 说明未成功的 job 全都一步没执行：

  ```bash
  gh run view <运行 ID> --json jobs --jq '[.jobs[] | select(.conclusion != "success" and .conclusion != "skipped")] | length > 0 and all(.conclusion == "cancelled" and (.steps | length) == 0)'
  ```

  - 输出 `true`，且 `gh run view <运行 ID> --json attempt --jq .attempt` 小于 `5`：等到 `attempt` 增加，再回到原来的等待命令；约 2 分钟后仍未增加时按失败处理
  - 输出 `false`，或已是第 5 次：按失败处理
- 涉及 `git fetch`、`git push`、`gh` 的命令需要网络与 GitHub 认证；若当前环境受沙箱限制，按环境支持的方式申请权限后执行

## 1. 确定版本号

- 从用户消息或调用时附带的参数中提取版本号，不带前缀 `v`：
  - 稳定版：`X.Y.Z`
  - 公测版：`X.Y.Z-beta.N`
  - 内测版：`X.Y.Z-alpha.N`
- “公测版” “测试版” 对应 `X.Y.Z-beta.N`，“内测版” “开发版” 对应 `X.Y.Z-alpha.N`；未提及通道时为稳定版
- 未给出完整版本号时（包括只说了公测或内测、未给出序号 `N`），直接向用户询问；不得自行推断 “下一个版本”

## 2. 准备更新说明

这一版的更新说明放在 `docs/release-notes/<版本号>/`，每种支持语言一份 Markdown。先运行发布检查：

```bash
./scripts/release/check-release.sh <版本号>
```

按结果分流：

- 退出码为 `0`：更新说明已齐全且前置检查通过，直接进入第 3 步（除非用户明确要求重新起草或修改）
- 退出码非 `0`，且报错只涉及更新说明不全（`的更新说明不全`）：按下方 “起草” 步骤处理
- 其它报错（版本号格式、构建号、远端已有同名标签、远端查询失败等）：把报错原文告诉用户并停止

### 起草

1. 先阅读 `docs/releasing.md` 的 “更新说明” 一节与 `AGENTS.md` 的 “中文行文” 一节，严格遵循其中的格式、分类标题与排版规范；界面叫法对照 `Sources/Spooky/Resources/<语言>.lproj/Localizable.strings`，也可参考 `docs/release-notes/` 下已有版本的写法。

2. 取得远端最新的 `main` 与标签：

```bash
git fetch origin
```

3. 按版本类型在 `origin/main` 上找起算的基准标签（稳定版找最近稳定版，公测版找最近公测版或稳定版，内测版找最近任一版本）：

```bash
# 稳定版
git describe --tags --abbrev=0 --match 'v*' --exclude 'v*-*' origin/main

# 公测版
git describe --tags --abbrev=0 --match 'v*' --exclude 'v*-alpha.*' origin/main

# 内测版
git describe --tags --abbrev=0 --match 'v*' origin/main
```

若命令返回非零（仓库尚无匹配标签），第 4 步的日志范围去掉 `<标签>..`，直接针对 `origin/main` 查询。

4. 列出此后合并进 `main` 的 PR；从提交标题 `Merge pull request #<编号> from …` 中取出 PR 编号，并逐个读取标题与描述：

```bash
git log --first-parent --merges --format=%s <标签>..origin/main
gh pr view <PR 编号> --json title,body
```

若存在非 merge 提交（或没有 merge 提交），同时检查这些提交以免遗漏改动：

```bash
git log --first-parent --no-merges --format='%h %s' <标签>..origin/main
```

5. 在 `docs/release-notes/<版本号>/` 下写出全部八份文件，**不要提交**（留在工作区由下一步脚本带进发布提交）：

`en.md`、`zh-Hans.md`、`zh-Hant.md`、`ja.md`、`ko.md`、`de.md`、`fr.md`、`es.md`

6. 写完后重跑发布检查，确认退出码为 `0`；若仍有报错，先修正再继续：

```bash
./scripts/release/check-release.sh <版本号>
```

7. 把 `zh-Hans.md` 的完整内容展示给用户，并说明另外七份文件的路径，等待用户确认后再进入第 3 步；若用户提出修改，同步改到八份文件里并重跑发布检查。
   - 仅当用户在本次请求一开始就明确表示无需确认（如 “不用问” “直接发”）时，才跳过确认。

## 3. 开 release PR

```bash
mise run release <版本号>
```

- 失败：把脚本的输出与报错原文告诉用户并停止；说明更新说明仍留在工作区的 `docs/release-notes/<版本号>/`，修好后重试时会自动使用
- 成功：从输出的 `已创建 PR：<PR 链接>` 中提取 PR 链接与链接末尾的 PR 编号

## 4. 等检查

```bash
gh pr checks <PR 编号> --watch
```

- 刚创建的 PR 可能尚未登记检查：若返回 `no checks reported` 或检查列表为空，间隔约 15–30 秒重试（使用当前环境支持的等待方式，最多约 2 分钟）；若始终未出现检查项，如实报告用户并停止
- 若命令超时但检查仍在进行，继续用 `gh pr checks <PR 编号> --watch` 或 `gh pr checks <PR 编号>` 跟进，直到所有检查有明确结论
- 任一检查失败：用 `gh pr checks <PR 编号> --json name,bucket,link` 取失败检查项的链接，链接里 `/actions/runs/` 后面是运行 ID；按总则判断是不是没分配到机器，是则等它重跑后继续本步
- 其余的失败：报告失败的检查项名称与链接，停止，**不合并**

## 5. 合并

- 全部检查通过后，向用户报告 PR 链接与检查结果，询问一次是否合并
  - 仅当用户在本次请求一开始就明确说了 “直接合并” “不用问” 之类的话时，才跳过询问
- 用户同意后，用 merge commit 合并并删除发布分支（不使用 `--squash` 或 `--rebase`）：

```bash
gh pr merge <PR 编号> --merge --delete-branch
```

- 合并失败：把报错原文告诉用户并停止

## 6. 等发布

合并后，`release.yml` workflow 会对这个 PR 运行一次。先取得 PR 最后一个提交的 SHA：

```bash
gh pr view <PR 编号> --json headRefOid --jq .headRefOid
```

再按该 SHA 找到这次 workflow 运行：

```bash
gh run list --workflow release.yml --commit <提交 SHA> --json databaseId,url
```

- 返回空列表 `[]` 说明运行尚未登记：间隔约 10–15 秒重试（最多约 2 分钟）；仍未出现时如实报告用户并停止
- 找到运行 ID 后监听直至结束：

```bash
gh run watch <运行 ID> --exit-status
```

- 若命令超时，用 `gh run view <运行 ID> --json status,conclusion,url` 或再次运行 `gh run watch <运行 ID> --exit-status` 跟进，直到 `status` 为 `completed`
- 运行失败时按总则判断是不是没分配到机器，是则等它重跑后再次监听

## 7. 报告结果

成功（`conclusion` 为 `success`）：获取 GitHub Release 链接并提供给用户：

```bash
gh release view v<版本号> --json url --jq .url
```

失败：提供 Actions 运行链接，并说明：

- PR 已合并，但本次发布未完成
- 若在构建或创建 Release 前失败：修好失败原因后，再说一次 “发布 `<版本号>`” 即可重发
- 若 Release 已建好、仅最后替换最新稳定版更新清单失败：按 `docs/releasing.md` 中的说明从刚建好的 Release 取下 `appcast.xml` 与 `appcast-x86_64.xml` 并手动换上
