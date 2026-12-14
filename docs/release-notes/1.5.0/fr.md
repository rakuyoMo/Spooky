### Nouveautés

- La vue **Séparée** affiche l’ancienne et la nouvelle version du texte avec un défilement synchronisé. Des bandes relient les modifications correspondantes et les mots modifiés sont mis en évidence. Cliquez sur une ligne repliée pour afficher les lignes inchangées. Le menu **Présentation** › **Vue du diff** permet de passer d’**Unifiée** à **Séparée**.
- Prévisualisez les deux versions d’une image suivie par Git LFS dans la copie de travail et l’historique des commits. Spooky indique si une image n’a pas encore été téléchargée.
- En disposition normale, la barre latérale peut être **Fixe** ou **Flottante**. La barre flottante s’ouvre au-dessus du contenu principal, qui conserve sa largeur. Affichez ou masquez la barre latérale depuis la barre d’outils ou le menu **Présentation**.
- Les scripts des boutons personnalisés peuvent changer la vue du diff ou le mode de la barre latérale, afficher ou masquer celle-ci et lire l’état de chacun de ces réglages.
- Modifiez le titre de vos pull requests ou merge requests directement depuis l’en-tête de la conversation.
- Choisissez Rex dans les réglages **Général** pour ouvrir des dépôts locaux ou sur un serveur avec **Ouvrir dans le terminal**. L’ouverture d’un dépôt sur un serveur nécessite Rex 0.1.0-preview.28 ou une version ultérieure.

### Améliorations

- Dans la vue séparée, les icônes près des numéros de ligne permettent d’indexer, de désindexer ou d’abandonner un groupe de modifications ou les lignes sélectionnées.
- Personnalisez la couleur **Modifications** de la vue séparée dans **Thèmes**.
- Dans **Modifications**, sous **Revue des branches**, développez ou repliez d’un seul coup les diffs de tous les fichiers.
- Le gestionnaire de dépôts propose des zones de dépôt distinctes pour les dossiers et les URL de clonage. Vous pouvez aussi y créer ou rechercher un dépôt local.
- Le téléchargement est plus léger. Les symboles de débogage pour analyser les plantages sont disponibles séparément sur GitHub Releases.

### Corrections

- Après un clic avec la touche Maj enfoncée, les lignes du diff restent sélectionnées si vous faites glisser le pointeur immédiatement après.
- Spooky ne se ferme plus inopinément lorsqu’une commande Git ferme son entrée prématurément.
- En cas d’échec du montage SSHFS, le message d’erreur est récupéré en entier.
