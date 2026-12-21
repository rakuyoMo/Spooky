### Neu

- Im Terminal-Menü der Einstellungen unter **Allgemein** gibt es jetzt **Anderes Terminal …**, um auch eine Terminal-App außerhalb der integrierten Liste für **Im Terminal öffnen** zu verwenden. Die Öffnungsweise lässt sich für lokale und Server-Repositorys getrennt festlegen; **Programm ausführen** unterstützt Argumentvorlagen mit Anführungszeichen, und **Nur App öffnen** zeigt zunächst den Pfad oder SSH-Befehl zum Kopieren an.
- Die Symbolleistensuche in der **Branch-Übersicht** verwendet jetzt standardmäßig **Branch-Name**, um lokale Branches und Remote-Branches von origin per unscharfer Suche zu filtern. Ist ein einzelner Branch ausgewählt, lässt sich im Suchmenü weiterhin auf Commits oder **Änderungen** umschalten.

### Verbessert

- Beim Erstellen eines Pull Requests oder Merge Requests füllt Spooky Titel und Beschreibung automatisch aus dem Commit aus, wenn der Quell-Branch gegenüber dem Ziel-Branch genau einen eigenen Commit enthält. Eigene Änderungen bleiben erhalten.
- Beim Zusammenführen eines Pull Requests oder Merge Requests wird **Branch nach dem Merge löschen** anhand der Repository-Voreinstellung sowie der Löschbarkeit des Quell-Branches (Standard-Branch, Branch-Schutz und eigene Berechtigungen) vorausgewählt.
- Der Speicherbedarf beim Laden großer Commit-Verläufe wurde verringert. Zudem laufen das Laden vieler Branches und Referenzen, das Durchsuchen lokaler Ordner, das Finden lokaler Repositorys, das Verarbeiten von Submodulen und Git-LFS-Diffs, das Umschreiben des Verlaufs samt Rückgängigmachen sowie das Laden von Pull-Request-/Merge-Request-Listen und CI/CD-Prüfprotokollen schneller.
- Lokales Ordnerdurchsuchen und Repository-Scannen, Revisions-Export, Commit- und Tag-Signaturprüfung sowie interaktives Rebasing nutzen nun integrierte native Implementierungen statt auf System-Perl, tar oder find angewiesen zu sein.

### Behoben

- In der ganzseitigen Commit-Ansicht wird die linke Infokarte bei kurzen Commit-Nachrichten nicht mehr unnötig hoch dargestellt, während lange Nachrichtentexte weiterhin bis zur maximalen Höhe scrollbar bleiben.
- Beim Ändern der Fensterbreite eines Repositorys über die Grenze zwischen normalem und schmalem Layout tritt im Trenner der Symbolleiste keine Ausnahme mehr auf.
- Nach der Rückkehr aus der Ansicht für fehlende Repositorys zu **Repositorys** oder beim Verlassen einer Repository-Ansicht wird die Seitenleiste nicht mehr unerwartet eingeklappt und die gemeinsame Breite der geteilten Ansicht nicht mehr überschrieben.
