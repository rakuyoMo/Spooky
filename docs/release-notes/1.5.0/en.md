### New

- Compare text in the **Side by Side** diff view. The old and new versions scroll together, with bands connecting related changes and highlights marking changed words. Click a folded row to reveal unchanged lines. Switch between **Unified** and **Side by Side** from **View** › **Diff View**.
- Preview the old and new versions of images tracked by Git LFS in the working copy and commit history. Spooky indicates when an image hasn’t been downloaded.
- In the regular repository layout, the sidebar can be **Fixed** or **Floating**. The floating sidebar opens over the main content and preserves its width. Use the toolbar or the **View** menu to show or hide it.
- Custom toolbar scripts can switch diff views, change the sidebar mode, and show or hide the sidebar. Scripts can also read the current view, mode, and visibility.
- Edit the title of your own pull request or merge request directly from the conversation header.
- Choose Rex in **General** settings to open local or server repositories through **Open in Terminal**. Opening server repositories requires Rex 0.1.0-preview.28 or later.

### Improved

- In a side-by-side diff, use the icons beside the line numbers to stage, unstage, or discard a change or its selected lines.
- Customize the **Changed** color for side-by-side diffs in **Themes**.
- In **Branches Review**, expand or collapse all file diffs at once in the **Changeset**.
- The repository manager has separate drop areas for folders and clone URLs. Creating or finding a local repository is also available from the same screen.
- The download is smaller. Debug symbols are available separately on GitHub Releases for diagnosing crashes.

### Fixed

- Lines selected with Shift-click stay selected when you drag immediately afterward in a diff.
- A Git command closing its input early no longer causes Spooky to quit.
- If an SSHFS mount fails, its error message is captured in full.
