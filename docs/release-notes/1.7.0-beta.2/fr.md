### Nouveautés

- Ajout des actions **Ouvrir dans le navigateur** et **Copier l’URL** pour les pull requests et merge requests, accessibles via des boutons à côté du numéro dans l’en-tête détaillé ainsi que dans les menus contextuels de la liste et de l’en-tête de **Conversation**.

### Améliorations

- La chronologie de **Conversation** des pull requests et merge requests affiche désormais des horodatages absolus avec les secondes pour les descriptions, commentaires, commentaires de revue, événements d’activité et commits. Les en-têtes de groupes de commits affichent toujours leur date calendaire, les lignes d’événements reprennent le fond et le séparateur des groupes de commits, et les changements d’étiquettes s’enchaînent sur une seule ligne pour une meilleure lisibilité.
- Réduction des redessins d’interface et des recalculs de coloration inutiles lors de la saisie du sujet et du corps d’un commit ou de la fusion des actualisations en arrière-plan, pour une frappe plus fluide.
- Les opérations de commit, d’amendement et de poursuite d’un rebase, cherry-pick ou revert en cours vérifient désormais entre la confirmation et l’exécution que HEAD, l’opération en cours et le contenu indexé n’ont pas changé ; en cas de divergence, l’opération est interrompue et l’état actualisé afin d’éviter tout commit involontaire.

### Corrections

- Correction de l’écrasement du texte en cours de composition IME par les redessins d’interface ou les actualisations en arrière-plan dans les champs de sujet et de corps de commit, les commentaires de pull requests et merge requests, les scripts de boutons personnalisés de barre d’outils et les sélecteurs de révision.
- Correction dans les discussions de pull requests et merge requests des retours à la ligne prématurés dans les listes et notes de bas de page Markdown, des en-têtes de tableau étirés ou de la dernière ligne tronquée, des anomalies de chargement et de réutilisation d’images, de la troncature des horodatages de revue dans les fenêtres étroites ainsi que du décalage de date des commits autour de minuit.
- Correction des blocs dépliables dans les discussions de pull requests et merge requests qui conservaient un état d’ouverture erroné lors de la réutilisation de lignes au défilement ou d’un changement de requête, et dont la hauteur de ligne ne se mettait pas à jour lors du dépliage ou du repliage.
- Correction de la migration d’alias dans **Hôtes SSH** et de son nettoyage après annulation afin d’éviter la suppression prématurée d’anciens identifiants ou la persistance de copies lors de conflits ou d’achèvements partiels, avec des indications plus claires sur la suite à donner ; correction également des conflits d’association de dépôts distants dans les dépôts multi-distants qui affectaient d’autres dépôts distants ou étaient ignorés silencieusement lors des enregistrements en arrière-plan et avant la fermeture de l’app.
