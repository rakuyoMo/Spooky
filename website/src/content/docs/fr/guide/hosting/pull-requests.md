---
title: "Pull requests et merge requests"
description: "Listez, créez, commentez, extrayez, fusionnez et fermez des pull requests sur GitHub et des merge requests sur GitLab."
---

Spooky affiche les pull requests sur GitHub et les merge requests sur GitLab pour le dépôt distant d’un dépôt. Vous pouvez les lire et en discuter, voir leur statut CI/CD, les extraire, les fusionner et en créer, sans quitter la fenêtre du dépôt.

Il faut pour cela un [compte d’hébergement](/guide/hosting/accounts/) pour le dépôt distant. Quand le dépôt distant est sur GitLab, la barre latérale, les menus et les zones de dialogue indiquent merge request au lieu de pull request.

::screenshot[La vue Merge requests d’un dépôt dont le dépôt distant est sur GitLab. La liste affiche des requêtes ouvertes, fusionnées et fermées, ainsi qu’un brouillon. Chaque ligne a une icône d’état avant le titre, puis le numéro, l’auteur, la date, les branches et les étiquettes, et à droite une icône pour le statut CI/CD. Add a units toggle est sélectionnée. Sa conversation, à droite, affiche ses étiquettes avec le bouton Ajouter, la description, un commit et trois commentaires.]{name="hosting-requests" frame="window" markers="34.5,9 39,9 20.3,46.8 43.5,40 63.9,9"}

