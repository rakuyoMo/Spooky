---
title: "Pull Requests und Merge Requests"
description: "Pull Requests auf GitHub und Merge Requests auf GitLab auflisten, erstellen, diskutieren, auschecken, zusammenführen und schließen."
---

Spooky zeigt für das Remote eines Repositorys die Pull Requests auf GitHub und Merge Requests auf GitLab. Sie können sie lesen und diskutieren, ihren CI/CD-Status sehen, sie auschecken, zusammenführen und neue erstellen, ohne das Repository-Fenster zu verlassen.

Dafür brauchen Sie einen [Hosting-Account](/guide/hosting/accounts/) für das Remote. Wenn das Remote bei GitLab liegt, steht in Seitenleiste, Menüs und Dialogfenstern Merge Request statt Pull Request.

::screenshot[Die Ansicht Merge Requests eines Repositorys, dessen Remote bei GitLab liegt. Die Liste zeigt offene, zusammengeführte und geschlossene Requests sowie einen Entwurf. Jede Zeile hat vor dem Titel ein Symbol für den Status, darunter Nummer, Autor, Datum, Branches und Labels, und rechts ein Symbol für den CI/CD-Status. Add a units toggle ist ausgewählt. Rechts steht seine Unterhaltung mit den Labels und der Taste Hinzufügen, der Beschreibung, einem Commit und drei Kommentaren.]{name="hosting-requests" frame="window" markers="31.5,9 39,9 20.3,46.8 43.5,40 64.7,9"}

