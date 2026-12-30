### Neu

- Spooky unterstützt neben Apple Chip jetzt auch Macs mit Intel-Prozessor (x86_64) nativ. Für Apple Chip (arm64) und Intel (x86_64) werden getrennte Einzelarchitektur-Pakete bereitgestellt, und automatische Updates wählen selbstständig den zur Architektur Ihres Mac passenden Feed.
- Die Seitenleiste von Repository-Fenstern erkennt jetzt automatisch verschachtelte Git-Repositorys im aktuellen Arbeitsverzeichnis (für lokale und Server-Repositorys; registrierte Submodule und Worktrees werden ausgeschlossen) und listet sie unter **Verschachtelte Repositories** mit Filterunterstützung auf. Ein Klick zeigt schreibgeschützte Details wie Name, Pfad, aktuelle Revision und Branch, ein Doppelklick öffnet das Repository im aktuellen Fenster, und das Kontextmenü bietet das Öffnen im aktuellen Fenster, in einem neuen Tab oder neuen Fenster sowie **Verschachteltes Repository im Finder zeigen**, **Pfad kopieren** und **Im Terminal öffnen**.

### Behoben

- Ein Absturz oder hängen bleibende Schreibvorgänge beim Trennen, Abbrechen oder Schließen einer entfernten SSH-Verbindung wurden behoben, wenn ein Hintergrund-Ausgabestream nach Ablauf des Zeitlimits noch geöffnet blieb.