1. Le dépôt distant dont les requêtes sont listées
2. Le bouton de filtre, qui passe de :ui[pullRequests.filter.open] à :ui[pullRequests.filter.all] et inversement
3. L’icône de l’état d’une requête
4. L’icône de son statut CI/CD
5. Les vues de la requête sélectionnée. Consultez [Lire une requête](#details).

## Ouvrir la liste {#list}

Cliquez sur :ui[pr.title] dans la barre latérale, ou choisissez :ui[menu.view > pr.show.menu] (<kbd>⌘4</kbd>).

Choisissez un dépôt distant dans le menu en haut de la liste. Chaque ligne affiche :

- Une icône pour son état, puis le titre. L’icône est verte pour une requête ouverte, grise pour un brouillon, rouge pour une requête fermée et violette pour une requête fusionnée. Placez le pointeur dessus pour voir le nom de l’état.
- Le numéro, l’auteur et la date d’ouverture
- La branche source et la branche de destination. Pour une requête venant d’un fork, la branche source est accompagnée de son projet.
- Ses étiquettes, chacune dans sa couleur. Placez le pointeur sur une étiquette pour voir sa description. Les étiquettes qui ne tiennent pas sur une ligne ne sont pas affichées.
- À droite, une icône d’avertissement lorsqu’une requête ouverte présente des conflits de fusion, et une icône pour son [statut CI/CD](#checks) quand elle en a un

Faites défiler jusqu’en bas pour en charger d’autres. Pour relire la liste, cliquez sur :ui[action.refresh] ou appuyez sur <kbd>⌘R</kbd>.

La liste n’affiche d’abord que les requêtes ouvertes. Pour voir aussi les requêtes fermées et fusionnées, cliquez sur le bouton de filtre en haut de la liste et choisissez :ui[pullRequests.filter.all]. Les requêtes fermées et fusionnées ne peuvent être ni fusionnées ni fermées. À la prochaine ouverture de la fenêtre, la liste revient à :ui[pullRequests.filter.open].

Si la liste ne peut pas se charger, elle indique pourquoi. Les requêtes déjà chargées restent en dessous. Quand le jeton du compte est rejeté ou qu’il lui manque une portée, vous pouvez cliquer sur :ui[accounts.reauthenticate] directement à cet endroit.

Quand la liste ne sait pas quel compte utiliser, consultez [Quel compte un dépôt distant utilise](/guide/hosting/accounts/#remotes).

## Lire une requête {#details}

Sélectionnez une requête pour l’afficher à droite. Pour une requête ouverte, la barre supérieure indique si elle présente des conflits de fusion. Passez d’une vue à l’autre en haut, parmi quatre :

- :ui[pullRequests.conversation] : le titre et l’état, les étiquettes, la description, les commentaires, les événements d’activité et les commits groupés par jour, du plus ancien au plus récent.
- :ui[pullRequests.commits] : les commits de la requête. Cliquez sur un commit pour le sélectionner, ou double-cliquez dessus pour l’ouvrir. La barre du dessus liste les contributeurs et le nombre de commits.
- :ui[pullRequests.changeset] : ce que la requête modifie, par rapport à l’endroit où sa branche source s’est séparée.
- :ui[pullRequests.checks] : les vérifications de la requête ou les jobs de son pipeline. Consultez [Statut CI/CD](#checks).

Cliquez sur les boutons à côté du numéro en haut des détails pour ouvrir la requête dans votre navigateur par défaut ou copier son lien web. Vous pouvez aussi cliquer avec le bouton droit sur la requête dans la liste ou sur l’en-tête de la conversation, puis choisir :ui[pullRequests.openInBrowser] ou :ui[pullRequests.copyURL].

Les fichiers de :ui[pullRequests.changeset] fonctionnent comme lorsque vous [comparez deux révisions](/guide/history/commit-details/#compare). Les fichiers et blocs de modifications contenant des commentaires de revue affichent le nombre de commentaires et les présentent en ligne.

Une fois les commits de la requête dans votre dépôt, le champ de recherche de la barre d’outils permet de chercher dans ses commits sous :ui[compare.commits] ou de filtrer les fichiers modifiés sous :ui[history.changeset]. La saisie bascule automatiquement vers l’onglet correspondant. Un double-clic sur un commit ouvre ses détails en pleine page, avec le message complet (corps compris) et une recherche limitée à :ui[history.changeset].

Dans la conversation, double-cliquez sur un commit ou appuyez sur <kbd>Retour</kbd> pour l’ouvrir. Cliquez avec le bouton droit sur un commit pour copier son hash. Cliquez sur un lien dans le texte pour l’ouvrir.

:ui[pullRequests.commits] et :ui[pullRequests.changeset] ont besoin des commits de la requête dans votre dépôt. S’ils n’y sont pas encore, cliquez sur :ui[pullRequests.fetch]. Spooky les récupère depuis le dépôt distant sans modifier vos branches.

GitLab ne conserve les commits d’une merge request que 14 jours après sa fermeture ou sa fusion. Ensuite, :ui[pullRequests.fetch] ne peut plus les récupérer, et Spooky indique que les commits ne sont plus disponibles. Cela ne vous concerne que si les commits ne sont pas encore dans votre dépôt.

## Statut CI/CD {#checks}

:ui[pullRequests.checks] montre où en est le dernier commit de la requête :

- **GitHub** : les vérifications et les statuts de commit de ce commit
- **GitLab** : les jobs du dernier pipeline de la requête

Le statut global est en haut, et chaque vérification ou job figure en dessous avec le sien. Tant que quelque chose est en attente ou en cours, Spooky met la vue à jour tout seul.

Dans la liste, l’icône sur la ligne d’une requête représente son statut global. Placez le pointeur dessus pour voir le nom du statut. Une requête sans vérification ni pipeline n’a pas d’icône.

Cliquez sur le triangle à gauche d’une ligne pour afficher les étapes ou le journal en dessous. Cliquez de nouveau pour replier la ligne.

- **GitHub** : Les jobs GitHub Actions en attente ou en cours affichent leurs étapes et leur durée. Un job déplié affiche le journal complet à la fin de l’exécution. S’il est ignoré, la ligne se replie.
- **GitLab** : chaque job du pipeline peut être développé. Tant qu’un job est en cours, son journal se met à jour avec le statut.

Si un job ou une vérification a un lien, utilisez :ui[pullRequests.checks.openInBrowser] à droite de la ligne ou dans son menu contextuel. Le même bouton dans la zone des étapes ouvre le journal en direct sur GitHub.

Le journal n’affiche ni les horodatages ni les codes de couleur. Vous pouvez sélectionner et copier son texte.

::screenshot[Vue CI/CD d’une pull request GitHub. Le job unit tests est en cours et déplié. Ses étapes montrent leur état et leur durée. Un bouton ouvre le journal en direct dans le navigateur.]{name="hosting-checks-running" frame="closeup"}

::screenshot[La vue CI/CD d’une merge request dont le pipeline a échoué. Les jobs install, typecheck et lint ont réussi. Le job unit tests a échoué, et son journal s’affiche sous sa ligne. Le journal se termine par le test qui a échoué et l’erreur qui a arrêté le job. Le job preview a été ignoré.]{name="hosting-checks" frame="closeup"}

## Créer une requête {#create}

La branche source doit déjà se trouver sur un dépôt distant. Poussez-la d’abord, puis faites l’une de ces actions :

- Cliquez sur le bouton d’ajout en haut de la liste.
- Choisissez :ui[menu.repository > pr.create.menu] (<kbd>⌃⌘P</kbd>).
- Cliquez avec le bouton droit sur une branche dans la barre latérale et choisissez :ui[pr.forBranch.create]{1="feature/units-toggle"} dans le menu. Si la branche a déjà une requête ouverte, l’élément s’appelle :ui[pr.forBranch.show]{1="feature/units-toggle"}.

Dans la zone de dialogue :

1. À côté de :ui[pullRequests.source] et de :ui[pullRequests.target], choisissez un dépôt distant et l’une de ses branches. Au début, la source est la branche sur laquelle vous avez cliqué avec le bouton droit ou la branche actuelle, et la cible est la branche par défaut du dépôt distant. Seuls les dépôts distants situés sur la même instance que le compte sont listés. Une source située dans un autre projet donne une requête venant d’un fork.
2. Au début, le titre est le nom de la branche source. La description est facultative.
3. Cliquez sur :ui[pr.create.submit].

La source et la cible ne peuvent pas être la même branche.

Lors du choix des branches source et cible, Spooky vérifie automatiquement si la fusion provoque des conflits et liste les fichiers concernés. Si une requête ouverte existe déjà pour ces branches, la zone de dialogue vous avertit et empêche toute création en double.

## Discuter {#discuss}

Pour ajouter un commentaire, cliquez sur :ui[pullRequests.addComment] à la fin de la conversation, ou appuyez sur <kbd>⌘S</kbd>.

En plus des commentaires et des commits, la chronologie affiche les changements d’étiquettes, de jalons, d’assignations, de titre, de branche cible et d’état, ainsi que des cartes de commentaires de revue de code. Chaque carte indique l’extrait de code, les numéros de ligne et l’état obsolète ou résolu, et permet de répondre, modifier ou supprimer directement.

Les descriptions et commentaires prennent en charge la syntaxe Markdown de GitHub et GitLab, notamment les listes de tâches, blocs dépliables, alertes, blocs de code avec coloration syntaxique, tableaux, formules mathématiques, emoji, notes de bas de page et images.

Pour mentionner quelqu’un dans un commentaire, saisissez `@`. Spooky liste les participants de la requête et les membres du projet, et réduit la liste à mesure que vous saisissez un nom d’utilisateur ou un nom. Appuyez sur <kbd>↑</kbd> ou <kbd>↓</kbd> pour choisir une personne, sur <kbd>Retour</kbd> pour insérer son nom d’utilisateur et sur <kbd>Esc</kbd> pour fermer la liste.

::screenshot[Un nouveau commentaire qui commence par @. La liste en dessous affiche sam, jonas, alex, mina, priya et leo, chacun avec ses initiales et son nom complet. sam est sélectionné.]{name="hosting-mention" frame="closeup"}

Pour vos propres commentaires, utilisez :ui[pullRequests.comment.edit] et :ui[pullRequests.comment.delete] sur le commentaire, ou cliquez dessus avec le bouton droit. Un double-clic sur votre commentaire l’ouvre aussi pour modification. La suppression d’un commentaire ne peut pas être annulée.

Sur GitLab, vous pouvez aussi répondre à n’importe quel commentaire avec :ui[pullRequests.comment.reply]. La réponse rejoint la même discussion sur GitLab.

Pour votre propre requête, vous pouvez aussi :

- Modifier le titre : cliquez sur :ui[pullRequests.edit] à côté du titre, ou cliquez avec le bouton droit sur l’en-tête et choisissez :ui[pullRequests.editTitle.menu] dans le menu.
- Modifier la description : cliquez sur :ui[pullRequests.edit] à côté d’elle, ou cliquez dessus avec le bouton droit et choisissez :ui[pullRequests.editDescription.menu] dans le menu.
- Modifier le titre, la description et la branche cible : double-cliquez sur la requête dans la liste, ou cliquez dessus avec le bouton droit et choisissez :ui[pr.edit.menu]{1="#12"} dans le menu. La source et le projet cible restent tels quels.

::screenshot[La zone de dialogue permettant de modifier le titre d’une merge request, affichant l’icône de l’app, l’en-tête et la description. Le champ de titre contient Add metric/imperial units toggle, avec les boutons Annuler et Enregistrer les modifications en bas à droite.]{name="hosting-edit-title" frame="dialog"}

## Modifier les étiquettes {#labels}

Les étiquettes d’une requête se trouvent dans :ui[pullRequests.conversation], sous le titre.

- Pour retirer une étiquette, cliquez sur le × après son nom.
- Pour ajouter une étiquette, cliquez sur :ui[pullRequests.labels.add] et choisissez l’une des étiquettes du projet. Saisissez du texte dans le champ du haut pour les filtrer.
- Pour créer une étiquette, cliquez sur :ui[pullRequests.labels.add], puis sur :ui[pullRequests.labels.new]. Saisissez un nom, choisissez une couleur et cliquez sur :ui[pullRequests.createLabel.title]. Spooky crée l’étiquette dans le projet et l’ajoute à la requête.

::screenshot[Les étiquettes d’une requête, enhancement et ui, chacune suivie d’un ×, puis le bouton Ajouter. En dessous, la liste des autres étiquettes du projet est ouverte, avec le champ Filtrer les étiquettes en haut et Nouvelle étiquette… en bas.]{name="hosting-labels" frame="closeup"}

La liste affiche la modification aussitôt. Si votre compte n’est pas autorisé à modifier les étiquettes, Spooky affiche la réponse du service et les étiquettes restent telles quelles.

## Extraire une requête {#checkout}

Pour travailler sur le code d’une requête, cliquez sur :ui[pullRequests.checkout] en bas des détails, ou cliquez avec le bouton droit sur la requête et choisissez :ui[pr.checkout.menu]{1="#12"} dans le menu.

Saisissez un nom pour la branche locale et cliquez sur :ui[pullRequests.checkout]. Au début, c’est le nom de la branche source. Pour une requête venant d’un fork, c’est `pullrequests/<author>/<branch>`.

Spooky récupère d’abord les commits de la requête, puis extrait la branche :

- Si une branche locale de ce nom pointe déjà sur ces commits, Spooky l’extrait.
- Si elle pointe ailleurs, la zone de dialogue l’indique. Choisissez un autre nom.
- Sinon, Spooky crée la branche. Pour une requête du même projet, elle suit la branche source sur le dépôt distant, à condition que celle-ci soit sur le même commit.

Si des fichiers suivis sont modifiés, Spooky demande s’il faut d’abord les remiser. Consultez [Remisage automatique](/guide/work/stash/#auto-stash).

L’extraction n’est pas disponible quand la branche locale qui suit la branche source a des commits que vous n’avez pas poussés. Elle ne l’est pas non plus quand cette branche est la branche actuelle et se trouve déjà sur le commit de la requête.

Une merge request dont GitLab ne conserve plus les commits ne peut être extraite que si les commits sont déjà dans votre dépôt.

## Fusionner une requête {#merge}

Cliquez sur :ui[pullRequests.merge] en bas des détails. La fusion se fait sur le service d’hébergement. Elle ne peut pas être annulée.

- **GitHub** : choisissez un :ui[pullRequests.mergeType] parmi ceux que le dépôt autorise : :ui[pullRequests.method.merge], :ui[pullRequests.method.rebase] ou :ui[pullRequests.method.squash]. Spooky propose celui que vous avez utilisé la dernière fois.
- **GitLab** : la zone de dialogue affiche la :ui[pullRequests.mergeStrategy] du projet. Sélectionnez :ui[pullRequests.squash] pour fusionner les commits en un seul. L’option est absente quand le projet ne l’autorise pas. Elle reste activée quand le projet l’exige.

:ui[pullRequests.deleteBranch] supprime la branche source sur le service. Au début, l’option reprend le réglage du projet.

Si la requête ne peut pas être fusionnée, la zone de dialogue indique pourquoi. Par exemple, c’est un brouillon, elle a des conflits, votre compte n’a pas le droit de fusionner, ou le service vérifie encore.

Après la fusion, Spooky récupère depuis le dépôt distant pour mettre ses branches à jour.

## Fermer une requête {#close}

Cliquez sur :ui[pullRequests.close] en bas des détails, puis confirmez. Pour la rouvrir, rendez-vous sur le service d’hébergement.

:::note[Dépôts sur un serveur]
La liste, le statut CI/CD et tout ce que vous faites sur le service partent de votre Mac. La récupération des commits d’une requête, son extraction et la récupération après une fusion s’exécutent sur le serveur. Il en va de même pour les comparaisons dans :ui[pullRequests.commits] et :ui[pullRequests.changeset].
:::

Chaque requête envoyée au service apparaît sur la page :ui[activity.service] de la fenêtre :ui[activity.title]. Les mises à jour automatiques du statut CI/CD n’y apparaissent pas.

## Voir aussi

- [Comptes d’hébergement](/guide/hosting/accounts/)
- [Branches](/guide/branches/branches/)
- [Revue des branches](/guide/branches/review/)
