# Android ADB & Remote Desktop (RDP / VNC)

English · [简体中文](zh/adb-and-desktop.md) · [Back to README](../README.md)

Beyond SSH and serial consoles, Pipit Term includes native GPU-rendered **RDP / VNC** viewers and **Android ADB** management inside the same host inventory and workspace.

---

## Android ADB Connections

### Prerequisites

Install [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools) separately—Pipit Term does not bundle or download `adb`, nor does it automatically enable `adb tcpip`.

By default, Pipit Term detects `adb` via `PIPIT_ADB`, `PATH`, standard Android SDK directories, and Homebrew. You can override the binary path under **ADB Tool → Choose path**.

### Creating Saved ADB Hosts

Choose **New Host → ADB**:

- **USB**: Select or enter the complete device serial. Enable **USB debugging** on the Android device and accept the authorization prompt.
- **Wireless**: Enter the host address and **connection port** shown on Android's **Wireless debugging** screen.
- **Android 11+ First-Time Pairing**: Expand **Pair device** and enter the separate **pairing port** and six-digit **pairing code**.

Saving an ADB host does not require the device to be currently online.

### Quick Connect Syntax

Both Quick Connect and the Hosts search bar accept ad-hoc ADB targets (temporary targets are not saved automatically):

```text
adb usb:R58M1234ABC
adb tcp:192.0.2.10:44643
adb tcp:[2001:db8::7]:37123
```

Saved ADB hosts support history reconnect and workspace layout restoration (restored panes wait for an explicit connect action). Device file browsing opens in the Android device panel alongside screen mirroring.

### Vault Sync & Downgrade Notice

- Local `adb` executable paths, pairing codes, and ADB keys are **never** included in Vault cloud sync or config exports.
- **Upgrade all sync clients before syncing ADB host records**: clients older than `v0.3.0` cannot read ADB host records. Before downgrading an older client, back up your Vault and export a compatible configuration without ADB hosts, and never overwrite a newer sync container with an older client.

---

## Native Remote Desktop (RDP & VNC)

- **RDP Engine**: Pure-Rust `IronRDP` client with Network Level Authentication (NLA) rendered directly on a GPUI canvas (`pipit-desktop-gpui`).
- **VNC Engine**: Built-in native VNC client with BGRA framebuffer pipeline and keyboard/pointer forwarding.
- **Jump-Host Tunneling**: Route RDP and VNC sessions transparently through one or more SSH jump hosts (`ProxyJump`), eliminating the need to expose RDP/VNC ports directly on public networks.
- **MCP Integration**: Authorized RDP and VNC sessions can be inspected and operated by AI agents via `desktop_screenshot` and `desktop_act`, with automatic immediate abort whenever human input takeover is detected.

### RDP Clipboard, File Copy & Paste

Pipit Term implements native `CLIPRDR` clipboard synchronization for RDP sessions (text, screenshots/images, and delayed-rendering file copy/paste) with global defaults, per-host overrides, and strict safety boundaries.

#### Global Defaults & Safety Limits

Configure defaults under **Preferences → Connections & Data → Remote Desktop**:

- **Default Clipboard Sync Mode**: `Bidirectional` (default), `Local → Remote Only`, or `Disabled`.
- **Default Clipboard File Copy & Paste**: `Disabled` (default), `Local → Remote Only`, or `Bidirectional`.
- **Map Cmd+C/X/V to Remote Ctrl+C/X/V (macOS)**: Off by default so local macOS shortcuts stay untouched; enable to translate `Cmd+C`/`Cmd+X`/`Cmd+V` when the RDP canvas has focus.
- **Clipboard & Input Safety Limits** (out-of-range entries are automatically clamped; click **Reset Remote Desktop Defaults** to restore all values):

| Limit | Allowed Range | Default |
| :--- | :--- | :--- |
| Max Clipboard Text Size | `256–16384 KiB` | `2048 KiB` (`2 MiB`) |
| Max Clipboard Image Size | `1–64 MiB` | `16 MiB` |
| Max Files per Batch | `10–5000` files | `500` |
| Max Total File Batch Size | `10–2048 MiB` | `256 MiB` |
| Max "Type Clipboard" Characters | `256–65536` chars | `4096` |

#### Per-Host Overrides & Runtime Control

- **Follow Global Default**: Saved RDP hosts inherit global defaults by default (displaying the active global value) and may override clipboard sync mode, file copy/paste mode, and macOS `Cmd+C/X/V` mapping individually.
- **Direction Monotonicity**: Setting clipboard sync mode to `Disabled` forces file copy/paste to `Disabled`. Setting clipboard sync mode to `Local → Remote Only` caps file copy/paste at `Local → Remote Only`.
- **Live Toolbar Switching**: While connected with the clipboard channel active, use the RDP toolbar policy pill to switch between `Bidirectional`, `Local → Remote Only`, and `Disabled` immediately without reconnecting. If clipboard sync was `Disabled` at connect time, `CLIPRDR` is not registered for that session—enable it in Host or Remote Desktop settings and reconnect.
- **Type Clipboard Fallback**: On bastion hosts, login screens, or remote Windows hosts where Group Policy disables or does not initialize `CLIPRDR`, click **Type Clipboard** in the toolbar to type local plain text via Unicode/XT keystrokes (subject to the configured character limit).

#### File Copy & Paste

- **Workflow**: Copy and paste single files, multiple files, or nested folders using `Ctrl+C` / `Ctrl+V` (or `Cmd+C` / `Cmd+V` on macOS—see [macOS RDP Clipboard Shortcuts](shortcuts-and-desktop.md#remote-desktop-rdp-clipboard--shortcuts)). Native cross-window RDP drag-and-drop is not supported; use clipboard copy/paste instead.
- **Delayed Rendering**: Transfers run over `CLIPRDR` using `FileGroupDescriptorW`, `clipDataId` locking, and 1 MiB chunked `FileContents` streaming so data is read only on paste.
- **Progress & Cancellation**: The toolbar shows a live transfer status bar with direction, file count/name, byte progress, and a one-click **Cancel** button. Blocked paths, exceeded limits, and remote rejections surface as non-blocking notices.
- **Security Boundaries**:
  - Remote descriptors are validated against path traversal (`..`), absolute paths, drive letters / NTFS alternate data streams (`:`), NUL/control characters, case-insensitive collisions, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`).
  - Outbound local folder walks reject outbound or broken symlinks, and batch count / total byte limits are enforced on both declared metadata and actual streamed bytes.
  - Remote-to-local files are written into an ephemeral per-session staging directory (`0700` on Unix) that is cleaned up automatically on batch overwrite, cancellation, session disconnect, and dead-PID orphan sweeps on startup.
