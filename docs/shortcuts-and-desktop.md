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

Expanded sidebar menu labels, including Hosts, Recent, and Settings, use bold text at a 14 px base font size and follow the interface font size setting.

In the Notes and Snippets libraries, the left pane uses a unified collapsible folder-and-item hybrid tree with a compact header and filter strip (automatically flattening to a result list while searching or filtering), and right-click pin and favorite actions preserve unsaved edits. If the record has changed elsewhere, saving reports a conflict and keeps the draft for review. Markdown exports support mixed Chinese, Latin, and emoji note titles.

In **All**, clear the search box to drag rows in the tree. Drop a folder or notebook above or below a sibling to move its whole branch. Drop a snippet or note on a folder or notebook to append it, or on the upper or lower half of another item to place it before or after that item, including across groups. Drop on **Unfiled** to remove the item from its group. The target appears during a drag even when empty.

Dragging an item switches the list to **Manual**. Click the sort button to cycle through automatic sorting and return to the saved order. Manual order is encrypted locally on each device. Folder membership follows normal vault sync.

Records whose folders become unavailable after sync appear under **Unfiled** in **All**. You can drag them into an available folder.

Note and snippet rows use the active theme's shared list hover color.

When typing a snippet trigger and pressing <kbd>Tab</kbd> in a terminal, snippets with placeholders only on the last line (at most one occurrence, and safe for the shell's paste mode when multiline without line-by-line send) expand inline with the cursor placed directly at that placeholder (or at the end of its default value). Snippets with multiple occurrences or non-last-line placeholders open an in-terminal parameter popover (<kbd>Tab</kbd> to cycle fields, <kbd>Enter</kbd> to insert, <kbd>Esc</kbd> to cancel) without leaving the active session.

The parameter popover handles keys while it has focus in its source session and closes when you navigate away. Line-by-line confirmation and sending preserve the text before and after the trigger.

Snippet triggers, command candidates, and local inline history suggestions resume after native <kbd>Tab</kbd> completion or <kbd>↑</kbd>/<kbd>↓</kbd> history navigation once the Shell echoes an identifiable single-line input with the cursor at the end. Suggestions wait while the Shell redraws or the cursor has text after it; unknown editing and password input continue to suspend input tracking.

---

## Remote Desktop (RDP) Clipboard & Shortcuts

RDP sessions support bidirectional `CLIPRDR` text, image, and delayed-rendering file copy/paste (`Ctrl+C` / `Ctrl+V`). Native RDP cross-window drag-and-drop is replaced by clipboard copy/paste.

### macOS Workflow & Optional `Cmd+C/X/V` Mapping

- **Default (Zero System Shortcut Interception)**:
  - **Local → Remote**: Press <kbd>⌘</kbd> + <kbd>C</kbd> in Finder or any macOS app, then <kbd>Ctrl</kbd> + <kbd>V</kbd> inside the RDP session.
  - **Remote → Local**: Press <kbd>Ctrl</kbd> + <kbd>C</kbd> inside the RDP session, then <kbd>⌘</kbd> + <kbd>V</kbd> in Finder or any macOS app.
- **Opt-In Mapping**: Enable **Map Cmd+C/X/V to Remote Ctrl+C/X/V (macOS)** globally under **Preferences → Connections & Data → Remote Desktop**, or override it per host in the RDP Host Editor. When enabled, <kbd>⌘</kbd> + <kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd> (with no extra `Ctrl`, `Alt`, or `Shift` modifiers) are sent to the remote host as <kbd>Ctrl</kbd> + <kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd> only while the RDP canvas has keyboard focus.

### Policies, Fallback & Safety

- Defaults and clamped safety limits live under **Preferences → Connections & Data → Remote Desktop** (text `256–16384 KiB`, image `1–64 MiB`, file count `10–5000`, file batch size `10–2048 MiB`, Type Clipboard `256–65536` chars).
- Saved RDP hosts default to **Follow Global Default** and honor direction monotonicity (disabling clipboard forces file copy off; `Local → Remote Only` caps file copy to `Local → Remote Only`).
- Active sessions with `CLIPRDR` enabled support live toolbar switching without reconnecting; when remote Group Policy disables `CLIPRDR`, use **Type Clipboard** in the toolbar to type local plain text. See [ADB & Remote Desktop](adb-and-desktop.md#rdp-clipboard-file-copy--paste) for full details and security boundaries.

---

## Deep-Link Protocols

PipitTerm registers OS URL handlers for:

- `pipit://`
- `ssh://`
- `telnet://`

You can launch sessions directly from web consoles, monitoring alerts, wiki runbooks, or issue trackers. If the workbench is hidden in the Windows system tray, opening a deep link or bastion adapter handoff restores the window automatically.

---

## Windows System Tray

Under **Preferences → General**, enable **Minimize to System Tray on Close** (Windows only, off by default, takes effect immediately):

- Clicking the close button or pressing **Alt+F4** hides the main window while keeping active terminal sessions and file transfers running in the background.
- Click the tray icon to restore the workbench, or right-click it for **Show Main Window** and **Quit PipitTerm**.
- Disabling the option immediately restores a hidden main window and removes the tray icon.

---

## Migrating From Existing Clients

Click **Import** in the unlocked Hosts Home header (or **Import Hosts** in the empty-vault onboarding screen) to open the unified migration wizard covering **20 third-party clients plus credential-free Pipit Portable JSON import/export**, with read-only dry-run preview, multi-level folder preservation, optional wrapper import folder, duplicate policies (**Skip**, **Rename**, **Overwrite**), and explicit opt-in before saving recovered passwords into the encrypted Vault:

- **Master / Export Password Decryption (Pure Rust, Local)**:
  1. **WindTerm** (`user.sessions` + sibling `user.config` / `onekeys.config`, decrypting `session.autoLogin` and OneKey accounts)
  2. **MobaXterm** (`.mxtsessions` / `.ini` with `SubRep` hierarchy, UTF-8/GB18030 toggle, and optional `Stored Passwords.txt` decryption)
  3. **Tabby** (`config.yaml` with Vault passphrase decryption and private-key paths)
  4. **UniTerm** (`.utm` JSON with export-password decryption)
  5. **mRemoteNG** (`confCons.xml` with default or custom master-password decryption, including full-file encryption)
  6. **MoTTY** (`motty-hosts.json` host catalog v1–v5; unlock encrypted catalogs with the export password to recover SSH/SFTP, RDP and VNC login passwords, including shared credentials, with optional saving in the preview)
- **Optional Readable / Plaintext Password Candidates**:
  7. **Electerm** (`.json` bookmarks with nested groups)
  8. **Netcatty** (Vault CSV)
  9. **FileZilla** (`sitemanager.xml` / `recentservers.xml`, SFTP → SSH)
  10. **Remote Desktop Manager (RDM)** (JSON / XML)
  11. **Termius** (CSV / JSON)
- **Connections, Groups & Usernames (Proprietary Encrypted Passwords Not Cracked)**:
  12. **OpenSSH** (`~/.ssh/config` with bounded `Include`, `ProxyJump`, and `IdentityFile`)
  13. **Xshell** (`.xsh`, `.xts` archive with GBK filename support, and `Sessions` directory tree)
  14. **FinalShell** (`conn` / data directory)
  15. **SecureCRT** (`.xml` export and `Config/Sessions` `.ini` tree + `Credentials` username lookup)
  16. **PuTTY** (Unix session files/folder and Windows `.reg` export)
  17. **WinSCP** (`.ini` / `.reg`)
  18. **Xterminal** (read-only SQLite `local-store.db`)
  19. **XPipe** (`storage` / Vault / Git sync folder)
  20. **NyaTerm** (native `.nya` backups with schema 2–4, current and legacy backup-password envelopes, or sessions JSON; preserves nested folders and notes)

MoTTY and NyaTerm support SSH/SFTP, Telnet, RDP, VNC and serial connections; SFTP becomes an SSH host. Encrypted MoTTY catalogs support login-password import, expanding shared credentials into the corresponding hosts; plaintext catalogs do not import passwords. Configure NyaTerm credentials and both clients' private keys, proxy routes and login commands after import. MoTTY Telnet passwords, login-command passwords and VNC system-account credentials are not migrated. Select a MoTTY host catalog export; full application backups are not supported. To add passwords to previously imported hosts, choose Overwrite and enable password saving.

The import wizard does not add host tags. In the preview, duplicate handling, import grouping and password saving are shown below the host list.

Imports enforce strict ceilings (16 MiB per file, 64 MiB per archive/directory walk, 10,000 hosts max) and UTF-8 / UTF-16 BOM / GB18030 decoding before writing anything to your encrypted Vault.

---

## Multi-Destination E2EE Cloud Sync

Under **Preferences → Data & Cloud Sync**, you can attach one or more independent encrypted cloud targets:

- **Supported Backends (6)**: WebDAV, GitHub Gist, GitLab, Gitea / Forgejo / Gogs, S3 / Cloudflare R2 / MinIO, and Google Drive.
- **Per-Destination Modes**: Choose **Two-Way Sync** (3-way merge with interactive conflict review) or **Push-Only Backup**, with independent auto-sync intervals and **Sync All**.
- **Granular Scopes (7 categories)**: Independently toggle sync for **Hosts & Tunnels**, **Credentials**, **Known Hosts**, **Snippets**, **Notes**, **AI Providers & Keys**, and **MCP Token**—either inheriting global defaults or overriding per destination.
