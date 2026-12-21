---
title: "整合"
description: "選擇外部比較與合併工具、編輯器和終端機，設定與 Finder 的整合。"
---

Spooky 能與 Mac 上的其他 App 搭配：瀏覽器、比較與合併 App、編輯器、終端機，以及 Finder。這一頁說明各自在哪裡設定。

## 整合頁 {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration] 裡有三項設定。

### 來自 github.com 的連結 {#github-links}

在 github.com 上，儲存庫頁面裡那個用桌面 App 開啟儲存庫的按鈕，會給你的 Mac 傳一個連結。:ui[settings.github] 決定由哪個 App 接收它。選單裡列出這台 Mac 上能開啟這種連結的 App。

選 Spooky，這些連結就會開啟複製對話框。見 [複製儲存庫](/guide/repositories/navigation/#link-clone)。

### SSH agent {#ssh-agent}

SSH agent 存著已經解鎖的金鑰。Spooky 經 SSH 登入伺服器和遠端、用 SSH 金鑰為提交簽署時，都用它。

:ui[settings.sshAgent] 只有一個選項：:ui[settings.sshAgent.system]。Spooky 按下面的順序找它：

1. :ui[settings.environment] 頁裡你自己加的 `SSH_AUTH_SOCK`（見 [本機的變數](/guide/settings/general/#local-variables)）
2. 從登入 shell 讀到的 `SSH_AUTH_SOCK`，前提是那裡開啟了讀取
3. macOS 替你啟動的 agent

想用別的 agent，例如密碼管理工具附帶的那個，就在 :ui[settings.environment] 頁或登入 shell 裡設定 `SSH_AUTH_SOCK`。

agent 沒在執行時，選單旁邊會出現黃色的警告按鈕。按一下它可以看到該怎麼辦。

:::note[伺服器儲存庫]
Spooky 從不把你的 agent 轉送到伺服器。伺服器上的 Git 用那台機器自己的 agent 與金鑰。
:::

### 當機報告 {#crash-reports}

Spooky 上次意外結束時，下次啟動會問要不要回報這次當機。勾選 :ui[settings.crashReports.always]，就不再問，直接開啟問題頁。起初是關閉的。

報告裡有什麼，見 [當機報告](/reference/data-privacy/#crash-reports)。

## 工具欄按鈕 {#toolbar-buttons}

工具欄按鈕按一下就執行你自己寫的腳本。:ui[app.name > settings.title > settings.toolbar] 列出你建立的按鈕。

::screenshot[設定視窗的工具欄頁。表格列出 “部署到預備環境” “執行測試” 與 “切換 Diff 版面”，每一列有按鈕的圖示與腳本的第一行。表格下方有加入與移除按鈕，右邊是 “編輯…” 按鈕。]{name="settings-toolbar-buttons" frame="window"}

- 想建立一個，按一下加入按鈕，選個圖示，取個名稱，再寫上腳本。
- 想修改一個，按兩下它，或選取它再按一下 :ui[toolbarButtons.edit]。
- 想刪除一個，選取它再按一下移除按鈕。每個視窗的工具欄裡都不會再有它。

::screenshot[「部署到預備環境」的編輯工具列按鈕對話框。圖示是一架紙飛機。腳本先執行 make deploy，成功時呼叫 spooky notify，失敗時呼叫 spooky dialog。按鈕是「取消」與「儲存」。]{name="settings-toolbar-buttons-edit" frame="dialog"}

想把按鈕放進工具欄，選 :ui[menu.view > menu.customizeToolbar]，把它拖到想放的位置。名稱太長時，工具欄只顯示前面一段，末尾加上 “…”。把指標停在按鈕上，可以看到完整的名稱。

按一下按鈕時：

- 腳本在這台 Mac 上執行，工作目錄是儲存庫資料夾。
- 腳本交給 zsh 執行。第一行以 `#!` 開頭時，改由這一行選程式，例如 `#!/usr/bin/env python3`。想執行現有的腳本檔，就寫一條執行它的指令，例如 `sh ~/bin/deploy.sh`。
- 腳本拿到的變數與本機的 Git 相同，見 [本機的變數](/guide/settings/general/#local-variables)。
- 成功時什麼也不顯示，除非腳本要 Spooky 顯示點什麼。失敗時，Spooky 會顯示腳本的輸出與結束狀態。

腳本還會拿到下面這些描述儲存庫與目前視窗狀態的變數。沒有值的變數不設定。

| 變數 | 值 |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | 儲存庫資料夾。伺服器儲存庫是它在伺服器上的路徑。 |
| `SPOOKY_REPOSITORY_NAME` | 這個資料夾的名稱 |
| `SPOOKY_SSH_HOST` | 伺服器儲存庫的主機別名 |
| `SPOOKY_BRANCH` | 目前的分支。HEAD 分離時不設定。 |
| `SPOOKY_HEAD` | HEAD 指向的提交的完整雜湊 |
| `SPOOKY_UPSTREAM` | 目前分支的上游，例如 `origin/main` |
| `SPOOKY_REMOTE` | 上游所在的遠端。沒有遠端上的上游時是 `origin`。 |
| `SPOOKY_REMOTE_URL` | 這個遠端的擷取位址 |
| `SPOOKY_DIFF_VIEW` | 目前的 Diff 視圖：`unified` 或 `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | 目前一般版面的側邊欄模式：`fixed` 或 `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | 目前視窗的側邊欄是否顯示：`1` 或 `0` |

腳本還可以用 `spooky` 指令，讓 Spooky 顯示一些東西，或控制 Diff 視圖與側邊欄：

| 指令 | 作用 |
|---|---|
| `spooky notify <標題> [<內文>]` | Spooky 發出一則通知。見 [系統通知](/guide/advanced/queue-activity/#notifications)。 |
| `spooky dialog <標題> [<說明>] [<內容>]` | 儲存庫視窗上會跳出一個對話框。內容顯示在 :ui[toolbarButtons.dialog.details] 裡，可以捲動和拷貝。 |
| `spooky diff-view <unified\|side-by-side\|toggle>` | 在所有儲存庫視窗裡切換 Diff 視圖，設為 :ui[diff.view.unified] 或 :ui[diff.view.sideBySide]，或用 `toggle` 來回切換。見 [單欄與兩欄](/guide/work/diff/#views)。 |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | 在所有儲存庫視窗裡切換一般版面的側邊欄模式（`fixed`、`floating` 或 `toggle`），或用 `show`、`hide`、`toggle-visibility` 控制目前視窗的側邊欄顯隱。見 [側邊欄的呈現方式](/guide/repositories/navigation/#sidebar-presentation)。 |

- `notify` 與 `dialog` 的每一項都用引號括起來。只想顯示內容、不要說明時，說明留空，例如 `spooky dialog "完成" "" "$log"`。
- Spooky 處理指令時，腳本照常繼續執行。
- 與上面的變數一樣，這個指令只有腳本與它啟動的程式能用。在終端機裡執行，會出現「command not found」。
- 其他語言寫的腳本也能執行它。例如在 Python 裡：`subprocess.run(["spooky", "notify", "完成"])`。
- 用法不對時，指令會寫出正確的用法，並以狀態 2 結束。

例如下面這個腳本先部署，再回報結果：

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "部署完成" "$SPOOKY_BRANCH 已部署到預備環境"
else
  spooky dialog "部署失敗" "make deploy 出錯停下了。" "$(cat deploy.log)"
fi
```

::screenshot[部署失敗時腳本跳出的對話框，帶有 Spooky 的圖示。標題是「部署失敗」，說明是 make deploy 出錯停下了，「詳細資訊」裡是部署的記錄。只有一個「關閉」按鈕。]{name="settings-toolbar-buttons-result" frame="dialog"}

也可以只建立一個按鈕，在 “兩欄 Diff + 隱藏的浮動側邊欄” 與 “單欄 Diff + 顯示的固定側邊欄” 之間來回切換：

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

::screenshot[「切換 Diff 版面」的編輯工具列按鈕對話框。圖示是左右分欄。腳本依 SPOOKY_DIFF_VIEW 在單欄 Diff 配顯示的固定側邊欄與兩欄 Diff 配隱藏的浮動側邊欄之間切換。按鈕是「取消」與「儲存」。]{name="settings-toolbar-buttons-layout" frame="dialog"}

如果只想直接反轉目前的 Diff 視圖與側邊欄模式，用 `toggle` 兩行就夠了：

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[伺服器儲存庫]
腳本同樣在這台 Mac 上執行，工作目錄是個人資料夾。想在伺服器上執行指令，就用 ssh 加上上面的變數。例如：

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## 比較與合併工具 {#diff-merge-tools}

這些工具在 :ui[settings.gitConfig] 頁設定。

| 設定 | 作用 |
|---|---|
| :ui[externalTool.diffTool] | 用來比較檔案的 App。起初是 :ui[externalTool.noneSelected]。 |
| :ui[externalTool.directoryDiff] | 比較多個檔案時，在一個視窗裡把它們當作兩個資料夾開啟。只有 Kaleidoscope 支援。別的 App 一次開啟一個檔案。起初是開啟的。 |
| :ui[externalTool.mergeTool] | 用來解決衝突的 App。起初是 :ui[externalTool.noneSelected]。 |
| :ui[externalTool.keepBackups] | 在檔案旁邊留一份合併前的樣子，檔名末尾加 `.orig`。起初是關閉的。 |

Spooky 支援這些 App：

| App | 比較 | 合併 |
|---|---|---|
| Araxis Merge | 支援 | 支援 |
| BBEdit | 支援 | 不支援 |
| Beyond Compare | 支援 | 支援 |
| DeltaWalker | 支援 | 支援 |
| FileMerge | 支援 | 支援 |
| Kaleidoscope | 支援 | 支援 |
| P4Merge | 支援 | 支援 |
| TextMate | 支援 | 不支援 |
| Visual Studio Code | 支援 | 支援 |

選單裡也會列出沒安裝的 App，但選不了。還沒選工具就用到它時，Spooky 會問用哪個 App。

怎樣使用，見 [在其他 App 裡比較](/guide/work/diff/#external) 與 [在其他 App 裡合併](/guide/work/conflicts/#merge-tool)。

## 編輯器 {#editors}

Spooky 沒有單獨的編輯器設定。想用別的 App 開啟檔案，在工作區裡對它按右鍵，選 :ui[files.open] 或 :ui[files.openWith]。:ui[files.openWith] 子選單列出能開啟這個檔案的 App，預設的那個排在最前。提交的檔案樹與衝突精靈裡也有同樣的子選單。

在伺服器儲存庫裡，Visual Studio Code、Visual Studio Code Insiders 與 Cursor 裝了 Remote SSH 延伸模組時，會直接開啟伺服器上的檔案。別的 App 拿到的是一份副本，儲存時 Spooky 把變更寫回伺服器。見 [終端機與其他 App](/guide/server/local-location/#terminal)。

## 終端機 {#terminal}

:ui[settings.general] 頁的 :ui[settings.terminal] 決定 :ui[action.openTerminal] 用哪個 App。Spooky 支援 Terminal、iTerm、Warp、Ghostty、WezTerm、Otty 與 Rex，選單裡列出已安裝的，以及你加入的其他終端機。起初用 Terminal。

::screenshot[Spooky 設定的一般頁面，終端機選項已選取 Rex。]{name="settings-terminal" frame="closeup"}

這些地方有 :ui[action.openTerminal]：

- :ui[menu.file] 選單
- 工具列裡的 :ui[toolbar.terminal]
- 側邊欄裡工作區的選單
- 工作區檔案列表裡檔案或資料夾的選單。終端機開啟在那個資料夾，或者檔案所在的資料夾。
- 儲存庫管理視窗裡儲存庫的選單，以及最近複製的選單
- 側邊欄裡工作樹的選單
- [快速操作](/guide/repositories/navigation/#quick-actions)

本機儲存庫的終端機開啟在這台 Mac 上的資料夾裡。伺服器儲存庫則經 SSH 登入，進入伺服器上的資料夾。見 [終端機與其他 App](/guide/server/local-location/#terminal)。

選用 [Rex](https://www.superlogical.com/rex) 時，本機資料夾會在 Rex 的分頁中開啟。開啟伺服器儲存庫時，Rex 會建立本機工作階段，用現有的主機別名透過 SSH 連線。開啟伺服器儲存庫需要 Rex 0.1.0-preview.28 或更新版本。

Spooky 第一次開啟 Terminal、iTerm 或用 Rex 開啟伺服器儲存庫時，macOS 會詢問是否允許自動化控制。不允許的話，Spooky 會顯示 :ui[error.terminal]。之後想允許，選 **蘋果選單 › 系統設定 › 隱私權與安全性 › 自動化**，在 Spooky 下面開啟那個 App。

### 其他終端機 {#other-terminal}

想用不在列表裡的終端機，在選單裡選 :ui[settings.terminal.other]。在 :ui[customTerminal.application] 選單裡選 :ui[customTerminal.choose] 選好 App，再分別為本機儲存庫和伺服器儲存庫選擇 Spooky 開啟它的方式：

| 方式 | 作用 |
|---|---|
| :ui[customTerminal.method.openDirectory] | 把資料夾交給 App，就像把資料夾拖到 App 的圖像上。只用於本機儲存庫。 |
| :ui[customTerminal.method.runProgram] | 用你填的參數執行一個程式。選好 App 時，程式會填成這個 App 自己的執行檔。 |
| :ui[customTerminal.method.launchOnly] | 只開啟 App。 |

參數裡的 `{directory}` 換成這台 Mac 上的資料夾，`{command}` 換成登入伺服器並進入資料夾的 SSH 指令。它們各自作為一個完整的參數傳入，含空格或引號也一樣，所以不用再加引號。參數按空格切開；要讓一個參數裡帶空格，用單引號或雙引號括起來。

例如 Alacritty，兩邊都選 :ui[customTerminal.method.runProgram]：

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[為 Alacritty 設定的其他終端機對話框。本機儲存庫與伺服器儲存庫都選了「執行程式」，啟動程式是 Alacritty.app 裡的執行檔，參數分別是 `--working-directory {directory}` 與 `-e /bin/sh -c {command}`。按鈕是「取消」與「儲存」。]{name="settings-terminal-other" frame="dialog"}

選 :ui[customTerminal.method.launchOnly] 時，:ui[action.openTerminal] 會先顯示資料夾路徑（伺服器儲存庫是 SSH 指令）和拷貝按鈕。從那裡開啟終端機，再貼上。

Spooky 只儲存一個其他終端機。要修改，再選一次 :ui[settings.terminal.other]。

## Finder {#finder}

- **顯示資料夾**：:ui[action.revealFinder] 在 Finder 裡顯示儲存庫資料夾或檔案。伺服器儲存庫需要有在這台 Mac 上的位置，見 [顯示於 Finder](/guide/server/local-location/#show-in-finder)。
- **加入儲存庫**：把儲存庫資料夾從 Finder 拖進儲存庫管理視窗。見 [加入儲存庫](/guide/repositories/manager/#add)。
- **Dock**：把資料夾拖到 Spooky 的圖示上，開啟它所在的儲存庫。在圖示上按右鍵，可以選一個最近的儲存庫，伺服器儲存庫也在裡面。見 [最近的儲存庫與 Dock](/guide/repositories/navigation/#recent)。
- **主題**：在 Finder 裡開啟 `.spookytheme` 檔案，就能加入主題。見 [分享主題](/guide/settings/appearance/#share-themes)。

## 相關頁面

- [一般、更新與環境](/guide/settings/general/)
- [身分設定檔與 Git 設定](/guide/settings/identity/)
- [在這台 Mac 上的位置](/guide/server/local-location/)
- [準備 SSH](/guide/server/prepare-ssh/)
