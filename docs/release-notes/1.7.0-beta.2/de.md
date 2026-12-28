### Neu

- Pull Requests und Merge Requests bieten jetzt die Aktionen **Im Browser öffnen** und **URL kopieren** – direkt als Tasten neben der Nummer im Detailkopf sowie über das Kontextmenü in der Liste und im Kopfbereich von **Unterhaltung**.

### Verbessert

- Die Zeitleiste in **Unterhaltung** bei Pull Requests und Merge Requests zeigt Beschreibungen, Kommentare, Review-Kommentare, Aktivitätsereignisse und Commits jetzt einheitlich mit absoluten Zeitstempeln samt Sekunden an. Commit-Gruppenköpfe zeigen stets das zugehörige Kalenderdatum, Ereigniszeilen teilen Hintergrund und Trennlinie der Commit-Gruppen, und Label-Änderungen fließen übersichtlich in einer Zeile.
- Überflüssige Oberflächen-Neuzeichnungen und Highlight-Neuberechnungen beim Bearbeiten von Commit-Betreff und -Nachricht sowie beim Zusammenfassen von Hintergrundaktualisierungen wurden reduziert, sodass die Eingabe flüssiger reagiert.
- Beim Committen, Ergänzen (Amend) sowie beim Fortsetzen laufender Rebase-, Cherry-Pick- oder Revert-Vorgänge werden HEAD, laufender Vorgang und gestagter Index zwischen Bestätigung und Ausführung überprüft; bei Abweichungen wird der Vorgang abgebrochen und der Zustand aktualisiert, um versehentliche Commits zu verhindern.

### Behoben

- Noch nicht übernommene IME-Eingaben beim Schreiben von Commit-Betreff und -Nachricht, Kommentaren in Pull Requests und Merge Requests, Skripten eigener Symbolleisten-Tasten sowie in Revisions-Auswahlfeldern werden nicht mehr durch Neuzeichnungen oder Hintergrundaktualisierungen überschrieben.
- In der Unterhaltung von Pull Requests und Merge Requests wurden vorzeitige Zeilenumbrüche bei Markdown-Listen und Fußnoten, überhöhte Tabellenköpfe oder abgeschnittene letzte Tabellenzeilen, Darstellungsfehler beim Laden und Wiederverwenden von Bildern, abgeschnittene Zeitstempel bei Review-Kommentaren in schmalen Fenstern sowie falsche Tageszuordnungen bei Commits um Mitternacht behoben.
- Einklappbare Bereiche in der Unterhaltung von Pull Requests und Merge Requests übernehmen beim Scrollen durch wiederverwendete Zeilen oder beim Wechseln des Requests keinen falschen Aufklappzustand mehr und passen beim Auf- oder Zuklappen die Zeilenhöhe direkt an.
- Bei der Alias-Migration unter **SSH-Hosts** und deren Abbruch-Bereinigung werden bei Konflikten oder teilweiser Durchführung keine alten Zugangsdaten mehr versehentlich gelöscht oder Kopien zurückgelassen, ergänzt um klarere Hinweise für die nächsten Schritte; zudem wirken sich Remote-Zuordnungskonflikte in Repositorys mit mehreren Remotes nicht mehr auf andere Remotes aus und werden beim automatischen Speichern im Hintergrund sowie vor dem Beenden nicht mehr stillschweigend verworfen.
