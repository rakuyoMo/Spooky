### New

- Spooky now runs on macOS 15 and later. If your Mac’s Git is older than 2.41, install a newer version to open repositories
- Add custom toolbar buttons in Settings › **Integration**. Pick a system symbol and write a script, then place the button through **View › Customize Toolbar…**. The script runs on your Mac and receives repository details through environment variables
- Toolbar button scripts can use **spooky notify** to send a system notification and **spooky dialog** to show a dialog in the repository window

### Improved

- When adding a server repository, choose a host alias from your SSH configuration, enter one manually, or open **Manage SSH Hosts…** from the same menu
- Spooky fetches remotes when you open or switch to a repository view, even if scheduled fetching is off. To turn this off, go to Settings › **General** and clear **Fetch remotes when entering a repository**. Turning it off also cancels any fetch waiting for the repository to finish opening

### Fixed

- The clone dialog handles long paths and host aliases, and **Clone To** keeps showing the selected machine as you edit the URL or folder. The folder picker and destination menu also respond when you open the dialog from the repository manager’s drop area
- Long usernames or self-hosted server domains stay within the account menus in **Associate Remote** and in narrow pull request or merge request lists
- Restored the native Liquid Glass appearance on macOS 26 and later
- On macOS 27, clicking a branch in the repository sidebar highlights it and opens its history again
- On macOS 15, icons in the repository toolbar and the **Customize Toolbar…** panel now use a consistent size
- Access tokens for GitHub accounts authorized through a browser now refresh automatically before they expire, reducing how often you need to sign in again. Signing in again or removing an account also discards any refresh already in progress
- Renaming a one-letter SSH host alias now keeps the mount location, working copy list mode, and sidebar state for its repositories
- Closing a repository window now releases the resources it was using

