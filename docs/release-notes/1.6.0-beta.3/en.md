### New

- Added **Other Terminal…** to the terminal menu in **General** settings, so you can use a terminal app outside the built-in list with **Open in Terminal**. Choose how Spooky opens it for local and server repositories separately; **Run Program** supports argument templates with quotes, and **Open App Only** shows the path or SSH command to copy first.
- Toolbar search in **Branches Review** now defaults to **Branch Name** to fuzzy-filter local and origin remote branches. With a single branch selected, you can still switch to searching its commits or **Changeset** from the search menu.

### Improved

- When creating a pull request or merge request from a branch with a single unique commit over the target branch, Spooky prefills the title and description from that commit while keeping any edits you make.
- When merging a pull request or merge request, **Delete Branch after Merge** is now preselected based on the repository’s default setting as well as whether the source branch can be deleted (checking the default branch, branch protection, and your permissions).
- Reduced memory usage when loading large commit histories, and improved speed when loading many branches and references, browsing local folders, scanning local repositories, working with submodules and Git LFS diffs, rewriting history and undoing operations, and loading pull or merge request lists and CI/CD check logs.
- Local folder browsing and repository scanning, revision export, commit and tag signature verification, and interactive rebase now run through bundled native implementations instead of relying on system Perl, tar, or find.

### Fixed

- Fixed the left-hand commit info card in full-page commit details stretching too tall for short commit messages, while keeping long bodies scrollable up to the height limit.
- Fixed an exception that could occur in the toolbar separator when resizing a repository window across the regular and narrow layouts.
- Fixed the sidebar collapsing unexpectedly and overwriting the shared split-view width after returning to **Repositories** from the missing-repository screen or leaving a repository view.
