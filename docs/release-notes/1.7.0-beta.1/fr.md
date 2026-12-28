### Nouveautés

- La chronologie de **Conversation** des pull requests et merge requests affiche désormais les événements d’activité liés aux étiquettes, jalons, assignations, demandes de revue, titres, branches cibles et changements d’état.
- Les pull requests et merge requests prennent désormais en charge les commentaires de revue de code : dans **Conversation**, des cartes affichent l’extrait de code, les numéros de ligne ainsi que l’état obsolète ou résolu, avec réponse, modification et suppression directes ; dans **Modifications**, les fichiers et blocs de diff commentés indiquent le nombre de commentaires et affichent les fils en ligne.
- Les listes et en-têtes détaillés des pull requests et merge requests indiquent désormais la présence de conflits de fusion. Lors de la création d’une requête, le choix des branches source et cible vérifie automatiquement les conflits, liste les fichiers concernés et détecte toute requête déjà ouverte pour ces branches afin d’éviter les doublons.
- Ajout de l’option **Monter sur ce Mac** lors du clonage d’un dépôt sur un serveur afin de monter automatiquement le dossier une fois le clonage terminé.

### Améliorations

- Rendu Markdown enrichi pour les descriptions et commentaires des pull requests et merge requests : listes de tâches, blocs dépliables, alertes, blocs de code avec coloration syntaxique et copie en un clic, tableaux, formules mathématiques, table des matières, emoji, notes de bas de page et images.
- Suppression du séparateur interne dans la barre d’outils des fenêtres de dépôt et alignement compact des commandes à droite dans toutes les dispositions. Faire glisser les séparateurs de volets n’affecte plus la barre d’outils et le champ de recherche se déploie ou se replie automatiquement selon l’espace disponible. Les dispositions par défaut enregistrées sont mises à niveau automatiquement tout en conservant les personnalisations.
- La coloration syntaxique repose désormais sur un moteur natif intégré, accélérant nettement la coloration des fichiers et diffs volumineux ainsi que la vitesse et la précision de la détection de langage pour les fichiers sans extension, tout en annulant immédiatement les tâches obsolètes lors d’un changement de fichier.
- Les réglages et données utilisateur (signets, profils d’identité, comptes d’hébergement, boutons personnalisés de barre d’outils, etc.) sont migrés vers des fichiers structurés dans ~/Library/Application Support/Spooky/, avec verrouillage multi-instance, fusion sécurisée et signalement des conflits. Les modifications non enregistrées affichent une bannière permettant de réessayer dans **Dépôts** et les réglages, ainsi qu’une confirmation avant de quitter l’app.
- Si un ancien jeton du trousseau ne peut pas être supprimé immédiatement lors de la suppression d’un compte d’hébergement, vous pouvez relancer le nettoyage depuis **Comptes et identités** ; si la migration des données associées après le renommage d’un alias dans **Hôtes SSH** est interrompue ou entre en conflit, les réglages affichent son état pour réessayer ou annuler.
- Amélioration du choix de la machine cible dans les dialogues de clonage et d’analyse pour mettre à jour l’interface dès la première sélection d’un serveur, sans mettre en cache le dernier dossier cloné par serveur.
- Optimisation des binaires compilés et des ressources d’icônes réduisant nettement la taille de l’app et des paquets de mise à jour.

### Corrections

- Correction du passage involontaire en édition du champ de recherche lors du basculement de la barre latérale fixe, ainsi que du scintillement des icônes de la barre d’outils lors du déplacement d’un séparateur après le passage de la barre latérale fixe à flottante.
- Correction d’erreurs lors de la navigation dans les dossiers distants pendant un clonage sur serveur lorsque la connexion était encore en cours d’initialisation ou fermée après inactivité, ainsi que de la lecture prématurée du résumé dans **Dépôts** avant la fin d’un nouveau clonage.
- Correction de conflits de concurrence lors du renouvellement automatique des jetons OAuth des comptes d’hébergement afin d’éviter la réécriture d’identifiants de comptes supprimés ou l’écrasement de nouveaux jetons après une reconnexion.
- Correction de chemins pouvant être mal résolus lors de l’ouverture, de la réécriture et de l’indexation dans un outil de fusion externe pour les noms de fichiers contenant des barres obliques inverses.
