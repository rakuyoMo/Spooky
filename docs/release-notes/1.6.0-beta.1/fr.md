### Améliorations

- Les dépôts de serveur exécutent désormais les commandes Git en parallèle, transfèrent les fichiers volumineux en flux continu, annulent les opérations et gèrent les demandes de mot de passe, de phrase secrète et de signature sur une seule session SSH. Il n’est plus nécessaire d’activer SFTP sur le serveur, d’autoriser le transfert de sockets Unix ni de régler MaxSessions sur 10 ou plus.
- La lecture de l’état de **Copie de travail**, le chargement des diffs volumineux, la mise en évidence des mots modifiés ainsi que l’indexation, la désindexation et l’abandon des lignes sélectionnées sont plus rapides et consomment moins de mémoire.
- Dans les dépôts locaux, les demandes de Git pour les mots de passe, les phrases secrètes de clé, la signature des commits et les éditeurs passent désormais par un utilitaire natif intégré plutôt que par le Perl du système. L’annulation d’une commande Git locale met aussi fin à ses processus enfants.
