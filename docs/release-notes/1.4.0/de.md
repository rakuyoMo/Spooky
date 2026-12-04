### Neu

- Klone ein SVN-Repository auf deinem Mac oder öffne eine vorhandene git-svn-Arbeitskopie. Du kannst SVN-Revisionen abrufen, den aktuellen Branch aktualisieren, Git-Commits in SVN veröffentlichen und nach einer Unterbrechung prüfen, welche Revisionen bereits veröffentlicht wurden
- Klappe im Bereich **CI/CD** eines Pull Requests einen wartenden oder laufenden GitHub Actions-Job auf, um den Fortschritt und die Dauer seiner Schritte zu sehen. Sobald der Job endet, wechselt die aufgeklappte Ansicht automatisch zum vollständigen Protokoll
- GitHub-Prüfungen und GitLab-Jobs mit einem Weblink lassen sich direkt aus der **CI/CD**-Liste im Browser öffnen
- Unter **Themen** stehen neun GitHub-Farbschemata sowie One Dark, Dracula, Material Oceanic, Material Lighter und Mariana · Rakuyo zur Verfügung. Ist Xcode installiert, zeigt Spooky auch dessen mitgelieferte Editor-Vorlagen an

### Verbessert

- Diffs verwenden standardmäßig Syntaxhervorhebung. Wenn du sie ausgeschaltet hast, bleibt deine Einstellung erhalten
- Unter **Themen** kannst du pro Syntaxkategorie Farbe, Fettdruck und Kursivschrift festlegen. Die Farben für Änderungen innerhalb einer Zeile lassen sich für hinzugefügten und entfernten Text getrennt einstellen
- In den Einstellungen stehen unter **Accounts & Identitäten** die Identitätsprofile für Commits über den Hosting-Accounts. Eigene Symbolleisten-Tasten findest du im neuen Tab **Symbolleiste**
- Beim Auswählen eines Branches in der Seitenleiste oder eines Listeneintrags erscheint die Markierung sofort, während der Inhalt im Hintergrund geladen wird
- Die Dateilisten in Vergleichen, Stash-Details und im Dateiverlauf eines Ordners unterstützen Tastaturnavigation und Mehrfachauswahl. In Vergleichen und Stash-Details kannst du mehrere ausgewählte Dateien auf einmal in einem externen Vergleichswerkzeug öffnen

### Behoben

- Diffs, Dateiinhalte und Blame zeigen den Text von Anfang an mit Syntaxhervorhebung an. So bleiben die Farben beim Öffnen stabil
- Liegt der aktuelle Branch in einem eingeklappten Ordner, zeigt der Ordner in der Seitenleiste die HEAD-Markierung an
- Beim aufsteigenden Sortieren der Tags in der Seitenleiste stehen Vorabversionen vor dem zugehörigen stabilen Tag. Die Nummern der Vorabversionen werden numerisch sortiert
- Beim Hinzufügen eines Server-Repositorys kannst du einen lesbaren Ordner per Doppelklick an einer beliebigen Stelle seiner Zeile öffnen
