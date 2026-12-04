---
title: "Git と SVN"
description: "Mac に SVN リポジトリをクローンし、リビジョンの取得、ブランチの更新、Git コミットの SVN への公開を行います。"
---

Spooky は `git svn` を使って、Mac 上の Git リポジトリと SVN リポジトリを同期します。SVN からクローンするか、既存の `git svn` 作業コピーを [リポジトリウインドウ](/guide/repositories/manager/) で開けます。

## はじめる前に {#requirements}

:ui[app.name > settings.title > settings.gitConfig] で選んだ Git で `git svn --version` を実行します。失敗する場合は、`git-svn` と Subversion の Perl バインディングをインストールするか、両方が使える Git を選んでください。サーバーで認証や証明書の信頼設定が必要な場合は、先に Mac の SVN クライアントで設定します。

## SVN リポジトリをクローンする {#clone}

リポジトリウインドウの追加メニューから :ui[svn.clone] を選びます。SVN の URL と、この Mac 上の空の保存先フォルダを入力します。まだ存在しないフォルダも指定できます。

::screenshot[SVN のクローンダイアログ。リポジトリの URL とこの Mac 上の保存先が入力され、標準レイアウトが選択されています。]{name="svn-clone" frame="dialog"}

:ui[svn.layout] を選び、:ui[clone.submit] をクリックします。進捗はリポジトリ一覧に表示されます。:ui[toolbar.clone] から取り消しや再試行ができます。

- :ui[svn.layout.single] — プロジェクトの `trunk` など、追跡したい SVN パスの URL を入力します。
- :ui[svn.layout.standard] — `trunk`、`branches`、`tags` を含むプロジェクトの URL を入力します。
- :ui[svn.layout.custom] — プロジェクトの URL と :ui[svn.trunk] を入力します。プロジェクトで使っていれば :ui[svn.branches] と :ui[svn.tags] も入力します。

## リビジョンを取得して更新する {#sync}

リポジトリのサイドバーの :ui[svn.remotes] で対象リモートのメニューを開きます。リモートを展開すると追跡参照を確認できます。通常の Git リモートは :ui[svn.gitRemotes] にまとまっています。

- :ui[svn.fetch] — リビジョンを取得し、SVN の追跡参照を更新します。現在のブランチの位置はそのままです。
- :ui[svn.update] — リビジョンを取得し、現在のブランチを SVN の変更の上にリベースします。ローカルの変更は先にコミットまたはスタッシュしてください。競合で止まったら [競合画面](/guide/work/conflicts/) で続行または中止できます。

## コミットを公開する {#publish}

作業コピーがクリーンで、空でないコミットが直線的に並んでいるときに :ui[svn.publish] を選びます。確定する前に公開先の URL とコミット数を確認してください。公開するとローカルの Git コミットのハッシュが変わることがあります。

::screenshot[SVN への公開の確認ダイアログ。トランクの URL が表示され、2 件のコミットを公開するか確認しています。]{name="svn-publish" frame="dialog"}

公開が中断され、メニューに :ui[svn.verify] が表示されたら、再公開する前に実行してください。確認済みの SVN リビジョンと残りのコミット数は :ui[activity.title] で確認できます。公開済みの変更がローカルブランチに残っている場合は、SVN からブランチを更新して再度確認してください。
