---
title: "Git and SVN"
description: "Clone an SVN repository on your Mac, fetch revisions, update your branch, and publish Git commits to SVN."
---

Spooky uses `git svn` to keep a local Git repository in sync with an SVN repository. You can clone from SVN or open an existing `git svn` working copy through the [Repositories window](/guide/repositories/manager/).

## Before you start {#requirements}

Run `git svn --version` with the Git binary selected in :ui[app.name > settings.title > settings.gitConfig]. If it fails, install `git-svn` and the Subversion Perl bindings, or choose a Git binary that already has them. For servers that require authentication or certificate trust, set that up first with the SVN client on your Mac.

## Clone an SVN repository {#clone}

In the Repositories window, choose :ui[svn.clone] from the add menu. Enter the SVN URL and an empty destination folder on your Mac. The folder can be new.

::screenshot[The SVN clone dialog with the repository URL, a destination folder on this Mac, and the standard layout selected.]{name="svn-clone" frame="dialog"}

Choose a :ui[svn.layout] and click :ui[clone.submit]. Progress shows in the repository list, and you can cancel or retry from :ui[toolbar.clone].

- :ui[svn.layout.single] — Give the URL of the exact SVN path you want to track, such as the project’s `trunk`.
- :ui[svn.layout.standard] — Give the project URL above `trunk`, `branches`, and `tags`.
- :ui[svn.layout.custom] — Give the project URL and fill in :ui[svn.trunk]. Fill in :ui[svn.branches] and :ui[svn.tags] if your project uses them.

## Fetch and update {#sync}

In the repository sidebar, open the menu for a remote under :ui[svn.remotes]. Expand the remote to browse its tracked refs. Ordinary Git remotes are listed separately under :ui[svn.gitRemotes].

- :ui[svn.fetch] — Downloads revisions and updates the SVN tracking refs. Your current branch stays where it is.
- :ui[svn.update] — Fetches revisions and rebases the current branch on top of SVN. Commit or stash local changes first. If the rebase stops for conflicts, use the [conflict view](/guide/work/conflicts/) to continue or abort.

## Publish commits {#publish}

With a clean working copy and a linear series of non-empty commits, choose :ui[svn.publish]. Check the destination URL and commit count before confirming. Publishing can change the hashes of your local Git commits.

::screenshot[The SVN publication confirmation shows the trunk URL and asks whether to publish two commits.]{name="svn-publish" frame="dialog"}

If publication is interrupted and the menu shows :ui[svn.verify], use it before publishing again. Check :ui[activity.title] for the confirmed SVN revisions and how many commits remain. If the local branch still includes changes already published, update it from SVN and verify again.
