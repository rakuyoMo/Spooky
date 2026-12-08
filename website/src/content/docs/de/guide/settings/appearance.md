---
title: "Erscheinungsbild und Themen"
description: "Wählen Sie das Erscheinungsbild, verwenden Sie ein integriertes Thema oder erstellen, importieren und exportieren Sie eigene, legen Sie die Optionen für Text und Editor fest und suchen Sie ein App-Symbol aus."
---

Vier Seiten unter :ui[app.name > settings.title] bestimmen, wie Spooky aussieht: :ui[settings.appearance] für die App als Ganzes, :ui[settings.themes] für die Farben von Diffs und Dateien, :ui[settings.text] für die Darstellung von Text und :ui[settings.editor] für die Commit-Nachricht.

## Erscheinungsbild {#appearance}

Klicken Sie in der Zeile :ui[settings.appearance.label] auf ein Bild, um die ganze App umzuschalten:

- :ui[appearance.system] folgt macOS. Das ist der Standard.
- :ui[appearance.light] und :ui[appearance.dark] bleiben gleich, egal was macOS verwendet.

In einem Repository-Fenster können Sie auch über die [Schnellaktionen](/guide/repositories/navigation/#quick-actions) umschalten: Suchen Sie das Erscheinungsbild und führen Sie :ui[quickActions.setAppearance] aus.

## App-Symbol {#app-icon}

Unter dem Erscheinungsbild führt :ui[settings.appIcon.label] die Symbole auf, die Sie wählen können, in zwei Serien:

| Serie | Symbole |
|---|---|
| :ui[appIcon.series.hideAndSeek] | :ui[appIcon.rise] (der Standard), :ui[appIcon.front], :ui[appIcon.hide], :ui[appIcon.reveal] |
| :ui[appIcon.series.cherryPick] | :ui[appIcon.midnight], :ui[appIcon.perch], :ui[appIcon.cherryPick], :ui[appIcon.armful] |

Zeigen Sie auf ein Symbol, um es links groß zu sehen. Darunter stehen die vier Arten, wie es im Dock erscheint: normal, mit einem Server verbunden, dunkel und dunkel mit Verbindung. Klicken Sie auf das Symbol, um es zu verwenden. Wenn die Symbole den Tastaturfokus haben, bewegen Sie sich mit den Pfeiltasten zwischen ihnen, und die <kbd>Leertaste</kbd> verwendet das aktuelle.

Wenn Sie den Zeiger wegbewegen, bleibt das zuletzt betrachtete Symbol in der Vorschau.

Das neue Symbol erscheint im Dock, im App-Umschalter (<kbd>⌘Tab</kbd>) und im Finder, auch wenn Spooky nicht läuft. Einige Dinge, die Sie wissen sollten:

- Solange ein Server-Repository verbunden ist, leuchtet das Symbol. Bei den Symbolen der Serie :ui[appIcon.series.hideAndSeek] gehen die Lichter des Servers an. Bei den Symbolen der Serie :ui[appIcon.series.cherryPick] werden die Augen des Geists zu leuchtenden Sternen.
- Ab macOS 26 erscheint die dunkle Version, wenn der Symbol- und Widgetstil unter **Systemeinstellungen › Erscheinungsbild** dunkel ist oder automatisch ist, während Spooky dunkel ist. Bei einem transparenten oder getönten Stil leuchtet das Symbol nicht.
- Wenn Sie zu :ui[appIcon.rise] oder davon weg wechseln, startet das Dock einmal neu. Sonst würde ein im Dock behaltenes Spooky weiter das alte Symbol zeigen.
- Jedes andere Symbol sichert Spooky in `Spooky.app`. Wenn es dort nicht schreiben kann, nennt die Seite den Grund, und das Symbol ändert sich nicht.

## Themen {#themes}

Ein Thema legt die Schrift, die Farben und die Schriftstile fest, die Diffs und Dateiinhalte verwenden. Spooky bietet GitHub-Themen sowie One Dark, Dracula, Material Oceanic, Material Lighter und Mariana · Rakuyo. Wenn Xcode installiert ist, erscheinen beim Start von Spooky auch dessen Editor-Voreinstellungen in der Liste.

Standard sind GitHub Light Default für das helle Erscheinungsbild und GitHub Dark Default für das dunkle. Die GitHub-Themen umfassen auch Varianten der beiden mit hohem Kontrast, für Farbenblindheit und für Tritanopie, dazu GitHub Dark Dimmed.

Das in der Liste ausgewählte Thema ist das, welches das aktuelle Erscheinungsbild verwendet. Hell und dunkel merken sich jeweils ihr eigenes. Um das Thema für das andere Erscheinungsbild festzulegen, wechseln Sie zuerst dorthin. Auch die Schnellaktionen können Themen wechseln, mit :ui[quickActions.applyTheme].

::screenshot[Die Seite „Themen“ des Einstellungsfensters. Die Liste links zeigt die verfügbaren Themen, das Standardthema des aktuellen Erscheinungsbilds ist ausgewählt, unten stehen die Tasten zum Hinzufügen und Entfernen. Rechts stehen ein Schriftfeld mit Menlo-Regular 11.0 und eine Liste von Textarten wie normaler Text, Schlüsselwort, Typ und eingebauter Name, jede in ihrer Farbe. Unter der Liste stehen das Farbfeld für die Schriftfarbe und die Tasten für fett und kursiv der ausgewählten Textart, daneben Farbfelder für Hintergrund, Auswahl, Hinzugefügt, Gelöscht, Geändert, Inline hinzugefügt und Inline gelöscht. Ganz unten steht eine kurze Diff-Vorschau von Swift-Code in diesen Farben, die geänderten Wörter sind hervorgehoben.]{name="themes" frame="window" markers="13.3,52 9.4,95.3 54.9,17.8 61.1,37.3 95.9,56.9 80,82.7"}

1. Die Liste der Themen
2. :ui[themes.add] und :ui[themes.remove]
3. Die Schrift
4. Die Textarten, die die Syntaxhervorhebung unterscheidet
5. Die Farbfelder und die Tasten für den Schriftstil
6. Eine Vorschau eines Diffs in diesem Thema

### Ein Thema erstellen und bearbeiten {#edit-theme}

1. Klicken Sie auf die Hinzufügen-Taste unter der Liste. Spooky fügt :ui[themes.newName] hinzu, mit den Farben des Standardthemas für das aktuelle Erscheinungsbild, und wählt dessen Namen aus.
2. Geben Sie einen Namen ein und drücken Sie den <kbd>Zeilenschalter</kbd>.
3. Klicken Sie auf das Schriftfeld, um im Schriftfenster eine Schrift und Größe zu wählen.
4. Wählen Sie in der Liste eine Textart aus und klicken Sie auf :ui[themes.text], um ihre Farbe zu ändern. Mit den beiden Tasten von :ui[themes.fontStyle] wird sie fett oder kursiv. :ui[themes.background], :ui[themes.selection], :ui[themes.added] und :ui[themes.deleted] legen die Farben um den Text herum fest. :ui[themes.modified] färbt in der Ansicht :ui[diff.view.sideBySide] die Änderungen, die auf beiden Seiten Zeilen haben. :ui[themes.inlineAdded] und :ui[themes.inlineDeleted] markieren in der Ansicht :ui[diff.view.unified] die Wörter, die sich innerhalb einer Zeile geändert haben.

Um von einem vorhandenen Thema auszugehen, klicken Sie es mit der rechten Maustaste an und wählen Sie :ui[themes.duplicate]. Spooky wählt die Kopie zum Bearbeiten aus.

Änderungen werden sofort gesichert. Die Vorschau zeigt sie laufend. Um ein Thema später umzubenennen, wählen Sie es aus und drücken Sie den <kbd>Zeilenschalter</kbd>.

Die Themenvoreinstellungen können Sie bearbeiten, aber nicht umbenennen oder löschen. Um ein anderes Thema zu löschen, wählen Sie es aus und klicken Sie auf die Entfernen-Taste. Spooky fragt vorher nach, weil sich das nicht widerrufen lässt. Ein Erscheinungsbild, das das Thema verwendet hat, kehrt zu seinem Standardthema zurück.

### Themen weitergeben {#share-themes}

Jedes Thema ist eine `.spookytheme`-Datei.

- **Exportieren**: Ziehen Sie ein Thema aus der Liste in einen Ordner im Finder.
- **Importieren**: Ziehen Sie `.spookytheme`-Dateien auf die Liste. Sie können sie auch im Finder öffnen oder auf das Symbol von Spooky im Dock ziehen.

Wenn ein Thema mit demselben Namen existiert, fragt Spooky, ob es ersetzt werden soll. Eine Datei, die kein gültiges Thema ist, wird mit einer Meldung übersprungen.

Klicken Sie mit der rechten Maustaste auf ein Thema und wählen Sie :ui[action.revealFinder], um seine Datei im Finder auszuwählen. Sie können dort Dateien duplizieren, heruntergeladene `.spookytheme`-Dateien in den Ordner legen oder sie in einem Texteditor bearbeiten. Wenn Sie zu Spooky zurückkehren, erscheinen neue Themen in der Liste und gespeicherte Änderungen werden übernommen. Kopien erscheinen als eigene Themen.

Spooky bewahrt Themen in `~/Library/Application Support/Spooky/Themes/` auf. Siehe [Daten und Datenschutz](/reference/data-privacy/#mac).

## Text {#text}

Die Seite :ui[settings.text] legt fest, wie Text in Diffs und Dateiinhalten aussieht. Die Farben kommen aus dem Thema.

::screenshot[Die Seite „Text“ des Einstellungsfensters. Die Zeile „Diff-Ansicht“ zeigt zwei Bilder, „Vereinheitlicht“ und „Geteilt“, ausgewählt ist „Vereinheitlicht“. Darunter stehen die beiden Kontrollkästchen zur Syntaxhervorhebung, das Kontrollkästchen für unsichtbare Zeichen und die Tabulatorbreite.]{name="settings-text" frame="window"}

| Einstellung | Standard | Wirkung |
|---|---|---|
| :ui[text.diffView] | :ui[diff.view.unified] | Oder :ui[diff.view.sideBySide], mit der alten Version links und der neuen rechts. Siehe [Vereinheitlicht oder geteilt](/guide/work/diff/#views). |
| :ui[text.enableSyntaxColoring] | Ein | Färbt Code nach seiner Sprache |
| :ui[text.syntaxColoringInDiffs] | Ein | Verwendet Syntaxfarben auch in Diffs. Erfordert eingeschaltete Syntaxhervorhebung. |
| :ui[text.showInvisibles] | Aus | Zeigt Leerzeichen, Tabulatoren und Zeilenenden als Symbole |
| :ui[text.tabWidth] | 4 | Wie breit ein Tabulator ist, von 1 bis 100 Leerzeichen |

## Editor {#editor}

Die Seite :ui[settings.editor] richtet die Felder der Commit-Nachricht ein. Wie sie sich verhalten, lesen Sie unter [Die Nachricht schreiben](/guide/work/commit/#write).

| Einstellung | Standard | Wirkung |
|---|---|---|
| :ui[editor.showsCounter] | Ein | Zählt die im Betreff verbleibenden Zeichen herunter |
| :ui[editor.subjectLimit] | 50 | Wie lang der Betreff höchstens sein sollte, in Zeichen. Wählen Sie einen Wert oder geben Sie einen von 1 bis 1.000 ein. |
| :ui[editor.wrapping] | :ui[editor.softWrap] | Oder :ui[editor.hardWrap], mit einer Schrift fester Breite und ohne automatischen Umbruch |
| :ui[editor.bodyLimit] | 72 | Die Zeilengrenze für :ui[editor.hardWrap] |
| :ui[editor.showsGuide] | Ein | Zeichnet bei :ui[editor.hardWrap] eine Linie an dieser Grenze |
| :ui[editor.warnsComments] | Ein | Warnt vor Zeilen, die Git als Kommentare behandeln würde. Siehe [Kommentare in der Nachricht](/guide/work/commit/#comments). |
| :ui[editor.stripsComments] | Aus | Entfernt diese Zeilen beim Committen. Verfügbar, solange die Warnung ausgeschaltet ist. |
| :ui[editor.completesIssues] | Ein | Vervollständigt Issue-Nummern nach `#`. Siehe [Automatische Vervollständigung](/guide/work/commit/#autocomplete). |

## Siehe auch

- [Allgemein, Updates und Umgebung](/guide/settings/general/)
- [Änderungen prüfen und stagen](/guide/work/diff/)
- [Änderungen committen](/guide/work/commit/)
- [Fenster und Navigation](/guide/repositories/navigation/)
