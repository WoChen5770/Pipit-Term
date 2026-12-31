# File Transfers & Remote Operations

English · [简体中文](zh/file-transfer-and-ops.md) · [Back to README](../README.md)

PipitTerm combines non-intrusive file transfer protocols with live remote host telemetry, system inspection, and container operations—all over your existing SSH connections without installing remote agents.

---

## SFTP & Automatic SCP Fallback

When opening the file workspace or starting a file transfer on an SSH session:

1. **SFTP First**: On first connection, PipitTerm negotiates the standard SFTP subsystem—and probes common `sftp-server` binary locations when the subsystem alias is unavailable.
2. **Zero-Install SCP Fallback**: If SFTP cannot be initialized (common on minimal appliances, routers, embedded Linux, or restricted hosts), PipitTerm automatically falls back to traditional **SCP** over the same authenticated SSH connection without installing anything remotely.
3. **Per-Host Protocol Memory & Quick Switching**: Once a protocol succeeds, PipitTerm saves it to the host's profile (`SFTP` or `SCP`) so subsequent connections use that protocol directly without re-probing. You can switch between **SFTP** and **SCP** directly from the file panel header (or configure it in Host settings). Automatic protocol memory preserves host edits saved while the connection was opening.

### SCP Mode Capabilities & Boundaries

- **Directory Browsing**: Requires a POSIX shell with GNU/BusyBox-compatible `stat` and `readlink`.
- **Transfers**: Supports both file and folder uploads/downloads; however, pausing a download in SCP mode restarts from the beginning on resume.
- **SFTP-Only Operations**: Revision-guarded remote editor saves, SSH key deployment, and in-place replacement of existing folders require SFTP.

---

## Streaming `tar` Acceleration & Transfer Workspace

For large directory trees with many small files, per-file SFTP round-trips are slow. PipitTerm accelerates directory transfers with **streaming `tar` batching**:

- **Archive Mode**: Configurable as **Auto**, **Always**, or **Per-File** (Never), with **1–8 concurrent upload jobs**.
- **Path Safety**: Archive extraction strictly validates paths and symlinks to prevent path traversal outside the target directory.
- **Workspace Ergonomics**:
  - Collapse the left **Files** panel to a narrow rail; use its **Expand Files** button to reopen it with the previous width and browsing state. The toggle shortcut is **⌘B** on macOS or **Ctrl+Shift+B** on Windows.
  - Drag-and-drop uploads directly into the SFTP panel.
  - Optional automatic directory refresh and **follow terminal working directory** (`cd` sync).
  - Integrated collapsible **Transfers** panel and searchable, paginated **Transfer History Center** displaying creation/update timestamps, sizes, progress, route tooltips, conflict resolution (skip/overwrite), and host-scoped cleanup.
- **Inline Terminal Transfers**: Built-in **ZMODEM** and **TRZSZ** support for jumping through bastion hosts where direct SFTP channels are blocked.
- **Standalone Remote File Editor**: Edit remote config files in a dedicated syntax-highlighted window with optimistic revision checking on save.

---

## Live Host Telemetry & Accelerator Monitoring

Without deploying Prometheus exporters or daemon agents, PipitTerm probes connected hosts on demand (with per-session caching, explicit refresh, and automatic cache wipe on session close or Vault lock):

- **Host Metrics**: Real-time CPU, memory, disk I/O and capacity, and network throughput—visible both inline in the host inventory and in the session monitor drawer.
- **GPU & NPU Accelerators**: Native telemetry parsing for **NVIDIA GPUs** (`nvidia-smi`) and **Huawei Ascend NPUs** (`npu-smi`), reporting model, memory utilization, compute utilization, temperature, and power draw.

---

## Processes, Ports, Tunnels & Containers

- **Processes & Listening Ports**: Searchable process table and listening socket inspector with detail views and guarded signals (`TERM` / `HUP` / `KILL`) backed by confirmation and stale-PID checks.
- **Docker / Podman & Compose**: List containers and Compose stacks, inspect metadata, follow/filter live logs, view resource stats, and run lifecycle actions (`start` / `stop` / `restart`).
- **SSH Port-Forwarding Tunnels**: Manage Local, Remote, and Dynamic (SOCKS) forwarding rules with live runtime state tracking and clean stop/teardown.
