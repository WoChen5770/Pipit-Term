<div align="center">

<img src="assets/icons/pipit-term-1024.png" alt="PipitTerm" width="88" />

# PipitTerm

**A native Rust + GPUI remote operations workbench—built for production infrastructure, bastion handoff, zero-knowledge sync, and guarded MCP automation.**

<p>
  <strong>English</strong> · <a href="README_zh.md">简体中文</a>
</p>

<p>
  <a href="https://github.com/WoChen5770/PipitTerm/releases"><img src="https://img.shields.io/github/v/release/WoChen5770/PipitTerm?include_prereleases&style=flat-square&color=3B82F6&label=Release" alt="Latest Release" /></a>
  <a href="https://github.com/WoChen5770/PipitTerm/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/WoChen5770/PipitTerm/ci.yml?branch=main&style=flat-square&label=CI" alt="CI" /></a>
  <img src="https://img.shields.io/badge/Rust-Edition_2024-DEA584?style=flat-square" alt="Rust Edition 2024" />
  <img src="https://img.shields.io/badge/Platform-macOS_%7C_Windows-334155?style=flat-square" alt="macOS and Windows" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-22C55E?style=flat-square" alt="MIT License" /></a>
</p>

<p>
  <a href="#why-pipitterm">Why PipitTerm</a> ·
  <a href="#capabilities">Capabilities</a> ·
  <a href="#preview">Preview</a> ·
  <a href="#mcp-quick-start">MCP</a> ·
  <a href="#installation--build">Install</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#documentation">Docs</a>
</p>

<br />

<img src="assets/screenshots/hero-dark-en.png" alt="PipitTerm Workbench" width="100%" />

</div>

---

## Why PipitTerm?

Engineers migrating away from **Xshell**, **SecureCRT**, **MobaXterm**, or **Termius** usually face an awkward trade-off: Electron-based open-source clients carry heavy memory footprints and cannot integrate with corporate bastion portals, while pure GPU terminals omit host inventories, encrypted vaults, SFTP workspaces, and RDP/VNC viewers.

**PipitTerm** closes that gap. Written in pure Rust on top of **GPUI**, **alacritty_terminal**, **russh**, and **IronRDP**, it combines low-latency native rendering with enterprise bastion adapters, self-hostable zero-knowledge sync, non-intrusive host telemetry, and a guarded **26-tool MCP server**—under the **MIT License**.

| Dimension | Commercial Suites *(Xshell / SecureCRT / Termius)* | Electron Clients *(Tabby / Electerm)* | Pure GPU Terminals *(Alacritty / Ghostty / WezTerm)* | **PipitTerm** |
| :--- | :--- | :--- | :--- | :--- |
| **Rendering & Runtime** | Native / mixed (often single-OS legacy UI) | Chromium + Node.js runtime | Native GPU rendering | **Pure Rust + GPUI + `alacritty_terminal`** |
| **Remote Ops Scope** | SSH + SFTP (desktop/monitoring varies) | SSH + SFTP + plugin ecosystem | Local terminal only (manual config) | **SSH, SFTP/SCP, RDP, VNC, Mosh, Serial, Telnet, ADB + telemetry & containers** |
| **Bastion & Migration** | Native target of legacy bastion portals | Usually incompatible with bastion launchers | Not applicable | **6 bastion tool adapters + online plugin registry + 20 client importers** |
| **Security & Data Sovereignty** | Closed-source; vendor cloud sync or local files | Local/plugin-dependent | Plaintext dotfiles | **Argon2id + AES-256-GCM Vault + multi-destination E2EE sync (self-hostable)** |
| **AI & Agent Control** | Basic or vendor-hosted AI | Optional plugins | None / external wrappers | **In-app multi-provider AI + 26-tool MCP with redaction, 4-tier risk & audit** |
| **License & Platforms** | Proprietary / paid licenses | Open-source, cross-platform | Open-source, cross-platform | **MIT open-source · macOS (Apple Silicon) & Windows (Installer + Portable)** |

---

## Capabilities

### 1. Enterprise Connectivity, Bastion Handoff & Frictionless Migration

