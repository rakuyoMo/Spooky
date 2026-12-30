### Nouveautés

- Spooky prend désormais en charge nativement les Mac à processeur Intel (x86_64) en plus des Mac à puce Apple (arm64). Chaque version propose des paquets mono-architecture distincts pour arm64 et x86_64, et les mises à jour automatiques suivent automatiquement le flux correspondant à l’architecture de votre Mac.
- La barre latérale des fenêtres de dépôt détecte désormais automatiquement les dépôts Git imbriqués dans l’arbre de travail actuel (pour les dépôts locaux comme distants, en excluant les sous-modules enregistrés et les worktrees) et les regroupe sous **Dépôts imbriqués** avec prise en charge du filtrage. Un clic affiche les informations en lecture seule (nom, chemin, révision actuelle et branche), un double-clic ouvre le dépôt dans la fenêtre actuelle, et le menu contextuel permet de l’ouvrir dans la fenêtre actuelle, un nouvel onglet ou une nouvelle fenêtre, ainsi que d’utiliser **Afficher le dépôt imbriqué dans le Finder**, **Copier le chemin** et **Ouvrir dans le terminal**.

### Corrections

- Correction d’un plantage ou d’un blocage de requête d’écriture pouvant survenir lors de la déconnexion, de l’annulation ou de la fermeture d’une connexion SSH distante lorsqu’un flux de sortie en arrière-plan reste ouvert au-delà du délai d’attente de fermeture.
