---
title: "Review and Stage Changes"
description: "Read the changes in a file, adjust how diffs are shown, and stage or discard changes by file, by chunk, or by line."
---

Select a file in the Working Copy, and the right column shows its diff: what changed, line by line. From there, you can stage only the parts that belong in the next commit and throw away the rest.

## Read a diff {#read}

A diff is split into chunks. A chunk is a group of changed lines with a few unchanged lines around them. Its header line tells where the chunk is in the file.

- Added lines are green, and removed lines are red. The two columns of line numbers are for the old and the new version of the file. In the :ui[diff.view.sideBySide] view, each side has only its own line numbers, next to the middle.
- When a file has both staged and unstaged changes, switch between them with :ui[working.unstaged] and :ui[working.staged] at the top of the column. A side with no changes is dimmed.
- The bar below the diff shows the number of chunks and how many lines were added and removed.
- For an image — including one stored with [Git LFS](/guide/advanced/lfs/#images) — the diff shows the old and new picture. :ui[diff.twoUp] puts them side by side. :ui[diff.oneUp] shows one at a time, and you switch between :ui[diff.old] and :ui[diff.new]. If an LFS image hasn’t been downloaded yet, Spooky shows :ui[diff.imageLFSUnavailable].

::screenshot[An image diff in Two-Up mode showing the old and new versions of a WebP image side by side over a checkerboard, with pixel dimensions and file sizes below each picture and the Two-Up and One-Up buttons at the bottom.]{name="diff-image" frame="closeup"}

A very large diff can make the window slow, so Spooky asks first: :ui[working.largeDiff] Click :ui[working.showDiff] to see it. The size limit is :ui[working.diffThreshold] in :ui[app.name > settings.title] › :ui[settings.general]. It’s 20,000 kB by default. See [History and diffs](/guide/settings/general/#history).

## Unified or side by side {#views}

Spooky shows a diff in one of two views:

- :ui[diff.view.unified] puts the old and new lines in one column: the removed lines of each change, then the added ones. This is the default.
- :ui[diff.view.sideBySide] puts the old version on the left and the new one on the right. Each side runs straight down, with no blank rows.

::screenshot[A diff in one column, with removed lines in red and the added lines in green below them.]{name="diff-unified" frame="closeup"}

::screenshot[The same diff in two columns, with the old version on the left and the new one on the right. The edited lines are blue, with a band joining their two sides across the middle and each changed word highlighted within its line. The added class is green, with a thin line on the left.]{name="diff-side-by-side" frame="closeup"}

In the :ui[diff.view.sideBySide] view:

- A change is red when it only removes lines, green when it only adds lines, and blue when it has lines on both sides.
- A band in the middle joins the two sides of each change. Where one side has no lines, a thin line in the same color marks the spot.
- In a blue change, changed words are highlighted in full color: red for removed, green for added, and blue for changed. The rest is lighter. If nothing in the group stayed the same, no words are marked. In the screenshot, `Number(windSpeed)` changes to `numeric(line, "wind speed", windSpeed)`. The blue highlight follows the changed words across wrapped lines.
- The two sides scroll together, with one scroll bar. In a change, the shorter side stops and waits for the other, and the two line up about a third of the way down.
- There are no chunk header lines. Between two chunks, the unchanged lines fold into one row with a wavy line across it, such as :ui[diff.unchangedLines]{1="12"}. Click the row to show those lines in place.

To switch, choose a view from :ui[menu.view > diff.viewMenu]. Or open :ui[app.name > settings.title] › :ui[settings.text] and click a picture in the :ui[text.diffView] row. You can also switch with `spooky diff-view` in a [toolbar button](/guide/settings/integration/#toolbar-buttons) script.

The view applies everywhere: in all repositories, in the Working Copy, and in the history. Two diffs always use the :ui[diff.view.unified] view:

- The changeset of a merge commit while :ui[history.mergeDiff] is set to :ui[history.mergeDiff.mergedFilePaths]. See [The changeset](/guide/history/commit-details/#changeset).
- The preview in :ui[app.name > settings.title] › :ui[settings.themes]

## Diff options {#options}

The bar below the diff has the options you change most often:

- At its left end are two buttons. Hold the pointer over them to see their names.
  - :ui[diff.ignoreWhitespace] leaves out changes that only touch spaces and tabs. If nothing else changed in the file, the diff says :ui[diff.onlyWhitespace]
  - :ui[diff.showEntireFile] shows the whole file with the changes in place. It applies only to the diff you’re looking at.
- At its right end, :ui[diff.context] sets how many unchanged lines appear around each change. The default is 3. You can also choose it from :ui[menu.view > diff.contextMenu].

The whitespace and context settings apply everywhere: in all repositories, in the Working Copy, and in the history.

More options are in :ui[app.name > settings.title] › :ui[settings.text]:

| Setting | What it does |
|---|---|
| :ui[text.diffView] | Shows diffs in one column or in two. See [Unified or side by side](#views). |
| :ui[text.enableSyntaxColoring] | Colors code by its language. On by default. |
| :ui[text.syntaxColoringInDiffs] | Uses syntax colors in diffs too. On by default. |
| :ui[text.showInvisibles] | Shows spaces, tabs, and line endings as symbols |
| :ui[text.tabWidth] | How wide a tab is, in spaces |

[Text](/guide/settings/appearance/#text) has more about these settings. The colors come from the theme. See [Themes](/guide/settings/appearance/#themes).

## Stage whole files {#stage-file}

Staging picks the changes that go into the next commit. To stage whole files, do one of the following:

- Select the checkbox in front of the file. If the file is selected, all selected files are staged.
- Select files and press <kbd>Space</kbd>. If a selected file has unstaged changes, Space stages it. Otherwise it unstages it.
- Click :ui[working.stageAll] above the list, or choose :ui[workspace.title > working.stageAllMenu] (<kbd>⇧⌘E</kbd>).

To unstage, clear the checkbox, press <kbd>Space</kbd> again, or choose :ui[workspace.title > working.unstageAllMenu] (<kbd>⌥⇧⌘E</kbd>). When everything is staged, the :ui[working.stageAll] button turns into :ui[working.unstageAll]. While only some changes are staged, hold <kbd>⌥</kbd> to switch it.

## Stage chunks {#chunks}

Each chunk has buttons at the right end of its header line:

- On the :ui[working.unstaged] side: :ui[working.discardChunk] and :ui[working.stageChunk]
- On the :ui[working.staged] side: :ui[working.unstageChunk]

The chunk moves to the other side right away. The rest of the file stays where it was.

The :ui[diff.view.sideBySide] view has no chunk headers. Instead, each change has icons next to the line number of its first line:

- On the :ui[working.unstaged] side: » on the left discards the change, and + on the right stages it.
- On the :ui[working.staged] side: − on the right unstages it. The left side has no icon.

Hold the pointer over an icon to see what it does, such as :ui[working.stageGroup]. An icon that can’t be used is dimmed.

## Stage lines {#lines}

When a chunk mixes changes for different commits, stage only some of its lines.

1. Click the line number of a changed line to select it. Click it again to deselect it.
2. To select more lines, click their numbers too. Drag across line numbers to select a run of lines, or hold <kbd>⇧</kbd> and click to select every line in between.
3. Click :ui[working.stageLines] in the chunk header.

::screenshot[A chunk in the diff of src/readings.ts. Five lines are selected by their line numbers, and the chunk header shows the Discard Lines and Stage Lines buttons.]{name="staging" frame="closeup"}

Only changed lines can be selected. Each chunk has its own selection, and its buttons work on the lines selected in it. On the :ui[working.staged] side, the button is :ui[working.unstageLines].

In the :ui[diff.view.sideBySide] view, click line numbers in the left column for removed lines and in the right column for added lines. Some things work differently there:

- Dragging selects lines only in the column where you start.
- A <kbd>⇧</kbd>-click selects the lines in between in one column when both clicks are in that column, and in both columns when they aren’t.
- There are no chunk buttons. The icons of a change work on the lines selected in it, and their names change to match, such as :ui[working.stageLines]. With nothing selected in the change, they work on the whole change.

## Discard changes {#discard}

Discarding throws away changes you don’t want to keep.

- **A file**: right-click it and choose :ui[working.discard.menu] from the menu, or choose :ui[workspace.title > working.discardMenu] (<kbd>⇧⌘⌫</kbd>).
- **Everything**: choose :ui[workspace.title > working.discardAllMenu] from the menu bar.
- **A chunk or some lines**: click :ui[working.discardChunk] or :ui[working.discardLines] in the chunk header. In the :ui[diff.view.sideBySide] view, click » next to a change.

For files, Spooky asks first. Tracked files go back to how they were in the last commit, including any staged changes. New files go to the Trash. Click :ui[working.discard] or :ui[working.discardAll.submit] to go ahead.

For chunks and lines, Spooky asks :ui[working.discardContent.title] Select :ui[dialog.doNotAskAgain] to skip the question next time. To get it back, turn on :ui[settings.warnDiscardingChunks] in :ui[app.name > settings.title] › :ui[settings.general]. See [Confirmations](/guide/settings/general/#confirmations).

:::caution
Discarded changes aren’t in any commit. The only way back is :ui[menu.edit > menu.undo] (<kbd>⌘Z</kbd>), and only until the repository changes again. New files come back from the Trash as long as they’re still there.
:::

:::note[Server repositories]
Discarding overwrites the files on the server. New files go to the server’s Trash. If the server has no Trash, they’re deleted for good. The question has :ui[dialog.doNotAskAgain]. To get it back, turn on :ui[settings.warnDiscardingOnServer] in :ui[settings.general].
:::

## Compare in another app {#external}

To look at a change in a diff app, such as FileMerge or Kaleidoscope:

- Hold the pointer over the file name at the top of the right column, and click :ui[externalTool.action.diffTool]. It compares the side you’re looking at.
- Or right-click the file and choose from the :ui[externalTool.compare] submenu: :ui[externalTool.compare.workingTreeToBase], :ui[externalTool.compare.workingTreeToIndex], or :ui[externalTool.compare.indexToBase].

The first time, Spooky asks which app to use. To change it later, use :ui[externalTool.diffTool] in :ui[app.name > settings.title] › :ui[settings.gitConfig]. Spooky works with Araxis Merge, BBEdit, Beyond Compare, DeltaWalker, FileMerge, Kaleidoscope, P4Merge, TextMate, and Visual Studio Code. See [Diff and merge tools](/guide/settings/integration/#diff-merge-tools).

:::note[Server repositories]
The diff app gets copies of the files in a temporary folder on your Mac. The folder is removed when you close the repository.
:::

## See also

- [Working Copy](/guide/work/working-copy/)
- [Commit Changes](/guide/work/commit/)
- [Undo and Recovery](/guide/work/undo/)
