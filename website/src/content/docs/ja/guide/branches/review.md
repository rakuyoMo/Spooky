---
title: "ブランチの整理"
description: "ローカルブランチと origin リモートブランチをベースブランチと比較し、チェックアウトせずにレビューし、アーカイブの提案に従い、ブランチを自動でアーカイブします。"
---

ブランチの整理は、ローカルブランチと `origin` リモートブランチを一覧にして、それぞれをベースブランチと比較します。リモートブランチはチェックアウトしなくてもそのまま内容を確認してレビューでき、マージできるブランチ、競合するブランチ、古いブランチ、リモートブランチがなくなったブランチがわかります。何をレビューし、マージし、アーカイブし、削除するかを決めるのに役立ちます。

開くには、サイドバーの上部にある :ui[review.title] をクリックするか、:ui[menu.view > review.show]（<kbd>⌘5</kbd>）を選びます。

::screenshot[ブランチの整理のウインドウ。ベースブランチは main です。一覧には feature/csv-export から spike/radar-overlay までの 6 つのブランチが並び、それぞれにマージの状態、進んでいるコミットと遅れているコミットの数、追跡しているブランチが表示されています。feature/units-toggle が選択されていて、右側の詳細にはそのコミットと競合のボタンが表示されています。]{name="branches-review" frame="window" markers="41.8,9 47.3,9 22,52 76,9"}

1. ベースブランチ
2. フィルタボタン
3. ブランチをきれいにマージできるかどうか
4. 競合のボタン

## 一覧 {#list}

一覧の上部にある :ui[review.compareTo] のメニューでベースブランチを選びます。ローカルブランチと `origin` リモートブランチのどちらも選べます。最初は `next`、`develop`、`dev`、`main`、`master` のうち、リポジトリにある最初のものです。どれもなければ現在のブランチです。

一覧にはローカルブランチと `origin` リモートブランチの両方が並び（両方ある場合はグループに分かれます）、ブランチごとに 1 行が表示されます。

- 左のアイコンは、ブランチをベースへきれいにマージできるか、競合が起きるかを示します。ポインタを合わせると詳細がわかります。
- 右には、ブランチがベースよりどれだけ進んでいて、どれだけ遅れているかがコミットの数で表示されます。Spooky が比較している間は :ui[review.comparing] と表示されます。
- 2 行目には、ローカルブランチが追跡しているリモートブランチ（なければ :ui[review.noTracking]、リモートブランチがなくなっていると赤文字）、または `origin` リモートブランチのリモート名が表示されます。
- ブランチが最後に更新された時期と、そのブランチの最新のプルリクエストまたはマージリクエスト。番号と、状態を表す色が付きます。

## フィルタと並べ替え {#filter}

右上のフィルタボタンで、一部のブランチだけを表示できます。

