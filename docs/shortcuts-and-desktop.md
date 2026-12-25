# Keyboard Shortcuts, Desktop Integration & Migration

English · [简体中文](zh/shortcuts-and-desktop.md) · [Back to README](../README.md)

---

## Keyboard Shortcuts

| Action | macOS | Windows / Linux |
| :--- | :--- | :--- |
| Quick Connect | <kbd>⌘</kbd> + <kbd>K</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>K</kbd> |
| Command Palette | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> |
| New Local Terminal Tab | <kbd>⌘</kbd> + <kbd>T</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>T</kbd> |
| Close Active Tab / Pane | <kbd>⌘</kbd> + <kbd>W</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>W</kbd> |
| Split Pane Right | <kbd>⌘</kbd> + <kbd>D</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> |
| Split Pane Down | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> | <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> |
| Toggle Broadcast Input | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> |
| Toggle Remote Files (SFTP) | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> |
| Save Remote Editor File | <kbd>⌘</kbd> + <kbd>S</kbd> | <kbd>Ctrl</kbd> + <kbd>S</kbd> |
| Open Snippets Library | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> |
| Fill Vault Credential | <kbd>⌘</kbd> + <kbd>⌥</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>P</kbd> |
| Start / Stop Session Recording | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> |
| Lock / Unlock Vault | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> |
| Find in Terminal | <kbd>⌘</kbd> + <kbd>F</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>F</kbd> |
| Toggle Sidebar | <kbd>⌘</kbd> + <kbd>B</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>B</kbd> |
| Focus Hosts Home | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> |
| Zoom In / Out / Reset | <kbd>⌘</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> | <kbd>Ctrl</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> |
| Open Preferences | <kbd>⌘</kbd> + <kbd>,</kbd> | <kbd>Ctrl</kbd> + <kbd>,</kbd> |
| Close Window / Quit | <kbd>⌘</kbd> + <kbd>Q</kbd> | <kbd>Alt</kbd> + <kbd>F4</kbd> |

---

## Deep-Link Protocols

Pipit Term registers OS URL handlers for:

- `pipit://`
- `ssh://`
- `telnet://`

You can launch sessions directly from web consoles, monitoring alerts, wiki runbooks, or issue trackers. If the workbench is hidden in the Windows system tray, opening a deep link or bastion adapter handoff restores the window automatically.

---

## Windows System Tray

Under **Preferences → General**, enable **Minimize to System Tray on Close** (Windows only, off by default, takes effect immediately):

- Clicking the close button or pressing **Alt+F4** hides the main window while keeping active terminal sessions and file transfers running in the background.
- Click the tray icon to restore the workbench, or right-click it for **Show Main Window** and **Quit Pipit Term**.
- Disabling the option immediately restores a hidden main window and removes the tray icon.

---

## Migrating From Existing Clients

Pipit Term ships **7 built-in config importers** with dry-run preview, folder hierarchy preservation, and duplicate policies (**Skip**, **Rename**, **Overwrite**):

1. **Xshell**
2. **WindTerm**
3. **Termius**
4. **MobaXterm**
5. **Tabby**
6. **WinSCP**
7. **Remote Desktop Manager (RDM)**

Import files are validated with strict size bounds (up to 16 MiB / 10,000 hosts) and UTF-8 / UTF-16 BOM decoding before writing anything to your encrypted Vault.

---

## Multi-Destination E2EE Cloud Sync

Under **Preferences → Data & Cloud Sync**, you can attach one or more independent encrypted cloud targets:

- **Supported Backends (6)**: WebDAV, GitHub Gist, GitLab, Gitea / Forgejo / Gogs, S3 / Cloudflare R2 / MinIO, and Google Drive.
- **Per-Destination Modes**: Choose **Two-Way Sync** (3-way merge with interactive conflict review) or **Push-Only Backup**, with independent auto-sync intervals and **Sync All**.
- **Granular Scopes (7 categories)**: Independently toggle sync for **Hosts & Tunnels**, **Credentials**, **Known Hosts**, **Snippets**, **Notes**, **AI Providers & Keys**, and **MCP Token**—either inheriting global defaults or overriding per destination.
