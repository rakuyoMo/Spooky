---
title: "Git und SVN"
description: "Klonen Sie ein SVN-Repository auf Ihren Mac, holen Sie Revisionen ab, aktualisieren Sie Ihren Branch und veröffentlichen Sie Git-Commits in SVN."
---

Spooky hält mit `git svn` ein lokales Git-Repository mit einem SVN-Repository synchron. Sie können aus SVN klonen oder eine vorhandene `git svn`-Arbeitskopie im [Repository-Fenster](/guide/repositories/manager/) öffnen.

## Vorbereitung {#requirements}

Führen Sie `git svn --version` mit dem Git-Programm aus, das unter :ui[app.name > settings.title > settings.gitConfig] ausgewählt ist. Falls der Befehl fehlschlägt, installieren Sie `git-svn` und die Subversion-Perl-Bindings oder wählen Sie eine Git-Installation, die beides enthält. Anmeldung und Vertrauen für Serverzertifikate richten Sie bei Bedarf zuerst im SVN-Client auf Ihrem Mac ein.

## Ein SVN-Repository klonen {#clone}

Wählen Sie im Menü zum Hinzufügen des Repository-Fensters :ui[svn.clone]. Geben Sie die SVN-Adresse und einen leeren Zielordner auf Ihrem Mac an. Der Ordner kann auch neu sein.

::screenshot[SVN-Klondialog mit Repository-Adresse, Zielordner auf diesem Mac und ausgewähltem Standardlayout.]{name="svn-clone" frame="dialog"}

Wählen Sie ein :ui[svn.layout] und klicken Sie auf :ui[clone.submit]. Den Fortschritt sehen Sie in der Repository-Liste. Unter :ui[toolbar.clone] können Sie den Vorgang abbrechen oder erneut starten.

- :ui[svn.layout.single] — Geben Sie die vollständige Adresse des SVN-Pfads ein, den Sie verfolgen möchten, etwa den `trunk` des Projekts.
- :ui[svn.layout.standard] — Geben Sie die Projektadresse oberhalb von `trunk`, `branches` und `tags` ein.
- :ui[svn.layout.custom] — Geben Sie die Projektadresse und :ui[svn.trunk] an. Füllen Sie :ui[svn.branches] und :ui[svn.tags] aus, wenn Ihr Projekt sie verwendet.

## Revisionen holen und aktualisieren {#sync}

Öffnen Sie in der Seitenleiste unter :ui[svn.remotes] das Menü des gewünschten Remotes. Klappen Sie den Remote auf, um seine Tracking-Referenzen zu sehen. Normale Git-Remotes stehen separat unter :ui[svn.gitRemotes].

- :ui[svn.fetch] — Lädt Revisionen und aktualisiert die SVN-Tracking-Referenzen. Der aktuelle Branch bleibt an seiner Position.
- :ui[svn.update] — Holt Revisionen und setzt den aktuellen Branch per Rebase auf den SVN-Stand. Committen Sie lokale Änderungen zuerst oder legen Sie sie im Stash ab. Bei Konflikten können Sie den Rebase in der [Konfliktansicht](/guide/work/conflicts/) fortsetzen oder abbrechen.

## Commits veröffentlichen {#publish}

Wählen Sie :ui[svn.publish], wenn die Arbeitskopie sauber ist und eine lineare Reihe nicht leerer Commits vorliegt. Prüfen Sie vor der Bestätigung die Zieladresse und die Anzahl der Commits. Die Veröffentlichung kann die Hashes Ihrer lokalen Git-Commits ändern.

::screenshot[Die Bestätigung der SVN-Veröffentlichung zeigt die Trunk-Adresse und fragt, ob zwei Commits veröffentlicht werden sollen.]{name="svn-publish" frame="dialog"}

Erscheint nach einer unterbrochenen Veröffentlichung :ui[svn.verify] im Menü, verwenden Sie den Eintrag vor einem erneuten Veröffentlichen. Unter :ui[activity.title] sehen Sie bestätigte SVN-Revisionen und die Zahl der übrigen Commits. Sind bereits veröffentlichte Änderungen noch im lokalen Branch enthalten, aktualisieren Sie ihn aus SVN und prüfen Sie erneut.