- :ui[review.filter.stale] と :ui[review.filter.active] は、古いかどうかでブランチを分けます。古いとは、サイドバーの [表示設定](/guide/branches/branches/#filter) で決めた期間、新しいコミットがないことです。最初は 6 か月です。
- :ui[review.filter.trackingError] は、リモートブランチがなくなったブランチを表示します。
- :ui[review.filter.mergeable] と :ui[review.filter.conflicts] は、ベースへマージしたときの結果で分けます。
- :ui[pr.filter.with] と :ui[pr.filter.without] は、オープンなプルリクエストまたはマージリクエストの有無で分けます。リモートの [ホスティングアカウント](/guide/hosting/accounts/) が必要です。ない場合は、一覧がそのことを知らせます。
- :ui[review.filter.none] は、すべてのブランチをまた表示します。

隣の表示設定ボタンは、一覧を :ui[review.sort.name] または :ui[review.sort.date] で、:ui[review.sort.ascending] または :ui[review.sort.descending] に並べ替えます。Spooky はフィルタと並び順の両方を覚えています。

ツールバーの検索フィールドは、最初は :ui[review.search.branchName] で一覧を絞り込みます。ローカルブランチと `origin` リモートブランチの両方が対象です。入力した文字がその順にブランチ名に含まれていれば、間に別の文字があっても一致します。ブランチを 1 つ選択すると、虫眼鏡メニューからその比較結果の検索に切り替えられます。:ui[compare.commits] の範囲（:ui[history.search.message]、:ui[history.search.author]、:ui[history.search.committer]、:ui[history.search.file]、:ui[history.search.hash]、:ui[history.search.sinceDate]、:ui[history.search.untilDate]）、または :ui[history.changeset] の範囲（:ui[history.search.fileName]、:ui[history.search.path]）を選びます。このとき検索語を入力すると、対応するタブへ自動で切り替わります。

## 詳細 {#details}

ブランチを選択すると、ベースとの比較が右側に表示されます。上部にはブランチとベースが表示されます。マージで競合が起きる場合は、そこにあるボタンでファイルの一覧を見られます。

:ui[compare.commits] には、ブランチがベースから分かれたあとに作ったコミットが並びます。クリックするとコミットを選択でき、ダブルクリックするとウインドウ全体のコミット詳細が開き、本文を含むメッセージ全体を確認できます。この状態ではツールバーの検索は :ui[history.changeset] によるファイルの絞り込みだけを行います。:ui[history.changeset] は、それらのコミットが変更した内容を表示します。両方の上にある概要には、:ui[review.summary.contributors]、:ui[review.summary.updated]、:ui[review.summary.tracking]、:ui[review.summary.mergeStatus] が表示されます。

:ui[history.changeset] のファイルは、[2 つのリビジョンを比較する](/guide/history/commit-details/#compare) ときと同じように扱えます。すべてのファイルの変更を表示または隠すには、一覧の上にある :ui[history.expandAll] または :ui[history.collapseAll] をクリックするか、<kbd>⌃⌘→</kbd> または <kbd>⌃⌘←</kbd> を押します。

::screenshot[ブランチの整理の右側にある詳細エリア。上部に feature/units-toggle → main が表示され、変更セットのタブが選択されています。概要の下にすべて折りたたむボタンとファイル数が並び、その下に展開された README.md のシンタックスハイライト付きの差分が表示されています。]{name="branches-review-changeset" frame="closeup"}

複数のブランチを一度に選択できます。たとえば、まとめてアーカイブまたは削除するときに使います。

## ブランチを操作する {#actions}

ブランチを右クリックするとメニューが開きます。ローカルブランチはサイドバーと同じメニューで、ベースと競合する場合は :ui[review.resolveConflicts] も表示されます（Spooky がそのブランチをチェックアウトしてベースをマージするので、そのあとブランチ上で競合を解決します。[競合を解決する](/guide/work/conflicts/) を参照）。`origin` リモートブランチにはリモートブランチ向けの操作が用意されており、チェックアウトせずにレビューや操作ができます。同じ種類のブランチを複数選択すると、そのすべてに操作を適用できます。2 つだけ選択し、そのうち少なくとも 1 つが `origin` リモートブランチの場合は、メニューから比較できます。

ローカルブランチを削除するには、選択して <kbd>⌘⌫</kbd> を押すか、行を左へスワイプして :ui[review.delete] をクリックします。サイドバーと同じように、Spooky は先に確認します。

## アーカイブの提案 {#archive-suggestions}

Spooky は、次の場合にローカルブランチの [アーカイブ](/guide/branches/branches/#archive) を提案します。

- 古いブランチである場合
- プルリクエストまたはマージリクエストがマージされ、そのあとブランチに新しいコミットがない場合

ピン留めしたブランチとアーカイブ済みのブランチは提案されません。`main`、`master`、`trunk`、`dev`、`develop`、`next` と、ほかのブランチの親になっているブランチも同じです。

提案があり、自動アーカイブがオフのときは、ブランチの数が付いたボタンがサイドバー下部に現れます。クリックすると :ui[review.archive.title] が開きます。

1. アーカイブするブランチを選択するか、:ui[menu.selectAll] を選択します。最初は何も選択されていません。各ブランチには、提案された理由が表示されます。:ui[pr.archive.merged] か :ui[review.filter.stale] です。
2. :ui[review.archive.submit] をクリックします。

::screenshot[ブランチをアーカイブするダイアログ。3 つのブランチが並び、どれにも「古い」と表示されていて、1 つが選択されています。下端には、ブランチを自動でアーカイブするスイッチがあります。]{name="branches-archive" frame="dialog"}

そのあと、サイドバー下部に、アーカイブしたブランチの数を知らせるメモが :ui[review.archived.undo] ボタンと一緒に表示されます。<kbd>⌘Z</kbd> も使えます。:ui[activity.title] には、各ブランチがアーカイブされた理由が記録されます。

## 自動でアーカイブする {#auto-archive}

Spooky は、アーカイブするブランチがないかを 1 日に 1 回調べられます。次のどれでもオンにできます。どれも同じ設定です。

- :ui[review.archive.title] ダイアログの :ui[review.archive.auto]
- サイドバーの表示設定の :ui[sidebar.autoArchive]
- :ui[app.name > settings.title] › :ui[settings.general] の :ui[settings.autoArchive]（[操作](/guide/settings/general/#operations) を参照）

最初はオフです。

Spooky は、リポジトリごとに 1 日に 1 回、そのウインドウで作業している間に提案を探します。提案があれば、同じダイアログを開きます。そこでアーカイブするブランチを選びます。アーカイブしてもしなくても、次に調べるのは 1 日後です。

ブランチを対象から外すには、ブランチを右クリックして、メニューのアーカイブの項目の下にある :ui[review.skipAutoArchive] を選択します。

この方法でブランチがアーカイブされると、次のようになります。

- 通知に :ui[review.archived.notification] と表示されます。:ui[activity.title] の記録の名前は :ui[review.autoArchive] です。
- サイドバーの :ui[sidebar.archived] の横の点は、まだ見ていないブランチがあることを示します。そのブランチをクリックすると、少ししてマークが消えます。すべて消すには、:ui[sidebar.archived] を右クリックして :ui[sidebar.markAllReviewed] を選びます。

## 関連ページ

- [ブランチ](/guide/branches/branches/)
- [マージとリベース](/guide/branches/merge-rebase/)
- [プルリクエストとマージリクエスト](/guide/hosting/pull-requests/)
- [ホスティングアカウント](/guide/hosting/accounts/)
