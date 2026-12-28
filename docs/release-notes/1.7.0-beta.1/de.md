### Neu

- Die Zeitleiste in **Unterhaltung** bei Pull Requests und Merge Requests zeigt jetzt Aktivitätsereignisse wie Änderungen an Labels, Meilensteinen, Zuweisungen, Review-Anfragen, Titel, Ziel-Branch und Status an.
- Pull Requests und Merge Requests unterstützen jetzt Code-Review-Kommentare: In **Unterhaltung** zeigen Karten den Code-Ausschnitt, die Zeilennummern sowie den Status „Veraltet“ oder „Gelöst“ und erlauben direktes Antworten, Bearbeiten und Löschen; unter **Änderungen** zeigen Dateien und Diff-Blöcke mit Review-Kommentaren die Kommentaranzahl und blenden Threads direkt inline ein.
- Listen und Kopfbereiche von Pull Requests und Merge Requests zeigen jetzt den Merge-Konfliktstatus an. Beim Erstellen eines Requests prüft Spooky nach Auswahl von Quell- und Ziel-Branch automatisch auf Merge-Konflikte, listet betroffene Dateien auf und erkennt bereits offene Requests für dieselben Branches, um Duplikate zu verhindern.
- Beim Klonen eines Repositorys auf einen Server gibt es jetzt die Option **Auf diesem Mac einbinden**, die den Ordner nach Abschluss des Klonens automatisch einbindet.

### Verbessert

- Verbesserte Markdown-Darstellung für Beschreibungen und Kommentare in Pull Requests und Merge Requests mit Unterstützung für Aufgabenlisten, einklappbare Bereiche, Hinweiskästen, Code-Blöcke mit Syntaxhervorhebung und Kopierfunktion, Tabellen, mathematische Formeln, Inhaltsverzeichnisse, Emoji, Fußnoten und Bilder.
- Der innere Trenner in der Symbolleiste von Repository-Fenstern wurde entfernt und die Steuerungselemente werden in allen Layouts kompakt rechtsbündig angeordnet. Das Ziehen von Bereichstrennern beeinflusst die Symbolleiste nicht mehr, und das Suchfeld klappt je nach verfügbarem Platz automatisch auf oder ein. Gespeicherte Standardanordnungen werden automatisch aktualisiert, eigene Anpassungen bleiben erhalten.
- Die Syntaxhervorhebung nutzt nun eine integrierte native Engine, was das Hervorheben großer Dateien und Diffs sowie Geschwindigkeit und Genauigkeit der Spracherkennung bei Dateien ohne Erweiterung deutlich verbessert; beim Dateiwechsel werden laufende alte Aufgaben sofort abgebrochen.
- App-Einstellungen und Benutzerdaten (Lesezeichen, Benutzerprofile, Hosting-Accounts, eigene Symbolleisten-Tasten und mehr) wurden in strukturierte Dateien unter ~/Library/Application Support/Spooky/ migriert – mit Dateisperren, Konflikterkennung und sicherem Zusammenführen über mehrere Instanzen hinweg. Bei ungespeicherten Änderungen erscheinen Hinweise zum erneuten Versuch in **Repositorys** und den Einstellungen sowie eine Bestätigung vor dem Beenden.
- Lässt sich ein altes Token beim Entfernen eines Hosting-Accounts nicht sofort aus dem Schlüsselbund löschen, kann die Bereinigung unter **Accounts & Identitäten** erneut versucht werden. Wird die Migration zugehöriger Einträge beim Umbenennen eines Alias unter **SSH-Hosts** unterbrochen oder stößt auf einen Konflikt, zeigen die Einstellungen den Status mit Optionen zum Wiederholen oder Abbrechen an.
- Die Auswahl des Zielrechners in den Dialogen zum Klonen und Scannen wurde verbessert, sodass beim ersten Wechsel auf einen Server die Ansicht sofort aktualisiert wird; der zuletzt verwendete Klon-Ordner pro Server wird nicht mehr zwischengespeichert.
- Kompilierte Binärdateien und Symbolressourcen wurden optimiert, wodurch die Größe von App und Update-Paket deutlich sinkt.

### Behoben

- Beim Ein- und Ausblenden der fixierten Seitenleiste beginnt das Suchfeld der Symbolleiste nicht mehr unerwartet mit der Bearbeitung, und nach dem Wechsel von fixierter zu schwebender Seitenleiste flackern die Symbolleisten-Symbole beim Ziehen von Trennern nicht mehr.
- Beim Klonen auf einen Server schlägt das Durchsuchen entfernter Ordner nicht mehr fehl, wenn die Verbindung gerade erst aufgebaut wird oder im Leerlauf getrennt wurde; außerdem liest die Detailansicht in **Repositorys** die Übersicht eines frisch geklonten Repositorys nicht mehr verfrüht mit Fehlermeldung ein.
- Nebenläufigkeitskonflikte bei der automatischen OAuth-Token-Erneuerung von Hosting-Accounts wurden behoben, sodass Zugangsdaten gelöschter Accounts nicht erneut geschrieben und neu angemeldete Tokens nicht von veralteten Antworten überschrieben werden.
- Bei Dateinamen mit Backslashes lösen Öffnen, Zurückschreiben und Stagen über externe Merge-Tools den Pfad nun korrekt auf.