- **Multi-Protocol Transport**: Local PTY, pure-Rust **SSH** (`russh` with multi-hop `ProxyJump`, TOTP/2FA, X11 forwarding, Local/Remote/Dynamic port tunnels, legacy SSH algorithms for aging network gear, Eternal Terminal/roaming, and `tmux`), **Mosh** (adaptive local-echo prediction with password-prompt rollback), **Telnet**, and **Serial** (modem support).
- **Native Remote Desktop & Devices**: GPU-rendered **RDP** (`IronRDP` with NLA, plus native `CLIPRDR` text/image/file clipboard sync with configurable policies and safety limits) and **VNC**—including transparent tunneling through SSH jump hosts—plus **Android ADB** (USB & wireless debugging, Android 11+ pairing, device file browser, and screen mirroring).
- **Bastion Tool Adapters & Online Plugin Registry**: Six lightweight adapters (**Xshell**, **PuTTY**, **SecureCRT**, **WinSCP**, **FileZilla**, **Xftp**) translate corporate bastion launches into PipitTerm sessions without bypassing enterprise authentication or audit workflows. Managed in-app via an online static registry with custom HTTPS mirror support, concurrent streaming downloads, SHA-256 verification, manual confirmation, and one-use memory-only credentials. → [Bastion Adapters Guide](docs/bastion-adapters.md)
- **One-Click Migration (20 Clients + Master-Password Decryption)**: Unified dry-run import wizard with multi-level folder preservation, conflict policies, explicit password-save consent, and pure-Rust master/export password decryption (**WindTerm**, **MobaXterm**, **Tabby**, **UniTerm**, **mRemoteNG**, **MoTTY**). Supports **OpenSSH (`~/.ssh/config`)**, **Xshell** (`.xsh` / `.xts` / `Sessions`), **MobaXterm**, **WindTerm**, **FinalShell**, **SecureCRT** (`.xml` / `Sessions`), **PuTTY**, **Electerm**, **Termius**, **Tabby**, **WinSCP**, **Remote Desktop Manager (RDM)**, **FileZilla**, **mRemoteNG**, **Xterminal**, **Netcatty**, **XPipe**, **UniTerm**, **MoTTY** (host catalog JSON), **NyaTerm** (`.nya` backup / sessions JSON), plus credential-free Pipit Portable JSON. Encrypted MoTTY catalogs recover host and shared login passwords with optional saving. NyaTerm backups unlock with their backup password; NyaTerm saved credentials are not migrated.

### 2. Zero-Install File Transfers & Live Remote Operations

- **SFTP with Automatic SCP Fallback & Per-Host Memory**: On first connection, prefers SFTP (probing standard subsystems and common `sftp-server` paths) and transparently falls back to traditional **SCP** on minimal appliances or legacy hosts—installing nothing remotely. The working protocol is saved to the host profile for direct reuse on subsequent connections and can be switched between **SFTP** and **SCP** from the file panel header.
- **Streaming `tar` Directory Acceleration**: Accelerates directory uploads/downloads using streaming `tar` batching (Auto / Always / Per-File modes, 1–8 concurrent uploads) with strict archive path and symlink traversal validation.
- **Integrated Transfer & Editing Workflow**: Drag-and-drop uploads, directory auto-refresh, terminal working-directory following, inline **ZMODEM / TRZSZ** over jump hosts, a standalone syntax-highlighted **Remote File Editor** with revision checks, and a searchable **Transfer History Center**.
- **Agentless Telemetry, Accelerators & Containers**: Live CPU, memory, disk, and network probes; native **NVIDIA GPU** (`nvidia-smi`) and **Huawei Ascend NPU** (`npu-smi`) metrics; guarded process & listening port management; and **Docker / Podman & Compose** lifecycle control with live log streaming. → [File Transfers & Remote Ops Guide](docs/file-transfer-and-ops.md)

### 3. Zero-Knowledge Vault & Multi-Destination E2EE Sync

