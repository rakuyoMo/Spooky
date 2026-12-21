---
title: "Integration"
description: "Choose external diff and merge tools, editors, and terminals, and set up Finder integration."
---

Spooky works with other apps on your Mac: your browser, diff and merge apps, editors, a terminal, and Finder. This page shows where each one is set up.

## The Integration page {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration] has three settings.

### Links from github.com {#github-links}

On github.com, the button that opens a repository in a desktop app sends a link to your Mac. :ui[settings.github] decides which app gets it. The menu lists the apps on your Mac that can open these links.

Choose Spooky, and these links open the clone dialog. See [Clone a repository](/guide/repositories/navigation/#link-clone).

### SSH agent {#ssh-agent}

An SSH agent keeps unlocked keys ready. Spooky uses it to log in to servers and remotes over SSH, and to sign commits with SSH keys.

:ui[settings.sshAgent] has one choice, :ui[settings.sshAgent.system]. Spooky finds it in this order:

1. `SSH_AUTH_SOCK` among your own variables on the :ui[settings.environment] page (see [Variables on this Mac](/guide/settings/general/#local-variables))
2. `SSH_AUTH_SOCK` from your login shell, if reading it is turned on there
3. The agent macOS starts for you

To use another agent, such as one that comes with a password manager, set `SSH_AUTH_SOCK` on the :ui[settings.environment] page or in your login shell.

If the agent isn’t running, a yellow warning button shows up next to the menu. Click it to see what to do.

:::note[Server repositories]
Spooky never forwards your agent to a server. Git on the server uses that machine’s own agent and keys.
:::

### Crash reports {#crash-reports}

If Spooky quit unexpectedly last time, it asks at the next launch whether to report the crash. Select :ui[settings.crashReports.always] to skip the question and open the issue page right away. It’s off at first.

See [Crash reports](/reference/data-privacy/#crash-reports) for what the report contains.

## Toolbar buttons {#toolbar-buttons}

A toolbar button runs a script of your own with one click. :ui[app.name > settings.title > settings.toolbar] lists the buttons you’ve made.

::screenshot[The Toolbar page of the Settings window. The table lists Deploy to Staging, Run Tests, and Toggle Diff Layout, each with its icon and the first line of its script. Below the table are the add and remove buttons, and an Edit button on the right.]{name="settings-toolbar-buttons" frame="window"}

- To make one, click the add button. Pick an icon, give it a name, and type the script.
- To change one, double-click it, or select it and click :ui[toolbarButtons.edit].
- To delete one, select it and click the remove button. It disappears from the toolbar of every window.

::screenshot[The Edit Toolbar Button dialog for Deploy to Staging. The icon is a paper plane. The script runs make deploy, then calls spooky notify if it succeeds or spooky dialog if it fails. The buttons are Cancel and Save.]{name="settings-toolbar-buttons-edit" frame="dialog"}

To put a button in the toolbar, choose :ui[menu.view > menu.customizeToolbar] and drag it anywhere you like. If the name is too long, the toolbar cuts it short with “…”. Hold the pointer over the button to see the whole name.

When you click the button:

- The script runs on this Mac, in the repository folder.
- It runs in zsh. If the first line starts with `#!`, that line picks the program instead, such as `#!/usr/bin/env python3`. To run a script file you already have, type a command that runs it, such as `sh ~/bin/deploy.sh`.
- It gets the same variables as Git on this Mac. See [Variables on this Mac](/guide/settings/general/#local-variables).
- Nothing is shown if it succeeds, unless the script asks Spooky to show something. If it fails, Spooky shows its output and exit status.

The script also gets these variables about the repository and the current window. A variable without a value isn’t set.

| Variable | Value |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | The repository folder. For a server repository, its path on the server. |
| `SPOOKY_REPOSITORY_NAME` | The name of that folder |
| `SPOOKY_SSH_HOST` | The host alias of a server repository |
| `SPOOKY_BRANCH` | The current branch. Not set when HEAD is detached. |
| `SPOOKY_HEAD` | The full hash of the commit HEAD points to |
| `SPOOKY_UPSTREAM` | The upstream of the current branch, such as `origin/main` |
| `SPOOKY_REMOTE` | The remote the upstream is on. `origin` when there’s no upstream on a remote. |
| `SPOOKY_REMOTE_URL` | The fetch URL of that remote |
| `SPOOKY_DIFF_VIEW` | The current diff view: `unified` or `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | The regular-layout sidebar mode: `fixed` or `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | Whether the sidebar is visible in the current window: `1` or `0` |

The script can also ask Spooky to show something or control the diff view and sidebar, with the `spooky` command:

| Command | What it does |
|---|---|
| `spooky notify <title> [<body>]` | Spooky posts a notification. See [System notifications](/guide/advanced/queue-activity/#notifications). |
| `spooky dialog <title> [<message>] [<content>]` | A dialog opens over the repository window. The content is shown under :ui[toolbarButtons.dialog.details], where you can scroll and copy it. |
| `spooky diff-view <unified\|side-by-side\|toggle>` | Switches the diff view across all repository windows to :ui[diff.view.unified] or :ui[diff.view.sideBySide], or flips between the two with `toggle`. See [Unified or side by side](/guide/work/diff/#views). |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | Switches the regular-layout sidebar across all repository windows (`fixed`, `floating`, or `toggle`), or shows, hides, or toggles the sidebar in the current window (`show`, `hide`, or `toggle-visibility`). See [Sidebar presentation](/guide/repositories/navigation/#sidebar-presentation). |

- Put each part of `notify` and `dialog` in quotes. To show content without a message, leave the message empty, as in `spooky dialog "Done" "" "$log"`.
- The script goes on running while Spooky handles the command.
- Like the variables above, the command is only available to the script and the programs it starts. In a terminal, you get “command not found”.
- Scripts in other languages run it too. In Python, for example: `subprocess.run(["spooky", "notify", "Done"])`.
- If the command is used the wrong way, it prints how to use it and exits with status 2.

For example, this script deploys, then reports how it went:

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "Deployed" "$SPOOKY_BRANCH is on staging"
else
  spooky dialog "Deploy failed" "make deploy stopped with an error." "$(cat deploy.log)"
fi
```

::screenshot[The dialog the script opens when the deploy fails, with the Spooky icon. The title is Deploy failed and the message is make deploy stopped with an error. Details shows the deploy log. The only button is Close.]{name="settings-toolbar-buttons-result" frame="dialog"}

You can also toggle between two-column diffs with a hidden floating sidebar and single-column diffs with a visible fixed sidebar using a single button:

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

::screenshot[The Edit Toolbar Button dialog for Toggle Diff Layout. The icon is a split view. The script checks SPOOKY_DIFF_VIEW and switches between unified diff with a visible fixed sidebar and side-by-side diff with a hidden floating sidebar. The buttons are Cancel and Save.]{name="settings-toolbar-buttons-layout" frame="dialog"}

To flip the diff view and sidebar mode without checking the current state, use `toggle`:

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[Server repositories]
The script runs on this Mac too, in your home folder. To run commands on the server, use ssh with the variables above. For example:

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## Diff and merge tools {#diff-merge-tools}

The tools are set on the :ui[settings.gitConfig] page.

| Setting | What it does |
|---|---|
| :ui[externalTool.diffTool] | The app that compares files. :ui[externalTool.noneSelected] at first. |
| :ui[externalTool.directoryDiff] | When you compare several files, opens them as two folders in one window. Only Kaleidoscope supports this. Other apps open one file at a time. On at first. |
| :ui[externalTool.mergeTool] | The app that resolves conflicts. :ui[externalTool.noneSelected] at first. |
| :ui[externalTool.keepBackups] | Keeps the file as it was before the merge, next to it with `.orig` at the end. Off at first. |

Spooky works with these apps:

| App | Compare | Merge |
|---|---|---|
| Araxis Merge | Yes | Yes |
| BBEdit | Yes | No |
| Beyond Compare | Yes | Yes |
| DeltaWalker | Yes | Yes |
| FileMerge | Yes | Yes |
| Kaleidoscope | Yes | Yes |
| P4Merge | Yes | Yes |
| TextMate | Yes | No |
| Visual Studio Code | Yes | Yes |

The menus list apps that aren’t installed too, but you can’t choose them. If you use a tool before choosing one, Spooky asks which app to use.

To use them, see [Compare in another app](/guide/work/diff/#external) and [Merge in another app](/guide/work/conflicts/#merge-tool).

## Editors {#editors}

Spooky doesn’t have its own editor setting. To open a file in another app, right-click it in the Working Copy and choose :ui[files.open] or :ui[files.openWith]. The :ui[files.openWith] submenu lists the apps that can open the file, with the default one first. The same submenu is in the file tree of a commit and in the conflict wizard.

In a server repository, Visual Studio Code, Visual Studio Code Insiders, and Cursor open the file on the server directly, if their Remote SSH extension is installed. Other apps get a copy. When you save, Spooky writes your changes back to the server. See [Terminal and other apps](/guide/server/local-location/#terminal).

## Terminal {#terminal}

:ui[settings.terminal] on the :ui[settings.general] page chooses the app for :ui[action.openTerminal]. Spooky works with Terminal, iTerm, Warp, Ghostty, WezTerm, Otty, and Rex. The menu lists the ones that are installed, plus the other terminal you’ve added. Terminal is used at first.

::screenshot[Rex selected in the terminal menu on the General page of Spooky Settings.]{name="settings-terminal" frame="closeup"}

You’ll find :ui[action.openTerminal] in these places:

- The :ui[menu.file] menu
- :ui[toolbar.terminal] in the toolbar
- The menu of the Working Copy in the sidebar
- The menu of a file or folder in the Working Copy’s file list. The terminal opens in that folder, or in the folder the file is in.
- The menus of repositories in the Repositories window and of recent clones
- The menu of a worktree in the sidebar
- [Quick Actions](/guide/repositories/navigation/#quick-actions)

For a local repository, the terminal opens in the folder on this Mac. For a server repository, it logs in with SSH and goes to the folder on the server. See [Terminal and other apps](/guide/server/local-location/#terminal).

With [Rex](https://www.superlogical.com/rex) selected, a folder on your Mac opens in a Rex tab. For a server repository, Rex creates a new local session and runs SSH with the existing host alias. Opening server repositories requires Rex 0.1.0-preview.28 or later.

macOS asks for Automation permission the first time Spooky opens Terminal or iTerm, or opens a server repository in Rex. If you don’t allow it, Spooky shows :ui[error.terminal]. To allow it later, go to **Apple menu › System Settings › Privacy & Security › Automation**, and turn on the app under Spooky.

### Other terminals {#other-terminal}

To use a terminal that isn’t in the list, choose :ui[settings.terminal.other] in the menu. Choose :ui[customTerminal.choose] in the :ui[customTerminal.application] menu to pick the app, then choose how Spooky opens it, once for local repositories and once for server repositories:

| Option | What it does |
|---|---|
| :ui[customTerminal.method.openDirectory] | Hands the folder to the app, like dropping it on the app’s icon. Only for local repositories. |
| :ui[customTerminal.method.runProgram] | Runs a program with the arguments you type. When you pick the app, the program is set to the app’s own executable. |
| :ui[customTerminal.method.launchOnly] | Only opens the app. |

In the arguments, `{directory}` becomes the folder on this Mac, and `{command}` becomes the SSH command that logs in to the server and goes to the folder. Each is passed as one whole argument, even with spaces or quotes in it, so there’s no need to put quotes around it. The arguments are split at spaces. To keep spaces inside one argument, put that argument in single or double quotes.

For example, Alacritty works with :ui[customTerminal.method.runProgram] on both sides:

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[The Other Terminal dialog set up for Alacritty. Local repositories and Server repositories both use Run Program. The program is the executable inside Alacritty.app, and the arguments are `--working-directory {directory}` and `-e /bin/sh -c {command}`. The buttons are Cancel and Save.]{name="settings-terminal-other" frame="dialog"}

With :ui[customTerminal.method.launchOnly], :ui[action.openTerminal] first shows the folder path, or the SSH command for a server repository, with a button to copy it. Open the terminal from there, then paste it in.

Spooky keeps one other terminal. To change it, choose :ui[settings.terminal.other] again.

## Finder {#finder}

- **Show a folder**: :ui[action.revealFinder] shows the repository folder or a file in Finder. For a server repository, it needs a location on this Mac. See [Show in Finder](/guide/server/local-location/#show-in-finder).
- **Add repositories**: drag repository folders from Finder into the Repositories window. See [Add repositories](/guide/repositories/manager/#add).
- **The Dock**: drop a folder on Spooky’s icon to open the repository it’s in. Right-click the icon to choose a recent repository, server repositories included. See [Recent repositories and the Dock](/guide/repositories/navigation/#recent).
- **Themes**: open a `.spookytheme` file in Finder to add the theme. See [Share themes](/guide/settings/appearance/#share-themes).

## See also

- [General, Updates, and Environment](/guide/settings/general/)
- [User Profiles and Git Config](/guide/settings/identity/)
- [Location on This Mac](/guide/server/local-location/)
- [Prepare SSH](/guide/server/prepare-ssh/)
