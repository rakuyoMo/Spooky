### New

- Added **New GPG Key…** to the signing key menu in **Git Config**, **User Profiles**, and repository **Settings** (staying accessible even when no keys exist yet, with a tooltip if GnuPG is missing or outdated). The dialog pre-fills your name and email, supports an optional passphrase, and lets you choose the algorithm (**RSA 4096** or **Ed25519**) and expiration (**Never**, **1 Year**, or **2 Years**). For server repositories, Spooky creates the key on this Mac, imports it to the server, configures trust, and applies it to the repository, letting you retry from the failed step if an intermediate step fails.

### Improved

- The repository window sidebar now displays **Archived Branches**, **Submodules**, and **Worktrees** only when they have content, keeping the sidebar cleaner when those sections are unused.
- Multi-file changeset lists in **History**, **Compare Revisions**, and **Stashes** now preserve your scroll position without jumping when diffs above the viewport expand, collapse, or finish loading, remember row heights as you scroll, and prioritize loading visible and nearby diffs (along with manually expanded or retried files) so off-screen files do not block what is on screen.
- Added session-level caching for read-only text and image diffs together with faster Git object-based syntax highlighting, making revisiting diffs in **History**, **Compare Revisions**, **Stashes**, and file history noticeably faster and smoother.