- **Local Cryptography**: `Argon2id` key derivation + envelope encryption + `AES-256-GCM` SQLite Vault with automatic buffer zeroization (`zeroize`) and native **Touch ID** (macOS) / **Windows Hello** (Windows) unlock.
- **6 Self-Hostable & Cloud Backends**: End-to-end encrypted sync over **WebDAV**, **GitHub Gist**, **GitLab**, **Gitea / Forgejo / Gogs**, **S3 / Cloudflare R2 / MinIO**, and **Google Drive**.
- **Multi-Destination Sync & Backup**: Attach multiple targets simultaneously—each independently configured as **Two-Way Sync** (3-way merge with conflict review) or **Push-Only Backup** across 7 selectable scopes (Hosts & Tunnels, Credentials, Known Hosts, Snippets, Notes, AI Keys, MCP Token).

### 4. Guarded AI Assistant & 26-Tool MCP Control Plane

- **In-App AI Assistant**: Manage multiple providers (**OpenAI Chat/Compatible**, **OpenAI Responses**, **Anthropic**, **Gemini**, **DeepSeek**, **Ollama**) with model discovery, encrypted API keys/custom headers, custom proxies, and multi-tab conversations (terminal-scoped or standalone).
- **Native 26-Tool MCP Server**: Built-in loopback Streamable HTTP (`127.0.0.1:19222/mcp`), Stdio bridge, and headless CLI (`pipit-mcp serve`) spanning terminal execution (including concurrent `terminal_exec_many` across 2–16 hosts), SFTP/transfers, host telemetry/processes/containers, notes/snippets, and RDP/VNC `desktop_screenshot` & `desktop_act`.
- **Defense-in-Depth Guardrails**: Automatic secret redaction before output leaves the machine, 4-tier command risk classification (`Low` → `Critical`), per-host authorization, 4 policies (**Read-Only**, **Ask Every Time**, **AI Auto-Approve**, **Allow All**), an interactive **MCP Tasks** approval queue, and local audit logs. → [MCP & AI Guide](docs/mcp-and-ai.md)

### 5. GPU-Accelerated Terminal Ergonomics

- **UI Language**: Choose English, Simplified Chinese, or Follow System in Preferences. Follow System prioritizes the macOS preferred language or Windows display language; terminal locale variables are used only when the OS language is unavailable. Unsupported languages fall back to English.
- **High-Throughput Terminal**: GPUI GPU rendering + `alacritty_terminal` VT engine with Sixel inline graphics, split panes, workspaces, multi-pane **broadcast input**, OSC 133 command blocks, row timestamps, customizable keyword highlight rules, and session recording/replay.
- **Typography, Themes & Workflow Polish**: Ships 6 bundled coding fonts (*JetBrains Mono*, *Fira Code*, *Hack*, *IBM Plex Mono*, *Source Code Pro*, *Inconsolata*) with Nerd Font fallback and CJK wide-character alignment; 4 built-in themes (**Cloud**, **Stone**, **Graphite**, **Abyss**) + `.itermcolors`/`.json` import; native English & 简体中文 UI; parameterized snippets (`{{var:default}}` + `trigger + Tab`); host-linked Markdown runbooks; `pipit://` / `ssh://` / `telnet://` deep links; and optional Windows system tray minimization.

---

## Preview

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/terminal-session.png" alt="GPU-Accelerated SSH Terminal" />
      <p align="center"><sub><b>SSH Terminal Workspace</b> — Native GPU rendering, IP-first tabs, syntax highlighting, and clickable URL/IP links.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/remote-ops.png" alt="Live Host Telemetry and GPU/NPU Monitor" />
      <p align="center"><sub><b>Agentless Telemetry &amp; GPU/NPU Monitor</b> — Live CPU, memory, disk, network charts, and NVIDIA / Ascend accelerator probes.</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-plugins.png" alt="Bastion Tool Adapters and Online Plugin Registry" />
      <p align="center"><sub><b>Bastion Tool Adapters</b> — Online registry for Xshell, PuTTY, SecureCRT, WinSCP, FileZilla, and Xftp handoff plugins.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-mcp.png" alt="Native MCP Service Settings" />
      <p align="center"><sub><b>MCP Control Plane</b> — Loopback HTTP/Stdio bridge, token rotation, access policies, and per-host authorization.</sub></p>
    </td>
  </tr>
</table>

