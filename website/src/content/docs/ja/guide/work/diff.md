---
title: "変更を確認してステージする"
description: "ファイルの変更の読み方、差分の表示の調整、ファイル単位・ブロック単位・行単位でのステージと破棄について説明します。"
---

作業コピーでファイルを選択すると、右のカラムにその差分が表示されます。何が変わったかを 1 行ずつ確認できます。ここで、次のコミットに入れる部分だけをステージし、残りを破棄できます。

## 差分を読む {#read}

差分はブロックに分かれています。ブロックは、変更された行と、その前後にある変更のない数行をまとめたものです。見出しの行は、そのブロックがファイルのどこにあるかを示します。

- 追加された行は緑、削除された行は赤で表示されます。2 列の行番号は、ファイルの古いバージョンと新しいバージョンのものです。:ui[diff.view.sideBySide] では、それぞれの列にその列の行番号だけが、中央に寄せて表示されます。
- ファイルにステージ済みの変更と未ステージの変更の両方があるときは、カラムの上部にある :ui[working.unstaged] と :ui[working.staged] で切り替えます。変更のない側は淡く表示されます。
- 差分の下のバーには、ブロックの数と、追加された行数、削除された行数が表示されます。
- 画像の場合は、[Git LFS](/guide/advanced/lfs/#images) で保存されているものも含めて、古い画像と新しい画像が表示されます。:ui[diff.twoUp] は 2 つを並べて表示します。:ui[diff.oneUp] は 1 つずつ表示し、:ui[diff.old] と :ui[diff.new] で切り替えます。LFS オブジェクトがまだダウンロードされていないときは、:ui[diff.imageLFSUnavailable] と表示されます。

::screenshot[並べて表示の画像差分。市松模様の上に WebP 画像の旧バージョンと新バージョンが左右に並び、それぞれの画像の下にピクセルサイズとファイルサイズ、下部に「並べて表示」と「1 枚ずつ表示」の切り替えボタンが表示されています。]{name="diff-image" frame="closeup"}

とても大きな差分はウインドウの動作を遅くすることがあるため、Spooky は先に確認を求めます：:ui[working.largeDiff] 表示するには :ui[working.showDiff] をクリックします。サイズの上限は、:ui[app.name > settings.title] › :ui[settings.general] の :ui[working.diffThreshold] です。デフォルトは 20,000 kB です。[履歴と差分](/guide/settings/general/#history) を参照してください。

## ユニファイド表示と分割表示 {#views}

差分の表示には 2 種類あります。

- :ui[diff.view.unified] は、古い行と新しい行を 1 列に並べます。変更ごとに、削除された行のあとに追加された行が続きます。これがデフォルトです。
- :ui[diff.view.sideBySide] は、古いバージョンを左、新しいバージョンを右に並べます。それぞれの列は、空白の行を挟まずに上から続けて並びます。

::screenshot[1 列に並んだ差分。削除された行は赤、その下の追加された行は緑です。]{name="diff-unified" frame="closeup"}

::screenshot[同じ差分を 2 列に並べたもの。左が古いバージョン、右が新しいバージョンです。書き換えた行は青で、中央の帯が左右を結び、変更された語は、それぞれの行の中で強調表示されています。追加したクラスは緑で、左の列の対応する位置には細い線が引かれています。]{name="diff-side-by-side" frame="closeup"}

:ui[diff.view.sideBySide] では、次のように表示されます。

- 行を削除しただけの変更は赤、行を追加しただけの変更は緑、両側に行がある変更は青になります。
- 中央の帯が、同じ変更の左右の行を結びます。片側に行がないときは、その側の対応する位置に同じ色の細い線が引かれます。
- 青の変更では、変更された語が削除・追加・変更に応じて赤・緑・青の濃い色で示され、残りは淡い色になります。グループ全体が変わった場合は語を個別に示しません。図では `Number(windSpeed)` が `numeric(line, "wind speed", windSpeed)` に変わり、青い強調表示は折り返された行でも変更された語に沿って表示されます。
- 2 つの列は 1 本のスクロールバーで一緒にスクロールします。1 つの変更の中では短い方の列が止まってもう片方を待ち、変更は上から約 3 分の 1 の位置でそろいます。
- ブロックの見出しの行はありません。2 つのブロックの間の変更のない行は、波線が横切る 1 行にまとめられ、:ui[diff.unchangedLines]{1="12"} のように表示されます。クリックすると、その場で展開されます。

切り替えるには、:ui[menu.view > diff.viewMenu] から選びます。:ui[app.name > settings.title] › :ui[settings.text] を開き、:ui[text.diffView] の行の絵をクリックしても切り替えられます。[ツールバーボタン](/guide/settings/integration/#toolbar-buttons)のスクリプトから `spooky diff-view` で切り替えることもできます。

選んだ表示は、すべてのリポジトリ、作業コピー、履歴のどこにでも適用されます。次の 2 つの差分は、常に :ui[diff.view.unified] です。

- :ui[history.mergeDiff] が :ui[history.mergeDiff.mergedFilePaths] のときの、マージコミットの変更セット。[変更セット](/guide/history/commit-details/#changeset) を参照してください。
- :ui[app.name > settings.title] › :ui[settings.themes] のプレビュー

## 差分のオプション {#options}

差分の下のバーには、よく変更するオプションがあります。

- 左端には 2 つのボタンがあります。ポインタを合わせると名前が表示されます。
  - :ui[diff.ignoreWhitespace] は、スペースとタブだけの変更を除外します。ファイルにそれ以外の変更がない場合、差分には :ui[diff.onlyWhitespace] と表示されます。
  - :ui[diff.showEntireFile] は、変更を反映した状態でファイル全体を表示します。いま見ている差分にだけ適用されます。
- 右端の :ui[diff.context] では、それぞれの変更の前後に表示する変更のない行の数を設定します。デフォルトは 3 です。:ui[menu.view > diff.contextMenu] からも選べます。

空白とコンテキストの設定は、すべてのリポジトリ、作業コピー、履歴のどこにでも適用されます。

そのほかのオプションは :ui[app.name > settings.title] › :ui[settings.text] にあります。

| 設定 | 動作 |
|---|---|
| :ui[text.diffView] | 差分を 1 列で表示するか、2 列で表示するかを選びます。[ユニファイド表示と分割表示](#views) を参照してください。 |
| :ui[text.enableSyntaxColoring] | コードを言語に合わせて色分けします。デフォルトでオンです。 |
| :ui[text.syntaxColoringInDiffs] | 差分でもシンタックスカラーを使います。デフォルトでオンです。 |
| :ui[text.showInvisibles] | スペース、タブ、行末を記号で表示します |
| :ui[text.tabWidth] | タブの幅をスペースの数で指定します |

これらの設定について詳しくは、[テキスト](/guide/settings/appearance/#text) を参照してください。色はテーマで決まります。[テーマ](/guide/settings/appearance/#themes) を参照してください。

## ファイル全体をステージする {#stage-file}

ステージとは、次のコミットに入れる変更を選ぶことです。ファイル全体をステージするには、次のいずれかの操作をします。

- ファイルの前にあるチェックボックスを選択します。そのファイルが選択されている場合は、選択中のすべてのファイルがステージされます。
- ファイルを選択して <kbd>スペース</kbd> を押します。選択中のファイルに未ステージの変更があればステージし、なければステージを解除します。
- 一覧の上の :ui[working.stageAll] をクリックするか、:ui[workspace.title > working.stageAllMenu]（<kbd>⇧⌘E</kbd>）を選びます。

ステージを解除するには、チェックボックスの選択を解除するか、もう一度 <kbd>スペース</kbd> を押すか、:ui[workspace.title > working.unstageAllMenu]（<kbd>⌥⇧⌘E</kbd>）を選びます。すべてがステージされると、:ui[working.stageAll] ボタンは :ui[working.unstageAll] に変わります。一部の変更だけがステージされている間は、<kbd>⌥</kbd> を押したままにすると切り替わります。

## ブロックをステージする {#chunks}

それぞれのブロックには、見出しの行の右端にボタンがあります。

- :ui[working.unstaged] 側：:ui[working.discardChunk] と :ui[working.stageChunk]
- :ui[working.staged] 側：:ui[working.unstageChunk]

ブロックはすぐに反対側へ移動します。ファイルの残りの部分はそのままです。

:ui[diff.view.sideBySide] にはブロックの見出しがありません。代わりに、変更の最初の行の行番号の横にアイコンがあります。

- :ui[working.unstaged] 側：左の列の » で変更を破棄し、右の列の + でステージします。
- :ui[working.staged] 側：右の列の − でステージを解除します。左の列にはアイコンはありません。

アイコンにポインタを置くと、:ui[working.stageGroup] のように何をするかが表示されます。使えないアイコンは淡く表示されます。

## 行をステージする {#lines}

1 つのブロックに別々のコミットに入れたい変更が混ざっているときは、一部の行だけをステージします。

1. 変更された行の行番号をクリックして選択します。もう一度クリックすると選択が解除されます。
2. さらに行を選択するには、その行番号もクリックします。行番号の上をドラッグすると連続した行を選択でき、<kbd>⇧</kbd> を押しながらクリックすると間にあるすべての行を選択できます。
3. ブロックの見出しにある :ui[working.stageLines] をクリックします。

::screenshot[src/readings.ts の差分にあるブロック。5 つの行が行番号で選択されていて、ブロックの見出しに「選択行を破棄」ボタンと「選択行をステージ」ボタンが表示されています。]{name="staging" frame="closeup"}

選択できるのは変更された行だけです。選択はブロックごとに独立していて、ボタンはそのブロックで選択した行に対して働きます。:ui[working.staged] 側では、ボタンは :ui[working.unstageLines] になります。

:ui[diff.view.sideBySide] では、削除された行は左の列の行番号を、追加された行は右の列の行番号をクリックします。次の点が異なります。

- ドラッグで選択されるのは、押し始めた列の行だけです。
- <kbd>⇧</kbd> を押しながらクリックすると、2 回のクリックが同じ列にあるときは、その列の間にある行だけが選択されます。別々の列にあるときは、両方の列の間にある行が選択されます。
- ブロックのボタンはありません。変更のアイコンは、その変更の中で選択した行に対して働き、名前も :ui[working.stageLines] のように変わります。変更の中で何も選択していないときは、変更全体に対して働きます。

## 変更を破棄する {#discard}

破棄すると、残しておきたくない変更が捨てられます。

- **1 つのファイル**：ファイルを右クリックしてメニューから :ui[working.discard.menu] を選ぶか、:ui[workspace.title > working.discardMenu]（<kbd>⇧⌘⌫</kbd>）を選びます。
- **すべて**：メニューバーから :ui[workspace.title > working.discardAllMenu] を選びます。
- **ブロックまたは一部の行**：ブロックの見出しにある :ui[working.discardChunk] または :ui[working.discardLines] をクリックします。:ui[diff.view.sideBySide] では、変更の横にある » をクリックします。

ファイルの場合、Spooky は先に確認を求めます。追跡中のファイルは、ステージ済みの変更も含めて、最後のコミットの状態に戻ります。新しいファイルはゴミ箱に入ります。実行するには、:ui[working.discard] または :ui[working.discardAll.submit] をクリックします。

ブロックと行の場合、Spooky は :ui[working.discardContent.title] と尋ねます。次回から確認を省くには、:ui[dialog.doNotAskAgain] を選択します。もう一度確認されるようにするには、:ui[app.name > settings.title] › :ui[settings.general] で :ui[settings.warnDiscardingChunks] をオンにします。[確認](/guide/settings/general/#confirmations) を参照してください。

:::caution
破棄した変更は、どのコミットにも入っていません。元に戻す方法は :ui[menu.edit > menu.undo]（<kbd>⌘Z</kbd>）だけで、それもリポジトリが次に変更されるまでです。新しいファイルは、ゴミ箱に残っている間は元に戻せます。
:::

:::note[サーバリポジトリ]
破棄すると、サーバ上のファイルが上書きされます。新しいファイルはサーバのゴミ箱に入ります。サーバにゴミ箱がない場合は、完全に削除されます。確認のダイアログには :ui[dialog.doNotAskAgain] があります。もう一度確認されるようにするには、:ui[settings.general] で :ui[settings.warnDiscardingOnServer] をオンにします。
:::

## ほかのアプリケーションで比較する {#external}

FileMerge や Kaleidoscope などの比較ツールで変更を確認するには、次のようにします。

- 右のカラムの上部にあるファイル名にポインタを合わせ、:ui[externalTool.action.diffTool] をクリックします。いま見ている側が比較されます。
- または、ファイルを右クリックして :ui[externalTool.compare] サブメニューから :ui[externalTool.compare.workingTreeToBase]、:ui[externalTool.compare.workingTreeToIndex]、:ui[externalTool.compare.indexToBase] のいずれかを選びます。

初回は、どのアプリケーションを使うかを Spooky が尋ねます。あとで変更するには、:ui[app.name > settings.title] › :ui[settings.gitConfig] の :ui[externalTool.diffTool] を使います。Spooky は Araxis Merge、BBEdit、Beyond Compare、DeltaWalker、FileMerge、Kaleidoscope、P4Merge、TextMate、Visual Studio Code に対応しています。[比較ツールとマージツール](/guide/settings/integration/#diff-merge-tools) を参照してください。

:::note[サーバリポジトリ]
比較ツールには、Mac 上の一時フォルダにあるファイルのコピーが渡されます。このフォルダは、リポジトリを閉じると削除されます。
:::

## 関連ページ

- [作業コピー](/guide/work/working-copy/)
- [変更をコミットする](/guide/work/commit/)
- [取り消しと復元](/guide/work/undo/)
