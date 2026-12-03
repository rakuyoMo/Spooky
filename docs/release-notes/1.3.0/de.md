### Neu

- Spooky läuft jetzt unter macOS 15 und neuer. Wenn die Git-Version auf deinem Mac älter als 2.41 ist, installiere eine neuere Version, um Repositorys zu öffnen
- Unter **Integration** in den Einstellungen kannst du eigene Symbolleisten-Tasten anlegen. Wähle ein Systemsymbol und schreibe ein Skript. Über **Darstellung › Symbolleiste anpassen …** fügst du die Taste zur Symbolleiste hinzu. Das Skript läuft auf deinem Mac und erhält Repository-Informationen über Umgebungsvariablen
- Skripte für Symbolleisten-Tasten können mit **spooky notify** eine Systemmitteilung senden und mit **spooky dialog** einen Dialog im Repository-Fenster anzeigen

### Verbessert

- Beim Hinzufügen eines Server-Repositorys kannst du einen Host-Alias aus deiner SSH-Konfiguration auswählen, ihn von Hand eingeben oder im selben Menü **SSH-Hosts verwalten …** öffnen
- Beim Öffnen oder Wechseln der Repository-Ansicht ruft Spooky die Remotes auch dann automatisch ab, wenn der regelmäßige Abruf ausgeschaltet ist. Unter **Allgemein** in den Einstellungen kannst du **Beim Öffnen der Repository-Ansicht Remotes abrufen** deaktivieren. Beim Deaktivieren wird auch ein Abruf abgebrochen, der auf das Öffnen des Repositorys wartet

### Behoben

- Lange Pfade und Host-Aliasse passen jetzt in den Dialog zum Klonen. **Klonen nach** zeigt auch nach Änderungen an URL oder Ordner den ausgewählten Rechner an. Die Ordnerauswahl und das Zielmenü reagieren auch, wenn du den Dialog über den Ablagebereich der Repository-Verwaltung öffnest
- Lange Benutzernamen und Domains selbst gehosteter Server sprengen das Kontomenü in **Remote zuordnen** und in schmalen Pull- oder Merge-Request-Listen nicht mehr
- Auf macOS 26 und neuer verwendet Spooky wieder das native Design mit Liquid Glass
- Auf macOS 27 lässt sich ein Branch in der Seitenleiste des Repositorys wieder per Klick auswählen. Dabei öffnet sich sein Verlauf
- Auf macOS 15 haben die Symbole in der Repository-Symbolleiste und im Bereich **Symbolleiste anpassen …** jetzt eine einheitliche Größe
- Für im Browser autorisierte GitHub-Konten werden Zugriffstoken jetzt vor Ablauf automatisch erneuert, sodass eine erneute Anmeldung seltener nötig ist. Wenn du dich erneut anmeldest oder ein Konto entfernst, wird das Ergebnis einer laufenden Erneuerung verworfen
- Beim Umbenennen eines einbuchstabigen SSH-Host-Alias bleiben Einhängeort, Listenmodus der Arbeitskopie und Seitenleistenstatus der zugehörigen Repositorys erhalten
- Beim Schließen eines Repository-Fensters werden die von diesem Fenster verwendeten Repository-Ressourcen freigegeben

