### Nouveautés

- Spooky fonctionne désormais sur macOS 15 et les versions ultérieures. Si la version de Git sur votre Mac est antérieure à 2.41, installez une version plus récente pour ouvrir des dépôts
- Ajoutez des boutons personnalisés dans **Intégration**, dans les réglages. Choisissez un symbole système et écrivez un script, puis placez le bouton via **Présentation › Personnaliser la barre d’outils…**. Le script s’exécute sur votre Mac et reçoit les informations sur le dépôt par des variables d’environnement
- Les scripts des boutons peuvent envoyer une notification système avec **spooky notify** et afficher une boîte de dialogue dans la fenêtre du dépôt avec **spooky dialog**

### Améliorations

- Lorsque vous ajoutez un dépôt sur un serveur, vous pouvez choisir un alias d’hôte dans votre configuration SSH, le saisir à la main ou ouvrir **Gérer les hôtes SSH…** depuis le même menu
- Spooky récupère automatiquement les dépôts distants à l’ouverture d’une vue de dépôt ou en passant à une autre, même si la récupération périodique est désactivée. Cette option se désactive dans **Général**, dans les réglages, en décochant **Récupérer les dépôts distants à chaque ouverture de la vue du dépôt**. La désactivation annule aussi toute récupération en attente de l’ouverture du dépôt

### Corrections

- Les chemins et alias d’hôte longs tiennent dans la boîte de dialogue de clonage. **Cloner dans** continue d’afficher la machine choisie quand vous modifiez l’URL ou le dossier. La sélection du dossier et de la destination fonctionne aussi quand vous ouvrez la boîte de dialogue depuis la zone de dépôt du gestionnaire de dépôts
- Les noms de compte longs et les domaines de serveurs auto-hébergés restent dans les limites du menu de comptes dans **Associer le dépôt distant** et dans les listes étroites de pull requests ou de merge requests
- L’apparence native Liquid Glass est de retour sur macOS 26 et les versions ultérieures
- Sur macOS 27, un clic sur une branche dans la barre latérale du dépôt la met de nouveau en surbrillance et ouvre son historique
- Sur macOS 15, les icônes de la barre d’outils du dépôt et du panneau **Personnaliser la barre d’outils…** ont désormais une taille uniforme
- Les jetons d’accès des comptes GitHub autorisés dans un navigateur sont désormais renouvelés automatiquement avant leur expiration, ce qui réduit la fréquence des reconnexions. Lorsque vous vous reconnectez ou retirez un compte, le résultat d’un renouvellement en cours est ignoré
- Renommer un alias d’hôte SSH d’une seule lettre conserve le point de montage, le mode d’affichage de la copie de travail et l’état de la barre latérale des dépôts concernés
- La fermeture d’une fenêtre de dépôt libère désormais les ressources du dépôt utilisées par cette fenêtre

