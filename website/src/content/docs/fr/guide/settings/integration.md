---
title: "Intégration"
description: "Choisissez les outils externes de comparaison et de fusion, les éditeurs et les terminaux, et configurez l’intégration au Finder."
---

Spooky travaille avec d’autres apps de votre Mac : votre navigateur, les apps de comparaison et de fusion, les éditeurs, un terminal et le Finder. Cette page montre où chacune se configure.

## La page Intégration {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration] comporte trois réglages.

### Liens depuis github.com {#github-links}

Sur github.com, le bouton qui ouvre un dépôt dans une app de bureau envoie un lien à votre Mac. :ui[settings.github] décide quelle app le reçoit. Le menu liste les apps de votre Mac qui peuvent ouvrir ces liens.

Choisissez Spooky, et ces liens ouvrent la zone de dialogue de clonage. Consultez [Cloner un dépôt](/guide/repositories/navigation/#link-clone).

### Agent SSH {#ssh-agent}

Un agent SSH garde des clés déverrouillées à disposition. Spooky s’en sert pour se connecter aux serveurs et aux dépôts distants via SSH, et pour signer les commits avec des clés SSH.

:ui[settings.sshAgent] propose un seul choix, :ui[settings.sshAgent.system]. Spooky le trouve dans cet ordre :

1. `SSH_AUTH_SOCK` parmi vos propres variables sur la page :ui[settings.environment] (consultez [Variables sur ce Mac](/guide/settings/general/#local-variables))
2. `SSH_AUTH_SOCK` de votre shell de connexion, si sa lecture y est activée
3. L’agent que macOS lance pour vous

Pour utiliser un autre agent, comme celui d’un gestionnaire de mots de passe, définissez `SSH_AUTH_SOCK` sur la page :ui[settings.environment] ou dans votre shell de connexion.

Si l’agent ne tourne pas, un bouton d’avertissement jaune apparaît à côté du menu. Cliquez dessus pour voir quoi faire.

:::note[Dépôts sur un serveur]
Spooky ne transfère jamais votre agent à un serveur. Le Git du serveur utilise l’agent et les clés de cette machine.
:::

### Rapports de plantage {#crash-reports}

Si Spooky a quitté de façon inattendue la dernière fois, il demande au lancement suivant s’il faut signaler le plantage. Sélectionnez :ui[settings.crashReports.always] pour passer la question et ouvrir tout de suite la page de signalement. Désactivé au départ.

Consultez [Rapports de plantage](/reference/data-privacy/#crash-reports) pour le contenu du rapport.

## Boutons de la barre d’outils {#toolbar-buttons}

Un bouton de la barre d’outils exécute un script à vous en un clic. :ui[app.name > settings.title > settings.toolbar] liste les boutons que vous avez créés.

::screenshot[La page Barre d’outils de la fenêtre Réglages. Le tableau liste Déployer en préproduction, Lancer les tests et Basculer la vue Diff, chacun avec son icône et la première ligne de son script. Sous le tableau figurent les boutons d’ajout et de suppression, et à droite un bouton Modifier.]{name="settings-toolbar-buttons" frame="window"}

- Pour en créer un, cliquez sur le bouton d’ajout. Choisissez une icône, donnez-lui un nom et saisissez le script.
- Pour en modifier un, double-cliquez dessus, ou sélectionnez-le et cliquez sur :ui[toolbarButtons.edit].
- Pour en supprimer un, sélectionnez-le et cliquez sur le bouton de suppression. Il disparaît de la barre d’outils de toutes les fenêtres.

::screenshot[La zone de dialogue Modifier le bouton de barre d’outils pour Déployer en préproduction. L’icône est un avion en papier. Le script exécute make deploy, puis appelle spooky notify s’il réussit ou spooky dialog s’il échoue. Les boutons sont Annuler et Enregistrer.]{name="settings-toolbar-buttons-edit" frame="dialog"}

Pour placer un bouton dans la barre d’outils, choisissez :ui[menu.view > menu.customizeToolbar] et faites-le glisser où vous voulez. Si le nom est trop long, la barre d’outils le raccourcit avec « … ». Placez le pointeur sur le bouton pour voir le nom complet.

Quand vous cliquez sur le bouton, voici ce qui se passe :

- Le script s’exécute sur ce Mac, dans le dossier du dépôt.
- Il s’exécute avec zsh. Si la première ligne commence par `#!`, c’est cette ligne qui choisit le programme, par exemple `#!/usr/bin/env python3`. Pour exécuter un fichier de script que vous avez déjà, saisissez une commande qui le lance, par exemple `sh ~/bin/deploy.sh`.
- Il reçoit les mêmes variables que le Git de ce Mac. Consultez [Variables sur ce Mac](/guide/settings/general/#local-variables).
- Rien ne s’affiche s’il réussit, sauf si le script demande à Spooky d’afficher quelque chose. S’il échoue, Spooky affiche ce qu’il a écrit et son code de sortie.

Le script reçoit aussi ces variables sur le dépôt et la fenêtre actuelle. Une variable sans valeur n’est pas définie.

| Variable | Valeur |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | Le dossier du dépôt. Pour un dépôt sur un serveur, son chemin sur le serveur. |
| `SPOOKY_REPOSITORY_NAME` | Le nom de ce dossier |
| `SPOOKY_SSH_HOST` | L’alias d’hôte d’un dépôt sur un serveur |
| `SPOOKY_BRANCH` | La branche actuelle. Non définie quand la HEAD est détachée. |
| `SPOOKY_HEAD` | Le hash complet du commit sur lequel pointe la HEAD |
| `SPOOKY_UPSTREAM` | La branche amont de la branche actuelle, par exemple `origin/main` |
| `SPOOKY_REMOTE` | Le dépôt distant de la branche amont. `origin` quand il n’y a pas de branche amont sur un dépôt distant. |
| `SPOOKY_REMOTE_URL` | L’URL de récupération de ce dépôt distant |
| `SPOOKY_DIFF_VIEW` | La vue de diff actuelle : `unified` ou `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | Le mode de la barre latérale en disposition normale : `fixed` ou `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | Indique si la barre latérale est visible dans la fenêtre actuelle : `1` ou `0` |

Le script peut aussi demander à Spooky d’afficher quelque chose ou de contrôler la vue de diff et la barre latérale, avec la commande `spooky` :

| Commande | Effet |
|---|---|
| `spooky notify <titre> [<texte>]` | Spooky envoie une notification. Consultez [Notifications du système](/guide/advanced/queue-activity/#notifications). |
| `spooky dialog <titre> [<message>] [<contenu>]` | Une zone de dialogue s’ouvre sur la fenêtre du dépôt. Le contenu s’affiche sous :ui[toolbarButtons.dialog.details], où vous pouvez le faire défiler et le copier. |
| `spooky diff-view <unified\|side-by-side\|toggle>` | Passe la vue de diff en :ui[diff.view.unified] ou en :ui[diff.view.sideBySide] dans toutes les fenêtres de dépôt, ou alterne entre les deux avec `toggle`. Consultez [Une colonne ou deux](/guide/work/diff/#views). |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | Change le mode de la barre latérale en disposition normale dans toutes les fenêtres de dépôt (`fixed`, `floating` ou `toggle`), ou affiche, masque ou bascule la barre latérale de la fenêtre actuelle (`show`, `hide` ou `toggle-visibility`). Consultez [Présentation de la barre latérale](/guide/repositories/navigation/#sidebar-presentation). |

- Mettez chaque partie de `notify` et `dialog` entre guillemets. Pour afficher du contenu sans message, laissez le message vide, comme dans `spooky dialog "Terminé" "" "$log"`.
- Le script continue de s’exécuter pendant que Spooky traite la commande.
- Comme les variables ci-dessus, la commande n’est disponible que pour le script et les programmes qu’il lance. Dans un terminal, vous obtenez « command not found ».
- Les scripts dans d’autres langages peuvent aussi l’exécuter. En Python, par exemple : `subprocess.run(["spooky", "notify", "Terminé"])`.
- Si la commande est mal utilisée, elle indique comment l’utiliser et se termine avec le code 2.

Par exemple, ce script déploie, puis indique comment cela s’est passé :

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "Déployé" "$SPOOKY_BRANCH est en préproduction"
else
  spooky dialog "Échec du déploiement" "make deploy s’est arrêté sur une erreur." "$(cat deploy.log)"
fi
```

::screenshot[La zone de dialogue que le script ouvre quand le déploiement échoue, avec l’icône de Spooky. Le titre est Échec du déploiement et le message make deploy s’est arrêté sur une erreur. Détails affiche le journal du déploiement. Le seul bouton est Fermer.]{name="settings-toolbar-buttons-result" frame="dialog"}

Un seul bouton suffit aussi pour alterner entre les diffs sur deux colonnes avec barre latérale flottante masquée et les diffs sur une colonne avec barre latérale fixe visible :

```sh
if [ "$SPOOKY_DIFF_VIEW" = "side-by-side" ]; then
  spooky diff-view unified
  spooky sidebar fixed
  spooky sidebar show
else
  spooky diff-view side-by-side
  spooky sidebar floating
  spooky sidebar hide
fi
```

::screenshot[La zone de dialogue Modifier le bouton de barre d’outils pour Basculer la vue Diff. L’icône est une vue scindée. Le script vérifie SPOOKY_DIFF_VIEW et alterne entre la vue unifiée avec barre latérale fixe visible et la vue côte à côte avec barre latérale flottante masquée. Les boutons sont Annuler et Enregistrer.]{name="settings-toolbar-buttons-layout" frame="dialog"}

Pour simplement inverser la vue de diff et le mode de la barre latérale sans vérifier l’état actuel, deux lignes avec `toggle` suffisent :

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[Dépôts sur un serveur]
Là aussi, le script s’exécute sur ce Mac, dans votre dossier de départ. Pour exécuter des commandes sur le serveur, utilisez ssh avec les variables ci-dessus. Par exemple :

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## Outils de comparaison et de fusion {#diff-merge-tools}

Les outils se règlent sur la page :ui[settings.gitConfig].

| Réglage | Ce qu’il fait |
|---|---|
| :ui[externalTool.diffTool] | L’app qui compare les fichiers. :ui[externalTool.noneSelected] au départ. |
| :ui[externalTool.directoryDiff] | Quand vous comparez plusieurs fichiers, les ouvre sous forme de deux dossiers dans une seule fenêtre. Seul Kaleidoscope le permet. Les autres apps ouvrent un fichier à la fois. Activé au départ. |
| :ui[externalTool.mergeTool] | L’app qui résout les conflits. :ui[externalTool.noneSelected] au départ. |
| :ui[externalTool.keepBackups] | Garde le fichier tel qu’il était avant la fusion, à côté de lui, avec `.orig` à la fin. Désactivé au départ. |

Spooky fonctionne avec ces apps :

| App | Comparaison | Fusion |
|---|---|---|
| Araxis Merge | Oui | Oui |
| BBEdit | Oui | Non |
| Beyond Compare | Oui | Oui |
| DeltaWalker | Oui | Oui |
| FileMerge | Oui | Oui |
| Kaleidoscope | Oui | Oui |
| P4Merge | Oui | Oui |
| TextMate | Oui | Non |
| Visual Studio Code | Oui | Oui |

Les menus listent aussi les apps qui ne sont pas installées, mais vous ne pouvez pas les choisir. Si vous utilisez un outil avant d’en avoir choisi un, Spooky demande quelle app utiliser.

Pour les utiliser, consultez [Comparer dans une autre app](/guide/work/diff/#external) et [Fusionner dans une autre app](/guide/work/conflicts/#merge-tool).

## Éditeurs {#editors}

Spooky n’a pas de réglage d’éditeur à lui. Pour ouvrir un fichier dans une autre app, cliquez dessus avec le bouton droit dans la copie de travail et choisissez :ui[files.open] ou :ui[files.openWith]. Le sous-menu :ui[files.openWith] liste les apps qui peuvent ouvrir le fichier, l’app par défaut en premier. Le même sous-menu se trouve dans l’arborescence des fichiers d’un commit et dans l’assistant de conflits.

Dans un dépôt sur un serveur, Visual Studio Code, Visual Studio Code Insiders et Cursor ouvrent le fichier directement sur le serveur, si leur extension Remote SSH est installée. Les autres apps reçoivent une copie. Quand vous enregistrez, Spooky réécrit vos modifications sur le serveur. Consultez [Terminal et autres apps](/guide/server/local-location/#terminal).

## Terminal {#terminal}

:ui[settings.terminal], sur la page :ui[settings.general], choisit l’app utilisée par :ui[action.openTerminal]. Spooky fonctionne avec Terminal, iTerm, Warp, Ghostty, WezTerm, Otty et Rex. Le menu liste celles qui sont installées, ainsi que l’autre terminal que vous avez ajouté. Terminal est utilisé au départ.

::screenshot[Rex est sélectionné comme terminal dans la page Général des réglages de Spooky.]{name="settings-terminal" frame="closeup"}

Vous trouverez :ui[action.openTerminal] à ces endroits :

- Le menu :ui[menu.file]
- :ui[toolbar.terminal] dans la barre d’outils
- Le menu de la copie de travail dans la barre latérale
- Le menu d’un fichier ou d’un dossier dans la liste de fichiers de la copie de travail. Le terminal s’ouvre dans ce dossier, ou dans le dossier où se trouve le fichier.
- Les menus des dépôts dans la fenêtre Dépôts et ceux des clones récents
- Le menu d’un worktree dans la barre latérale
- Les [Actions rapides](/guide/repositories/navigation/#quick-actions)

Pour un dépôt local, le terminal s’ouvre dans le dossier sur ce Mac. Pour un dépôt sur un serveur, il ouvre une session avec SSH et se place dans le dossier sur le serveur. Consultez [Terminal et autres apps](/guide/server/local-location/#terminal).

Si vous choisissez [Rex](https://www.superlogical.com/rex), les dossiers sur votre Mac s’ouvrent dans un onglet de Rex. Pour un dépôt sur un serveur, Rex crée une session locale et se connecte par SSH avec l’alias d’hôte existant. L’ouverture de dépôts sur un serveur nécessite Rex 0.1.0-preview.28 ou une version ultérieure.

macOS demande l’autorisation d’automatisation la première fois que Spooky ouvre Terminal ou iTerm, ou ouvre un dépôt sur un serveur dans Rex. Si vous refusez, Spooky affiche :ui[error.terminal]. Pour l’autoriser plus tard, accédez à **menu Pomme › Réglages Système › Confidentialité et sécurité › Automatisation**, et activez l’app sous Spooky.

### Autres terminaux {#other-terminal}

Pour utiliser un terminal absent de la liste, choisissez :ui[settings.terminal.other] dans le menu. Choisissez :ui[customTerminal.choose] dans le menu :ui[customTerminal.application] pour sélectionner l’app, puis choisissez comment Spooky l’ouvre, d’une part pour les dépôts locaux, d’autre part pour les dépôts sur un serveur :

| Option | Ce qu’elle fait |
|---|---|
| :ui[customTerminal.method.openDirectory] | Passe le dossier à l’app, comme si vous le déposiez sur son icône. Uniquement pour les dépôts locaux. |
| :ui[customTerminal.method.runProgram] | Exécute un programme avec les arguments que vous saisissez. Quand vous sélectionnez l’app, le programme devient l’exécutable de l’app. |
| :ui[customTerminal.method.launchOnly] | Ouvre seulement l’app. |

Dans les arguments, `{directory}` devient le dossier sur ce Mac, et `{command}` la commande SSH qui ouvre une session sur le serveur et se place dans le dossier. Chacun est transmis comme un argument entier, même avec des espaces ou des guillemets, il est donc inutile de les mettre entre guillemets. Les arguments sont séparés aux espaces. Pour garder des espaces dans un même argument, mettez-le entre guillemets simples ou doubles.

Par exemple, Alacritty fonctionne avec :ui[customTerminal.method.runProgram] des deux côtés :

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[La zone de dialogue Autre terminal configurée pour Alacritty. Les dépôts locaux et les dépôts sur des serveurs utilisent tous les deux Exécuter le programme. Le programme est l’exécutable dans Alacritty.app, et les arguments sont `--working-directory {directory}` et `-e /bin/sh -c {command}`. Les boutons sont Annuler et Enregistrer.]{name="settings-terminal-other" frame="dialog"}

Avec :ui[customTerminal.method.launchOnly], :ui[action.openTerminal] affiche d’abord le chemin du dossier, ou la commande SSH pour un dépôt sur un serveur, avec un bouton pour la copier. Ouvrez le terminal à partir de là, puis collez-la.

Spooky garde un seul autre terminal. Pour le modifier, choisissez de nouveau :ui[settings.terminal.other].

## Finder {#finder}

- **Afficher un dossier** : :ui[action.revealFinder] affiche le dossier du dépôt ou un fichier dans le Finder. Pour un dépôt sur un serveur, il faut un emplacement sur ce Mac. Consultez [Afficher dans le Finder](/guide/server/local-location/#show-in-finder).
- **Ajouter des dépôts** : faites glisser des dossiers de dépôt du Finder vers la fenêtre Dépôts. Consultez [Ajouter des dépôts](/guide/repositories/manager/#add).
- **Le Dock** : déposez un dossier sur l’icône de Spooky pour ouvrir le dépôt dont il fait partie. Cliquez sur l’icône avec le bouton droit pour choisir un dépôt récent, dépôts sur un serveur compris. Consultez [Dépôts récents et Dock](/guide/repositories/navigation/#recent).
- **Thèmes** : ouvrez un fichier `.spookytheme` dans le Finder pour ajouter le thème. Consultez [Partager des thèmes](/guide/settings/appearance/#share-themes).

## Voir aussi

- [Général, mises à jour et environnement](/guide/settings/general/)
- [Profils utilisateur et configuration Git](/guide/settings/identity/)
- [Emplacement sur ce Mac](/guide/server/local-location/)
- [Préparer SSH](/guide/server/prepare-ssh/)
