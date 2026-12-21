### New

- Added **Other Terminal…** to the terminal menu in **General** settings, so you can configure a terminal app outside the built-in list for **Open in Terminal**. Choose how Spooky opens it for local and server repositories separately; **Run Program** supports argument templates with quotes, and **Open App Only** shows the path or SSH command to copy first.
- **Branches Review** now lists both local and origin remote branches. Pick a base from either group and review remote branches directly.
- Toolbar search in **Branches Review** adds **Branch Name** as the default scope to fuzzy-filter local and origin remote branches. With a single branch selected, you can still switch to searching its commits or **Changeset** from the search menu.
- Search commits and filter the **Changeset** by file name or path in branch, pull request, and merge request comparisons. Search suggestions come from the current comparison.

### Improved

- Server repositories now run Git commands in parallel, stream large files, cancel operations, and handle password, passphrase, and signing prompts over a single SSH session. Servers no longer need SFTP enabled, Unix socket forwarding allowed, or MaxSessions set to 10 or more.
- When creating a pull request or merge request from a branch with a single unique commit over the target branch, Spooky prefills the title and description from that commit while keeping any edits you make.
- When merging a pull request or merge request, **Delete Branch after Merge** is now preselected based on the repository’s default setting as well as whether the source branch can be deleted (checking the default branch, branch protection, and your permissions).
- Full-page commit details now show the entire commit message, including its body, and toolbar search can filter the **Changeset**.
- Faster local repository opening, **Working Copy** status reading, large diff loading, word-level change highlighting, history pagination, and line-level staging, unstaging, and discarding, with lower memory usage for large diffs and large commit histories.
- Faster loading of large sets of branches and references, local folder browsing, local repository scanning, submodule and Git LFS diff handling, history rewriting and undo, and pull or merge request lists and CI/CD check logs.
- Local password, key passphrase, commit signing, and editor prompts, along with local folder browsing, repository scanning, revision export, commit and tag signature verification, and interactive rebase, now run through bundled native implementations instead of relying on system Perl, tar, or find. Cancelling a local Git command also terminates its child processes.

### Fixed

- Fixed an exception that could occur in the toolbar separator when resizing a repository window across the regular and narrow layouts.
- Fixed the sidebar collapsing unexpectedly and overwriting the shared split-view width after returning to **Repositories** from the missing-repository screen or leaving a repository view.
- Fixed a residual toolbar divider after toggling the fixed sidebar in a repository window, and prevented collapsing the fixed sidebar from moving keyboard focus into the toolbar search field.
- Fixed dialog headers shifting horizontally when a dialog first appears.
- Fixed dropdown menus stuttering or leaving ghosting artifacts when choosing an item that opens a file panel, dialog, or settings window.
- Fixed selecting and managing multiple entries in **Stashes** that share the same commit hash independently.
- Fixed cached commit history, change statistics, and diffs continuing to return stale results after changes to .gitattributes, Git configuration, or shallow-clone boundaries within the same session.
