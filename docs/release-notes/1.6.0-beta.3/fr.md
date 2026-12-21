### Nouveautés

- Ajout d’**Autre terminal…** au menu du terminal dans les réglages **Général** pour utiliser une app de terminal hors de la liste intégrée avec **Ouvrir dans le terminal**. Vous pouvez choisir séparément comment l’ouvrir pour les dépôts locaux et les dépôts sur serveur ; **Exécuter le programme** prend en charge les modèles d’arguments entre guillemets et **Ouvrir l’app seulement** affiche d’abord le chemin ou la commande SSH à copier.
- La recherche de la barre d’outils dans la **Revue des branches** utilise désormais **Nom de la branche** par défaut pour filtrer par recherche floue les branches locales et les branches distantes d’origin. Lorsqu’une seule branche est sélectionnée, le menu de recherche permet toujours de passer aux commits ou aux **Modifications**.

### Améliorations

- Lors de la création d’une pull request ou d’une merge request, si la branche source ne compte qu’un seul commit propre par rapport à la branche cible, Spooky préremplit le titre et la description avec ce commit tout en conservant vos modifications manuelles.
- Lors de la fusion d’une pull request ou d’une merge request, l’option **Supprimer la branche après la fusion** est présélectionnée selon le réglage par défaut du dépôt et la possibilité de supprimer la branche source (branche par défaut, protection de branche et autorisations du compte).
- Réduction de la mémoire utilisée lors du chargement d’historiques volumineux, et accélération du chargement d’un grand nombre de branches et de références, de la navigation dans les dossiers locaux, de la recherche de dépôts locaux, du traitement des sous-modules et des diffs Git LFS, de la réécriture d’historique et de l’annulation, ainsi que du chargement des listes de pull requests ou merge requests et des journaux CI/CD.
- La navigation locale et la recherche de dépôts, l’exportation de révisions, la vérification des signatures de commits et d’étiquettes ainsi que le rebasage interactif reposent désormais sur des implémentations natives intégrées plutôt que sur Perl, tar ou find du système.

### Corrections

- Dans les détails d’un commit en pleine page, la carte d’informations à gauche ne s’étire plus trop en hauteur pour les messages courts, tout en conservant le défilement au-delà de la hauteur maximale pour les corps longs.
- Correction d’une exception pouvant survenir dans le séparateur de la barre d’outils lors du redimensionnement d’une fenêtre de dépôt entre les dispositions normale et étroite.
- Correction d’un problème qui repliait la barre latérale de façon inattendue et écrasait la largeur partagée des volets après un retour vers **Dépôts** depuis l’écran de dépôt introuvable ou en quittant la vue d’un dépôt.