1. Das Remote, dessen Requests aufgelistet werden
2. Die Filtertaste, die zwischen :ui[pullRequests.filter.open] und :ui[pullRequests.filter.all] wechselt
3. Das Symbol für den Status eines Requests
4. Das Symbol für seinen CI/CD-Status
5. Die Ansichten des ausgewählten Requests. Siehe [Einen Request lesen](#details).

## Die Liste öffnen {#list}

Klicken Sie in der Seitenleiste auf :ui[pr.title] oder wählen Sie :ui[menu.view > pr.show.menu] (<kbd>⌘4</kbd>).

Wählen Sie im Menü oben in der Liste ein Remote. Jede Zeile zeigt:

- Ein Symbol für den Status, dann den Titel. Das Symbol ist bei einem offenen Request grün, bei einem Entwurf grau, bei einem geschlossenen rot und bei einem zusammengeführten violett. Bewegen Sie den Zeiger darüber, um den Namen des Status zu sehen.
- Die Nummer, den Autor und wann der Request geöffnet wurde
- Den Quell-Branch und den Branch, in den er geht. Bei einem Request aus einem Fork steht beim Quell-Branch sein Projekt.
- Die Labels, jedes in seiner Farbe. Bewegen Sie den Zeiger über ein Label, um seine Beschreibung zu sehen. Labels, die nicht in eine Zeile passen, werden weggelassen.
- Rechts ein Warnsymbol, wenn ein offener Request Merge-Konflikte hat, sowie ein Symbol für den [CI/CD-Status](#checks), wenn es einen gibt

Scrollen Sie nach unten, um mehr zu laden. Um die Liste neu einzulesen, klicken Sie auf :ui[action.refresh] oder drücken Sie <kbd>⌘R</kbd>.

Die Liste zeigt zunächst nur offene Requests. Um auch geschlossene und zusammengeführte zu sehen, klicken Sie oben in der Liste auf die Filtertaste und wählen Sie :ui[pullRequests.filter.all]. Geschlossene und zusammengeführte Requests lassen sich nicht zusammenführen oder schließen. Wenn Sie das Fenster das nächste Mal öffnen, steht die Liste wieder auf :ui[pullRequests.filter.open].

Wenn die Liste nicht geladen werden kann, nennt sie den Grund. Die bereits geladenen Requests bleiben darunter stehen. Wenn das Token des Accounts abgelehnt wird oder ihm ein Scope fehlt, können Sie gleich dort auf :ui[accounts.reauthenticate] klicken.

Wenn die Liste nicht erkennt, welcher Account zu verwenden ist, lesen Sie [Welchen Account ein Remote verwendet](/guide/hosting/accounts/#remotes).

## Einen Request lesen {#details}

Wählen Sie einen Request aus, um ihn rechts zu sehen. Bei einem offenen Request zeigt die obere Leiste an, ob Merge-Konflikte vorliegen. Oben wechseln Sie zwischen vier Ansichten:

- :ui[pullRequests.conversation]: Titel und Status, die Labels, die Beschreibung, die Kommentare, Aktivitätsereignisse und die Commits nach Tagen gruppiert, die ältesten zuerst.
- :ui[pullRequests.commits]: die Commits des Requests. Klicken Sie auf einen Commit, um ihn auszuwählen, oder doppelklicken Sie darauf, um ihn zu öffnen. Die Leiste darüber führt die Mitwirkenden und die Anzahl der Commits auf.
- :ui[pullRequests.changeset]: was der Request ändert, verglichen mit der Stelle, an der sein Quell-Branch abgezweigt ist.
- :ui[pullRequests.checks]: die Checks oder Pipeline-Jobs des Requests. Siehe [CI/CD-Status](#checks).

Klicken Sie oben in den Details auf die Tasten neben der Nummer, um den Request im Standardbrowser zu öffnen oder seinen Web-Link zu kopieren. Sie können auch mit der rechten Maustaste auf den Request in der Liste oder auf den Kopf der Konversation klicken und :ui[pullRequests.openInBrowser] oder :ui[pullRequests.copyURL] wählen.

Die Dateien in :ui[pullRequests.changeset] funktionieren wie beim [Vergleich zweier Revisionen](/guide/history/commit-details/#compare). Dateien und Änderungsblöcke mit Code-Review-Kommentaren zeigen die Anzahl der Kommentare und blenden den zugehörigen Thread direkt inline ein.

Sobald die Commits des Requests in Ihrem Repository liegen, können Sie über das Suchfeld in der Symbolleiste seine Commits unter :ui[compare.commits] durchsuchen oder geänderte Dateien unter :ui[history.changeset] filtern. Beim Tippen wechselt Spooky automatisch zum passenden Tab. Ein Doppelklick auf einen Commit öffnet die Ganzseiten-Details; dort wird die vollständige Commit-Nachricht samt Textkörper angezeigt und die Symbolleistensuche behält nur :ui[history.changeset].

Doppelklicken Sie in der Konversation auf einen Commit oder drücken Sie den <kbd>Zeilenschalter</kbd>, um ihn zu öffnen. Klicken Sie mit der rechten Maustaste auf einen Commit, um seinen Hash zu kopieren. Klicken Sie auf einen Link im Text, um ihn zu öffnen.

:ui[pullRequests.commits] und :ui[pullRequests.changeset] brauchen die Commits des Requests in Ihrem Repository. Wenn sie noch nicht da sind, klicken Sie auf :ui[pullRequests.fetch]. Spooky holt sie vom Remote, ohne Ihre Branches zu ändern.

GitLab bewahrt die Commits eines Merge Requests nur bis 14 Tage nach dem Schließen oder Zusammenführen auf. Danach kann :ui[pullRequests.fetch] sie nicht mehr holen, und Spooky meldet, dass die Commits nicht mehr verfügbar sind. Das betrifft Sie nur, wenn die Commits noch nicht in Ihrem Repository sind.

## CI/CD-Status {#checks}

:ui[pullRequests.checks] zeigt, wie es um den neuesten Commit des Requests steht:

- **GitHub**: die Checks und Commit-Status dieses Commits
- **GitLab**: die Jobs der neuesten Pipeline des Requests

Oben steht der Gesamtstatus, darunter jeder Check oder Job mit seinem eigenen. Solange etwas aussteht oder läuft, hält Spooky die Ansicht von selbst aktuell.

In der Liste zeigt das Symbol in der Zeile eines Requests seinen Gesamtstatus. Bewegen Sie den Zeiger darüber, um den Namen des Status zu sehen. Ein Request ohne Checks und ohne Pipeline hat kein Symbol.

Klicken Sie auf das Dreieck links in einer Zeile, um die Schritte oder das Protokoll darunter anzuzeigen. Ein weiterer Klick klappt die Zeile wieder zu.

- **GitHub**: Wartende und laufende GitHub-Actions-Jobs zeigen ihre Schritte und deren Laufzeiten. Ein aufgeklappter Job wechselt beim Abschluss zum vollständigen Protokoll. Wird der Job übersprungen, klappt die Zeile zu.
- **GitLab**: Jeder Job der Pipeline lässt sich aufklappen. Solange ein Job läuft, wird sein Protokoll zusammen mit dem Status aktualisiert.

Wenn ein Check oder Job einen Link hat, wählen Sie :ui[pullRequests.checks.openInBrowser] rechts in der Zeile oder im Kontextmenü. Dieselbe Schaltfläche bei den Schritten öffnet das Live-Protokoll auf GitHub.

Das Protokoll zeigt keine Zeitstempel und Farbcodes. Sie können den Text auswählen und kopieren.

::screenshot[Die CI/CD-Ansicht eines GitHub Pull Requests. Der laufende Job unit tests ist aufgeklappt. Seine Schritte zeigen Status und Laufzeit, und über eine Schaltfläche lässt sich das Live-Protokoll im Browser öffnen.]{name="hosting-checks-running" frame="closeup"}

::screenshot[Die Ansicht CI/CD eines Merge Requests, dessen Pipeline fehlgeschlagen ist. Die Jobs install, typecheck und lint sind bestanden. Der Job unit tests ist fehlgeschlagen. Sein Protokoll steht unter seiner Zeile und endet mit dem fehlgeschlagenen Test und dem Fehler, der den Job beendet hat. Der Job preview wurde übersprungen.]{name="hosting-checks" frame="closeup"}

## Einen Request erstellen {#create}

Der Quell-Branch muss bereits auf einem Remote liegen. Pushen Sie ihn zuerst und führen Sie dann einen der folgenden Schritte aus:

- Klicken Sie oben in der Liste auf die Hinzufügen-Taste.
- Wählen Sie :ui[menu.repository > pr.create.menu] (<kbd>⌃⌘P</kbd>).
- Klicken Sie in der Seitenleiste mit der rechten Maustaste auf einen Branch und wählen Sie :ui[pr.forBranch.create]{1="feature/units-toggle"} aus dem Menü. Wenn der Branch bereits einen offenen Request hat, heißt der Eintrag stattdessen :ui[pr.forBranch.show]{1="feature/units-toggle"}.

Im Dialogfenster:

1. Wählen Sie neben :ui[pullRequests.source] und :ui[pullRequests.target] jeweils ein Remote und einen Branch darauf. Die Quelle ist anfangs der Branch, auf den Sie mit der rechten Maustaste geklickt haben, oder der aktuelle Branch, das Ziel der Standard-Branch des Remotes. Es werden nur Remotes auf derselben Instanz wie der Account aufgeführt. Eine Quelle in einem anderen Projekt ergibt einen Request aus einem Fork.
2. Der Titel ist anfangs der Name des Quell-Branches. Die Beschreibung ist optional.
3. Klicken Sie auf :ui[pr.create.submit].

Quelle und Ziel dürfen nicht derselbe Branch sein.

Beim Auswählen von Quell- und Ziel-Branch prüft Spooky automatisch auf Merge-Konflikte und listet betroffene Dateien auf. Wenn für diese Branches bereits ein offener Request existiert, warnt das Dialogfenster und verhindert eine doppelte Erstellung.

## Diskutieren {#discuss}

Um einen Kommentar hinzuzufügen, klicken Sie am Ende der Konversation auf :ui[pullRequests.addComment] oder drücken Sie <kbd>⌘S</kbd>.

Neben Kommentaren und Commits zeigt die Zeitleiste Änderungen an Labels, Meilensteinen, Zuweisungen, Titel, Ziel-Branch und Status sowie Review-Kommentarkarten zu bestimmten Code-Stellen. Die Karten zeigen Code-Ausschnitt, Zeilennummern und den Veraltet-/Gelöst-Status und erlauben direktes Antworten, Bearbeiten oder Löschen.

Beschreibungen und Kommentare unterstützen GitHub- und GitLab-Markdown vollständig, einschließlich Aufgabenlisten, einklappbaren Bereichen, Hinweiskästen, Code-Blöcken mit Syntaxhervorhebung, Tabellen, mathematischen Formeln, Emoji, Fußnoten und Bildern.

Um jemanden in einem Kommentar zu erwähnen, geben Sie `@` ein. Spooky listet die Beteiligten des Requests und die Mitglieder des Projekts auf und grenzt die Liste ein, während Sie einen Benutzernamen oder Namen weitertippen. Drücken Sie <kbd>↑</kbd> oder <kbd>↓</kbd>, um einen Eintrag zu wählen, den <kbd>Zeilenschalter</kbd>, um den Benutzernamen einzufügen, und <kbd>Esc</kbd>, um die Liste zu schließen.

::screenshot[Ein neuer Kommentar, der mit @ beginnt. Die Liste darunter zeigt sam, jonas, alex, mina, priya und leo, jeweils mit Initialen und vollem Namen. sam ist ausgewählt.]{name="hosting-mention" frame="closeup"}

Bei Ihren eigenen Kommentaren verwenden Sie :ui[pullRequests.comment.edit] und :ui[pullRequests.comment.delete] am Kommentar, oder klicken Sie mit der rechten Maustaste darauf. Auch ein Doppelklick auf Ihren Kommentar öffnet ihn zum Bearbeiten. Das Löschen eines Kommentars lässt sich nicht widerrufen.

Auf GitLab können Sie außerdem mit :ui[pullRequests.comment.reply] auf jeden Kommentar antworten. Die Antwort kommt auf GitLab in dieselbe Diskussion.

Bei Ihrem eigenen Request können Sie außerdem:

- Den Titel ändern: Klicken Sie neben dem Titel auf :ui[pullRequests.edit], oder klicken Sie mit der rechten Maustaste auf den Kopf und wählen Sie :ui[pullRequests.editTitle.menu] aus dem Menü.
- Die Beschreibung ändern: Klicken Sie daneben auf :ui[pullRequests.edit], oder klicken Sie mit der rechten Maustaste darauf und wählen Sie :ui[pullRequests.editDescription.menu] aus dem Menü.
- Titel, Beschreibung und Ziel-Branch ändern: Doppelklicken Sie in der Liste auf den Request, oder klicken Sie mit der rechten Maustaste darauf und wählen Sie :ui[pr.edit.menu]{1="#12"} aus dem Menü. Die Quelle und das Zielprojekt bleiben, wie sie sind.

::screenshot[Das Dialogfenster zum Bearbeiten des Titels eines Merge Requests mit App-Symbol, Überschrift und Beschreibung. Das Titelfeld enthält Add metric/imperial units toggle, und unten rechts stehen die Tasten Abbrechen und Änderungen sichern.]{name="hosting-edit-title" frame="dialog"}

## Labels bearbeiten {#labels}

Die Labels eines Requests stehen in :ui[pullRequests.conversation] unter dem Titel.

- Um ein Label zu entfernen, klicken Sie auf das × hinter seinem Namen.
- Um ein Label hinzuzufügen, klicken Sie auf :ui[pullRequests.labels.add] und wählen Sie eines der Labels des Projekts. Tippen Sie in das Feld oben, um sie zu filtern.
- Um ein Label zu erstellen, klicken Sie auf :ui[pullRequests.labels.add] und dann auf :ui[pullRequests.labels.new]. Geben Sie einen Namen ein, wählen Sie eine Farbe und klicken Sie auf :ui[pullRequests.createLabel.title]. Spooky erstellt das Label im Projekt und fügt es dem Request hinzu.

::screenshot[Die Labels eines Requests, enhancement und ui, jeweils mit einem × hinter dem Namen, danach die Taste Hinzufügen. Darunter ist die Liste der übrigen Labels des Projekts geöffnet, mit dem Feld Labels filtern oben und dem Eintrag Neues Label … unten.]{name="hosting-labels" frame="closeup"}

Die Liste zeigt die Änderung gleich danach. Wenn Ihr Account keine Labels ändern darf, zeigt Spooky die Antwort des Dienstes, und die Labels bleiben, wie sie sind.

## Einen Request auschecken {#checkout}

Um am Code eines Requests zu arbeiten, klicken Sie unten in den Details auf :ui[pullRequests.checkout], oder klicken Sie mit der rechten Maustaste auf den Request und wählen Sie :ui[pr.checkout.menu]{1="#12"} aus dem Menü.

Geben Sie einen Namen für den lokalen Branch ein und klicken Sie auf :ui[pullRequests.checkout]. Der Name ist anfangs der Name des Quell-Branches. Bei einem Request aus einem Fork lautet er `pullrequests/<author>/<branch>`.

Spooky holt zuerst die Commits des Requests und checkt dann den Branch aus:

- Wenn ein lokaler Branch mit diesem Namen bereits auf sie zeigt, checkt Spooky ihn aus.
- Wenn er woandershin zeigt, weist das Dialogfenster darauf hin. Wählen Sie einen anderen Namen.
- Andernfalls erstellt Spooky den Branch. Bei einem Request aus demselben Projekt verfolgt er den Quell-Branch auf dem Remote, sofern dieser auf demselben Commit steht.

Wenn Sie Änderungen an versionierten Dateien haben, fragt Spooky, ob sie zuerst gestasht werden sollen. Siehe [Automatisches Stashen](/guide/work/stash/#auto-stash).

Das Auschecken ist nicht verfügbar, wenn der lokale Branch, der den Quell-Branch verfolgt, Commits hat, die Sie noch nicht gepusht haben. Es ist auch nicht verfügbar, wenn dieser Branch der aktuelle Branch ist und bereits auf dem Commit des Requests steht.

Einen Merge Request, dessen Commits GitLab nicht mehr aufbewahrt, können Sie nur auschecken, wenn die Commits schon in Ihrem Repository sind.

## Einen Request zusammenführen {#merge}

Klicken Sie unten in den Details auf :ui[pullRequests.merge]. Der Merge findet beim Hosting-Dienst statt. Er lässt sich nicht widerrufen.

- **GitHub**: Wählen Sie unter :ui[pullRequests.mergeType] eine der Arten, die das Repository erlaubt: :ui[pullRequests.method.merge], :ui[pullRequests.method.rebase] oder :ui[pullRequests.method.squash]. Spooky wählt die Art vor, die Sie beim letzten Mal verwendet haben.
- **GitLab**: Das Dialogfenster zeigt :ui[pullRequests.mergeStrategy] des Projekts. Aktivieren Sie :ui[pullRequests.squash], um die Commits zusammenzufassen. Die Option fehlt, wenn das Projekt das Zusammenfassen nicht erlaubt. Sie bleibt aktiviert, wenn das Projekt es verlangt.

:ui[pullRequests.deleteBranch] entfernt den Quell-Branch beim Dienst. Anfangs entspricht die Option der Einstellung des Projekts.

Wenn sich der Request nicht zusammenführen lässt, nennt das Dialogfenster den Grund. Zum Beispiel ist er ein Entwurf, hat Konflikte, Ihr Account darf nicht zusammenführen, oder der Dienst prüft noch.

Nach dem Merge ruft Spooky vom Remote ab, um dessen Branches auf den neuesten Stand zu bringen.

## Einen Request schließen {#close}

Klicken Sie unten in den Details auf :ui[pullRequests.close] und bestätigen Sie. Um ihn wieder zu öffnen, gehen Sie zum Hosting-Dienst.

:::note[Server-Repositorys]
Die Liste, der CI/CD-Status und alles, was Sie beim Dienst tun, gehen von Ihrem Mac aus. Das Abrufen der Commits eines Requests, das Auschecken und das Abrufen nach einem Merge laufen auf dem Server. Ebenso die Vergleiche in :ui[pullRequests.commits] und :ui[pullRequests.changeset].
:::

Jede Anfrage an den Dienst erscheint auf der Seite :ui[activity.service] des Fensters :ui[activity.title]. Die automatischen Aktualisierungen des CI/CD-Status erscheinen dort nicht.

## Siehe auch

- [Hosting-Accounts](/guide/hosting/accounts/)
- [Branches](/guide/branches/branches/)
- [Branch-Übersicht](/guide/branches/review/)
