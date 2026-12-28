### New

- Added **Open in Browser** and **Copy URL** actions for pull requests and merge requests, available as buttons next to the number in the detail header as well as in context menus on the list and the **Conversation** header.

### Improved

- The **Conversation** timeline for pull requests and merge requests now uses absolute timestamps with seconds across descriptions, comments, review comments, activity events, and commits. Commit group headers always display their calendar date, event rows share the commit group background and divider style, and label changes flow inline on a single line for clearer visual hierarchy.
- Reduced redundant UI redraws and highlight recomputation while editing commit subjects and bodies or coalescing background refreshes for smoother typing responsiveness.
- Commits, amends, and continuing in-progress rebase, cherry-pick, or revert operations now verify that HEAD, the active operation, and staged index contents have not changed across confirmation and queuing; if state drifts, the operation is aborted and the view refreshes to prevent accidental commits.

### Fixed

- Fixed uncommitted IME composition text being overwritten by UI redraws or background refreshes in commit subject and body editors, pull request and merge request comment editors, custom toolbar button scripts, and revision combo boxes.
- Fixed Markdown list items and footnotes wrapping prematurely, table headers stretching or clipping the last row, image loading and cell reuse glitches, truncated review comment timestamps in narrow windows, and midnight commits shifting onto the wrong day in pull request and merge request conversations.
- Fixed collapsible sections in pull request and merge request conversations carrying stale expansion state across reused rows or switched requests, and failing to update row height when expanded or collapsed.
- Fixed **SSH Hosts** alias migration and cancellation cleanup potentially deleting old credentials prematurely or leaving leftover copies during conflicts or partial completion, with clearer follow-up guidance; also fixed remote association conflicts in multi-remote repositories affecting unrelated remotes or being silently discarded during background flushes and before quitting.