<details>
<summary><b>More screenshots — Multi-Destination Sync, AI, Snippets &amp; Themes</b></summary>
<br />
<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-cloud.png" alt="Multi-Destination E2EE Cloud Sync Settings" />
      <p align="center"><sub><b>Multi-Destination E2EE Sync</b> — Two-Way Sync and Push-Only Backup across 6 backends and 7 Vault scopes.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-ai.png" alt="Multi-Provider AI Assistant Settings" />
      <p align="center"><sub><b>Multi-Provider AI &amp; Redaction</b> — Model discovery, secret redaction, and local command audit retention.</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/snippets-library.png" alt="Parameterized Snippets Library" />
      <p align="center"><sub><b>Snippets Library</b> — Categorized command templates with <code>trigger + Tab</code> expansion and placeholders.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/hero-light-en.png" alt="Cloud Light Theme Compact List" />
      <p align="center"><sub><b>Cloud</b> (Light) — Compact list view with OS badges and inline live host metrics.</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/theme-abyss.png" alt="Abyss Dark Theme" />
      <p align="center"><sub><b>Abyss</b> (Dark) — Deep oceanic surfaces with mint accents.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/theme-linen.png" alt="Linen Light Theme" />
      <p align="center"><sub><b>Linen</b> (Light) — Warm low-glare parchment palette.</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-appearance.png" alt="Appearance Settings" />
      <p align="center"><sub><b>Appearance Studio</b> — Live themes, accent colors, density, and corner geometry.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-terminal.png" alt="Terminal Typography Settings" />
      <p align="center"><sub><b>Terminal Typography</b> — Bundled fonts, ligatures, and cell-width controls.</sub></p>
    </td>
  </tr>
</table>
</details>

---

## MCP Quick Start

Enable the local bridge in **Preferences → MCP Service** (one-click export supports **Claude Code**, **Codex CLI**, **Cursor**, **VS Code**, **Windsurf**, and **OpenCode**):

```bash
# Claude Code (Streamable HTTP)
claude mcp add --transport http \
  --header "Authorization: Bearer <your-pipit-token>" \
  pipit-term http://127.0.0.1:19222/mcp
```

<details>
<summary><b>Codex CLI, Stdio Bridge &amp; Headless Mode (<code>pipit-mcp serve</code>)</b></summary>

**Codex CLI (`~/.codex/config.toml`)**

```toml
[mcp_servers.pipit-term]
url = "http://127.0.0.1:19222/mcp"
http_headers = { Authorization = "Bearer <your-pipit-token>" }
```

**Stdio Bridge (Cursor / VS Code / Claude Desktop)**

```json
{
  "mcpServers": {
    "pipit-term": {
      "command": "/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp",
      "args": []
    }
  }
}
```

**Headless Server (no desktop GUI required)**

```json
{
  "mcpServers": {
    "pipit-term-headless": {
      "command": "/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp",
      "args": ["serve", "--mode", "read-only"]
    }
  }
}
```

</details>

The stdio examples use the macOS helper path. On Windows, use `pipit-mcp.exe` from the actual PipitTerm installation directory or export the configuration from Preferences. See the [MCP Server & AI Assistant Guide](docs/mcp-and-ai.md) for the complete 26-tool reference, safety policies, and headless CLI flags.

---

## Installation & Build

### Prebuilt Releases

