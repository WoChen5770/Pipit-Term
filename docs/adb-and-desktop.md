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
