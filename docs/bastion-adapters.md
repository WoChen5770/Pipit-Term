# Bastion Tool Adapters & Online Plugin Registry

English · [简体中文](zh/bastion-adapters.md) · [Back to README](../README.md)

Enterprise bastion hosts and jump-server portals frequently launch a local SSH or SFTP client by executable path (such as Xshell, PuTTY, SecureCRT, or WinSCP). **Pipit Term** provides lightweight, independently versioned tool adapters that translate those launch arguments into local Pipit Term sessions—preserving corporate gateway authentication and audit trails without requiring legacy desktop clients.

---

## Supported Adapters

| Tool | Protocol | Executable (Windows) | Executable (macOS) |
| :--- | :--- | :--- | :--- |
| **Xshell** | SSH | `pipit-xshell.exe` | `pipit-xshell` |
| **PuTTY** | SSH | `pipit-putty.exe` | `pipit-putty` |
| **SecureCRT** | SSH | `pipit-securecrt.exe` | `pipit-securecrt` |
| **WinSCP** | SFTP | `pipit-winscp.exe` | `pipit-winscp` |
| **FileZilla** | SFTP | `pipit-filezilla.exe` | `pipit-filezilla` |
| **Xftp** | SFTP | `pipit-xftp.exe` | `pipit-xftp` |

> [!NOTE]
> Main Pipit Term installers, portable archives, and app updater packages intentionally exclude all adapter binaries. Install only the adapters your environment requires via **Preferences → Plugin Management**.

---

## Installing & Managing Adapters

Open **Preferences → AI & System → Plugin Management**. The page provides two tabs:

- **Installed**: View installed adapters grouped by SSH and SFTP, copy the adapter executable path for your bastion client settings, open its containing folder, enable/disable, update, or remove it.
- **Online**: Automatically fetches the static registry in the background without blocking offline management of installed adapters. Supports concurrent streaming downloads with live per-tool progress, cancellation, and SHA-256 verification before atomic installation.
- **Import Local**: Import a `.pipit-plugin` package manually in air-gapped or offline environments with a package preview step.

### Install Locations

Adapters are stored at deterministic paths so bastion host configurations remain stable across upgrades:

- **Windows (Installer & Portable)**: `<Pipit Term install dir>\plugins\<tool>\pipit-<tool>.exe`
- **macOS**: `~/Library/Application Support/PipitTTY/plugins/<tool>/pipit-<tool>`

Upgrading Pipit Term preserves the `plugins` directory; a full uninstall cleans it up. Disabling an adapter keeps its files and path intact while blocking new handoff requests (existing active sessions continue running).

---

## Online Registry & Custom Mirrors

By default, the online catalog fetches from the official static release index:

```text
https://github.com/WoChen5770/Pipit-Term-plugins/releases/download/registry/registry.json
```

If GitHub access is slow or restricted in your network, click **Mirror** in the **Online** tab to configure either:

1. **An HTTPS mirror prefix** (e.g., `https://gh-proxy.example.com`): Automatically rewrites both the `registry.json` URL and GitHub Release asset URLs to `{prefix}/{original_url}`.
2. **A self-hosted HTTPS registry URL** ending in `.json` (e.g., `https://mirror.corp.example/pipit/registry.json`): Fetches the index directly and resolves relative package paths against that base URL.

Only `https://` URLs without embedded credentials are accepted. Every downloaded package is size-bounded and verified against its declared byte length, SHA-256 checksum, and archive manifest before replacing files on disk.

---

## Security & Handoff Boundaries

Pipit Term's local handoff pipeline (`pipit-plugin-ipc`) is designed for strict least-privilege operation:

- **User-scoped local IPC**: Requests travel only over a per-user, per-session local channel; command lines and payloads are never written to disk or logged.
- **Manual unlock & explicit confirmation**: The Pipit Term workbench must be unlocked, and the user must explicitly confirm the target before any connection is dialed.
- **One-use ephemeral credentials**: Temporary passwords or tokens passed by a bastion portal are strictly memory-bounded, never persisted to the Vault or sync containers, and zeroized after use.
- **Protocol separation & host key verification**: SSH and SFTP handoffs open separate sessions and enforce standard host-key verification.
- **No audit bypass**: Adapters do not overwrite vendor binaries, bypass bastion authentication, or circumvent enterprise session recording/audit workflows.