Download binaries from [GitHub Releases](https://github.com/WoChen5770/PipitTerm/releases):

See [branding and integration notes](docs/branding.md) for data locations and plugin build requirements, and [automatic updates](docs/auto-updates.md) for the update process.

| Platform | Package | Requirements |
| :--- | :--- | :--- |
| **macOS (Apple Silicon)** | `PipitTerm-<ver>-macos-arm64.dmg` | macOS 13.0+ |
| **Windows (x86_64 Installer)** | `PipitTerm-<ver>-windows-x86_64-setup.exe` | Windows 10 / 11 (x64) |
| **Windows (x86_64 Portable)** | `PipitTerm-<ver>-windows-x86_64-portable.zip` | Windows 10 / 11 (x64) |

### Build from Source

Requires the Rust stable toolchain with **Edition 2024** support ([rustup.rs](https://rustup.rs/)).

```bash
git clone https://github.com/WoChen5770/PipitTerm.git
cd PipitTerm

# Run in release mode for full GPU performance
cargo run --release -p pipit-app --bin PipitTerm

# Run full workspace unit tests
cargo test --workspace --locked
```

```bash
# Package installers
./scripts/package-macos.sh       # macOS .app bundle + DMG
./scripts/package-windows.ps1    # Windows Inno Setup installer + portable ZIP
```

---

## Architecture

PipitTerm is organized as a modular **17-crate Rust Edition 2024 workspace** with a strict boundary between **GPUI presentation crates** and **UI-agnostic core, protocol, cryptography, IPC, and AI/MCP crates**—enabling independent testing and headless `pipit-mcp` execution:

```mermaid
flowchart TB
    subgraph UI["Presentation Layer (GPUI)"]
        app["pipit-app<br/>Entrypoint, Menus, Keybindings &amp; Deep Links"]
        ui["pipit-ui<br/>Workbench, Inventory, SFTP, Ops Panels, Settings"]
        ctrl["pipit-ui-controls<br/>Shared GPUI Controls &amp; Metrics"]
        tgpui["pipit-terminal-gpui<br/>GPU Grid &amp; Typography Renderer"]
        dgpui["pipit-desktop-gpui<br/>Native RDP / VNC Canvas"]
    end

    subgraph Services["AI, Automation &amp; Sync Layer"]
        ai["pipit-ai<br/>Multi-Provider LLM, Redaction &amp; Risk Engine"]
        mcp["pipit-mcp<br/>26-Tool HTTP / Stdio / Headless Server"]
        sync["pipit-sync<br/>Multi-Destination 3-Way Merge E2EE Sync"]
        updater["pipit-updater<br/>Release Check &amp; Safe Updater"]
    end

    subgraph Protocols["Protocol &amp; Operations Layer"]
        term["pipit-terminal<br/>alacritty_terminal, Sixel, ZMODEM, TRZSZ, Recording"]
        trans["pipit-transport<br/>PTY, SSH, SFTP/SCP, tar, Mosh, Telnet, Serial, Tunnels"]
        desk["pipit-desktop<br/>IronRDP &amp; VNC Protocol Engines"]
        ops["pipit-remote-ops<br/>Host Telemetry, GPU/NPU, Processes, Docker/Podman"]
        adb["pipit-android<br/>ADB Discovery, Pairing, Shell, Files &amp; Mirroring"]
    end

    subgraph Foundation["Foundation, Security &amp; IPC Layer"]
        vault["pipit-vault<br/>Argon2id + AES-256-GCM SQLite Vault &amp; Biometrics"]
        ipc["pipit-plugin-ipc<br/>Protected Local Bastion Adapter Handoff"]
        core["pipit-core<br/>Domain Models, Settings, Registry &amp; 7 Importers"]
    end

    app --> ui
    app --> updater
    app --> ipc
    ui --> ctrl
    ui --> tgpui
    ui --> dgpui
    ui --> ai
    ui --> mcp
    ui --> sync
    ui --> ops
    ui --> adb
    ui --> ipc
    tgpui --> ctrl
    tgpui --> term
    dgpui --> ctrl
    dgpui --> desk
    mcp --> trans
    mcp --> ops
    mcp --> desk
    sync --> vault
    ai --> core
    term --> core
    trans --> core
    vault --> core
    ipc --> core
```

<details>
<summary><b>All 17 Workspace Crates</b></summary>

| Crate | Responsibility |
| :--- | :--- |
| `pipit-app` | Desktop entrypoint (`PipitTerm`), native menus, keybindings, system tray, deep-link & adapter routing |
| `pipit-ui` | GPUI workbench shell, host inventory, split panes, file workspace, remote editor, ops panels, snippets, notes, settings |
| `pipit-ui-controls` | Unified GPUI button, dropdown, and layout metric primitives shared across presentation crates |
| `pipit-terminal-gpui` | Hardware-accelerated terminal grid renderer, bundled font loader, clickable URL/IP detection |
| `pipit-desktop-gpui` | Native GPUI canvas and input forwarding for RDP / VNC sessions |
| `pipit-terminal` | `alacritty_terminal` wrapper, OSC 133 command blocks, Sixel, Mosh local-echo prediction, ZMODEM, TRZSZ, recording, highlight rules |
| `pipit-transport` | `portable-pty`, pure-Rust `russh` / `russh-sftp`, automatic SCP fallback, streaming `tar` transfers, ProxyJump, TOTP, X11, tunnels, Mosh, Telnet, Serial, ET, `tmux` |
| `pipit-desktop` | `IronRDP` and VNC protocol clients and BGRA framebuffer pipeline |
| `pipit-remote-ops` | Host telemetry, NVIDIA GPU & Huawei Ascend NPU probes, process/port management, Docker/Podman & Compose |
| `pipit-android` | Android ADB device discovery, Android 11+ wireless pairing, shell, file browser, and mirroring |
| `pipit-ai` | Multi-provider LLM streaming client, secret redaction, 4-tier command risk classifier, AI review, local audit log |
| `pipit-mcp` | Embedded and standalone `pipit-mcp` server, 26 tools, Streamable HTTP / IPC / Stdio / Headless modes, client config export |
| `pipit-vault` | Zero-knowledge `Argon2id` + `AES-256-GCM` SQLite Vault, Touch ID / Windows Hello unlock, local history |
| `pipit-sync` | Multi-destination 3-way merge E2EE sync & push-only backup (WebDAV, Gist, GitLab, Gitea, S3/R2/MinIO, Google Drive) |
| `pipit-plugin-ipc` | User-scoped local IPC wire protocol and layout validation for independently distributed bastion tool adapters |
| `pipit-updater` | Release checking and safe binary update installer |
| `pipit-core` | Shared domain models, settings store, online plugin registry parser, portable bundles, 7 third-party config importers |

</details>

---

## Documentation

| Guide | Topics Covered |
| :--- | :--- |
| [Bastion Tool Adapters & Plugin Registry](docs/bastion-adapters.md) | 6 adapters (Xshell, PuTTY, SecureCRT, WinSCP, FileZilla, Xftp), online registry, HTTPS mirrors, security handoff boundaries |
| [MCP Server & AI Assistant](docs/mcp-and-ai.md) | Full 26-tool reference, client snippets (Claude Code / Codex / Cursor / VS Code / Windsurf / OpenCode), headless `pipit-mcp serve`, risk & audit model |
| [File Transfers & Remote Ops](docs/file-transfer-and-ops.md) | SFTP → SCP zero-install fallback boundaries, streaming `tar` directory acceleration, ZMODEM/TRZSZ, GPU/NPU telemetry, containers |
| [Android ADB & Remote Desktop](docs/adb-and-desktop.md) | USB/wireless ADB, Android 11+ pairing, Quick Connect syntax, sync/downgrade notice, RDP clipboard & file copy/paste, RDP/VNC jump-host tunneling |
| [Shortcuts, Desktop & Migration](docs/shortcuts-and-desktop.md) | Full macOS / Windows shortcuts, deep links (`pipit://`, `ssh://`, `telnet://`), Windows system tray, 20 importers with decryption, multi-destination cloud sync |
| [Automatic Updates](docs/auto-updates.md) | Ed25519-signed release verification, SQLite Vault backup & rollback, portable/installer update mechanics, and key rotation |

---

## Contributing & License

Issues, protocol compatibility reports, theme contributions, and pull requests are welcome:

1. Fork the repository and create a feature branch (`git checkout -b feat/your-change`).
2. Verify all workspace tests pass (`cargo test --workspace --locked`).
3. Open a pull request explaining the motivation and verification steps.

Licensed under the **MIT License** ([`LICENSE`](LICENSE)). Bundled OS icons and open-source font attributions are documented in [`assets/host-systems/README.md`](assets/host-systems/README.md) and [`assets/fonts/README.md`](assets/fonts/README.md). Built on the Rust open-source ecosystem, including **GPUI / gpui-kit**, **alacritty_terminal**, **russh**, **IronRDP**, and **Argon2**.
