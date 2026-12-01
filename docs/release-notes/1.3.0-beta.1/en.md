### New

- Spooky now runs on macOS 15 and later. If your Mac’s Git is older than 2.41, install a newer version to open repositories
- Add custom toolbar buttons in Settings › **Integration**. Pick a system symbol and write a script, then place the button through **View › Customize Toolbar…**. The script runs on your Mac and receives repository details through environment variables
- Toolbar button scripts can use **spooky notify** to send a system notification and **spooky dialog** to show a dialog in the repository window

### Improved

- When adding a server repository, choose a host alias from your SSH configuration, enter one manually, or open **Manage SSH Hosts…** from the same menu
- Spooky fetches remotes when you open or switch to a repository view, even if scheduled fetching is off. To turn this off, go to Settings › **General** and clear **Fetch remotes when entering a repository**

### Fixed

- The clone dialog handles long paths and host aliases, and **Clone To** keeps showing the selected machine as you edit the URL or folder. The folder picker and destination menu also respond when you open the dialog from the repository manager’s drop area
- Long usernames or self-hosted server domains stay within the account menus in **Associate Remote** and in narrow pull request or merge request lists
