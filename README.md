<a id="readme-top"></a>

<div align="center">

<img src="assets/icons/pipit-term-1024.png" alt="Pipit Term Logo" width="116" />

# Pipit Term

**A GPU-accelerated, AI-native terminal & remote operations workstation built in pure Rust + GPUI.**

[![Typing SVG](https://readme-typing-svg.demolab.com?font=JetBrains+Mono&weight=500&size=15&duration=2800&pause=1400&color=6E9BFF&center=true&vCenter=true&width=760&height=34&lines=SSH+%C2%B7+SFTP+%C2%B7+RDP+%C2%B7+VNC+%C2%B7+Mosh+%C2%B7+Serial+%C2%B7+Telnet+%C2%B7+Android+ADB;Zero-Knowledge+Argon2id+%2B+AES-256-GCM+Vault+%26+Multi-Cloud+E2EE+Sync;Built-in+AI+Assistant+%26+26-Tool+MCP+Server+for+Agentic+DevOps;Pure+Rust+%2B+GPUI+Native+Performance+on+macOS+%26+Windows)](https://github.com/WoChen5770/Pipit-Term)

<p>
  <strong>English</strong> · <a href="README_zh.md">简体中文</a>
</p>

<p>
  <a href="https://github.com/WoChen5770/Pipit-Term/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/WoChen5770/Pipit-Term/ci.yml?branch=main&style=flat-square&logo=githubactions&logoColor=white&label=CI" alt="CI Status" /></a>
  <a href="https://github.com/WoChen5770/Pipit-Term/releases"><img src="https://img.shields.io/github/v/release/WoChen5770/Pipit-Term?include_prereleases&style=flat-square&logo=github&label=Release&color=6E9BFF" alt="Latest Release" /></a>
  <a href="https://github.com/WoChen5770/Pipit-Term/stargazers"><img src="https://img.shields.io/github/stars/WoChen5770/Pipit-Term?style=flat-square&logo=github&color=F5A623" alt="GitHub Stars" /></a>
  <a href="https://github.com/WoChen5770/Pipit-Term/network/members"><img src="https://img.shields.io/github/forks/WoChen5770/Pipit-Term?style=flat-square&logo=git&color=4ECDC4" alt="GitHub Forks" /></a>
  <img src="https://img.shields.io/badge/Rust-Edition_2024-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust Edition 2024" />
  <img src="https://img.shields.io/badge/Platform-macOS_%7C_Windows-334155?style=flat-square&logo=apple&logoColor=white" alt="Platform" />
  <img src="https://img.shields.io/badge/MCP-26_Tools-7C3AED?style=flat-square" alt="MCP 26 Tools" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-22C55E?style=flat-square" alt="MIT License" /></a>
</p>

<p>
  <a href="#-highlights">Highlights</a> •
  <a href="#-screenshots">Screenshots</a> •
  <a href="#-mcp-server-integration">MCP Server</a> •
  <a href="#-installation--build">Installation</a> •
  <a href="#-architecture">Architecture</a> •
  <a href="#-keyboard-shortcuts">Shortcuts</a> •
  <a href="#-star-history">Star History</a>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/hero-dark-en.png" />
  <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/hero-light-en.png" />
  <img src="assets/screenshots/hero-dark-en.png" alt="Pipit Term Workbench" width="100%" />
</picture>

</div>

---

## ✨ Why Pipit Term?

Modern infrastructure teams juggle terminal emulators, SSH managers, SFTP clients, RDP/VNC viewers, credential vaults, monitoring dashboards, and AI coding agents across half a dozen disconnected tools.

**Pipit Term** unifies the entire remote operations workflow into a single **native, GPU-accelerated Rust desktop application** powered by **GPUI** and **alacritty_terminal**—combining low-latency rendering, zero-knowledge cryptography, multi-protocol connectivity, and a native **Model Context Protocol (MCP)** bridge so your AI agents can safely inspect and operate authorized infrastructure.

---

## 🚀 Highlights

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🌐 Multi-Protocol Connectivity</h3>
      <ul>
        <li><strong>Terminal &amp; Shell</strong>: Local PTY, pure-Rust <strong>SSH</strong> (<code>russh</code>), <strong>Mosh</strong>, <strong>Telnet</strong>, and <strong>Serial</strong> (with modem support).</li>
        <li><strong>Advanced SSH Routing</strong>: Multi-hop <code>ProxyJump</code>, TOTP / 2FA auto-fill, X11 forwarding, port-forwarding tunnels, roaming / Eternal Terminal, and <code>tmux</code> control integration.</li>
        <li><strong>Remote Desktop</strong>: Embedded native GPU viewers for <strong>RDP</strong> (via <code>IronRDP</code> with NLA) and <strong>VNC</strong>—including tunneling over SSH jump hosts.</li>
        <li><strong>Android ADB</strong>: Built-in USB &amp; wireless ADB shell, device file explorer, and screen mirroring.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>⚡ GPU-Accelerated Terminal Ergonomics</h3>
      <ul>
        <li><strong>High-FPS Rendering</strong>: GPUI native GPU pipeline + <code>alacritty_terminal</code> VT engine with Sixel graphics support.</li>
        <li><strong>Power Workflows</strong>: Split panes, workspaces, multi-pane <strong>broadcast input</strong>, shell integration, command blocks, row timestamps, keyword highlighting, and session recording &amp; replay.</li>
        <li><strong>Curated Typography</strong>: Ships 6 embedded coding fonts (JetBrains Mono, Fira Code, Hack, IBM Plex Mono, Source Code Pro, Inconsolata) plus automatic Nerd Font symbol fallback and CJK support.</li>
        <li><strong>Themes &amp; i18n</strong>: 4 built-in themes (<strong>Cloud</strong>, <strong>Linen</strong>, <strong>Graphite</strong>, <strong>Abyss</strong>), <code>.itermcolors</code> / <code>.json</code> import, and full <strong>English / 简体中文</strong> localization.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🤖 AI Assistant &amp; 26-Tool MCP Server</h3>
      <ul>
        <li><strong>Multi-Provider AI</strong>: OpenAI Chat/Compatible, OpenAI Responses, Anthropic, Gemini, DeepSeek, and local Ollama.</li>
        <li><strong>Defense-in-Depth Safety</strong>: Automatic sensitive-output redaction, 4-tier command risk classification (<code>Low</code> → <code>Critical</code>), approval queues, and persistent local audit logs.</li>
        <li><strong>Native MCP Bridge</strong>: Built-in Streamable HTTP (<code>127.0.0.1:19222/mcp</code>), Stdio, and headless <code>pipit-mcp</code> server exposing <strong>26 tools</strong> across Terminal, SFTP/Transfers, Remote Ops, Workspace, and Desktop screenshots/control.</li>
        <li><strong>Granular Authorization</strong>: Scope MCP access by host selection and policy (Read-Only, Ask Every Time, AI Auto-Approve, Allow All) with one-click config export for Claude Code, Codex, Cursor, and VS Code.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>🔐 Zero-Knowledge Vault &amp; E2EE Cloud Sync</h3>
      <ul>
        <li><strong>Local Cryptography</strong>: <code>Argon2id</code> KDF + envelope encryption + <code>AES-256-GCM</code> SQLite Vault with zeroized secret buffers.</li>
        <li><strong>Biometric Unlock</strong>: Native <strong>Touch ID</strong> (macOS) and <strong>Windows Hello</strong> (Windows) device unlock.</li>
        <li><strong>6 Cloud Sync Backends</strong>: 3-way merge end-to-end encrypted sync over <strong>WebDAV</strong>, <strong>GitHub Gist</strong>, <strong>GitLab</strong>, <strong>Gitea / Forgejo / Gogs</strong>, <strong>S3 / Cloudflare R2 / MinIO</strong>, and <strong>Google Drive</strong>.</li>
        <li><strong>Selective Sync Scopes</strong>: Independently toggle Hosts, Credentials, Known Hosts, Snippets, Notes, AI Keys, and MCP Tokens.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>📁 SFTP, ZMODEM, TRZSZ &amp; Remote Ops</h3>
      <ul>
        <li><strong>File Transfers</strong>: Integrated remote file browser, ZMODEM &amp; TRZSZ transfers, managed transfer queue, and a standalone syntax-highlighted <strong>Remote File Editor</strong> window. Pipit prefers SFTP (including an existing <code>sftp-server</code> at common locations), then automatically retries traditional SCP over the same authenticated SSH connection. The file header shows the selected protocol; nothing is installed remotely. SCP browsing requires a POSIX shell with GNU/BusyBox-compatible <code>stat</code> and <code>readlink</code>. SCP supports file/folder transfers, but download pause restarts from the beginning; revision-guarded editor saves, key deployment and replacement of existing folders require SFTP.</li>
        <li><strong>Live Host Telemetry</strong>: Real-time CPU, Memory, Disk, Network, and GPU/accelerator probes directly in the host inventory and session panel.</li>
        <li><strong>Systems &amp; Containers</strong>: Remote process explorer, listening port inspector, and Docker / Podman container management with live logs and stats.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>📚 Libraries &amp; One-Click Migration</h3>
      <ul>
        <li><strong>Parameterized Snippets</strong>: Organize commands in folders with <code>{{var:default}}</code> templates and instant <code>trigger + Tab</code> expansion inside any terminal.</li>
        <li><strong>Markdown Runbook Notes</strong>: Link operational runbooks directly to hosts and sync them encrypted across devices.</li>
        <li><strong>7 Built-in Importers</strong>: Migrate existing host inventories effortlessly from <strong>Xshell</strong>, <strong>WindTerm</strong>, <strong>Termius</strong>, <strong>MobaXterm</strong>, <strong>Tabby</strong>, <strong>WinSCP</strong>, and <strong>Remote Desktop Manager (RDM)</strong>.</li>
      </ul>
    </td>
  </tr>
</table>

---

## 📸 Screenshots

### Terminal Session & Snippets Library

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/terminal-session.png" alt="Active SSH Terminal Session" />
      <p align="center"><sub><b>GPU-Accelerated SSH Terminal</b> — Crisp syntax colors, clickable IP/URL detection, session status bar, and right-rail AI &amp; SFTP tools.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/snippets-library.png" alt="Snippets Library" />
      <p align="center"><sub><b>Snippets Library</b> — Categorized command templates with <code>trigger + Tab</code> expansion and parameterized placeholders.</sub></p>
    </td>
  </tr>
</table>

### Four Curated Themes (Light & Dark)

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/hero-dark-en.png" alt="Graphite Dark Theme" />
      <p align="center"><sub><b>Graphite</b> (Default Dark) — Nested host groups, OS badges, and quick metrics.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/theme-abyss.png" alt="Abyss Dark Theme" />
      <p align="center"><sub><b>Abyss</b> (Deep Teal Dark) — Low-glare oceanic surfaces with mint accents.</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/hero-light-en.png" alt="Cloud Light Theme" />
      <p align="center"><sub><b>Cloud</b> (Default Light) — High-density compact list view for large fleets.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/theme-linen.png" alt="Linen Light Theme" />
      <p align="center"><sub><b>Linen</b> (Warm Paper Light) — Eye-friendly warm parchment tones with emerald accents.</sub></p>
    </td>
  </tr>
</table>

### Preferences, AI Assistant, MCP Service & E2EE Sync

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-appearance.png" alt="Appearance Settings" />
      <p align="center"><sub><b>Appearance &amp; Theme Studio</b> — Switch themes, accent colors, density, and corner geometry live.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-terminal.png" alt="Terminal Typography Settings" />
      <p align="center"><sub><b>Terminal Typography</b> — Built-in coding fonts with live preview, ligatures, and cell-width controls.</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-mcp.png" alt="MCP Service Settings" />
      <p align="center"><sub><b>Native MCP Service</b> — Loopback HTTP/Stdio bridge, bearer token rotation, access policies, and per-host authorization.</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-ai.png" alt="AI Assistant Settings" />
      <p align="center"><sub><b>AI Assistant</b> — 6 model protocols, automatic secret redaction, and command audit retention.</sub></p>
    </td>
  </tr>
</table>

<details>
<summary><b>More Screenshots — End-to-End Encrypted Cloud Sync</b></summary>
<br />
<p align="center">
  <img src="assets/screenshots/preferences-cloud.png" alt="Data and Cloud Sync Settings" width="82%" />
  <br />
  <sub><b>Data &amp; Cloud Sync</b> — WebDAV, GitHub Gist, GitLab, Gitea, S3/R2, and Google Drive with granular E2EE Vault scopes.</sub>
</p>
</details>

---

## 🤖 MCP Server Integration

Pipit Term ships a built-in **Model Context Protocol (MCP)** server (`pipit-mcp` + in-app bridge) supporting **26 tools** across 6 categories:

| Category | Exposed Tools |
| :--- | :--- |
| **Core** | `list_sessions`, `list_hosts`, `session_open`, `tool_output_read` |
| **Terminal** | `terminal_read`, `terminal_exec`, `terminal_exec_many`, `terminal_start`, `terminal_poll`, `terminal_stop`, `terminal_send` |
| **Files & Transfers** | `sftp_list`, `sftp_read`, `sftp_write`, `sftp_manage`, `file_transfer_start`, `file_transfer_control` |
| **Remote Ops** | `remote_metrics`, `remote_system`, `remote_containers`, `tunnel_list` |
| **Workspace** | `note_query`, `note_edit`, `snippet_query` |
| **Remote Desktop** | `desktop_screenshot`, `desktop_act` |

Enable the bridge in **Preferences → MCP Service** and export a ready-to-use snippet for your AI client:

<details open>
<summary><b>Claude Code (Streamable HTTP)</b></summary>

```bash
claude mcp add --transport http \
  --header "Authorization: Bearer <your-pipit-token>" \
  pipit-term http://127.0.0.1:19222/mcp
```

</details>

<details>
<summary><b>Codex CLI (<code>~/.codex/config.toml</code>)</b></summary>

```toml
[mcp_servers.pipit-term]
url = "http://127.0.0.1:19222/mcp"
http_headers = { Authorization = "Bearer <your-pipit-token>" }
```

</details>

<details>
<summary><b>Cursor / Claude Desktop / VS Code (Stdio or Headless)</b></summary>

```json
{
  "mcpServers": {
    "pipit-term": {
      "command": "/path/to/pipit-mcp",
      "args": []
    }
  }
}
```

For headless server automation without the GUI running:

```json
{
  "mcpServers": {
    "pipit-term-headless": {
      "command": "/path/to/pipit-mcp",
      "args": ["serve", "--mode", "read_only"]
    }
  }
}
```

</details>

---

## 📦 Installation & Build

### Download Prebuilt Binaries

Grab the latest release for your platform from [GitHub Releases](https://github.com/WoChen5770/Pipit-Term/releases):

| Platform | Artifact | Requirements |
| :--- | :--- | :--- |
| **macOS (Apple Silicon)** | `Pipit-Term-<ver>-macos-arm64.dmg` | macOS 13.0+ (Ventura or later) |
| **Windows (x86_64)** | `Pipit-Term-<ver>-windows-x86_64-setup.exe` | Windows 10 / 11 (x64) |
| **Windows Portable (x86_64)** | `Pipit-Term-<ver>-windows-x86_64-portable.zip` | Windows 10 / 11 (x64) |

> [!TIP]
> Pipit Term registers deep-link handlers for `pipit://`, `ssh://`, and `telnet://` URLs so you can launch sessions directly from browsers, docs, or incident runbooks.

### Windows System Tray

Enable **Preferences → General → Minimize to System Tray on Close** to keep sessions and transfers running after closing the main window, including with **Alt+F4**. The option is off by default and takes effect immediately. Click the tray icon to restore the workspace, or right-click it for **Show Main Window** and **Quit Pipit Term**. Disabling the option restores a hidden main window and removes the tray icon.

### Android ADB Connections

Install [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools), then choose **New Host → ADB**. USB connections use the complete device serial; enable USB debugging and accept authorization on the device. Wireless connections use the host and **connection port** displayed in Android's Wireless debugging settings. For first-time Android 11+ pairing, expand **Pair device** and enter its separate pairing port and six-digit code. Saving a host does not require the device to be online.

Use **ADB tool → Choose path** for a local executable override, or keep automatic detection (`PIPIT_ADB`, PATH, Android SDK paths, Homebrew). This path and pairing codes are not included in host sync or configuration exports. Existing TCP ADB endpoints are supported with an explicit port; the app does not enable `adb tcpip` or bundle adb.

Quick Connect and the Hosts search accept `adb usb:R58M1234ABC`, `adb tcp:192.0.2.10:44643`, or `adb tcp:[2001:db8::7]:37123`. Select the candidate to connect; temporary targets are not saved automatically. Saved ADB hosts support history reconnect and workspace restoration; restored panes wait for an explicit connection action. Files open in the Android device panel, which also retains screen mirroring. Upgrade every sync client before sharing host records containing the new ADB protocol. Older clients cannot read ADB records; before downgrading, back up the vault and export compatible configurations without ADB. Do not overwrite a newer sync container with an older client.

### Build from Source

**Prerequisites**: Rust stable toolchain (Edition 2024 support, install via [rustup.rs](https://rustup.rs/)).

```bash
# Clone the repository
git clone https://github.com/WoChen5770/Pipit-Term.git
cd Pipit-Term

# Run the desktop application (release mode recommended for full GPU performance)
cargo run --release -p pipit-app --bin pipit-term

# Run workspace unit tests
cargo test --workspace --locked
```

### Packaging Installers

```bash
# macOS (.app bundle + DMG)
./scripts/package-macos.sh

# Windows (Inno Setup installer + portable ZIP)
./scripts/package-windows.ps1
```

---

## 🏗️ Architecture

Pipit Term is structured as a modular **15-crate Rust workspace** with a strict separation between **GPUI presentation crates** and **UI-agnostic core, protocol, cryptography, and AI/MCP crates**:

```mermaid
flowchart TB
    subgraph UI["Presentation Layer (GPUI)"]
        app["pipit-app<br/>Desktop Entrypoint & Menus"]
        ui["pipit-ui<br/>Workbench, Settings, SFTP, Snippets, Notes"]
        tgpui["pipit-terminal-gpui<br/>GPU Grid & Typography Renderer"]
        dgpui["pipit-desktop-gpui<br/>Native RDP/VNC Framebuffer View"]
    end

    subgraph Services["AI, Automation & Sync Layer"]
        ai["pipit-ai<br/>Multi-Provider LLM, Redaction & Risk Engine"]
        mcp["pipit-mcp<br/>26-Tool Streamable HTTP / Stdio / Headless Server"]
        sync["pipit-sync<br/>3-Way Merge E2EE Cloud Sync"]
        updater["pipit-updater<br/>Self-Updater"]
    end

    subgraph Protocols["Protocol & Operations Layer"]
        term["pipit-terminal<br/>alacritty_terminal, Sixel, ZMODEM, TRZSZ, Recording"]
        trans["pipit-transport<br/>Local PTY, SSH, SFTP, Mosh, Telnet, Serial, Tunnels"]
        desk["pipit-desktop<br/>IronRDP & VNC Engines"]
        ops["pipit-remote-ops<br/>Metrics, Processes, Ports, Docker/Podman"]
        adb["pipit-android<br/>ADB Shell, Files & Mirroring"]
    end

    subgraph Foundation["Foundation & Security Layer"]
        vault["pipit-vault<br/>Argon2id + AES-256-GCM SQLite Vault & Biometrics"]
        core["pipit-core<br/>Models, Settings, Importers, Deep Links"]
    end

    app --> ui
    app --> updater
    ui --> tgpui
    ui --> dgpui
    ui --> ai
    ui --> mcp
    ui --> sync
    ui --> ops
    ui --> adb
    tgpui --> term
    dgpui --> desk
    mcp --> trans
    mcp --> ops
    mcp --> desk
    sync --> vault
    ai --> core
    term --> core
    trans --> core
    vault --> core
```

<details>
<summary><b>Explore All 15 Workspace Crates</b></summary>

| Crate | Responsibility |
| :--- | :--- |
| `pipit-app` | Desktop application binary (`pipit-term`), native menus, keybindings, deep-link routing |
| `pipit-ui` | Full GPUI Workbench UI, host inventory, split panes, SFTP browser, editor window, snippets, notes, settings |
| `pipit-terminal-gpui` | Hardware-accelerated terminal grid renderer, bundled font loader, URL/IP detection |
| `pipit-desktop-gpui` | Native GPUI remote desktop canvas & input forwarding for RDP / VNC |
| `pipit-terminal` | `alacritty_terminal` engine wrapper, command blocks, OSC shell integration, Sixel, ZMODEM, TRZSZ, recording |
| `pipit-transport` | `portable-pty`, pure-Rust `russh` / `russh-sftp`, ProxyJump, TOTP, X11, tunnels, Mosh, Telnet, Serial, ET, tmux |
| `pipit-desktop` | `IronRDP` and VNC protocol sessions & BGRA framebuffer pipeline |
| `pipit-remote-ops` | Remote system telemetry, GPU/accelerator probes, process/port management, Docker/Podman containers |
| `pipit-android` | Android ADB discovery, wireless pairing, shell, file browser, and mirroring |
| `pipit-ai` | Multi-provider LLM client, secret redaction, 4-tier command risk classifier, AI review & audit log |
| `pipit-mcp` | Standalone & embedded MCP server (`pipit-mcp`), 26 tools, Streamable HTTP/IPC/Stdio, config exporter |
| `pipit-vault` | Zero-knowledge `Argon2id` + `AES-256-GCM` SQLite vault, Touch ID / Windows Hello unlock, local history |
| `pipit-sync` | Encrypted 3-way merge cloud sync (WebDAV, Gist, GitLab, Gitea, S3/R2, Google Drive) |
| `pipit-updater` | Release checking and safe binary update installer |
| `pipit-core` | Shared domain types, settings store, portable bundles, 7 third-party config importers |

</details>

---

## ⌨️ Keyboard Shortcuts

| Action | macOS | Windows / Linux |
| :--- | :--- | :--- |
| Quick Connect | <kbd>⌘</kbd> + <kbd>K</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>K</kbd> |
| Command Palette | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> |
| New Local Terminal Tab | <kbd>⌘</kbd> + <kbd>T</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>T</kbd> |
| Split Pane Right / Down | <kbd>⌘</kbd> + <kbd>D</kbd> / <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> / <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> |
| Toggle Broadcast Input | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> |
| Toggle Remote Files (SFTP) | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> |
| Open Snippets Library | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> |
| Fill Vault Credential | <kbd>⌘</kbd> + <kbd>⌥</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>P</kbd> |
| Start / Stop Session Recording | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> |
| Lock / Unlock Vault | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> |
| Find in Terminal | <kbd>⌘</kbd> + <kbd>F</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>F</kbd> |
| Toggle Sidebar / Hosts Home | <kbd>⌘</kbd> + <kbd>B</kbd> / <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>B</kbd> / <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> |
| Zoom In / Out / Reset | <kbd>⌘</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> | <kbd>Ctrl</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> |
| Open Preferences | <kbd>⌘</kbd> + <kbd>,</kbd> | <kbd>Ctrl</kbd> + <kbd>,</kbd> |

---

## 📊 Repository Pulse

<div align="center">

![Last Commit](https://img.shields.io/github/last-commit/WoChen5770/Pipit-Term?style=for-the-badge&logo=github&color=6E9BFF)
![Top Language](https://img.shields.io/github/languages/top/WoChen5770/Pipit-Term?style=for-the-badge&logo=rust&logoColor=white&color=DEA584)
![Code Size](https://img.shields.io/github/languages/code-size/WoChen5770/Pipit-Term?style=for-the-badge&color=38BDF8)
![Open Issues](https://img.shields.io/github/issues/WoChen5770/Pipit-Term?style=for-the-badge&color=F59E0B)
![Pull Requests](https://img.shields.io/github/issues-pr/WoChen5770/Pipit-Term?style=for-the-badge&color=10B981)
![Downloads](https://img.shields.io/github/downloads/WoChen5770/Pipit-Term/total?style=for-the-badge&color=8B5CF6)

</div>

---

## 📈 Star History

If **Pipit Term** helps your daily workflow, consider giving it a ⭐ on GitHub!

<div align="center">
  <a href="https://www.star-history.com/#WoChen5770/Pipit-Term&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=WoChen5770/Pipit-Term&type=Date&theme=dark" />
      <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=WoChen5770/Pipit-Term&type=Date" />
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=WoChen5770/Pipit-Term&type=Date" width="90%" />
    </picture>
  </a>
</div>

---

## 🤝 Contributing & Community

Contributions, bug reports, theme submissions, and feature ideas are warmly welcome!

1. Fork the repository and create your feature branch (`git checkout -b feat/amazing-feature`).
2. Verify formatting and tests pass (`cargo test --workspace --locked`).
3. Open a Pull Request describing your changes clearly.

### Contributors

<div align="center">
  <a href="https://github.com/WoChen5770/Pipit-Term/graphs/contributors">
    <img src="https://contrib.rocks/image?repo=WoChen5770/Pipit-Term" alt="Contributors" />
  </a>
</div>

### Stargazers & Forkers

<div align="center">
  <a href="https://github.com/WoChen5770/Pipit-Term/stargazers">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://reporoster.com/stars/dark/WoChen5770/Pipit-Term" />
      <source media="(prefers-color-scheme: light)" srcset="https://reporoster.com/stars/WoChen5770/Pipit-Term" />
      <img alt="Stargazers" src="https://reporoster.com/stars/WoChen5770/Pipit-Term" />
    </picture>
  </a>
  <br />
  <a href="https://github.com/WoChen5770/Pipit-Term/network/members">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://reporoster.com/forks/dark/WoChen5770/Pipit-Term" />
      <source media="(prefers-color-scheme: light)" srcset="https://reporoster.com/forks/WoChen5770/Pipit-Term" />
      <img alt="Forkers" src="https://reporoster.com/forks/WoChen5770/Pipit-Term" />
    </picture>
  </a>
</div>

---

## 📄 License & Acknowledgments

Pipit Term is open-source software licensed under the **MIT License** (see [`LICENSE`](LICENSE)).

Bundled operating-system marks retain their original colors and respective owners' rights; sources and brand-use information are recorded in [`assets/host-systems/README.md`](assets/host-systems/README.md).

Built on the shoulders of the Rust open-source ecosystem, including **GPUI / gpui-kit**, **alacritty_terminal**, **russh**, **IronRDP**, **Argon2**, and the open-source typeface families documented in [`assets/fonts/README.md`](assets/fonts/README.md).

<div align="center">
  <br />
  <a href="#readme-top">⬆️ Back to Top</a>
  <br /><br />
  <img src="https://capsule-render.vercel.app/api?type=waving&color=0:0F172A,50:3B82F6,100:14B8A6&height=96&section=footer" width="100%" alt="Footer Wave" />
</div>
