### Verbessert

- Server-Repositorys führen Git-Befehle jetzt parallel über eine einzige SSH-Sitzung aus und übertragen darüber auch große Dateien, Abbrüche sowie Abfragen für Passwörter, Passphrasen und Signaturen. Auf dem Server müssen weder SFTP aktiviert noch die Weiterleitung von Unix-Sockets erlaubt oder MaxSessions auf mindestens 10 gesetzt sein.
- Das Lesen des Status der **Arbeitskopie**, das Laden großer Diffs, das Hervorheben geänderter Wörter sowie das Stagen, Unstagen und Verwerfen ausgewählter Zeilen sind schneller und benötigen weniger Speicher.
- In lokalen Repositorys laufen Git-Abfragen für Passwörter, Schlüssel-Passphrasen, Commit-Signaturen und Editoren jetzt über ein mitgeliefertes natives Hilfsprogramm statt über das System-Perl. Beim Abbrechen eines lokalen Git-Befehls werden auch seine Kindprozesse beendet.
