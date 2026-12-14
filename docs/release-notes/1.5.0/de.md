### Neu

- In der Diff-Ansicht **Geteilt** scrollen die alte und die neue Textversion gemeinsam. Farbbänder verbinden zusammengehörige Änderungen und geänderte Wörter werden hervorgehoben. Ein Klick auf eine eingeklappte Zeile blendet unveränderte Zeilen ein. Unter **Darstellung** › **Diff-Ansicht** lässt sich zwischen **Vereinheitlicht** und **Geteilt** wechseln.
- Zeige in der Arbeitskopie und im Commit-Verlauf die alte und die neue Version von Bildern an, die mit Git LFS verfolgt werden. Spooky zeigt an, wenn ein Bild noch nicht heruntergeladen wurde.
- Die Seitenleiste im normalen Repository-Fenster kann **Fest** oder **Schwebend** sein. Die schwebende Seitenleiste öffnet sich über dem Hauptinhalt, dessen Breite erhalten bleibt. Über die Symbolleiste oder das Menü **Darstellung** lässt sich die Seitenleiste ein- und ausblenden.
- Skripte für eigene Symbolleistenschaltflächen können die Diff-Ansicht und den Modus der Seitenleiste wechseln, die Seitenleiste ein- und ausblenden und den jeweiligen Zustand abfragen.
- Bearbeite den Titel eigener Pull Requests oder Merge Requests direkt im Kopf der Unterhaltung.
- Wähle Rex in den Einstellungen unter **Allgemein**, um lokale und Server-Repositorys über **Im Terminal öffnen** zu öffnen. Server-Repositorys erfordern Rex 0.1.0-preview.28 oder neuer.

### Verbessert

- Über die Symbole neben den Zeilennummern in der geteilten Diff-Ansicht lassen sich ganze Änderungen oder ausgewählte Zeilen stagen, unstagen und verwerfen.
- Unter **Themen** lässt sich die Farbe **Geändert** für die geteilte Diff-Ansicht anpassen.
- Unter **Änderungen** in der **Branch-Übersicht** lassen sich die Diffs aller Dateien auf einmal auf- oder zuklappen.
- Die Repository-Verwaltung bietet getrennte Ablagebereiche für Ordner und Clone-URLs. Lokale Repositorys lassen sich dort auch erstellen oder suchen.
- Der Download ist kleiner. Debugsymbole zur Untersuchung von Abstürzen sind separat auf GitHub Releases verfügbar.

### Behoben

- Nach einem Klick mit gedrückter Umschalttaste bleiben die gewählten Diff-Zeilen auch beim sofortigen Ziehen ausgewählt.
- Spooky beendet sich nicht mehr unerwartet, wenn ein Git-Befehl seine Eingabe vorzeitig schließt.
- Wenn das Einbinden mit SSHFS fehlschlägt, wird die vollständige Fehlermeldung erfasst.
