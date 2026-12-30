### New

- Spooky now runs natively on Intel Macs (x86_64) in addition to Apple silicon Macs (arm64). Releases ship separate single-architecture packages for arm64 and x86_64, and automatic updates automatically follow the feed matching your Mac’s architecture.
- The repository window sidebar now automatically discovers nested Git repositories inside the current working tree (for both local and server repositories, excluding registered submodules and worktrees) and lists them under **Nested Repositories** with sidebar filtering support. Click an item to view read-only details (name, path, current revision, and branch), double-click to open it in the current window, or use the context menu to open it in the current window, a new tab, or a new window, as well as **Show Nested Repository in Finder**, **Copy Path**, and **Open in Terminal**.

### Fixed

- Fixed a crash or stalled write request that could occur when disconnecting, cancelling, or closing a remote SSH connection if a background output stream stayed open past the shutdown drain timeout.
