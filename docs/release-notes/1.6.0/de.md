### Neu

- Im Terminal-Menü der Einstellungen unter **Allgemein** gibt es jetzt **Anderes Terminal …**, um auch eine Terminal-App außerhalb der integrierten Liste für **Im Terminal öffnen** zu verwenden. Die Öffnungsweise lässt sich für lokale und Server-Repositorys getrennt festlegen; **Programm ausführen** unterstützt Argumentvorlagen mit Anführungszeichen, und **Nur App öffnen** zeigt zunächst den Pfad oder SSH-Befehl zum Kopieren an.
- Die **Branch-Übersicht** zeigt jetzt sowohl lokale Branches als auch Remote-Branches von origin. Beide lassen sich als Vergleichsbasis auswählen, und Remote-Branches können direkt geprüft werden.
- Die Symbolleistensuche in der **Branch-Übersicht** verwendet jetzt standardmäßig **Branch-Name**, um lokale Branches und Remote-Branches von origin per unscharfer Suche zu filtern. Ist ein einzelner Branch ausgewählt, lässt sich im Suchmenü weiterhin auf Commits oder **Änderungen** umschalten.
- In Vergleichen von Branches, Pull Requests und Merge Requests lassen sich Commits durchsuchen und **Änderungen** nach Dateiname oder Pfad filtern. Die Suchvorschläge beziehen sich auf den aktuellen Vergleich.

### Verbessert

- Server-Repositorys führen Git-Befehle jetzt parallel über eine einzige SSH-Sitzung aus und übertragen darüber auch große Dateien, Abbrüche sowie Abfragen für Passwörter, Passphrasen und Signaturen. Auf dem Server müssen weder SFTP aktiviert noch die Weiterleitung von Unix-Sockets erlaubt oder MaxSessions auf mindestens 10 gesetzt sein.
- Beim Erstellen eines Pull Requests oder Merge Requests füllt Spooky Titel und Beschreibung automatisch aus dem Commit aus, wenn der Quell-Branch gegenüber dem Ziel-Branch genau einen eigenen Commit enthält. Eigene Änderungen bleiben erhalten.
- Beim Zusammenführen eines Pull Requests oder Merge Requests wird **Branch nach dem Merge löschen** anhand der Repository-Voreinstellung sowie der Löschbarkeit des Quell-Branches (Standard-Branch, Branch-Schutz und eigene Berechtigungen) vorausgewählt.
- Die ganzseitige Commit-Ansicht zeigt jetzt die vollständige Commit-Nachricht einschließlich Nachrichtentext, und über die Suche in der Symbolleiste lassen sich **Änderungen** filtern.
- Das Öffnen lokaler Repositorys, das Lesen des Status der **Arbeitskopie**, das Laden großer Diffs, das Hervorheben geänderter Wörter, das seitenweise Laden des Verlaufs sowie das zeilenweise Stagen, Unstagen und Verwerfen sind schneller und benötigen bei großen Diffs und umfangreichen Commit-Verläufen weniger Speicher.
- Das Laden vieler Branches und Referenzen, das Durchsuchen lokaler Ordner, das Finden lokaler Repositorys, das Verarbeiten von Submodulen und Git-LFS-Diffs, das Umschreiben des Verlaufs samt Rückgängigmachen sowie das Laden von Pull-Request-/Merge-Request-Listen und CI/CD-Prüfprotokollen sind schneller.
- Lokale Git-Abfragen für Passwörter, Schlüssel-Passphrasen, Commit-Signaturen und Editoren sowie lokales Ordnerdurchsuchen, Repository-Scannen, Revisions-Export, Commit- und Tag-Signaturprüfung und interaktives Rebasing nutzen nun integrierte native Implementierungen statt auf System-Perl, tar oder find angewiesen zu sein. Beim Abbrechen eines lokalen Git-Befehls werden auch seine Kindprozesse beendet.

### Behoben

- Beim Ändern der Fensterbreite eines Repositorys über die Grenze zwischen normalem und schmalem Layout tritt im Trenner der Symbolleiste keine Ausnahme mehr auf.
- Nach der Rückkehr aus der Ansicht für fehlende Repositorys zu **Repositorys** oder beim Verlassen einer Repository-Ansicht wird die Seitenleiste nicht mehr unerwartet eingeklappt und die gemeinsame Breite der geteilten Ansicht nicht mehr überschrieben.
- Nach dem Ein- und Ausblenden der fixierten Seitenleiste bleibt kein überflüssiger Trenner in der Symbolleiste zurück, und beim Ausblenden wandert der Tastaturfokus nicht mehr in das Suchfeld der Symbolleiste.
- Beim ersten Anzeigen eines Dialogs springen Kopfbereich-Elemente wie Symbol und Titel nicht mehr horizontal.
- Beim Öffnen von Dateiauswahlfenstern, Dialogen oder den Einstellungen über ein Auswahlmenü ruckelt die Schließanimation des Menüs nicht mehr und hinterlässt keine Geisterbilder.
- Mehrere Einträge in **Stashes** mit demselben Commit-Hash lassen sich jetzt unabhängig voneinander auswählen und verwalten.
- Nach Änderungen an .gitattributes, der Git-Konfiguration oder Shallow-Clone-Grenzen innerhalb derselben Sitzung liefern zwischengespeicherte Verläufe, Änderungsstatistiken und Diffs keine veralteten Ergebnisse mehr.
