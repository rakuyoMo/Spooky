---
title: "查看与挑选改动"
description: "查看文件里改了什么，调整 Diff 的显示方式，按文件、按块、按行暂存与丢弃改动。"
---

在工作区里选中一个文件，右边一栏就显示它的 Diff，也就是逐行列出改了什么。在这里可以只暂存属于下一个提交的部分，把不要的扔掉。

## 看懂 Diff {#read}

Diff 分成一个个块。块是一组改动的行，前后带几行没改的内容。块的标题行写明这一块在文件里的位置。

- 新增的行是绿色，删掉的行是红色。行号有两列，分别对应文件的旧版与新版。在 :ui[diff.view.sideBySide] 视图里，每栏只显示本栏的行号，贴着中间。
- 文件既有已暂存的改动，也有没暂存的改动时，用这一栏顶部的 :ui[working.unstaged] 与 :ui[working.staged] 切换。没有改动的一侧是灰的。
- Diff 下面的底栏显示一共几个块，增加和删除了多少行。
- 图片的 Diff 显示新旧两张图，包括用 [Git LFS](/guide/advanced/lfs/#images) 存的图片。:ui[diff.twoUp] 把两张并排放，:ui[diff.oneUp] 一次显示一张，在 :ui[diff.old] 与 :ui[diff.new] 之间切换。LFS 对象还没下载时，显示 :ui[diff.imageLFSUnavailable]。

::screenshot[图片 Diff 的并排视图：棋盘格上左右摆着一张 WebP 图片的旧版与新版，下方各自标出像素尺寸和文件大小，底栏是 “并排” 与 “单张” 切换按钮。]{name="diff-image" frame="closeup"}

特别大的 Diff 会让窗口变慢，所以 Spooky 先问一句：:ui[working.largeDiff]点 :ui[working.showDiff] 就能看到。大小的上限是 :ui[app.name > settings.title] › :ui[settings.general] 里的 :ui[working.diffThreshold]，默认 20,000 kB，见 [历史与 Diff](/guide/settings/general/#history)。

## 单栏与两栏 {#views}

Diff 有两种视图：

- :ui[diff.view.unified] 把旧行与新行排在同一栏里：每处改动先是删掉的行，接着是新增的行。这是默认的视图。
- :ui[diff.view.sideBySide] 把旧版放在左边、新版放在右边。两栏各自从上往下连续排，中间不垫空行。

::screenshot[排在一栏里的 Diff：删掉的行是红色，下面接着绿色的新增行。]{name="diff-unified" frame="closeup"}

::screenshot[同一处改动排成两栏：左边是旧版，右边是新版。改过的行是蓝色，中间各有一条色带连起两栏，改动的词在各自行内高亮显示。新加的类是绿色，左栏对应处是一条细线。]{name="diff-side-by-side" frame="closeup"}

在 :ui[diff.view.sideBySide] 视图里：

- 一组改动只删了行时是红色，只加了行时是绿色，两边都有行时是蓝色。
- 中间有一条色带，把同一组改动在两栏里的行连起来。一边没有行时，这一边在对应的位置画一条同色的细线。
- 蓝色的一组里，改动的词按删除、新增、修改分别用红、绿、蓝色突出显示，其余部分颜色较淡。整组都变了时不单独标词。图中 `Number(windSpeed)` 改成了 `numeric(line, "wind speed", windSpeed)`，蓝色高亮会随着改动的词延伸到折行后的部分。
- 两栏一起滚，只有一条滚动条。同一组改动里，较短的一栏停住等另一栏，两栏的这一组在上方约三分之一处对齐。
- 不显示块的标题行。两个块之间没改的行折叠成一行，一条波浪线横贯这一行，比如 :ui[diff.unchangedLines]{1="12"}。点一下，这些行就在原处展开。

要切换，从 :ui[menu.view > diff.viewMenu] 里选一种。也可以打开 :ui[app.name > settings.title] › :ui[settings.text]，在 :ui[text.diffView] 一行点一张图，或者在 [工具栏按钮](/guide/settings/integration/#toolbar-buttons) 的脚本里运行 `spooky diff-view`。

选好的视图到处都生效：所有仓库、工作区和历史里都一样。有两处的 Diff 始终是 :ui[diff.view.unified]：

- 合并提交的变更集，在 :ui[history.mergeDiff] 选了 :ui[history.mergeDiff.mergedFilePaths] 的时候。见 [变更集](/guide/history/commit-details/#changeset)。
- :ui[app.name > settings.title] › :ui[settings.themes] 里的预览

## Diff 的显示选项 {#options}

最常改的几个选项在 Diff 下面的底栏上：

- 左端有两个按钮。把指针停在按钮上，可以看到它的名称。
  - :ui[diff.ignoreWhitespace] 隐藏只动了空格与制表符的改动。文件里没有别的改动时，Diff 显示 :ui[diff.onlyWhitespace]
  - :ui[diff.showEntireFile] 显示整个文件，改动留在原处。它只对正在看的这个 Diff 生效。
- 右端的 :ui[diff.context] 决定每处改动前后显示几行没改的内容，默认 3 行。也可以从 :ui[menu.view > diff.contextMenu] 里选。

空白与上下文这两项到处都生效：所有仓库、工作区和历史里都一样。

更多选项在 :ui[app.name > settings.title] › :ui[settings.text] 里：

| 设置 | 作用 |
|---|---|
| :ui[text.diffView] | Diff 排成一栏还是两栏，见 [单栏与两栏](#views) |
| :ui[text.enableSyntaxColoring] | 按代码的语言着色。默认打开 |
| :ui[text.syntaxColoringInDiffs] | Diff 里也用语法着色。默认打开 |
| :ui[text.showInvisibles] | 用符号显示空格、制表符与换行 |
| :ui[text.tabWidth] | 一个制表符占几个空格宽 |

这几项的详细说明见 [文本](/guide/settings/appearance/#text)。颜色来自主题，见 [主题](/guide/settings/appearance/#themes)。

## 暂存整个文件 {#stage-file}

暂存就是挑出哪些改动进入下一个提交。暂存整个文件，用下面任一种做法：

- 勾选文件前面的复选框。这个文件在选中的范围里时，所有选中的文件一起暂存。
- 选中文件，按 <kbd>空格</kbd>。所选的文件有没暂存的改动时，空格键暂存它；否则取消暂存。
- 点列表上方的 :ui[working.stageAll]，或选 :ui[workspace.title > working.stageAllMenu]（<kbd>⇧⌘E</kbd>）。

取消暂存：取消勾选复选框，再按一次 <kbd>空格</kbd>，或选 :ui[workspace.title > working.unstageAllMenu]（<kbd>⌥⇧⌘E</kbd>）。全部暂存以后，:ui[working.stageAll] 按钮会变成 :ui[working.unstageAll]。只暂存了一部分时，按住 <kbd>⌥</kbd> 也能让它变过来。

## 暂存块 {#chunks}

每个块的标题行右端都有按钮：

- :ui[working.unstaged] 一侧：:ui[working.discardChunk] 与 :ui[working.stageChunk]
- :ui[working.staged] 一侧：:ui[working.unstageChunk]

点了以后，这一块马上移到另一侧，文件里其余的改动不动。

:ui[diff.view.sideBySide] 视图里没有块的标题行，改用每组改动首行行号旁边的图标：

- 在 :ui[working.unstaged] 一侧：左栏的 » 丢弃这组改动，右栏的 + 暂存它。
- 在 :ui[working.staged] 一侧：右栏的 − 取消暂存它，左栏没有图标。

把指针停在图标上，可以看到它的作用，比如 :ui[working.stageGroup]。用不了的图标颜色变淡。

## 暂存行 {#lines}

一个块里混着属于不同提交的改动时，可以只暂存其中几行。

1. 点一行改动的行号，选中这一行。再点一次就取消选中。
2. 想多选几行，接着点它们的行号。在行号上拖过去，可以选中连续的几行；按住 <kbd>⇧</kbd> 再点，会选中中间的每一行。
3. 点块标题行上的 :ui[working.stageLines]。

::screenshot[src/readings.ts 的 Diff 里的一个块。用行号选中了五行，块的标题行上是 “丢弃所选行” 与 “暂存所选行” 两个按钮。]{name="staging" frame="closeup"}

只有改动的行能选中。每个块各有各的选择，块上的按钮只对这一块里选中的行起作用。在 :ui[working.staged] 一侧，按钮是 :ui[working.unstageLines]。

在 :ui[diff.view.sideBySide] 视图里，删掉的行点左栏的行号，新增的行点右栏的行号。有几点不一样：

- 在行号上拖过去时，只选中按下的那一栏里的行。
- 按住 <kbd>⇧</kbd> 再点时，两次点的行在同一栏，只选中这一栏里中间的行；不在同一栏，两栏里中间的行都选中。
- 没有块上的按钮。一组改动的图标只对这组里选中的行起作用，名称也随之变化，比如 :ui[working.stageLines]。组里没有选中的行时，图标对整组起作用。

## 丢弃改动 {#discard}

丢弃就是扔掉不想要的改动。

- **一个文件**：右键点按它，选 :ui[working.discard.menu]；或者选 :ui[workspace.title > working.discardMenu]（<kbd>⇧⌘⌫</kbd>）。
- **全部改动**：选 :ui[workspace.title > working.discardAllMenu]。
- **一个块或几行**：点块标题行上的 :ui[working.discardChunk] 或 :ui[working.discardLines]。在 :ui[diff.view.sideBySide] 视图里，点一组改动旁边的 »。

丢弃文件时，Spooky 会先问你。已跟踪的文件回到最后一次提交时的样子，已暂存的改动也一起扔掉。新文件移到废纸篓。点 :ui[working.discard] 或 :ui[working.discardAll.submit] 继续。

丢弃块或行时，Spooky 会问 :ui[working.discardContent.title]勾选 :ui[dialog.doNotAskAgain]，下次就不再问。想恢复这个提问，在 :ui[app.name > settings.title] › :ui[settings.general] 里打开 :ui[settings.warnDiscardingChunks]，见 [确认](/guide/settings/general/#confirmations)。

:::caution
丢弃的改动不在任何提交里。唯一的回头路是 :ui[menu.edit > menu.undo]（<kbd>⌘Z</kbd>），而且只在仓库还没有再变化之前有效。新文件只要还在废纸篓里，就能拿回来。
:::

:::note[服务器仓库]
丢弃会覆盖服务器上的文件。新文件移到服务器的废纸篓；服务器没有废纸篓时，直接永久删除。提问的对话框里有 :ui[dialog.doNotAskAgain]。想恢复这个提问，在 :ui[settings.general] 里打开 :ui[settings.warnDiscardingOnServer]。
:::

## 在别的 App 里比较 {#external}

想用 FileMerge、Kaleidoscope 这类比较工具看改动：

- 把指针停在右边一栏顶部的文件名上，点 :ui[externalTool.action.diffTool]。比较的是你正在看的那一侧。
- 或者右键点按文件，从 :ui[externalTool.compare] 子菜单里选：:ui[externalTool.compare.workingTreeToBase]、:ui[externalTool.compare.workingTreeToIndex] 或 :ui[externalTool.compare.indexToBase]。

第一次用时，Spooky 会问你用哪个 App。以后想换，改 :ui[app.name > settings.title] › :ui[settings.gitConfig] 里的 :ui[externalTool.diffTool]。Spooky 支持 Araxis Merge、BBEdit、Beyond Compare、DeltaWalker、FileMerge、Kaleidoscope、P4Merge、TextMate 与 Visual Studio Code，见 [比较与合并工具](/guide/settings/integration/#diff-merge-tools)。

:::note[服务器仓库]
比较工具拿到的是文件的副本，放在这台 Mac 上的一个临时文件夹里。关掉仓库时，这个文件夹会被删掉。
:::

## 相关页面

- [工作区](/guide/work/working-copy/)
- [提交改动](/guide/work/commit/)
- [撤销与找回](/guide/work/undo/)
