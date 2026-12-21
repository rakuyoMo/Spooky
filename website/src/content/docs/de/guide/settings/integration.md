---
title: "Integration"
description: "Wählen Sie externe Vergleichs- und Zusammenführungswerkzeuge, Editoren und Terminals und richten Sie die Finder-Integration ein."
---

Spooky arbeitet mit anderen Apps auf Ihrem Mac zusammen: Ihrem Browser, Vergleichs- und Zusammenführungswerkzeugen, Editoren, einem Terminal und dem Finder. Diese Seite zeigt, wo jede davon eingerichtet wird.

## Die Seite „Integration“ {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration] hat drei Einstellungen.

### Links von github.com {#github-links}

Auf github.com sendet die Taste, die ein Repository in einer Desktop-App öffnet, einen Link an Ihren Mac. :ui[settings.github] legt fest, welche App ihn erhält. Das Menü führt die Apps auf Ihrem Mac auf, die diese Links öffnen können.

Wählen Sie Spooky, und diese Links öffnen das Dialogfenster zum Klonen. Siehe [Ein Repository klonen](/guide/repositories/navigation/#link-clone).

### SSH-Agent {#ssh-agent}

Ein SSH-Agent hält entsperrte Schlüssel bereit. Spooky verwendet ihn, um sich per SSH an Servern und Remotes anzumelden und um Commits mit SSH-Schlüsseln zu signieren.

:ui[settings.sshAgent] hat eine Auswahl, :ui[settings.sshAgent.system]. Spooky sucht ihn in dieser Reihenfolge:

1. `SSH_AUTH_SOCK` unter Ihren eigenen Variablen auf der Seite :ui[settings.environment] (siehe [Variablen auf diesem Mac](/guide/settings/general/#local-variables))
2. `SSH_AUTH_SOCK` aus Ihrer Login-Shell, wenn das Lesen dort eingeschaltet ist
3. Der Agent, den macOS für Sie startet

Um einen anderen Agent zu verwenden, etwa den eines Passwortmanagers, setzen Sie `SSH_AUTH_SOCK` auf der Seite :ui[settings.environment] oder in Ihrer Login-Shell.

Wenn der Agent nicht läuft, erscheint neben dem Menü eine gelbe Warntaste. Klicken Sie darauf, um zu sehen, was zu tun ist.

:::note[Server-Repositorys]
Spooky leitet Ihren Agent niemals an einen Server weiter. Git auf dem Server verwendet den eigenen Agent und die eigenen Schlüssel jenes Rechners.
:::

### Absturzberichte {#crash-reports}

Wenn Spooky beim letzten Mal unerwartet beendet wurde, fragt es beim nächsten Start, ob der Absturz gemeldet werden soll. Aktivieren Sie :ui[settings.crashReports.always], um die Frage zu überspringen und die Issue-Seite sofort zu öffnen. Anfangs ist die Option ausgeschaltet.

Was der Bericht enthält, lesen Sie unter [Absturzberichte](/reference/data-privacy/#crash-reports).

## Symbolleistentasten {#toolbar-buttons}

Eine Symbolleistentaste führt mit einem Klick ein eigenes Skript aus. :ui[app.name > settings.title > settings.toolbar] listet die Tasten auf, die Sie angelegt haben.

::screenshot[Die Seite „Symbolleiste“ des Einstellungsfensters. Die Tabelle listet „Auf Staging bereitstellen“, „Tests ausführen“ und „Diff-Layout umschalten“, jeweils mit Symbol und der ersten Zeile des Skripts. Unter der Tabelle befinden sich die Tasten zum Hinzufügen und Entfernen, rechts eine Taste zum Bearbeiten.]{name="settings-toolbar-buttons" frame="window"}

- Zum Anlegen klicken Sie auf die Hinzufügen-Taste. Wählen Sie ein Symbol, geben Sie einen Namen ein und schreiben Sie das Skript.
- Zum Ändern doppelklicken Sie auf die Taste, oder wählen Sie sie aus und klicken Sie auf :ui[toolbarButtons.edit].
- Zum Löschen wählen Sie die Taste aus und klicken auf die Entfernen-Taste. Sie verschwindet aus der Symbolleiste jedes Fensters.

::screenshot[Das Dialogfenster „Taste bearbeiten“ für „Auf Staging bereitstellen“. Das Symbol ist ein Papierflieger. Das Skript führt make deploy aus und ruft danach bei Erfolg spooky notify auf, sonst spooky dialog. Die Tasten dienen zum Abbrechen und zum Sichern.]{name="settings-toolbar-buttons-edit" frame="dialog"}

Um eine Taste in die Symbolleiste zu legen, wählen Sie :ui[menu.view > menu.customizeToolbar] und ziehen sie an die gewünschte Stelle. Ist der Name zu lang, kürzt die Symbolleiste ihn mit „…“. Bewegen Sie den Zeiger über die Taste, um den ganzen Namen zu sehen.

Wenn Sie auf die Taste klicken:

- Das Skript läuft auf diesem Mac, im Ordner des Repositorys.
- Es läuft mit zsh. Beginnt die erste Zeile mit `#!`, wählt stattdessen diese Zeile das Programm, etwa `#!/usr/bin/env python3`. Um eine vorhandene Skriptdatei auszuführen, geben Sie einen Befehl ein, der sie startet, etwa `sh ~/bin/deploy.sh`.
- Es erhält dieselben Variablen wie Git auf diesem Mac. Siehe [Variablen auf diesem Mac](/guide/settings/general/#local-variables).
- Bei Erfolg wird nichts angezeigt, es sei denn, das Skript bittet Spooky darum. Schlägt es fehl, zeigt Spooky die Ausgabe des Skripts und den Status, mit dem es beendet wurde.

Das Skript erhält außerdem diese Variablen zum Repository und zum aktuellen Fenster. Eine Variable ohne Wert wird nicht gesetzt.

| Variable | Wert |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | Der Ordner des Repositorys. Bei einem Server-Repository der Pfad auf dem Server. |
| `SPOOKY_REPOSITORY_NAME` | Der Name dieses Ordners |
| `SPOOKY_SSH_HOST` | Der Host-Alias eines Server-Repositorys |
| `SPOOKY_BRANCH` | Der aktuelle Branch. Nicht gesetzt, wenn HEAD losgelöst ist. |
| `SPOOKY_HEAD` | Der vollständige Hash des Commits, auf den HEAD zeigt |
| `SPOOKY_UPSTREAM` | Der Upstream des aktuellen Branches, etwa `origin/main` |
| `SPOOKY_REMOTE` | Das Remote, auf dem der Upstream liegt. `origin`, wenn es keinen Upstream auf einem Remote gibt. |
| `SPOOKY_REMOTE_URL` | Die URL dieses Remotes zum Abrufen |
| `SPOOKY_DIFF_VIEW` | Die aktuelle Diff-Ansicht: `unified` oder `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | Der Seitenleistenmodus im normalen Layout: `fixed` oder `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | Ob die Seitenleiste im aktuellen Fenster sichtbar ist: `1` oder `0` |

Mit dem Befehl `spooky` kann das Skript Spooky außerdem bitten, etwas anzuzeigen oder Diff-Ansicht und Seitenleiste zu steuern:

| Befehl | Wirkung |
|---|---|
| `spooky notify <Titel> [<Text>]` | Spooky sendet eine Mitteilung. Siehe [Systemmitteilungen](/guide/advanced/queue-activity/#notifications). |
| `spooky dialog <Titel> [<Beschreibung>] [<Inhalt>]` | Über dem Repository-Fenster öffnet sich ein Dialog. Der Inhalt steht unter :ui[toolbarButtons.dialog.details], wo Sie ihn scrollen und kopieren können. |
| `spooky diff-view <unified\|side-by-side\|toggle>` | Schaltet die Diff-Ansicht in allen Repository-Fenstern auf :ui[diff.view.unified] oder :ui[diff.view.sideBySide] oder wechselt mit `toggle` zwischen beiden. Siehe [Eine Spalte oder zwei](/guide/work/diff/#views). |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | Schaltet den Seitenleistenmodus im normalen Layout in allen Repository-Fenstern um (`fixed`, `floating` oder `toggle`) oder blendet die Seitenleiste im aktuellen Fenster ein, aus oder um (`show`, `hide` oder `toggle-visibility`). Siehe [Darstellung der Seitenleiste](/guide/repositories/navigation/#sidebar-presentation). |

- Setzen Sie jeden Teil von `notify` und `dialog` in Anführungszeichen. Um Inhalt ohne Beschreibung zu zeigen, lassen Sie die Beschreibung leer, etwa `spooky dialog "Fertig" "" "$log"`.
- Während Spooky den Befehl ausführt, läuft das Skript weiter.
- Wie die Variablen oben steht der Befehl nur dem Skript und den Programmen zur Verfügung, die es startet. Im Terminal erscheint „command not found“.
- Auch Skripte in anderen Sprachen können ihn ausführen. In Python etwa: `subprocess.run(["spooky", "notify", "Fertig"])`.
- Wird der Befehl falsch verwendet, gibt er aus, wie er richtig verwendet wird, und endet mit Status 2.

Dieses Skript zum Beispiel stellt bereit und meldet dann, wie es gelaufen ist:

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "Bereitgestellt" "$SPOOKY_BRANCH läuft jetzt auf Staging"
else
  spooky dialog "Bereitstellung fehlgeschlagen" "make deploy ist mit einem Fehler abgebrochen." "$(cat deploy.log)"
fi
```

::screenshot[Das Dialogfenster, das das Skript öffnet, wenn die Bereitstellung fehlschlägt, mit dem Spooky-Symbol. Der Titel ist „Bereitstellung fehlgeschlagen“, die Beschreibung „make deploy ist mit einem Fehler abgebrochen.“ Unter „Details“ steht das Protokoll der Bereitstellung. Die einzige Taste dient zum Schließen.]{name="settings-toolbar-buttons-result" frame="dialog"}

Mit einer einzigen Taste können Sie auch zwischen zweispaltigen Diffs mit ausgeblendeter schwebender Seitenleiste und einspaltigen Diffs mit eingeblendeter fester Seitenleiste wechseln:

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

::screenshot[Das Dialogfenster „Taste bearbeiten“ für „Diff-Layout umschalten“. Das Symbol ist eine geteilte Ansicht. Das Skript prüft SPOOKY_DIFF_VIEW und wechselt zwischen zusammengeführtem Diff mit sichtbarer fester Seitenleiste und Nebeneinander-Diff mit ausgeblendeter schwebender Seitenleiste. Die Tasten dienen zum Abbrechen und zum Sichern.]{name="settings-toolbar-buttons-layout" frame="dialog"}

Wenn Sie Diff-Ansicht und Seitenleistenmodus einfach direkt umkehren möchten, genügen zwei Zeilen mit `toggle`:

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[Server-Repositorys]
Auch dann läuft das Skript auf diesem Mac, in Ihrem Benutzerordner. Um Befehle auf dem Server auszuführen, verwenden Sie ssh mit den Variablen oben. Zum Beispiel:

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## Vergleichs- und Zusammenführungswerkzeuge {#diff-merge-tools}

Die Werkzeuge werden auf der Seite :ui[settings.gitConfig] festgelegt.

| Einstellung | Wirkung |
|---|---|
| :ui[externalTool.diffTool] | Die App, die Dateien vergleicht. Anfangs :ui[externalTool.noneSelected]. |
| :ui[externalTool.directoryDiff] | Öffnet beim Vergleichen mehrerer Dateien diese als zwei Ordner in einem Fenster. Nur Kaleidoscope unterstützt das. Andere Apps öffnen eine Datei nach der anderen. Anfangs eingeschaltet. |
| :ui[externalTool.mergeTool] | Die App, die Konflikte löst. Anfangs :ui[externalTool.noneSelected]. |
| :ui[externalTool.keepBackups] | Behält die Datei, wie sie vor dem Zusammenführen war, daneben mit `.orig` am Ende. Anfangs ausgeschaltet. |

Spooky arbeitet mit diesen Apps:

| App | Vergleichen | Zusammenführen |
|---|---|---|
| Araxis Merge | Ja | Ja |
| BBEdit | Ja | Nein |
| Beyond Compare | Ja | Ja |
| DeltaWalker | Ja | Ja |
| FileMerge | Ja | Ja |
| Kaleidoscope | Ja | Ja |
| P4Merge | Ja | Ja |
| TextMate | Ja | Nein |
| Visual Studio Code | Ja | Ja |

Die Menüs führen auch Apps auf, die nicht installiert sind, aber Sie können sie nicht wählen. Wenn Sie ein Werkzeug verwenden, bevor Sie eines gewählt haben, fragt Spooky, welche App verwendet werden soll.

Wie Sie sie verwenden, lesen Sie unter [In einer anderen App vergleichen](/guide/work/diff/#external) und [In einer anderen App zusammenführen](/guide/work/conflicts/#merge-tool).

## Editoren {#editors}

Spooky hat keine eigene Editor-Einstellung. Um eine Datei in einer anderen App zu öffnen, klicken Sie in der Arbeitskopie mit der rechten Maustaste darauf und wählen Sie :ui[files.open] oder :ui[files.openWith]. Das Untermenü :ui[files.openWith] führt die Apps auf, die die Datei öffnen können, die Standard-App zuerst. Dasselbe Untermenü gibt es im Dateibaum eines Commits und im Konfliktassistenten.

In einem Server-Repository öffnen Visual Studio Code, Visual Studio Code Insiders und Cursor die Datei direkt auf dem Server, wenn ihre Remote-SSH-Erweiterung installiert ist. Andere Apps erhalten eine Kopie. Wenn Sie sichern, schreibt Spooky Ihre Änderungen auf den Server zurück. Siehe [Terminal und andere Apps](/guide/server/local-location/#terminal).

## Terminal {#terminal}

:ui[settings.terminal] auf der Seite :ui[settings.general] wählt die App für :ui[action.openTerminal]. Spooky arbeitet mit Terminal, iTerm, Warp, Ghostty, WezTerm, Otty und Rex. Das Menü führt die installierten auf, dazu das andere Terminal, das Sie hinzugefügt haben. Anfangs wird Terminal verwendet.

::screenshot[Die Seite „Allgemein“ in den Spooky-Einstellungen mit Rex als ausgewähltem Terminal.]{name="settings-terminal" frame="closeup"}

Sie finden :ui[action.openTerminal] an diesen Stellen:

- Im Menü :ui[menu.file]
- Als :ui[toolbar.terminal] in der Symbolleiste
- Im Menü der Arbeitskopie in der Seitenleiste
- Im Menü einer Datei oder eines Ordners in der Dateiliste der Arbeitskopie. Das Terminal öffnet sich in diesem Ordner oder in dem Ordner, in dem die Datei liegt.
- In den Menüs der Repositorys im Fenster „Repositorys“ und der kürzlich geklonten Repositorys
- Im Menü eines Worktrees in der Seitenleiste
- In den [Schnellaktionen](/guide/repositories/navigation/#quick-actions)

Bei einem lokalen Repository öffnet sich das Terminal im Ordner auf diesem Mac. Bei einem Server-Repository meldet es sich per SSH an und wechselt in den Ordner auf dem Server. Siehe [Terminal und andere Apps](/guide/server/local-location/#terminal).

Mit [Rex](https://www.superlogical.com/rex) öffnen sich Ordner auf Ihrem Mac in einem Rex-Tab. Für ein Server-Repository erstellt Rex eine neue lokale Sitzung und verbindet sich per SSH über den vorhandenen Host-Alias. Für Server-Repositorys ist Rex 0.1.0-preview.28 oder neuer erforderlich.

macOS fragt nach der Berechtigung zur Automation, wenn Spooky zum ersten Mal Terminal oder iTerm öffnet oder ein Server-Repository in Rex öffnet. Wenn Sie es nicht erlauben, zeigt Spooky :ui[error.terminal]. Um es später zu erlauben, gehen Sie zu **Apple-Menü › Systemeinstellungen › Datenschutz & Sicherheit › Automation** und schalten Sie die App unter Spooky ein.

### Andere Terminals {#other-terminal}

Um ein Terminal zu verwenden, das nicht in der Liste steht, wählen Sie im Menü :ui[settings.terminal.other]. Wählen Sie :ui[customTerminal.choose] im Menü :ui[customTerminal.application], um die App auszuwählen. Wählen Sie dann, wie Spooky sie öffnet, getrennt für lokale Repositorys und für Server-Repositorys:

| Option | Was sie tut |
|---|---|
| :ui[customTerminal.method.openDirectory] | Übergibt den Ordner an die App, so als ob Sie ihn auf ihr Symbol ziehen. Nur für lokale Repositorys. |
| :ui[customTerminal.method.runProgram] | Führt ein Programm mit den Argumenten aus, die Sie eingeben. Wenn Sie die App auswählen, wird das Programm auf die ausführbare Datei der App gesetzt. |
| :ui[customTerminal.method.launchOnly] | Öffnet nur die App. |

In den Argumenten wird `{directory}` durch den Ordner auf diesem Mac ersetzt und `{command}` durch den SSH-Befehl, der sich beim Server anmeldet und in den Ordner wechselt. Beide werden jeweils als ein ganzes Argument übergeben, auch mit Leerzeichen oder Anführungszeichen darin. Sie müssen sie also nicht in Anführungszeichen setzen. Die Argumente werden an Leerzeichen getrennt. Soll ein Argument selbst Leerzeichen enthalten, setzen Sie es in einfache oder doppelte Anführungszeichen.

Alacritty zum Beispiel funktioniert auf beiden Seiten mit :ui[customTerminal.method.runProgram]:

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[Das Dialogfenster „Anderes Terminal“, eingerichtet für Alacritty. Lokale Repositorys und Server-Repositorys verwenden beide „Programm ausführen“. Das Programm ist die ausführbare Datei in Alacritty.app, die Argumente sind `--working-directory {directory}` und `-e /bin/sh -c {command}`. Die Tasten dienen zum Abbrechen und zum Sichern.]{name="settings-terminal-other" frame="dialog"}

Mit :ui[customTerminal.method.launchOnly] zeigt :ui[action.openTerminal] zuerst den Pfad des Ordners, bei einem Server-Repository den SSH-Befehl, mit einer Taste zum Kopieren. Öffnen Sie dort das Terminal und fügen Sie ihn ein.

Spooky merkt sich nur ein anderes Terminal. Um es zu ändern, wählen Sie erneut :ui[settings.terminal.other].

## Finder {#finder}

- **Einen Ordner zeigen**: :ui[action.revealFinder] zeigt den Repository-Ordner oder eine Datei im Finder. Bei einem Server-Repository braucht es einen Ort auf diesem Mac. Siehe [Im Finder zeigen](/guide/server/local-location/#show-in-finder).
- **Repositorys hinzufügen**: Ziehen Sie Repository-Ordner aus dem Finder in das Fenster „Repositorys“. Siehe [Repositorys hinzufügen](/guide/repositories/manager/#add).
- **Das Dock**: Ziehen Sie einen Ordner auf das Symbol von Spooky, um das Repository zu öffnen, in dem er liegt. Klicken Sie mit der rechten Maustaste auf das Symbol, um ein zuletzt verwendetes Repository zu wählen, auch ein Server-Repository. Siehe [Zuletzt verwendete Repositorys und das Dock](/guide/repositories/navigation/#recent).
- **Themen**: Öffnen Sie eine `.spookytheme`-Datei im Finder, um das Thema hinzuzufügen. Siehe [Themen weitergeben](/guide/settings/appearance/#share-themes).

## Siehe auch

- [Allgemein, Updates und Umgebung](/guide/settings/general/)
- [Benutzerprofile und Git-Konfiguration](/guide/settings/identity/)
- [Ort auf diesem Mac](/guide/server/local-location/)
- [SSH vorbereiten](/guide/server/prepare-ssh/)
