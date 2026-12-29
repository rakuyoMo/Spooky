### New

- The **Conversation** timeline for pull requests and merge requests now shows activity events for labels, milestones, assignees, review requests, titles, target branches, and state changes.
- Pull requests and merge requests now support viewing and acting on code review comments: the **Conversation** timeline displays review cards with code snippets, line numbers, and outdated or resolved status, letting you reply, edit, and delete directly; files and diff chunks with review comments in **Changeset** show comment counts and display threads inline.
- Pull request and merge request lists and detail headers now indicate merge conflict status; when creating a request, choosing source and target branches checks for merge conflicts and lists conflicting files, while also detecting existing open requests for the same branches to prevent duplicates.
- Added **Open in Browser** and **Copy URL** actions for pull requests and merge requests, available as buttons next to the number in the detail header as well as in context menus on the list and the **Conversation** header.
- Added **Mount on This Mac** when cloning a repository to a server, automatically mounting the folder after the clone finishes.

### Improved

- Upgraded Markdown rendering for pull request and merge request descriptions and comments, adding support for task lists, collapsible sections, alerts, syntax-highlighted code blocks with one-click copy, tables, math formulas, tables of contents, emoji, footnotes, and images.
- The **Conversation** timeline for pull requests and merge requests now uses absolute timestamps with seconds across descriptions, comments, review comments, activity events, and commits, and commit group headers always display their calendar date.
- Removed the inner split-tracking divider from the repository window toolbar and aligned toolbar controls compactly to the right across all layouts. Dragging split dividers no longer affects toolbar layout, and the search field expands or collapses automatically based on available space. Saved default toolbar layouts upgrade automatically while custom layouts remain unchanged.
- Syntax highlighting now runs on a bundled native engine, substantially accelerating highlighting for large files and diffs as well as language detection speed and accuracy for extensionless files, while immediately cancelling superseded highlight tasks when switching files.
- Migrated app settings and user data (bookmarks, user profiles, hosting accounts, custom toolbar buttons, and more) to structured files under ~/Library/Application Support/Spooky/, with cross-instance locking, conflict detection, and safe merge behavior. Unsaved changes show a retry banner in **Repositories** and Settings and prompt for confirmation before quitting.
- If an old keychain token cannot be removed immediately when deleting a hosting account, you can retry cleanup from **Accounts & Identities** settings; if migrating related records after renaming an alias in **SSH Hosts** is interrupted or conflicts, Settings displays its status so you can retry or cancel.
- Commits, amends, and continuing in-progress rebase, cherry-pick, or revert operations now verify that HEAD, the active operation, and staged index contents have not changed across confirmation and queuing; if state drifts, the operation is aborted and the view refreshes to prevent accidental commits.
- Reduced redundant UI redraws and highlight recomputation while editing commit subjects and bodies or coalescing background refreshes for smoother typing responsiveness.
- Refined target machine selection in the clone and scan dialogs so switching to a server updates the dialog immediately, and stopped caching the last clone folder per server.
- Optimized compiled binaries and icon assets to noticeably reduce the app and update package size.

### Fixed

- Fixed the toolbar search field unexpectedly starting to edit when toggling the fixed sidebar, and fixed toolbar icons flickering when dragging dividers after switching from a fixed sidebar to a floating sidebar.
- Fixed uncommitted IME composition text being overwritten by UI redraws or background refreshes in commit subject and body editors, pull request and merge request comment editors, custom toolbar button scripts, and revision combo boxes.
- Fixed browsing remote folders while cloning to a server occasionally failing when the connection was still initializing or had closed while idle, and fixed the **Repositories** detail view prematurely reading repository summary before a new clone finished.
- Fixed commit group headers in pull request and merge request **Conversation** timelines shifting onto the wrong day for commits made near midnight.
- Fixed concurrency races during hosting account OAuth token renewal that could recreate tokens for deleted accounts or overwrite newly signed-in tokens with stale responses.
- Fixed external merge tool file opening, write-back, and staging potentially resolving the wrong path when filenames contain backslashes.
