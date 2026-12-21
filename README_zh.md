<a id="readme-top"></a>

<div align="center">

<img src="assets/icons/pipit-term-1024.png" alt="Pipit Term Logo" width="116" />

# Pipit Term

**基于纯 Rust + GPUI 构建的 GPU 加速、AI 原生桌面终端与远程运维工作台。**

[![Typing SVG](https://readme-typing-svg.demolab.com?font=JetBrains+Mono&weight=500&size=15&duration=2800&pause=1400&color=6E9BFF&center=true&vCenter=true&width=760&height=34&lines=SSH+%C2%B7+SFTP+%C2%B7+RDP+%C2%B7+VNC+%C2%B7+Mosh+%C2%B7+Serial+%C2%B7+Telnet+%C2%B7+Android+ADB;Argon2id+%2B+AES-256-GCM+%E9%9B%B6%E7%9F%A5%E8%AF%86%E5%8A%A0%E5%AF%86%E4%BF%9D%E9%99%A9%E5%BA%93+%26+%E5%A4%9A%E4%BA%91+E2EE+%E5%90%8C%E6%AD%A5;%E5%86%85%E7%BD%AE+AI+%E5%8A%A9%E6%89%8B+%26+26+%E5%B7%A5%E5%85%B7+MCP+%E6%9C%8D%E5%8A%A1%EF%BC%8C%E8%B5%8B%E8%83%BD+Agent+%E8%BF%90%E7%BB%B4;%E7%BA%AF+Rust+%2B+GPUI+%E5%8E%9F%E7%94%9F%E6%9E%81%E9%80%9F%E4%BD%93%E9%AA%8C%EF%BC%8C%E6%94%AF%E6%8C%81+macOS+%E4%B8%8E+Windows)](https://github.com/WoChen5770/Pipit-Term)

<p>
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

<p>
  <a href="https://github.com/WoChen5770/Pipit-Term/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/WoChen5770/Pipit-Term/ci.yml?branch=main&style=flat-square&logo=githubactions&logoColor=white&label=CI" alt="CI 状态" /></a>
  <a href="https://github.com/WoChen5770/Pipit-Term/releases"><img src="https://img.shields.io/github/v/release/WoChen5770/Pipit-Term?include_prereleases&style=flat-square&logo=github&label=Release&color=6E9BFF" alt="最新版本" /></a>
  <a href="https://github.com/WoChen5770/Pipit-Term/stargazers"><img src="https://img.shields.io/github/stars/WoChen5770/Pipit-Term?style=flat-square&logo=github&color=F5A623" alt="GitHub Stars" /></a>
  <a href="https://github.com/WoChen5770/Pipit-Term/network/members"><img src="https://img.shields.io/github/forks/WoChen5770/Pipit-Term?style=flat-square&logo=git&color=4ECDC4" alt="GitHub Forks" /></a>
  <img src="https://img.shields.io/badge/Rust-Edition_2024-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust Edition 2024" />
  <img src="https://img.shields.io/badge/Platform-macOS_%7C_Windows-334155?style=flat-square&logo=apple&logoColor=white" alt="支持平台" />
  <img src="https://img.shields.io/badge/MCP-26_Tools-7C3AED?style=flat-square" alt="MCP 26 工具" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-22C55E?style=flat-square" alt="MIT 协议" /></a>
</p>

<p>
  <a href="#-核心特性">核心特性</a> •
  <a href="#-界面预览">界面预览</a> •
  <a href="#-mcp-服务接入">MCP 服务</a> •
  <a href="#-安装与构建">安装与构建</a> •
  <a href="#-项目架构">项目架构</a> •
  <a href="#-快捷键一览">快捷键</a> •
  <a href="#-star-增长趋势">Star 趋势</a>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/hero-dark-zh.png" />
  <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/hero-light-zh.png" />
  <img src="assets/screenshots/hero-dark-zh.png" alt="Pipit Term 主机工作台" width="100%" />
</picture>

</div>

---

## ✨ 为什么选择 Pipit Term？

在日常开发与基础设施运维中，工程师往往不得不在终端模拟器、SSH 客户端、SFTP 工具、RDP/VNC 远程桌面、密码管理器、主机监控面板和 AI 编程助手之间频繁切换。

**Pipit Term** 将完整的远程运维工作流融为一体——基于 **纯 Rust**、**GPUI** 硬件加速渲染与 **alacritty_terminal** 终端引擎打造，集超低延迟渲染、零知识加密保险库、多协议远程连接与原生 **Model Context Protocol (MCP)** 服务于一身，让你与 AI Agent 都能在受控边界内高效协同运维。

---

## 🚀 核心特性

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🌐 全协议远程连接</h3>
      <ul>
        <li><strong>终端与命令行</strong>：原生支持本地 PTY、纯 Rust <strong>SSH</strong>（<code>russh</code>）、<strong>Mosh</strong>、<strong>Telnet</strong> 与 <strong>串口（Serial）</strong>（支持调制解调器）。</li>
        <li><strong>高级 SSH 能力</strong>：多级跳板机（<code>ProxyJump</code>）、TOTP / 2FA 动态口令、X11 转发、端口转发隧道、漫游重连 / Eternal Terminal 及 <code>tmux</code> 集成。</li>
        <li><strong>原生远程桌面</strong>：内置 GPU 渲染的 <strong>RDP</strong>（基于 <code>IronRDP</code>，支持 NLA）与 <strong>VNC</strong> 客户端，支持经由 SSH 跳板机隧道访问。</li>
        <li><strong>Android ADB</strong>：支持 USB 与无线 ADB Shell、设备文件浏览与投屏镜像。</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>⚡ GPU 加速终端与极致交互</h3>
      <ul>
        <li><strong>原生高帧率渲染</strong>：GPUI 原生 GPU 渲染管线 + <code>alacritty_terminal</code> VT 解析引擎，支持 Sixel 图像协议。</li>
        <li><strong>高效多窗格工作流</strong>：自由分屏、工作区、多窗格<strong>广播输入</strong>、Shell 集成、命令块、行级时间戳、关键词高亮以及会话录像与回放。</li>
        <li><strong>开箱即用的编程字体</strong>：内置 6 款精选等宽字体（JetBrains Mono、Fira Code、Hack、IBM Plex Mono、Source Code Pro、Inconsolata）并自带 Nerd Font 图标回退与 CJK 中文渲染优化。</li>
        <li><strong>主题与双语体验</strong>：内置 4 套高对比度主题（<strong>Cloud 云白</strong>、<strong>Linen 亚麻</strong>、<strong>Graphite 石墨</strong>、<strong>Abyss 深海</strong>），支持导入 <code>.itermcolors</code> / <code>.json</code>，原生中英双语界面。</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🤖 AI 助手与 26 工具 MCP 服务</h3>
      <ul>
        <li><strong>多模型协议支持</strong>：原生接入 OpenAI Chat/兼容网关、OpenAI Responses、Anthropic、Gemini、DeepSeek 与本地 Ollama。</li>
        <li><strong>纵深安全防线</strong>：终端上下文自动脱敏、四级命令风险评估（<code>Low</code> → <code>Critical</code>）、交互式审批队列与本地命令审计日志。</li>
        <li><strong>原生 MCP 桥接服务</strong>：内置 Streamable HTTP（<code>127.0.0.1:19222/mcp</code>）、Stdio 以及无头模式 <code>pipit-mcp</code>，共暴露 <strong>26 个标准工具</strong>，覆盖终端执行、SFTP/文件传输、远程监控/容器、笔记/片段与远程桌面截屏操控。</li>
        <li><strong>细粒度权限控制</strong>：按主机范围授权并支持四种策略（只读 / 每次询问 / AI 自动审批 / 全部允许），支持一键导出 Claude Code、Codex、Cursor 与 VS Code 配置。</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>🔐 零知识加密保险库与多云 E2EE 同步</h3>
      <ul>
        <li><strong>本地强加密架构</strong>：<code>Argon2id</code> 密钥派生 + 信封加密 + <code>AES-256-GCM</code> SQLite 保险库，敏感内存自动清零（<code>zeroize</code>）。</li>
        <li><strong>系统生物识别解锁</strong>：原生支持 macOS <strong>Touch ID</strong> 与 Windows <strong>Windows Hello</strong> 快速解锁。</li>
        <li><strong>6 大云同步后端</strong>：基于三路合并（3-Way Merge）的端到端加密同步，支持 <strong>WebDAV</strong>、<strong>GitHub Gist</strong>、<strong>GitLab</strong>、<strong>Gitea / Forgejo / Gogs</strong>、<strong>S3 / Cloudflare R2 / MinIO</strong> 与 <strong>Google Drive</strong>。</li>
        <li><strong>按类精细同步</strong>：可独立开关主机分组、凭据密钥、Known Hosts、快捷片段、笔记、AI 密钥与 MCP 令牌的云端同步。</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>📁 SFTP、ZMODEM、TRZSZ 与远程运维</h3>
      <ul>
        <li><strong>全能文件传输</strong>：集成侧栏 SFTP 文件管理器、ZMODEM / TRZSZ 协议传输、队列任务管理，并内置带语法高亮的独立<strong>远程文件编辑器窗口</strong>。</li>
        <li><strong>实时主机遥测</strong>：直接在主机列表与会话面板查看 CPU、内存、磁盘、网络与 GPU / 加速器指标。</li>
        <li><strong>系统与容器运维</strong>：内置远程进程管理、监听端口检查，以及 Docker / Podman 容器生命周期操作、实时日志与资源统计。</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>📚 个人资产库与一键迁移</h3>
      <ul>
        <li><strong>参数化快捷片段</strong>：支持文件夹分类、<code>{{变量:默认值}}</code> 占位符，以及终端内输入 <code>触发词 + Tab</code> 极速展开。</li>
        <li><strong>Markdown 运维笔记</strong>：支持将排障手册直接关联到主机资产，并随加密保险库跨设备同步。</li>
        <li><strong>7 款主流客户端一键导入</strong>：开箱支持从 <strong>Xshell</strong>、<strong>WindTerm</strong>、<strong>Termius</strong>、<strong>MobaXterm</strong>、<strong>Tabby</strong>、<strong>WinSCP</strong> 与 <strong>Remote Desktop Manager (RDM)</strong> 无痛迁移配置。</li>
      </ul>
    </td>
  </tr>
</table>

---

## 📸 界面预览

### 活跃 SSH 终端会话 & 快捷片段库

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/terminal-session.png" alt="SSH 终端会话" />
      <p align="center"><sub><b>GPU 加速 SSH 终端</b> — 清晰语法配色、IP/URL 识别高亮、状态栏与右侧 AI / SFTP 工具栏。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/snippets-library.png" alt="快捷片段库" />
      <p align="center"><sub><b>快捷片段库</b> — 分组管理命令模板，支持 <code>触发词 + Tab</code> 展开与参数占位符预览。</sub></p>
    </td>
  </tr>
</table>

### 四套精选内置主题（浅色 & 深色）

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/hero-dark-zh.png" alt="Graphite 石墨深色主题" />
      <p align="center"><sub><b>Graphite 石墨</b>（默认深色）— 多级嵌套分组、系统图标与实时指标入口。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/theme-abyss.png" alt="Abyss 深海主题" />
      <p align="center"><sub><b>Abyss 深海</b>（青蓝深色）— 低眩光深海质感配合薄荷绿强调色。</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/hero-light-zh.png" alt="Cloud 云白浅色主题" />
      <p align="center"><sub><b>Cloud 云白</b>（默认浅色）— 高密度紧凑列表视图，轻松驾驭大规模主机资产。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/theme-linen.png" alt="Linen 亚麻浅色主题" />
      <p align="center"><sub><b>Linen 亚麻</b>（暖纸浅色）— 柔和护眼的暖调纸感配色搭配翡翠绿点缀。</sub></p>
    </td>
  </tr>
</table>

### 偏好设置、AI 助手、MCP 服务与端到端云同步

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-appearance.png" alt="外观与主题设置" />
      <p align="center"><sub><b>外观与主题工作坊</b> — 实时切换主题、全局强调色、界面字号与圆角风格。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-terminal.png" alt="终端排版与字体设置" />
      <p align="center"><sub><b>终端字体与排版</b> — 内置 6 款编程字体实时预览，支持连字与字符宽度微调。</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-mcp.png" alt="MCP 服务设置" />
      <p align="center"><sub><b>原生 MCP 服务</b> — 本地 HTTP/Stdio 桥接、Bearer Token 轮换、访问策略与逐主机授权。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-ai.png" alt="AI 助手设置" />
      <p align="center"><sub><b>AI 助手设置</b> — 6 种主流模型协议、敏感输出自动脱敏与命令审计日志留存。</sub></p>
    </td>
  </tr>
</table>

<details>
<summary><b>查看更多截图 — 端到端加密云同步配置</b></summary>
<br />
<p align="center">
  <img src="assets/screenshots/preferences-cloud.png" alt="数据与云同步设置" width="82%" />
  <br />
  <sub><b>数据与云同步</b> — 支持 WebDAV、GitHub Gist、GitLab、Gitea、S3/R2 与 Google Drive 多端加密同步。</sub>
</p>
</details>

---

## 🤖 MCP 服务接入

Pipit Term 内置完整的 **Model Context Protocol (MCP)** 服务端（`pipit-mcp` 及应用内桥接服务），跨 6 大类别共提供 **26 个工具**：

| 类别 | 可用工具 |
| :--- | :--- |
| **核心发现** | `list_sessions`, `list_hosts`, `session_open`, `tool_output_read` |
| **终端交互** | `terminal_read`, `terminal_exec`, `terminal_exec_many`, `terminal_start`, `terminal_poll`, `terminal_stop`, `terminal_send` |
| **文件与传输** | `sftp_list`, `sftp_read`, `sftp_write`, `sftp_manage`, `file_transfer_start`, `file_transfer_control` |
| **远程运维** | `remote_metrics`, `remote_system`, `remote_containers`, `tunnel_list` |
| **工作区资产** | `note_query`, `note_edit`, `snippet_query` |
| **远程桌面** | `desktop_screenshot`, `desktop_act` |

在 **偏好设置 → MCP 服务** 中启用本地桥接后，即可一键复制配置接入主流 AI 客户端：

<details open>
<summary><b>Claude Code（Streamable HTTP）</b></summary>

```bash
claude mcp add --transport http \
  --header "Authorization: Bearer <你的-pipit-token>" \
  pipit-term http://127.0.0.1:19222/mcp
```

</details>

<details>
<summary><b>Codex CLI（<code>~/.codex/config.toml</code>）</b></summary>

```toml
[mcp_servers.pipit-term]
url = "http://127.0.0.1:19222/mcp"
http_headers = { Authorization = "Bearer <你的-pipit-token>" }
```

</details>

<details>
<summary><b>Cursor / Claude Desktop / VS Code（Stdio 或无头模式）</b></summary>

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

无需启动图形界面即可运行的无头模式（Headless）：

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

## 📦 安装与构建

### 下载预编译安装包

前往 [GitHub Releases](https://github.com/WoChen5770/Pipit-Term/releases) 获取对应平台的最新安装包：

| 平台 | 安装包文件 | 系统要求 |
| :--- | :--- | :--- |
| **macOS (Apple Silicon)** | `Pipit-Term-<ver>-macos-arm64.dmg` | macOS 13.0+ (Ventura 及以上) |
| **Windows (x86_64)** | `Pipit-Term-<ver>-windows-x86_64-setup.exe` | Windows 10 / 11 (64 位) |
| **Windows 便携版 (x86_64)** | `Pipit-Term-<ver>-windows-x86_64-portable.zip` | Windows 10 / 11 (64 位) |

> [!TIP]
> Pipit Term 会自动注册 `pipit://`、`ssh://` 与 `telnet://` 协议深链接，可直接从浏览器、文档或告警工单中一键唤起会话。

### Windows 系统托盘

在「系统配置 → 通用」开启「关闭窗口时最小化到系统托盘」后，点击主窗口关闭按钮或按 **Alt+F4** 会隐藏窗口，保持会话和文件传输在后台运行。该选项默认关闭，修改后立即生效。点击托盘图标可恢复工作台，右键菜单提供「显示主窗口」和「退出 Pipit Term」。关闭此选项会恢复已隐藏的主窗口并移除托盘图标。

### Android ADB 连接

安装 [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools)，然后选择「新建主机 → ADB」。USB 连接使用完整设备序列号，需要开启 USB 调试并在设备上确认授权。无线连接填写 Android「无线调试」页显示的主机和**连接端口**；Android 11+ 首次连接可展开「配对设备」，填写单独的配对端口和六位配对码。保存主机不要求设备在线。

「ADB 工具 → 选择路径」可设置本机程序，也可保留自动检测（`PIPIT_ADB`、PATH、Android SDK 目录和 Homebrew）。本机路径、配对码和 ADB 密钥不随主机同步或配置导出。已有传统 TCP ADB 服务可填写实际端口连接，应用不自动开启 `adb tcpip`，也不内置下载 adb。

主机页搜索和快速连接支持 `adb usb:R58M1234ABC`、`adb tcp:192.0.2.10:44643` 或 `adb tcp:[2001:db8::7]:37123`，选中候选后连接，临时目标不会自动保存。已保存 ADB 主机支持历史重连和工作区恢复；恢复布局后需要手动连接。文件入口复用 Android 设备面板，投屏入口继续保留。含新增 ADB 协议记录的主机同步要求所有参与客户端升级到支持版本。旧版无法读取 ADB 记录；回滚前先备份保险库并导出不含 ADB 的兼容配置，不要用旧版覆盖新版同步容器。

### 从源码编译

**环境要求**：Rust Stable 工具链（支持 Edition 2024，可通过 [rustup.rs](https://rustup.rs/) 安装）。

```bash
# 克隆仓库
git clone https://github.com/WoChen5770/Pipit-Term.git
cd Pipit-Term

# 启动桌面应用（建议使用 --release 获得最佳 GPU 渲染性能）
cargo run --release -p pipit-app --bin pipit-term

# 运行全工作区单元测试
cargo test --workspace --locked
```

### 打包发布产物

```bash
# macOS（生成 .app 与 DMG 镜像）
./scripts/package-macos.sh

# Windows（生成 Inno Setup 安装程序与便携版 ZIP）
./scripts/package-windows.ps1
```

---

## 🏗️ 项目架构

Pipit Term 采用模块化 **15-Crate Rust Workspace** 架构，严格隔离 **GPUI 表现层** 与 **UI 无关的核心协议、安全加密及 AI/MCP 层**：

```mermaid
flowchart TB
    subgraph UI["表现层 (GPUI)"]
        app["pipit-app<br/>桌面入口、菜单与快捷键"]
        ui["pipit-ui<br/>工作台、设置、SFTP、片段、笔记"]
        tgpui["pipit-terminal-gpui<br/>GPU 终端网格与字体渲染"]
        dgpui["pipit-desktop-gpui<br/>原生 RDP/VNC 帧缓冲视图"]
    end

    subgraph Services["AI、自动化与同步层"]
        ai["pipit-ai<br/>多模型路由、脱敏与风险分级"]
        mcp["pipit-mcp<br/>26 工具 HTTP / Stdio / Headless 服务"]
        sync["pipit-sync<br/>三路合并 E2EE 多云同步"]
        updater["pipit-updater<br/>自动更新安装器"]
    end

    subgraph Protocols["协议与运维层"]
        term["pipit-terminal<br/>alacritty_terminal、Sixel、ZMODEM、TRZSZ、录像"]
        trans["pipit-transport<br/>PTY、SSH、SFTP、Mosh、Telnet、Serial、隧道"]
        desk["pipit-desktop<br/>IronRDP 与 VNC 引擎"]
        ops["pipit-remote-ops<br/>主机指标、进程端口、Docker/Podman"]
        adb["pipit-android<br/>ADB Shell、文件与投屏"]
    end

    subgraph Foundation["基础与安全层"]
        vault["pipit-vault<br/>Argon2id + AES-256-GCM SQLite 保险库与生物解锁"]
        core["pipit-core<br/>核心模型、配置存储、导入器、深链接"]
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
<summary><b>查看全部 15 个 Workspace Crate 说明</b></summary>

| Crate | 职责说明 |
| :--- | :--- |
| `pipit-app` | 桌面主程序（`pipit-term`）、系统菜单、全局快捷键、深链接路由 |
| `pipit-ui` | 完整 GPUI 工作台界面、主机资产库、分屏、SFTP 抽屉、远程编辑器、片段/笔记与偏好设置 |
| `pipit-terminal-gpui` | 硬件加速终端网格绘制、内置字体加载、URL/IP 点击识别 |
| `pipit-desktop-gpui` | RDP / VNC 原生 GPUI 画布渲染与键鼠事件转发 |
| `pipit-terminal` | `alacritty_terminal` 封装、命令块、OSC Shell 集成、Sixel、ZMODEM、TRZSZ 与会话录像 |
| `pipit-transport` | `portable-pty`、纯 Rust `russh` / `russh-sftp`、跳板机、TOTP、X11、端口隧道、Mosh、Telnet、Serial、ET 与 tmux |
| `pipit-desktop` | `IronRDP` 与 VNC 协议实现及 BGRA 帧缓冲处理 |
| `pipit-remote-ops` | 远程主机性能遥测、GPU/加速器识别、进程与端口管理、Docker/Podman 容器运维 |
| `pipit-android` | Android ADB 设备发现、无线连接、Shell、文件管理与屏幕镜像 |
| `pipit-ai` | 多协议大模型客户端、敏感信息脱敏、四级命令风险评估、AI 复核与审计日志 |
| `pipit-mcp` | 独立与内嵌 MCP 服务端（`pipit-mcp`）、26 工具实现、Streamable HTTP/IPC/Stdio 与配置导出 |
| `pipit-vault` | 零知识 `Argon2id` + `AES-256-GCM` SQLite 保险库、Touch ID / Windows Hello 解锁与本地历史 |
| `pipit-sync` | 端到端加密三路合并同步引擎（WebDAV、Gist、GitLab、Gitea、S3/R2、Google Drive） |
| `pipit-updater` | 版本更新检查与安全替换安装器 |
| `pipit-core` | 共享领域类型、设置存储、便携包编解码与 7 款第三方客户端导入器 |

</details>

---

## ⌨️ 快捷键一览

| 操作 | macOS | Windows / Linux |
| :--- | :--- | :--- |
| 快速连接 | <kbd>⌘</kbd> + <kbd>K</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>K</kbd> |
| 命令面板 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> |
| 新建本地终端标签 | <kbd>⌘</kbd> + <kbd>T</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>T</kbd> |
| 向右 / 向下分屏 | <kbd>⌘</kbd> + <kbd>D</kbd> / <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> / <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> |
| 开关多窗格广播输入 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> |
| 打开 / 关闭远程文件（SFTP） | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> |
| 打开快捷片段库 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> |
| 填充保险库凭据 | <kbd>⌘</kbd> + <kbd>⌥</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>P</kbd> |
| 开始 / 停止会话录像 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> |
| 锁定 / 解锁保险库 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> |
| 在终端中查找 | <kbd>⌘</kbd> + <kbd>F</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>F</kbd> |
| 开关侧边栏 / 主机首页 | <kbd>⌘</kbd> + <kbd>B</kbd> / <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>B</kbd> / <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> |
| 放大 / 缩小 / 重置字号 | <kbd>⌘</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> | <kbd>Ctrl</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> |
| 打开偏好设置 | <kbd>⌘</kbd> + <kbd>,</kbd> | <kbd>Ctrl</kbd> + <kbd>,</kbd> |

---

## 📊 仓库动态指标

<div align="center">

![最近提交](https://img.shields.io/github/last-commit/WoChen5770/Pipit-Term?style=for-the-badge&logo=github&color=6E9BFF)
![主要语言](https://img.shields.io/github/languages/top/WoChen5770/Pipit-Term?style=for-the-badge&logo=rust&logoColor=white&color=DEA584)
![代码体积](https://img.shields.io/github/languages/code-size/WoChen5770/Pipit-Term?style=for-the-badge&color=38BDF8)
![开放 Issue](https://img.shields.io/github/issues/WoChen5770/Pipit-Term?style=for-the-badge&color=F59E0B)
![Pull Requests](https://img.shields.io/github/issues-pr/WoChen5770/Pipit-Term?style=for-the-badge&color=10B981)
![总下载量](https://img.shields.io/github/downloads/WoChen5770/Pipit-Term/total?style=for-the-badge&color=8B5CF6)

</div>

---

## 📈 Star 增长趋势

如果 **Pipit Term** 对你的日常开发与运维工作有帮助，欢迎点亮一颗 ⭐ 支持项目持续演进！

<div align="center">
  <a href="https://www.star-history.com/#WoChen5770/Pipit-Term&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=WoChen5770/Pipit-Term&type=Date&theme=dark" />
      <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=WoChen5770/Pipit-Term&type=Date" />
      <img alt="Star History 趋势图" src="https://api.star-history.com/svg?repos=WoChen5770/Pipit-Term&type=Date" width="90%" />
    </picture>
  </a>
</div>

---

## 🤝 参与贡献与社区

非常欢迎提交 Issue、主题配色、文档改进与 Pull Request！

1. Fork 本仓库并创建你的特性分支（`git checkout -b feat/amazing-feature`）。
2. 确保工作区构建与测试全部通过（`cargo test --workspace --locked`）。
3. 提交 Pull Request 并简要说明改动背景与验证方式。

### 贡献者

<div align="center">
  <a href="https://github.com/WoChen5770/Pipit-Term/graphs/contributors">
    <img src="https://contrib.rocks/image?repo=WoChen5770/Pipit-Term" alt="贡献者墙" />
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

## 📄 开源协议与致谢

Pipit Term 基于 **MIT License** 开源（详见 [`LICENSE`](LICENSE)）。

感谢 Rust 开源生态与众多优秀项目的支撑，包括 **GPUI / gpui-kit**、**alacritty_terminal**、**russh**、**IronRDP**、**Argon2**，以及 [`assets/fonts/README.md`](assets/fonts/README.md) 中收录的开源编程字体项目。

<div align="center">
  <br />
  <a href="#readme-top">⬆️ 返回顶部</a>
  <br /><br />
  <img src="https://capsule-render.vercel.app/api?type=waving&color=0:0F172A,50:3B82F6,100:14B8A6&height=96&section=footer" width="100%" alt="页脚波浪装饰" />
</div>
