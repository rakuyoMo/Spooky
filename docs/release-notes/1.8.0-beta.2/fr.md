### Nouveautés

- Ajout de **Nouvelle clé GPG…** dans le menu de clé de signature sous **Configuration Git**, **Profils utilisateur** et les **Réglages** du dépôt (accessible même lorsqu’aucune clé n’existe encore ; si GnuPG est absent ou obsolète, l’élément est désactivé avec une infobulle expliquant pourquoi). Le dialogue préremplit votre nom et votre adresse e-mail, prend en charge une phrase secrète facultative et permet de choisir l’algorithme (**RSA 4096** ou **Ed25519**) ainsi que la validité (**Jamais**, **1 an** ou **2 ans**). Pour les dépôts sur serveur, Spooky crée la clé sur ce Mac, l’importe sur le serveur, configure le niveau de confiance et l’applique au dépôt, tout en permettant de réessayer directement depuis l’étape en échec en cas d’erreur intermédiaire.

### Améliorations

- La barre latérale des fenêtres de dépôt n’affiche désormais **Branches archivées**, **Sous-modules** et **Worktrees** que lorsqu’ils contiennent des éléments, pour une barre latérale plus épurée.
- Les listes de modifications multi-fichiers dans **Historique**, **Comparer des révisions** et **Remisages** ancrent désormais la position de défilement sans saut lorsque des diffs au-dessus de la zone visible se déploient, se replient ou finissent de charger, mémorisent la hauteur des lignes au défilement et chargent en priorité les fichiers visibles et voisins (ainsi que ceux déployés ou relancés manuellement) afin que les fichiers hors écran ne bloquent plus l’affichage.
- Ajout d’un cache par session pour les diffs texte et image en lecture seule, associé à une coloration syntaxique plus rapide basée sur les objets Git, rendant la réouverture de diffs dans **Historique**, **Comparer des révisions**, **Remisages** et l’historique de fichiers nettement plus rapide et fluide.
