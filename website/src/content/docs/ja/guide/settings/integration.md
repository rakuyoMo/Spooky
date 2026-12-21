---
title: "連携"
description: "外部の比較ツールとマージツール、エディタ、ターミナルを選び、Finder との連携を設定します。"
---

Spooky は、Mac のほかのアプリケーションと連携します。ブラウザ、比較ツールとマージツール、エディタ、ターミナル、Finder です。このページでは、それぞれをどこで設定するかを説明します。

## 「連携」ページ {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration] には 3 つの設定があります。

### github.com からのリンク {#github-links}

github.com では、リポジトリをデスクトップアプリケーションで開くボタンが、Mac にリンクを送ります。どのアプリケーションが受け取るかは、:ui[settings.github] で決めます。メニューには、こうしたリンクを開ける Mac 上のアプリケーションが並びます。

Spooky を選ぶと、これらのリンクはクローンのダイアログを開きます。[リポジトリをクローンする](/guide/repositories/navigation/#link-clone) を参照してください。

### SSH エージェント {#ssh-agent}

SSH エージェントは、ロックを解除した鍵を保持します。Spooky は、SSH でサーバやリモートにログインするときと、SSH 鍵でコミットに署名するときに使います。

:ui[settings.sshAgent] の選択肢は :ui[settings.sshAgent.system] の 1 つです。Spooky は次の順序でエージェントを探します。

1. :ui[settings.environment] ページで自分で追加した変数の `SSH_AUTH_SOCK`（[この Mac 上の変数](/guide/settings/general/#local-variables) を参照）
2. ログインシェルの `SSH_AUTH_SOCK`。そのページでログインシェルの読み取りがオンになっている場合
3. macOS が起動するエージェント

パスワードマネージャに付属するものなど、別のエージェントを使うには、:ui[settings.environment] ページかログインシェルで `SSH_AUTH_SOCK` を設定します。

エージェントが動いていないと、メニューの横に黄色の警告ボタンが表示されます。クリックすると、対処方法が表示されます。

:::note[サーバリポジトリ]
Spooky がエージェントをサーバに転送することはありません。サーバの Git は、そのマシン自身のエージェントと鍵を使います。
:::

### クラッシュレポート {#crash-reports}

Spooky が前回予期せず終了したときは、次の起動時に、クラッシュを報告するかどうかを尋ねます。:ui[settings.crashReports.always] を選択すると、確認を省いてすぐに Issue ページを開きます。最初はオフです。

レポートに含まれる内容は [クラッシュレポート](/reference/data-privacy/#crash-reports) を参照してください。

## ツールバーボタン {#toolbar-buttons}

ツールバーボタンは、自分で書いたスクリプトをワンクリックで実行します。:ui[app.name > settings.title > settings.toolbar] に、作成したボタンが並びます。

::screenshot[設定ウインドウのツールバーページ。表には「ステージングにデプロイ」「テストを実行」「Diff レイアウトを切り替え」が並び、それぞれにアイコンとスクリプトの 1 行目があります。表の下に追加ボタンと削除ボタン、右側に「編集…」ボタンがあります。]{name="settings-toolbar-buttons" frame="window"}

- 作成するには、追加ボタンをクリックします。アイコンを選び、名前を付けて、スクリプトを入力します。
- 変更するには、ボタンをダブルクリックするか、選択して :ui[toolbarButtons.edit] をクリックします。
- 削除するには、選択して削除ボタンをクリックします。すべてのウインドウのツールバーからなくなります。

::screenshot[「ステージングにデプロイ」の「ツールバーボタンを編集」ダイアログ。アイコンは紙飛行機です。スクリプトは make deploy を実行し、成功したら spooky notify、失敗したら spooky dialog を呼び出します。ボタンは「キャンセル」と「保存」です。]{name="settings-toolbar-buttons-edit" frame="dialog"}

ボタンをツールバーに置くには、:ui[menu.view > menu.customizeToolbar] を選び、好きな位置にドラッグします。名前が長すぎるときは、ツールバーでは途中で切れて “…” が付きます。ボタンにポインタを合わせると、名前全体が表示されます。

ボタンをクリックしたときの動作は次のとおりです。

- スクリプトは、この Mac 上のリポジトリのフォルダで実行されます。
- zsh で実行されます。1 行目が `#!` で始まるときは、その行で選んだプログラムで実行されます。たとえば `#!/usr/bin/env python3` です。手元のスクリプトファイルを実行するには、`sh ~/bin/deploy.sh` のように、それを実行するコマンドを入力します。
- この Mac 上の Git と同じ変数を受け取ります。[この Mac 上の変数](/guide/settings/general/#local-variables) を参照してください。
- 成功したときは、スクリプトが Spooky に表示を頼まない限り何も表示されません。失敗すると、Spooky がスクリプトの出力と終了ステータスを表示します。

スクリプトは、リポジトリと現在のウインドウについての次の変数も受け取ります。値のない変数は設定されません。

| 変数 | 値 |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | リポジトリのフォルダ。サーバリポジトリでは、サーバ上のパスです。 |
| `SPOOKY_REPOSITORY_NAME` | そのフォルダの名前 |
| `SPOOKY_SSH_HOST` | サーバリポジトリのホストエイリアス |
| `SPOOKY_BRANCH` | 現在のブランチ。HEAD が分離しているときは設定されません。 |
| `SPOOKY_HEAD` | HEAD が指すコミットの完全なハッシュ |
| `SPOOKY_UPSTREAM` | 現在のブランチの上流。たとえば `origin/main` です。 |
| `SPOOKY_REMOTE` | 上流があるリモート。リモートに上流がないときは `origin` です。 |
| `SPOOKY_REMOTE_URL` | そのリモートのフェッチ URL |
| `SPOOKY_DIFF_VIEW` | 現在の差分表示：`unified` または `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | 通常レイアウトのサイドバー方式：`fixed` または `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | 現在のウインドウでサイドバーが表示されているか：`1` または `0` |

スクリプトから `spooky` コマンドを使って、通知やダイアログを表示したり、差分表示やサイドバーを切り替えたりできます。

| コマンド | 動作 |
|---|---|
| `spooky notify <タイトル> [<本文>]` | Spooky が通知を送ります。[システム通知](/guide/advanced/queue-activity/#notifications) を参照してください。 |
| `spooky dialog <タイトル> [<説明>] [<内容>]` | リポジトリのウインドウにダイアログが表示されます。内容は :ui[toolbarButtons.dialog.details] に表示され、スクロールやコピーができます。 |
| `spooky diff-view <unified\|side-by-side\|toggle>` | すべてのリポジトリウインドウで、差分表示を :ui[diff.view.unified] または :ui[diff.view.sideBySide] に切り替えるか、`toggle` で交互に切り替えます。[1 列と 2 列](/guide/work/diff/#views) を参照してください。 |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | すべてのリポジトリウインドウで通常レイアウトのサイドバー方式（`fixed`、`floating`、`toggle`）を切り替えるか、`show`、`hide`、`toggle-visibility` で現在のウインドウのサイドバーの表示・非表示を切り替えます。[サイドバーの表示方法](/guide/repositories/navigation/#sidebar-presentation) を参照してください。 |

- `notify` と `dialog` の各項目は引用符で囲みます。説明なしで内容だけを表示するには、`spooky dialog "完了" "" "$log"` のように説明を空にします。
- Spooky がコマンドを処理している間も、スクリプトはそのまま実行を続けます。
- 上の変数と同じく、このコマンドを使えるのはスクリプトと、そこから起動したプログラムだけです。ターミナルで実行すると「command not found」と表示されます。
- ほかの言語のスクリプトからも実行できます。たとえば Python では `subprocess.run(["spooky", "notify", "完了"])` です。
- 使い方が正しくないときは、使い方を出力して、ステータス 2 で終了します。

たとえば次のスクリプトは、デプロイしてから結果を知らせます。

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "デプロイ完了" "$SPOOKY_BRANCH をステージングに反映しました"
else
  spooky dialog "デプロイ失敗" "make deploy がエラーで止まりました。" "$(cat deploy.log)"
fi
```

::screenshot[デプロイに失敗したときにスクリプトが開くダイアログ。Spooky のアイコンが付いています。タイトルは「デプロイ失敗」、説明は「make deploy がエラーで止まりました。」で、「詳細」にデプロイのログが表示されています。ボタンは「閉じる」だけです。]{name="settings-toolbar-buttons-result" frame="dialog"}

1 つのボタンで、「2 列の差分表示 + 非表示のフローティングサイドバー」と「1 列の差分表示 + 表示した固定サイドバー」を行き来することもできます。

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

::screenshot[「Diff レイアウトを切り替え」の「ツールバーボタンを編集」ダイアログ。アイコンは 2 分割です。スクリプトは SPOOKY_DIFF_VIEW を確認し、1 列表示と表示した固定サイドバー、2 列表示と非表示のフローティングサイドバーを切り替えます。ボタンは「キャンセル」と「保存」です。]{name="settings-toolbar-buttons-layout" frame="dialog"}

現在の状態を確認せず、差分表示とサイドバー方式だけをそのまま切り替えるなら、`toggle` の 2 行で足ります。

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[サーバリポジトリ]
この場合も、スクリプトはこの Mac 上のホームフォルダで実行されます。サーバでコマンドを実行するには、上の変数を使って ssh を実行します。たとえば：

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## 比較ツールとマージツール {#diff-merge-tools}

ツールは :ui[settings.gitConfig] ページで設定します。

| 設定 | 内容 |
|---|---|
| :ui[externalTool.diffTool] | ファイルを比較するアプリケーション。最初は :ui[externalTool.noneSelected] です。 |
| :ui[externalTool.directoryDiff] | 複数のファイルを比較するとき、2 つのフォルダとして 1 つのウインドウで開きます。対応しているのは Kaleidoscope だけです。ほかのアプリケーションは、ファイルを 1 つずつ開きます。最初はオンです。 |
| :ui[externalTool.mergeTool] | 競合を解決するアプリケーション。最初は :ui[externalTool.noneSelected] です。 |
| :ui[externalTool.keepBackups] | マージ前のファイルを、末尾に `.orig` を付けて同じ場所に残します。最初はオフです。 |

Spooky は次のアプリケーションに対応しています。

| アプリケーション | 比較 | マージ |
|---|---|---|
| Araxis Merge | ○ | ○ |
| BBEdit | ○ | × |
| Beyond Compare | ○ | ○ |
| DeltaWalker | ○ | ○ |
| FileMerge | ○ | ○ |
| Kaleidoscope | ○ | ○ |
| P4Merge | ○ | ○ |
| TextMate | ○ | × |
| Visual Studio Code | ○ | ○ |

メニューには、インストールされていないアプリケーションも並びますが、選べません。ツールを選ぶ前に使おうとすると、どのアプリケーションを使うかを Spooky が尋ねます。

使い方は、[ほかのアプリケーションで比較する](/guide/work/diff/#external) と [ほかのアプリケーションでマージする](/guide/work/conflicts/#merge-tool) を参照してください。

## エディタ {#editors}

Spooky には、エディタを選ぶ独自の設定はありません。ファイルをほかのアプリケーションで開くには、作業コピーで右クリックして、:ui[files.open] または :ui[files.openWith] を選びます。:ui[files.openWith] サブメニューには、そのファイルを開けるアプリケーションが、デフォルトのものを先頭にして並びます。同じサブメニューは、コミットのファイルツリーと競合ウィザードにもあります。

サーバリポジトリでは、Visual Studio Code、Visual Studio Code Insiders、Cursor は、Remote SSH 拡張機能がインストールされていれば、サーバ上のファイルを直接開きます。ほかのアプリケーションには、コピーが渡されます。保存すると、Spooky が変更をサーバに書き戻します。[ターミナルとほかのアプリケーション](/guide/server/local-location/#terminal) を参照してください。

## ターミナル {#terminal}

:ui[settings.general] ページの :ui[settings.terminal] で、:ui[action.openTerminal] に使うアプリケーションを選びます。Spooky は、ターミナル、iTerm、Warp、Ghostty、WezTerm、Otty、Rex に対応しています。メニューには、インストールされているものと、追加したその他のターミナルが並びます。最初はターミナルが使われます。

::screenshot[Spooky の設定の一般ページで、ターミナルに Rex を選択した状態。]{name="settings-terminal" frame="closeup"}

:ui[action.openTerminal] は次の場所にあります。

- :ui[menu.file] メニュー
- ツールバーの :ui[toolbar.terminal]
- サイドバーの作業コピーのメニュー
- 作業コピーのファイル一覧にあるファイルまたはフォルダのメニュー。ターミナルは、そのフォルダ、またはファイルのあるフォルダで開きます。
- リポジトリウインドウのリポジトリのメニューと、最近のクローンのメニュー
- サイドバーのワークツリーのメニュー
- [クイックアクション](/guide/repositories/navigation/#quick-actions)

ローカルのリポジトリでは、ターミナルはこの Mac 上のフォルダで開きます。サーバリポジトリでは、SSH でログインして、サーバ上のフォルダに移動します。[ターミナルとほかのアプリケーション](/guide/server/local-location/#terminal) を参照してください。

[Rex](https://www.superlogical.com/rex) を選ぶと、Mac 上のフォルダは Rex のタブで開きます。サーバリポジトリの場合は、Rex がローカルにセッションを作成し、既存のホストエイリアスで SSH 接続します。サーバリポジトリを開くには Rex 0.1.0-preview.28 以降が必要です。

Spooky がターミナルや iTerm を初めて開くとき、または Rex でサーバリポジトリを初めて開くとき、macOS はオートメーションの許可を求めます。許可しないと、Spooky は :ui[error.terminal] と表示します。あとで許可するには、**アップルメニュー › システム設定 › プライバシーとセキュリティ › オートメーション** と選択し、Spooky の下でそのアプリケーションをオンにします。

### その他のターミナル {#other-terminal}

一覧にないターミナルを使うには、メニューで :ui[settings.terminal.other] を選びます。:ui[customTerminal.application] メニューで :ui[customTerminal.choose] を選んでアプリケーションを指定し、ローカルリポジトリとサーバリポジトリのそれぞれで、Spooky がそれを開く方法を選びます。

| 方法 | 内容 |
|---|---|
| :ui[customTerminal.method.openDirectory] | フォルダをアプリケーションに渡します。アイコンにフォルダをドロップするのと同じです。ローカルリポジトリでのみ使えます。 |
| :ui[customTerminal.method.runProgram] | 入力した引数でプログラムを実行します。アプリケーションを選ぶと、プログラムにはそのアプリケーション自身の実行ファイルが入ります。 |
| :ui[customTerminal.method.launchOnly] | アプリケーションを開くだけです。 |

引数の `{directory}` はこの Mac 上のフォルダに、`{command}` はサーバにログインしてフォルダに移動する SSH コマンドに置き換わります。どちらも、スペースや引用符を含んでいても 1 つの完全な引数として渡されるので、引用符で囲む必要はありません。引数はスペースで区切られます。1 つの引数の中にスペースを入れるには、一重引用符または二重引用符で囲みます。

たとえば Alacritty では、両方で :ui[customTerminal.method.runProgram] を選びます。

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[Alacritty 用に設定した「その他のターミナル」ダイアログ。ローカルリポジトリとサーバリポジトリはどちらも「プログラムを実行」で、起動プログラムは Alacritty.app 内の実行ファイル、引数はそれぞれ `--working-directory {directory}` と `-e /bin/sh -c {command}` です。ボタンは「キャンセル」と「保存」です。]{name="settings-terminal-other" frame="dialog"}

:ui[customTerminal.method.launchOnly] の場合、:ui[action.openTerminal] はまずフォルダのパス（サーバリポジトリでは SSH コマンド）とコピーボタンを表示します。そこからターミナルを開いて、ペーストします。

Spooky が保存するその他のターミナルは 1 つです。変更するには、もう一度 :ui[settings.terminal.other] を選びます。

## Finder {#finder}

- **フォルダを表示する**：:ui[action.revealFinder] は、リポジトリのフォルダまたはファイルを Finder で表示します。サーバリポジトリでは、この Mac 上の場所が必要です。[Finder で表示する](/guide/server/local-location/#show-in-finder) を参照してください。
- **リポジトリを追加する**：Finder からリポジトリのフォルダをリポジトリウインドウにドラッグします。[リポジトリを追加する](/guide/repositories/manager/#add) を参照してください。
- **Dock**：Spooky のアイコンにフォルダをドロップすると、そのフォルダがあるリポジトリが開きます。アイコンを右クリックすると、サーバリポジトリも含めて、最近使ったリポジトリを選べます。[最近使ったリポジトリと Dock](/guide/repositories/navigation/#recent) を参照してください。
- **テーマ**：Finder で `.spookytheme` ファイルを開くと、テーマが追加されます。[テーマを共有する](/guide/settings/appearance/#share-themes) を参照してください。

## 関連ページ

- [一般、アップデート、環境](/guide/settings/general/)
- [ユーザプロファイルと Git 設定](/guide/settings/identity/)
- [この Mac 上の場所](/guide/server/local-location/)
- [SSH を準備する](/guide/server/prepare-ssh/)
