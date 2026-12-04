---
title: "Git 與 SVN"
description: "在 Mac 上複製 SVN 儲存庫、取得修訂、更新分支，並將 Git 提交發佈到 SVN。"
---

Spooky 用 `git svn` 讓這台 Mac 上的 Git 儲存庫與 SVN 儲存庫同步。你可以從 SVN 複製，也可以用 [儲存庫管理視窗](/guide/repositories/manager/) 開啟現有的 `git svn` 工作副本。

## 開始之前 {#requirements}

用 :ui[app.name > settings.title > settings.gitConfig] 裡選取的 Git 程式執行 `git svn --version`。如果執行失敗，請安裝 `git-svn` 和 Subversion 的 Perl 繫結，或選擇已包含兩者的 Git 程式。如果伺服器需要登入或信任憑證，先在這台 Mac 的 SVN 用戶端完成設定。

## 複製 SVN 儲存庫 {#clone}

在儲存庫管理視窗的加入選單裡選 :ui[svn.clone]。填入 SVN 網址與這台 Mac 上的空白目的檔案夾，也可以指定尚未建立的檔案夾。

::screenshot[SVN 複製對話框，已填入儲存庫網址與這台 Mac 上的目的檔案夾，並選取標準配置。]{name="svn-clone" frame="dialog"}

選擇 :ui[svn.layout] 後按一下 :ui[clone.submit]。進度顯示在儲存庫列表裡，可從 :ui[toolbar.clone] 取消或重試。

- :ui[svn.layout.single] — 填入要追蹤的 SVN 路徑的完整網址，例如專案的 `trunk`。
- :ui[svn.layout.standard] — 填入包含 `trunk`、`branches` 和 `tags` 的專案網址。
- :ui[svn.layout.custom] — 填入專案網址與 :ui[svn.trunk]，再依專案的配置填寫 :ui[svn.branches] 和 :ui[svn.tags]。

## 取得修訂與更新分支 {#sync}

在儲存庫側邊欄的 :ui[svn.remotes] 下，開啟對應遠端的選單。展開遠端可瀏覽它的追蹤參照。一般的 Git 遠端單獨列在 :ui[svn.gitRemotes] 下。

- :ui[svn.fetch] — 下載修訂並更新 SVN 追蹤參照，目前的分支保持原位。
- :ui[svn.update] — 取得修訂後，將目前的分支重定基底至 SVN 的最新修訂。請先提交或暫存本機變更。如果重定基底因衝突暫停，可在 [衝突畫面](/guide/work/conflicts/) 繼續或中止。

## 發佈提交 {#publish}

工作區乾淨，且待發佈的非空提交排成線性歷史時，選擇 :ui[svn.publish]。確認前先核對目的網址和提交數量。發佈可能改變本機 Git 提交的雜湊值。

::screenshot[SVN 發佈確認對話框顯示主幹網址，並詢問是否要發佈兩筆提交。]{name="svn-publish" frame="dialog"}

如果發佈中斷後選單出現 :ui[svn.verify]，再次發佈前先用它確認。在 :ui[activity.title] 裡查看已確認的 SVN 修訂和剩餘的提交數。如果本機分支還包含已發佈的變更，先從 SVN 更新分支，再確認一次。
