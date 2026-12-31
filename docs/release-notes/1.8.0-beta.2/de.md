### Neu

- Im Signaturschlüssel-Menü unter **Git-Konfiguration**, **Benutzerprofile** und in den Repository-**Einstellungen** steht jetzt **Neuer GPG-Schlüssel …** zur Verfügung (auch dann bedienbar, wenn noch keine Schlüssel vorhanden sind; fehlt GnuPG oder ist die Version zu alt, bleibt der Eintrag deaktiviert und nennt den Grund im Tooltip). Der Dialog füllt Name und E-Mail vorab aus, unterstützt eine optionale Passphrase und bietet die Wahl von Algorithmus (**RSA 4096** oder **Ed25519**) und Gültigkeit (**Läuft nie ab**, **1 Jahr** oder **2 Jahre**). Bei Server-Repositorys erstellt Spooky den Schlüssel auf diesem Mac, importiert ihn auf den Server, richtet das Vertrauen ein und wendet ihn auf das Repository an; schlägt ein Zwischenschritt fehl, lässt er sich direkt wiederholen, ohne den Schlüssel neu zu erzeugen.

### Verbessert

- In der Seitenleiste von Repository-Fenstern werden **Archivierte Branches**, **Submodule** und **Worktrees** jetzt nur noch angezeigt, wenn sie Einträge enthalten, sodass die Seitenleiste aufgeräumter bleibt.
- Mehrdatei-Änderungslisten in **Verlauf**, **Revisionen vergleichen** und **Stashes** behalten beim Aufklappen, Einklappen oder Nachladen von Diffs oberhalb des sichtbaren Bereichs die Scrollposition ohne Springen bei, merken sich Zeilenhöhen beim Scrollen und laden sichtbare sowie nahegelegene Diffs (sowie manuell aufgeklappte oder erneut geladene Dateien) bevorzugt, damit Einträge außerhalb des Bildschirms nichts blockieren.
- Sitzungsweises Caching für schreibgeschützte Text- und Bild-Diffs sowie schnellere, direkt auf Git-Objekten basierende Syntaxhervorhebung beschleunigen das erneute Öffnen von Diffs in **Verlauf**, **Revisionen vergleichen**, **Stashes** und im Dateiverlauf spürbar.
