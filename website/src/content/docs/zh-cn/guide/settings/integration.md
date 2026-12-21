---
title: "集成"
description: "选择外部比较与合并工具、编辑器和终端，设置与访达的集成。"
---

Spooky 能与 Mac 上的其它 App 配合：浏览器、比较与合并 App、编辑器、终端，以及访达。这一页说明各自在哪里设置。

## 集成页 {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration] 里有三项设置。

### 来自 github.com 的链接 {#github-links}

在 github.com 上，仓库页面里那个用桌面 App 打开仓库的按钮，会给你的 Mac 发一个链接。:ui[settings.github] 决定由哪个 App 接收它。菜单里列出这台 Mac 上能打开这种链接的 App。

选 Spooky，这些链接就会打开克隆对话框。见 [克隆仓库](/guide/repositories/navigation/#link-clone)。

### SSH agent {#ssh-agent}

SSH agent 存着已经解锁的密钥。Spooky 经 SSH 登录服务器和远端、用 SSH 密钥为提交签名时，都用它。

:ui[settings.sshAgent] 只有一个选项：:ui[settings.sshAgent.system]。Spooky 按下面的顺序找它：

1. :ui[settings.environment] 页里你自己加的 `SSH_AUTH_SOCK`（见 [本机的变量](/guide/settings/general/#local-variables)）
2. 从登录 shell 读到的 `SSH_AUTH_SOCK`，前提是那里打开了读取
3. macOS 替你启动的 agent

想用别的 agent，比如密码管理器带的那个，就在 :ui[settings.environment] 页或登录 shell 里设置 `SSH_AUTH_SOCK`。

agent 没在运行时，菜单旁边会出现黄色的警告按钮。点它可以看到该怎么办。

:::note[服务器仓库]
Spooky 从不把你的 agent 转发到服务器。服务器上的 Git 用那台机器自己的 agent 与密钥。
:::

### 崩溃报告 {#crash-reports}

Spooky 上次意外退出时，下次启动会问要不要报告这次崩溃。勾选 :ui[settings.crashReports.always]，就不再问，直接打开问题页。起初是关闭的。

报告里有什么，见 [崩溃报告](/reference/data-privacy/#crash-reports)。

## 工具栏按钮 {#toolbar-buttons}

工具栏按钮点一下就运行你自己写的脚本。:ui[app.name > settings.title > settings.toolbar] 列出你建的按钮。

::screenshot[设置窗口的工具栏页。表格列出 “部署到预发布环境” “运行测试” 与 “切换 Diff 版面”，每一行有按钮的图标与脚本的第一行。表格下方有添加与移除按钮，右边是 “编辑…” 按钮。]{name="settings-toolbar-buttons" frame="window"}

- 想建一个，点添加按钮，选个图标，起个名称，再写上脚本。
- 想改一个，连按它，或者选中它再点 :ui[toolbarButtons.edit]。
- 想删一个，选中它再点移除按钮。每个窗口的工具栏里都不会再有它。

::screenshot[“部署到预发布环境” 的编辑工具栏按钮对话框。图标是一架纸飞机。脚本先运行 make deploy，成功时调用 spooky notify，失败时调用 spooky dialog。按钮是 “取消” 与 “保存”。]{name="settings-toolbar-buttons-edit" frame="dialog"}

想把按钮放进工具栏，选 :ui[menu.view > menu.customizeToolbar]，把它拖到想放的位置。名称太长时，工具栏只显示前面一段，末尾加 “…”。把指针停在按钮上，可以看到完整的名称。

点按钮时：

- 脚本在这台 Mac 上运行，工作目录是仓库文件夹。
- 脚本交给 zsh 运行。第一行以 `#!` 开头时，改由这一行选程序，比如 `#!/usr/bin/env python3`。想运行已有的脚本文件，就写一条运行它的命令，比如 `sh ~/bin/deploy.sh`。
- 脚本拿到的变量与本机的 Git 相同，见 [本机的变量](/guide/settings/general/#local-variables)。
- 成功时什么也不显示，除非脚本要 Spooky 显示点什么。失败时，Spooky 显示脚本的输出与退出状态。

脚本还会拿到下面这些描述仓库与当前窗口状态的变量。没有值的变量不设。

| 变量 | 值 |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | 仓库文件夹。服务器仓库是它在服务器上的路径。 |
| `SPOOKY_REPOSITORY_NAME` | 这个文件夹的名字 |
| `SPOOKY_SSH_HOST` | 服务器仓库的主机别名 |
| `SPOOKY_BRANCH` | 当前分支。HEAD 分离时不设。 |
| `SPOOKY_HEAD` | HEAD 指向的提交的完整哈希 |
| `SPOOKY_UPSTREAM` | 当前分支的上游，比如 `origin/main` |
| `SPOOKY_REMOTE` | 上游所在的远端。没有远端上的上游时是 `origin`。 |
| `SPOOKY_REMOTE_URL` | 这个远端的获取地址 |
| `SPOOKY_DIFF_VIEW` | 当前的 Diff 视图：`unified` 或 `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | 当前常规版式的侧边栏模式：`fixed` 或 `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | 当前窗口的侧边栏是否显示：`1` 或 `0` |

脚本还可以用 `spooky` 命令，让 Spooky 显示点东西，或者控制 Diff 视图与侧边栏：

| 命令 | 作用 |
|---|---|
| `spooky notify <标题> [<正文>]` | Spooky 发一条通知。见 [系统通知](/guide/advanced/queue-activity/#notifications)。 |
| `spooky dialog <标题> [<说明>] [<内容>]` | 仓库窗口上弹出一个对话框。内容显示在 :ui[toolbarButtons.dialog.details] 里，可以滚动和复制。 |
| `spooky diff-view <unified\|side-by-side\|toggle>` | 在所有仓库窗口里切换 Diff 视图，设为 :ui[diff.view.unified] 或 :ui[diff.view.sideBySide]，或用 `toggle` 来回切换。见 [单栏与两栏](/guide/work/diff/#views)。 |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | 在所有仓库窗口里切换常规版式的侧边栏模式（`fixed`、`floating` 或 `toggle`），或用 `show`、`hide`、`toggle-visibility` 控制当前窗口的侧边栏显隐。见 [侧边栏的呈现方式](/guide/repositories/navigation/#sidebar-presentation)。 |

- `notify` 与 `dialog` 的每一项都用引号括起来。只想显示内容、不要说明时，说明留空，比如 `spooky dialog "完成" "" "$log"`。
- Spooky 处理命令时，脚本照常往下运行。
- 与上面的变量一样，这个命令只有脚本与它启动的程序能用。在终端里运行，会提示 “command not found”。
- 别的语言写的脚本也能运行它。比如 Python 里：`subprocess.run(["spooky", "notify", "完成"])`。
- 用法不对时，命令会写出正确的用法，并以状态 2 退出。

比如下面这个脚本先部署，再报告结果：

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "部署完成" "$SPOOKY_BRANCH 已部署到预发布环境"
else
  spooky dialog "部署失败" "make deploy 出错停下了。" "$(cat deploy.log)"
fi
```

::screenshot[部署失败时脚本弹出的对话框，带 Spooky 的图标。标题是 “部署失败”，说明是 make deploy 出错停下了，“详细信息” 里是部署的日志。只有一个 “关闭” 按钮。]{name="settings-toolbar-buttons-result" frame="dialog"}

也可以只建一个按钮，在 “两栏 Diff + 隐藏的悬浮侧边栏” 与 “单栏 Diff + 显示的固定侧边栏” 之间来回切换：

```sh
if [ "$SPOOKY_DIFF_VIEW" = "side-by-side" ]; then
  spooky diff-view unified
  spooky sidebar fixed
  spooky sidebar show
else
  spooky diff-view side-by-side
  spooky sidebar floating
  spooky sidebar hide
fi
```

::screenshot[“切换 Diff 版面” 的编辑工具栏按钮对话框。图标是左右分栏。脚本根据 SPOOKY_DIFF_VIEW 在单栏 Diff 配显示的固定侧边栏与两栏 Diff 配隐藏的悬浮侧边栏之间切换。按钮是 “取消” 与 “保存”。]{name="settings-toolbar-buttons-layout" frame="dialog"}

如果只想直接反转当前的 Diff 视图和侧边栏模式，用 `toggle` 两行就够了：

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[服务器仓库]
脚本同样在这台 Mac 上运行，工作目录是个人文件夹。想在服务器上执行命令，就用 ssh 加上面的变量。例如：

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## 比较与合并工具 {#diff-merge-tools}

这些工具在 :ui[settings.gitConfig] 页设置。

| 设置 | 作用 |
|---|---|
| :ui[externalTool.diffTool] | 用来比较文件的 App。起初是 :ui[externalTool.noneSelected]。 |
| :ui[externalTool.directoryDiff] | 比较多个文件时，在一个窗口里把它们当作两个文件夹打开。只有 Kaleidoscope 支持。别的 App 一次打开一个文件。起初是打开的。 |
| :ui[externalTool.mergeTool] | 用来解决冲突的 App。起初是 :ui[externalTool.noneSelected]。 |
| :ui[externalTool.keepBackups] | 在文件旁边留一份合并前的样子，文件名末尾加 `.orig`。起初是关闭的。 |

Spooky 支持这些 App：

| App | 比较 | 合并 |
|---|---|---|
| Araxis Merge | 支持 | 支持 |
| BBEdit | 支持 | 不支持 |
| Beyond Compare | 支持 | 支持 |
| DeltaWalker | 支持 | 支持 |
| FileMerge | 支持 | 支持 |
| Kaleidoscope | 支持 | 支持 |
| P4Merge | 支持 | 支持 |
| TextMate | 支持 | 不支持 |
| Visual Studio Code | 支持 | 支持 |

菜单里也会列出没安装的 App，但选不了。还没选工具就用到它时，Spooky 会问用哪个 App。

怎样使用，见 [在别的 App 里比较](/guide/work/diff/#external) 与 [在别的 App 里合并](/guide/work/conflicts/#merge-tool)。

## 编辑器 {#editors}

Spooky 没有单独的编辑器设置。想用别的 App 打开文件，在工作区里右键点按它，选 :ui[files.open] 或 :ui[files.openWith]。:ui[files.openWith] 子菜单列出能打开这个文件的 App，默认的那个排在最前。提交的文件树与冲突向导里也有同样的子菜单。

在服务器仓库里，Visual Studio Code、Visual Studio Code Insiders 与 Cursor 装了 Remote SSH 扩展时，会直接打开服务器上的文件。别的 App 拿到的是一份副本，保存时 Spooky 把改动写回服务器。见 [终端与其它 App](/guide/server/local-location/#terminal)。

## 终端 {#terminal}

:ui[settings.general] 页的 :ui[settings.terminal] 决定 :ui[action.openTerminal] 用哪个 App。Spooky 支持 Terminal、iTerm、Warp、Ghostty、WezTerm、Otty 与 Rex，菜单里列出已安装的，以及你添加的其他终端。起初用 Terminal。

::screenshot[Spooky 设置的通用页，终端选项已选中 Rex。]{name="settings-terminal" frame="closeup"}

这些地方有 :ui[action.openTerminal]：

- :ui[menu.file] 菜单
- 工具栏里的 :ui[toolbar.terminal]
- 侧边栏里工作区的菜单
- 工作区文件列表里文件或文件夹的菜单。终端打开在那个文件夹，或者文件所在的文件夹。
- 仓库管理窗口里仓库的菜单，以及最近克隆的菜单
- 侧边栏里工作树的菜单
- [快捷操作](/guide/repositories/navigation/#quick-actions)

本机仓库的终端打开在这台 Mac 上的文件夹里。服务器仓库则经 SSH 登录，进入服务器上的文件夹。见 [终端与其它 App](/guide/server/local-location/#terminal)。

选用 [Rex](https://www.superlogical.com/rex) 时，本机文件夹在 Rex 的标签页里打开。打开服务器仓库时，Rex 会新建一个本机会话，用已有的主机别名经 SSH 连接。打开服务器仓库需要 Rex 0.1.0-preview.28 或更高版本。

Spooky 第一次打开 Terminal、iTerm 或用 Rex 打开服务器仓库时，macOS 会询问是否允许自动化控制。不允许的话，Spooky 会显示 :ui[error.terminal]。之后想允许，选 **苹果菜单 › 系统设置 › 隐私与安全性 › 自动化**，在 Spooky 下面打开那个 App。

### 其他终端 {#other-terminal}

想用不在列表里的终端，在菜单里选 :ui[settings.terminal.other]。在 :ui[customTerminal.application] 菜单里选 :ui[customTerminal.choose] 选好 App，再分别为本机仓库和服务器仓库选择 Spooky 打开它的方式：

| 方式 | 作用 |
|---|---|
| :ui[customTerminal.method.openDirectory] | 把文件夹交给 App，就像把文件夹拖到 App 的图标上。只用于本机仓库。 |
| :ui[customTerminal.method.runProgram] | 用你填的参数运行一个程序。选好 App 时，程序会填成这个 App 自己的可执行文件。 |
| :ui[customTerminal.method.launchOnly] | 只打开 App。 |

参数里的 `{directory}` 换成这台 Mac 上的文件夹，`{command}` 换成登录服务器并进入文件夹的 SSH 命令。它们各自作为一个完整的参数传入，含空格或引号也一样，所以不用再加引号。参数按空格切开；要让一个参数里带空格，用单引号或双引号括起来。

比如 Alacritty，两边都选 :ui[customTerminal.method.runProgram]：

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[为 Alacritty 设置的其他终端对话框。本机仓库与服务器仓库都选了 “运行程序”，启动程序是 Alacritty.app 里的可执行文件，参数分别是 `--working-directory {directory}` 与 `-e /bin/sh -c {command}`。按钮是 “取消” 与 “保存”。]{name="settings-terminal-other" frame="dialog"}

选 :ui[customTerminal.method.launchOnly] 时，:ui[action.openTerminal] 会先显示文件夹路径（服务器仓库是 SSH 命令）和复制按钮。从那里打开终端，再粘贴进去。

Spooky 只保存一个其他终端。要修改，再选一次 :ui[settings.terminal.other]。

## 访达 {#finder}

- **显示文件夹**：:ui[action.revealFinder] 在访达里显示仓库文件夹或文件。服务器仓库需要有在这台 Mac 上的位置，见 [在访达中显示](/guide/server/local-location/#show-in-finder)。
- **添加仓库**：把仓库文件夹从访达拖进仓库管理窗口。见 [添加仓库](/guide/repositories/manager/#add)。
- **程序坞**：把文件夹拖到 Spooky 的图标上，打开它所在的仓库。右键点按图标，可以选一个最近的仓库，服务器仓库也在里面。见 [最近的仓库与程序坞](/guide/repositories/navigation/#recent)。
- **主题**：在访达里打开 `.spookytheme` 文件，就能添加主题。见 [分享主题](/guide/settings/appearance/#share-themes)。

## 相关页面

- [通用、更新与环境](/guide/settings/general/)
- [身份档案与 Git 配置](/guide/settings/identity/)
- [在这台 Mac 上的位置](/guide/server/local-location/)
- [准备 SSH](/guide/server/prepare-ssh/)
