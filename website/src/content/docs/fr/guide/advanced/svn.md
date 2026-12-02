---
title: "Git et SVN"
description: "Clonez un dépôt SVN sur votre Mac, récupérez des révisions, mettez votre branche à jour et publiez vos commits Git dans SVN."
---

Spooky utilise `git svn` pour synchroniser un dépôt Git local avec un dépôt SVN. Vous pouvez cloner un dépôt SVN ou ouvrir une copie de travail `git svn` existante depuis la [fenêtre des dépôts](/guide/repositories/manager/).

## Avant de commencer {#requirements}

Exécutez `git svn --version` avec le programme Git sélectionné dans :ui[app.name > settings.title > settings.gitConfig]. Si la commande échoue, installez `git-svn` et les liaisons Perl de Subversion, ou sélectionnez un programme Git qui les inclut déjà. Si le serveur exige une authentification ou un certificat de confiance, configurez-les d’abord dans le client SVN de votre Mac.

## Cloner un dépôt SVN {#clone}

Dans la fenêtre des dépôts, choisissez :ui[svn.clone] dans le menu d’ajout. Saisissez l’URL SVN et un dossier de destination vide sur votre Mac. Le dossier peut être nouveau.

::screenshot[Dialogue de clonage SVN avec l’URL du dépôt, le dossier de destination sur ce Mac et la disposition standard sélectionnée.]{name="svn-clone" frame="dialog"}

Choisissez une :ui[svn.layout], puis cliquez sur :ui[clone.submit]. La progression s’affiche dans la liste des dépôts. Vous pouvez annuler ou réessayer depuis :ui[toolbar.clone].

- :ui[svn.layout.single] — Saisissez l’URL exacte du chemin SVN à suivre, par exemple le `trunk` du projet.
- :ui[svn.layout.standard] — Saisissez l’URL du projet qui contient `trunk`, `branches` et `tags`.
- :ui[svn.layout.custom] — Saisissez l’URL du projet et renseignez :ui[svn.trunk]. Renseignez :ui[svn.branches] et :ui[svn.tags] si votre projet les utilise.

## Récupérer les révisions et mettre à jour {#sync}

Dans la barre latérale du dépôt, ouvrez le menu d’un dépôt distant sous :ui[svn.remotes]. Dépliez le dépôt distant pour voir ses références de suivi. Les dépôts distants Git sont listés séparément sous :ui[svn.gitRemotes].

- :ui[svn.fetch] — Télécharge les révisions et actualise les références de suivi SVN. La branche courante reste au même point.
- :ui[svn.update] — Récupère les révisions, puis rebase la branche courante sur SVN. Commitez ou remisez d’abord les changements locaux. Si des conflits interrompent le rebase, utilisez la [vue des conflits](/guide/work/conflicts/) pour le poursuivre ou l’abandonner.

## Publier des commits {#publish}

Avec une copie de travail propre et une suite linéaire de commits non vides, choisissez :ui[svn.publish]. Vérifiez l’URL de destination et le nombre de commits avant de confirmer. La publication peut modifier les identifiants de vos commits Git locaux.

::screenshot[La confirmation de publication dans SVN indique l’URL de trunk et demande si deux commits doivent être publiés.]{name="svn-publish" frame="dialog"}

Si la publication s’interrompt et que le menu affiche :ui[svn.verify], utilisez cette commande avant de republier. Dans :ui[activity.title], consultez les révisions SVN confirmées et le nombre de commits restants. Si la branche locale contient encore des changements déjà publiés, mettez-la à jour depuis SVN, puis vérifiez à nouveau.
