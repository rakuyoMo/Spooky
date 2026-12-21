### Nouveautés

- Ajout d’**Autre terminal…** au menu du terminal dans les réglages **Général** pour utiliser une app de terminal hors de la liste intégrée avec **Ouvrir dans le terminal**. Vous pouvez choisir séparément comment l’ouvrir pour les dépôts locaux et les dépôts sur serveur ; **Exécuter le programme** prend en charge les modèles d’arguments entre guillemets et **Ouvrir l’app seulement** affiche d’abord le chemin ou la commande SSH à copier.
- La **Revue des branches** affiche désormais à la fois les branches locales et les branches distantes d’origin. Vous pouvez choisir la base de comparaison dans l’un ou l’autre groupe et examiner directement les branches distantes.
- La recherche de la barre d’outils dans la **Revue des branches** utilise désormais **Nom de la branche** par défaut pour filtrer par recherche floue les branches locales et les branches distantes d’origin. Lorsqu’une seule branche est sélectionnée, le menu de recherche permet toujours de passer aux commits ou aux **Modifications**.
- Dans les comparaisons de branches, de pull requests et de merge requests, vous pouvez rechercher des commits et filtrer les **Modifications** par nom de fichier ou par chemin. Les suggestions de recherche portent sur la comparaison en cours.

### Améliorations

- Les dépôts de serveur exécutent désormais les commandes Git en parallèle, transfèrent les fichiers volumineux en flux continu, annulent les opérations et gèrent les demandes de mot de passe, de phrase secrète et de signature sur une seule session SSH. Il n’est plus nécessaire d’activer SFTP sur le serveur, d’autoriser le transfert de sockets Unix ni de régler MaxSessions sur 10 ou plus.
- Lors de la création d’une pull request ou d’une merge request, si la branche source ne compte qu’un seul commit propre par rapport à la branche cible, Spooky préremplit le titre et la description avec ce commit tout en conservant vos modifications manuelles.
- Lors de la fusion d’une pull request ou d’une merge request, l’option **Supprimer la branche après la fusion** est présélectionnée selon le réglage par défaut du dépôt et la possibilité de supprimer la branche source (branche par défaut, protection de branche et autorisations du compte).
- Les détails d’un commit en pleine page affichent désormais le message complet, corps compris, et la recherche dans la barre d’outils permet de filtrer les **Modifications**.
- L’ouverture des dépôts locaux, la lecture de l’état de **Copie de travail**, le chargement des diffs volumineux, la mise en évidence des mots modifiés, le chargement paginé de l’historique ainsi que l’indexation, la désindexation et l’abandon ligne par ligne sont plus rapides, avec une consommation mémoire réduite pour les diffs volumineux et les grands historiques.
- Le chargement d’un grand nombre de branches et de références, la navigation dans les dossiers locaux, la recherche de dépôts locaux, le traitement des sous-modules et des diffs Git LFS, la réécriture d’historique et l’annulation, ainsi que le chargement des listes de pull requests ou merge requests et des journaux CI/CD sont plus rapides.
- Les demandes locales de mot de passe, de phrase secrète de clé, de signature de commit et d’éditeur, ainsi que la navigation dans les dossiers locaux, la recherche de dépôts, l’exportation de révisions, la vérification des signatures de commits et d’étiquettes et le rebasage interactif reposent désormais sur des implémentations natives intégrées plutôt que sur Perl, tar ou find du système. L’annulation d’une commande Git locale met aussi fin à ses processus enfants.

### Corrections

- Correction d’une exception pouvant survenir dans le séparateur de la barre d’outils lors du redimensionnement d’une fenêtre de dépôt entre les dispositions normale et étroite.
- Correction d’un problème qui repliait la barre latérale de façon inattendue et écrasait la largeur partagée des volets après un retour vers **Dépôts** depuis l’écran de dépôt introuvable ou en quittant la vue d’un dépôt.
- Correction d’un séparateur résiduel dans la barre d’outils après l’affichage ou le masquage de la barre latérale fixe, et du déplacement involontaire du focus clavier vers le champ de recherche lors du repli de la barre latérale fixe.
- Correction d’un décalage horizontal de l’en-tête (icône et titre) lors du premier affichage d’une boîte de dialogue.
- Correction de saccades ou d’artefacts visuels lors de la fermeture d’un menu déroulant qui ouvre un sélecteur de fichiers, une boîte de dialogue ou la fenêtre des réglages.
- Correction d’un problème empêchant de sélectionner et de gérer indépendamment plusieurs entrées de **Remisages** partageant le même hash de commit.
- Correction de résultats mis en cache pouvant rester obsolètes pour l’historique, les statistiques de modifications et les diffs après une modification de .gitattributes, de la configuration Git ou des limites d’un clone superficiel au cours de la même session.
