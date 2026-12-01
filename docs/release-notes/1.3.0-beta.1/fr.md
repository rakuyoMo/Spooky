### Nouveautés

- Spooky fonctionne désormais sur macOS 15 et les versions ultérieures. Si la version de Git sur votre Mac est antérieure à 2.41, installez une version plus récente pour ouvrir des dépôts
- Ajoutez des boutons personnalisés dans **Intégration**, dans les réglages. Choisissez un symbole système et écrivez un script, puis placez le bouton via **Présentation › Personnaliser la barre d’outils…**. Le script s’exécute sur votre Mac et reçoit les informations sur le dépôt par des variables d’environnement
- Les scripts des boutons peuvent envoyer une notification système avec **spooky notify** et afficher une boîte de dialogue dans la fenêtre du dépôt avec **spooky dialog**

### Améliorations

- Lorsque vous ajoutez un dépôt sur un serveur, vous pouvez choisir un alias d’hôte dans votre configuration SSH, le saisir à la main ou ouvrir **Gérer les hôtes SSH…** depuis le même menu
- Spooky récupère automatiquement les dépôts distants à l’ouverture d’une vue de dépôt ou en passant à une autre, même si la récupération périodique est désactivée. Cette option se désactive dans **Général**, dans les réglages, en décochant **Récupérer les dépôts distants à chaque ouverture de la vue du dépôt**

### Corrections

- Les chemins et alias d’hôte longs tiennent dans la boîte de dialogue de clonage. **Cloner dans** continue d’afficher la machine choisie quand vous modifiez l’URL ou le dossier. La sélection du dossier et de la destination fonctionne aussi quand vous ouvrez la boîte de dialogue depuis la zone de dépôt du gestionnaire de dépôts
- Les noms de compte longs et les domaines de serveurs auto-hébergés restent dans les limites du menu de comptes dans **Associer le dépôt distant** et dans les listes étroites de pull requests ou de merge requests
