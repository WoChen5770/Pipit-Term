<div align="center">

<img src="assets/icons/pipit-term-1024.png" alt="PipitTerm" width="88" />

# PipitTerm

**基于纯 Rust + GPUI 构建的原生远程运维工作台——面向真实生产环境、堡垒机接管、零知识多云同步与可控边界的 MCP 自动化。**

<p>
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

<p>
  <a href="https://github.com/WoChen5770/PipitTerm/releases"><img src="https://img.shields.io/github/v/release/WoChen5770/PipitTerm?include_prereleases&style=flat-square&color=3B82F6&label=Release" alt="最新版本" /></a>
  <a href="https://github.com/WoChen5770/PipitTerm/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/WoChen5770/PipitTerm/ci.yml?branch=main&style=flat-square&label=CI" alt="CI 状态" /></a>
  <img src="https://img.shields.io/badge/Rust-Edition_2024-DEA584?style=flat-square" alt="Rust Edition 2024" />
  <img src="https://img.shields.io/badge/Platform-macOS_%7C_Windows-334155?style=flat-square" alt="支持平台" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-22C55E?style=flat-square" alt="MIT 协议" /></a>
</p>

<p>
  <a href="#为什么选择-pipitterm">为什么选择</a> ·
  <a href="#核心能力">核心能力</a> ·
  <a href="#界面预览">界面预览</a> ·
  <a href="#mcp-快速接入">MCP 接入</a> ·
  <a href="#安装与构建">安装与构建</a> ·
  <a href="#项目架构">项目架构</a> ·
  <a href="#专题文档">专题文档</a>
</p>

<br />

<img src="assets/screenshots/hero-dark-zh.png" alt="PipitTerm 主机工作台" width="100%" />

</div>

---

## 为什么选择 PipitTerm

想要离开 **Xshell**、**SecureCRT**、**MobaXterm** 或 **Termius** 的运维与开发工程师，往往会撞上同一个断层：基于 Electron 的开源客户端内存偏重、难以接入公司堡垒机；而纯 GPU 本地终端缺少主机资产库、加密保险库、SFTP 工作台与 RDP/VNC 远程桌面。

**PipitTerm** 正是为了填平这一断层而生。基于纯 Rust、**GPUI** 硬件加速渲染、**alacritty_terminal**、**russh** 与 **IronRDP** 打造，将极速原生终端、企业堡垒机适配器、可私有化部署的零知识多云同步、无侵入主机遥测以及带纵深防线的 **26 工具 MCP 服务** 融于一体，并基于 **MIT 协议** 完全开源。

| 对比维度 | 商业闭源套件 *(Xshell / SecureCRT / Termius)* | Electron 开源客户端 *(Tabby / Electerm)* | 纯 GPU 本地终端 *(Alacritty / Ghostty / WezTerm)* | **PipitTerm** |
| :--- | :--- | :--- | :--- | :--- |
| **渲染引擎与体量** | 原生或混合架构（部分限于单平台） | Chromium + Node.js 运行时 | 原生 GPU 渲染 | **纯 Rust + GPUI + `alacritty_terminal`** |
| **协议与运维覆盖** | SSH + SFTP（桌面/监控因产品而异） | SSH + SFTP + 插件生态 | 仅本地终端（依赖手工配置） | **SSH、SFTP/SCP、RDP、VNC、Mosh、串口、Telnet、ADB + 遥测与容器** |
| **堡垒机与迁移成本** | 传统堡垒机默认对接目标 | 通常无法承接堡垒机客户端唤起 | 不适用 | **6 款堡垒机外部工具适配器 + 在线插件中心 + 20 款客户端一键导入** |
| **安全与数据主权** | 闭源；依赖厂商云或纯本地文件 | 取决于本地配置或第三方插件 | 明文 dotfiles | **Argon2id + AES-256-GCM 保险库 + 可私有化多目标 E2EE 同步** |
| **AI 与 Agent 控制面** | 基础能力或绑定厂商云端 | 依赖社区插件 | 无 / 外部封装 | **多服务商内置 AI + 26 工具 MCP（脱敏、四级风控、审批与审计）** |
| **开源协议与平台** | 商业闭源 / 订阅或买断 | 开源、跨平台 | 开源、跨平台 | **MIT 开源 · macOS (Apple Silicon) & Windows（安装版 + 便携版）** |

---

## 核心能力

### 1. 企业级连接、堡垒机接管与零痛迁移

- **全协议命令行与网络路由**：本地 PTY、纯 Rust **SSH**（`russh`，支持多级跳板机 `ProxyJump`、TOTP/2FA、X11 转发、本地/远端/动态端口隧道、兼容老旧网络设备的旧版 SSH 算法、Eternal Terminal / 漫游与 `tmux`）、**Mosh**（自适应本地回显预测与密码输入自动回滚）、**Telnet** 与 **串口（Serial）**（含调制解调器支持）。
- **原生远程桌面与设备连接**：内置 GPU 渲染的 **RDP**（基于 `IronRDP`，支持 NLA 与原生 `CLIPRDR` 文本/图片/文件剪贴板同步，可配置策略与安全上限）与 **VNC** 客户端，支持透明穿透 SSH 跳板机隧道；内置 **Android ADB** 支持（USB / 无线调试、Android 11+ 配对、设备文件浏览与投屏镜像）。
- **堡垒机外部工具适配器与在线插件中心**：提供 6 款独立分发的轻量适配器（**Xshell**、**PuTTY**、**SecureCRT**、**WinSCP**、**FileZilla**、**Xftp**），在不绕过企业认证与审计流程的前提下将堡垒机唤起无缝交接到 PipitTerm 工作台。内置在线插件中心支持自定义 HTTPS 加速源、并发流式下载、SHA-256 校验、解锁后人工确认与一次性内存凭据边界。→ [堡垒机适配器与插件指南](docs/zh/bastion-adapters.md)
- **20 款主流客户端一键迁移（含主密码解密）**：主机页内置统一导入向导，支持只读预览、多级分组目录保留、重复主机冲突策略、密码保存显式确认与纯 Rust 主密码/导出密码解密（**WindTerm**、**MobaXterm**、**Tabby**、**UniTerm**、**mRemoteNG**、**MoTTY**），全面覆盖 **OpenSSH (`~/.ssh/config`)**、**Xshell**（`.xsh`/`.xts`/`Sessions`）、**MobaXterm**、**WindTerm**、**FinalShell**、**SecureCRT**（`.xml`/`Sessions`）、**PuTTY**、**Electerm**、**Termius**、**Tabby**、**WinSCP**、**Remote Desktop Manager (RDM)**、**FileZilla**、**mRemoteNG**、**Xterminal**、**Netcatty**、**XPipe**、**UniTerm**、**MoTTY**（主机目录 JSON）、**NyaTerm**（`.nya` 备份 / sessions JSON）及 Pipit 便携配置 JSON。MoTTY 加密目录可恢复主机及共享凭据的登录密码，并在预览页选择保存。NyaTerm 备份可使用备份密码解锁，NyaTerm 已保存凭据不迁移。

### 2. 无侵入文件传输与实时主机运维

- **SFTP 优先 + 零侵入 SCP 自动回退与主机协议记忆**：首次连接默认协商标准 SFTP 并探测常见 `sftp-server` 路径；遇到精简镜像、路由器或老旧主机无 SFTP 时，自动在同一认证 SSH 连接上回退至传统 **SCP**，不在远端安装任何组件。连接成功后会将生效协议写入主机属性供后续直连，并可在文件面板顶栏一键切换 **SFTP / SCP**。
- **流式 `tar` 目录传输加速**：面对含大量小文件的目录，支持自动 / 始终 / 逐文件流式 `tar` 打包加速与 1–8 并发上传，并严格校验归档路径与符号链接防止路径穿越。
- **一体化文件与传输体验**：支持拖放上传、目录自动刷新与终端当前目录跟随；内置 **ZMODEM / TRZSZ** 适应禁 SFTP 的跳板环境；配备带语法高亮与版本冲突校验的独立**远程文件编辑器**，以及可搜索、分页的**传输记录中心**。
- **主机遥测、GPU / NPU 监控与容器运维**：按需无侵入采集 CPU、内存、磁盘与网络指标，原生支持 **NVIDIA GPU**（`nvidia-smi`）与 **华为昇腾 Ascend NPU**（`npu-smi`）监控；内置带防误杀保护的远端进程/监听端口管理，以及 **Docker / Podman 与 Compose** 容器生命周期控制和实时日志流。→ [文件传输与远程运维指南](docs/zh/file-transfer-and-ops.md)

### 3. 零知识加密保险库与私有化多目标 E2EE 同步

- **本地强加密体系**：`Argon2id` 密钥派生 + 信封加密 + `AES-256-GCM` SQLite 保险库，敏感缓冲自动清零（`zeroize`），支持 macOS **Touch ID** 与 Windows **Windows Hello** 生物识别解锁。
- **6 大可私有化与公有云后端**：基于端到端加密支持 **WebDAV**、**GitHub Gist**、**GitLab**、**Gitea / Forgejo / Gogs**、**S3 / Cloudflare R2 / MinIO** 与 **Google Drive**。
- **多目标同步与单向备份**：支持同时配置多个独立云端目标，按目标分别设为 **双向同步**（三路合并 + 冲突可视化处理）或 **仅推送备份**，并按 7 类资产独立控制同步范围（主机与隧道、凭据、Known Hosts、快捷片段、笔记、AI 密钥、MCP 令牌）。

### 4. 安全可控的 AI 助手与 26 工具 MCP 控制面

- **多服务商内置 AI 助手**：支持 **OpenAI Chat/兼容网关**、**OpenAI Responses**、**Anthropic**、**Gemini**、**DeepSeek** 与本地 **Ollama**，支持拉取与勾选启用模型、自定义代理与请求头（API Key 与自定义头均加密入库），以及按终端作用域组织的多会话标签页（也支持不关联终端直接提问）。
- **原生 26 工具 MCP 服务**：内置本地 Streamable HTTP（`127.0.0.1:19222/mcp`）、Stdio 桥接与无头命令行服务（`pipit-mcp serve`），覆盖单机与批量终端执行（`terminal_exec_many` 支持 2–16 主机并发单次审批）、SFTP/流式传输、主机监控/进程/容器、笔记与片段，以及 RDP/VNC 远程桌面 `desktop_screenshot` / `desktop_act`。
- **纵深安全边界**：敏感输出自动脱敏、四级命令风险分级（`Low` → `Critical`）、逐主机授权范围、四种访问策略（**只读** / **每次询问** / **AI 自动审批** / **全部允许**）、交互式 **MCP 任务** 审批队列与本地结构化审计日志。→ [MCP 服务与 AI 助手指南](docs/zh/mcp-and-ai.md)

### 5. GPU 加速终端与桌面细节

- **界面语言**：可在偏好设置中选择英文、简体中文或跟随系统。跟随系统优先读取 macOS 首选语言或 Windows 显示语言，仅在无法读取系统语言时回退到终端语言环境变量；不支持的语言使用英文。
- **高吞吐终端体验**：GPUI 原生渲染管线 + `alacritty_terminal` 解析引擎，支持 Sixel 图像协议、自由分屏与工作区、多窗格**广播输入**、OSC 133 命令块、行级时间戳、自定义关键词高亮规则以及会话录像与回放。
- **排版、主题与效率资产**：内置 6 款编程字体（*JetBrains Mono*、*Fira Code*、*Hack*、*IBM Plex Mono*、*Source Code Pro*、*Inconsolata*）与 Nerd Font 回退、CJK 中文宽字符对齐优化；4 套内置主题（**Cloud 云白**、**Stone 素石**、**Graphite 石墨**、**Abyss 深海**）并支持导入 `.itermcolors` / `.json`；原生中英双语、参数化快捷片段（`{{变量:默认值}}` + `触发词 + Tab`）、主机关联 Markdown 运维笔记、`pipit://` / `ssh://` / `telnet://` 协议深链接及 Windows 系统托盘后台驻留。

---

## 界面预览

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/terminal-session.png" alt="GPU 加速 SSH 终端" />
      <p align="center"><sub><b>SSH 终端工作区</b> — 原生 GPU 渲染、IP 优先标签页、语法高亮与可点击 IP/URL 链接。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/remote-ops.png" alt="实时主机遥测与 GPU/NPU 监控" />
      <p align="center"><sub><b>无侵入遥测与 GPU/NPU 监控</b> — 实时 CPU、内存、磁盘、网络曲线及 NVIDIA / 昇腾算力监控。</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-plugins.png" alt="堡垒机外部工具适配器与在线插件中心" />
      <p align="center"><sub><b>堡垒机适配器插件中心</b> — 在线安装与管理 Xshell、PuTTY、SecureCRT、WinSCP、FileZilla 与 Xftp 适配器。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-mcp.png" alt="原生 MCP 服务配置" />
      <p align="center"><sub><b>MCP 控制面</b> — 本地 HTTP/Stdio 桥接、令牌轮换、访问策略与逐主机授权。</sub></p>
    </td>
  </tr>
</table>

<details>
<summary><b>查看更多截图 — 多目标云同步、AI 助手、快捷片段与主题</b></summary>
<br />
<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-cloud.png" alt="多目标 E2EE 云同步配置" />
      <p align="center"><sub><b>多目标 E2EE 同步与备份</b> — 6 大后端同时支持双向同步与仅推送备份，7 类数据精细开关。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-ai.png" alt="多服务商 AI 助手与安全策略" />
      <p align="center"><sub><b>多服务商 AI 与脱敏审计</b> — 自动拉取勾选模型、敏感信息脱敏与本地审计留存。</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/snippets-library.png" alt="参数化快捷片段库" />
      <p align="center"><sub><b>快捷片段库</b> — 分组管理命令模板，支持 <code>触发词 + Tab</code> 极速展开与变量占位符。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/hero-light-zh.png" alt="Cloud 云白浅色主题紧凑列表" />
      <p align="center"><sub><b>Cloud 云白</b>（浅色）— 紧凑列表视图，内置系统图标与内联实时主机指标。</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/theme-abyss.png" alt="Abyss 深海深色主题" />
      <p align="center"><sub><b>Abyss 深海</b>（深色）— 低眩光深海质感配薄荷绿强调色。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/theme-linen.png" alt="Linen 亚麻浅色主题" />
      <p align="center"><sub><b>Linen 亚麻</b>（浅色）— 柔和护眼的暖调纸感配色。</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/preferences-appearance.png" alt="外观与主题设置" />
      <p align="center"><sub><b>外观设置</b> — 实时切换主题、强调色、界面密度与圆角风格。</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/preferences-terminal.png" alt="终端字体与排版" />
      <p align="center"><sub><b>终端排版</b> — 内置 6 款编程字体实时预览、连字与字宽微调。</sub></p>
    </td>
  </tr>
</table>
</details>

---

## MCP 快速接入

在 **偏好设置 → MCP 服务** 开启本地桥接后，可一键复制适用于 **Claude Code**、**Codex CLI**、**Cursor**、**VS Code**、**Windsurf** 与 **OpenCode** 的配置：

```bash
# Claude Code（Streamable HTTP）
claude mcp add --transport http \
  --header "Authorization: Bearer <你的-pipit-token>" \
  pipit-term http://127.0.0.1:19222/mcp
```

<details>
<summary><b>Codex CLI、Stdio 桥接与无头模式（<code>pipit-mcp serve</code>）</b></summary>

**Codex CLI（`~/.codex/config.toml`）**

```toml
[mcp_servers.pipit-term]
url = "http://127.0.0.1:19222/mcp"
http_headers = { Authorization = "Bearer <你的-pipit-token>" }
```

**Stdio 桥接（Cursor / VS Code / Claude Desktop）**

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

**无头服务模式（无需启动桌面界面）**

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

Stdio 示例使用 macOS 辅助程序路径。Windows 请使用实际 PipitTerm 安装目录中的 `pipit-mcp.exe`，或从偏好设置导出配置。完整的 26 个工具清单、风控策略与无头模式参数详见 [MCP 服务与 AI 助手指南](docs/zh/mcp-and-ai.md)。

---

## 安装与构建

### 下载预编译安装包

前往 [GitHub Releases](https://github.com/WoChen5770/PipitTerm/releases) 下载对应平台安装包：

数据目录、插件构建要求与外部配置说明见[品牌调整说明](docs/zh/branding.md)，更新流程见[自动更新](docs/zh/auto-updates.md)。

| 平台 | 发布包 | 系统要求 |
| :--- | :--- | :--- |
| **macOS (Apple Silicon)** | `PipitTerm-<ver>-macos-arm64.dmg` | macOS 13.0+ |
| **Windows (x86_64 安装版)** | `PipitTerm-<ver>-windows-x86_64-setup.exe` | Windows 10 / 11 (64 位) |
| **Windows (x86_64 便携版)** | `PipitTerm-<ver>-windows-x86_64-portable.zip` | Windows 10 / 11 (64 位) |

### 从源码编译

需要支持 **Rust Edition 2024** 的 Stable 工具链（[rustup.rs](https://rustup.rs/)）。

```bash
git clone https://github.com/WoChen5770/PipitTerm.git
cd PipitTerm

# 使用 --release 启动以获得完整 GPU 渲染性能
cargo run --release -p pipit-app --bin PipitTerm

# 运行全工作区单元测试
cargo test --workspace --locked
```

```bash
# 打包发行产物
./scripts/package-macos.sh       # macOS .app 与 DMG 镜像
./scripts/package-windows.ps1    # Windows Inno Setup 安装程序与便携版 ZIP
```

---

## 项目架构

PipitTerm 采用模块化 **17-Crate Rust Edition 2024 Workspace** 架构，严格隔离 **GPUI 表现层** 与 **UI 无关的核心协议、安全加密、本地 IPC 及 AI/MCP 层**，既利于独立单元测试，也支持 `pipit-mcp` 无头运行：

```mermaid
flowchart TB
    subgraph UI["表现层 (GPUI)"]
        app["pipit-app<br/>桌面入口、菜单、快捷键与深链接"]
        ui["pipit-ui<br/>工作台、主机库、文件工作台、运维面板、设置"]
        ctrl["pipit-ui-controls<br/>统一 GPUI 基础控件与尺寸规范"]
        tgpui["pipit-terminal-gpui<br/>GPU 终端网格与字体渲染"]
        dgpui["pipit-desktop-gpui<br/>原生 RDP / VNC 帧缓冲画布"]
    end

    subgraph Services["AI、自动化与同步层"]
        ai["pipit-ai<br/>多模型流式客户端、脱敏与风险分级"]
        mcp["pipit-mcp<br/>26 工具 HTTP / Stdio / 无头服务"]
        sync["pipit-sync<br/>多目标三路合并 E2EE 云同步与备份"]
        updater["pipit-updater<br/>版本检查与安全更新器"]
    end

    subgraph Protocols["协议与运维层"]
        term["pipit-terminal<br/>alacritty_terminal、Sixel、ZMODEM、TRZSZ、录像"]
        trans["pipit-transport<br/>PTY、SSH、SFTP/SCP、流式 tar、Mosh、Telnet、串口、隧道"]
        desk["pipit-desktop<br/>IronRDP 与 VNC 协议引擎"]
        ops["pipit-remote-ops<br/>主机遥测、GPU/NPU、进程端口、Docker/Podman"]
        adb["pipit-android<br/>ADB 发现、无线配对、Shell、文件与投屏"]
    end

    subgraph Foundation["基础、安全与本地 IPC 层"]
        vault["pipit-vault<br/>Argon2id + AES-256-GCM SQLite 保险库与生物解锁"]
        ipc["pipit-plugin-ipc<br/>受保护的本地堡垒机适配器交接协议"]
        core["pipit-core<br/>领域模型、配置、插件索引与 7 款导入器"]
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
<summary><b>全部 17 个 Workspace Crate 说明</b></summary>

| Crate | 职责说明 |
| :--- | :--- |
| `pipit-app` | 桌面入口（`PipitTerm`）、系统菜单、全局快捷键、系统托盘、深链接与外部适配器路由 |
| `pipit-ui` | 完整 GPUI 工作台界面、主机资产库、分屏、文件工作台、远程编辑器、运维面板、片段、笔记与设置 |
| `pipit-ui-controls` | 供表现层复用的统一 GPUI 按钮、下拉菜单与尺寸规范组件 |
| `pipit-terminal-gpui` | 硬件加速终端网格绘制、内置字体加载、URL/IP 点击识别 |
| `pipit-desktop-gpui` | RDP / VNC 原生 GPUI 画布渲染与键鼠事件转发 |
| `pipit-terminal` | `alacritty_terminal` 封装、OSC 133 命令块、Sixel、Mosh 本地回显预测、ZMODEM、TRZSZ、录像与高亮规则 |
| `pipit-transport` | `portable-pty`、纯 Rust `russh` / `russh-sftp`、SCP 自动回退、流式 `tar` 传输、跳板机、TOTP、X11、隧道、Mosh、Telnet、串口、ET 与 `tmux` |
| `pipit-desktop` | `IronRDP` 与 VNC 协议实现及 BGRA 帧缓冲管线 |
| `pipit-remote-ops` | 主机性能遥测、NVIDIA GPU 与华为昇腾 NPU 监控、进程/端口管理、Docker/Podman 与 Compose |
| `pipit-android` | Android ADB 设备发现、Android 11+ 无线配对、Shell、文件管理与投屏镜像 |
| `pipit-ai` | 多协议流式大模型客户端、敏感信息脱敏、四级命令风险评估、AI 复核与本地审计日志 |
| `pipit-mcp` | 内嵌与独立 `pipit-mcp` 服务端、26 工具实现、Streamable HTTP / IPC / Stdio / 无头模式与客户端配置导出 |
| `pipit-vault` | 零知识 `Argon2id` + `AES-256-GCM` SQLite 保险库、Touch ID / Windows Hello 解锁与本地历史 |
| `pipit-sync` | 多目标端到端加密三路合并同步与单向备份引擎（WebDAV、Gist、GitLab、Gitea、S3/R2/MinIO、Google Drive） |
| `pipit-plugin-ipc` | 面向独立分发堡垒机适配器的用户级本地 IPC 通信协议与目录布局校验 |
| `pipit-updater` | 版本更新检查与安全二进制替换安装器 |
| `pipit-core` | 共享领域类型、设置存储、在线插件索引解析、便携包编解码与 7 款第三方客户端导入器 |

</details>

---

## 专题文档

| 文档 | 内容范围 |
| :--- | :--- |
| [堡垒机适配器与在线插件中心](docs/zh/bastion-adapters.md) | 6 款适配器（Xshell / PuTTY / SecureCRT / WinSCP / FileZilla / Xftp）、在线索引、HTTPS 加速源与安全交接边界 |
| [MCP 服务与 AI 助手指南](docs/zh/mcp-and-ai.md) | 26 个 MCP 工具完整说明、各客户端接入配置、无头模式 `pipit-mcp serve`、多服务商 AI 与四级风控审计 |
| [文件传输与无侵入远程运维](docs/zh/file-transfer-and-ops.md) | SFTP → SCP 零侵入回退边界、流式 `tar` 目录加速、ZMODEM/TRZSZ、GPU/NPU 遥测与容器运维 |
| [Android ADB 与远程桌面](docs/zh/adb-and-desktop.md) | USB / 无线 ADB、Android 11+ 配对、快速连接语法、同步与降级提醒、RDP 剪贴板与文件复制粘贴、RDP/VNC SSH 跳板隧道 |
| [快捷键、桌面集成与客户端迁移](docs/zh/shortcuts-and-desktop.md) | 完整快捷键表、深链接（`pipit://` / `ssh://` / `telnet://`）、Windows 托盘、20 款客户端导入（含主密码解密）与多目标云同步 |
| [自动更新机制（English）](docs/auto-updates.md) | Ed25519 签名校验、更新前 SQLite 保险库备份与回滚、安装版/便携版升级机制与密钥轮换 |

---

## 参与贡献与开源协议

欢迎提交 Issue、协议兼容反馈、主题配色与 Pull Request：

1. Fork 本仓库并创建特性分支（`git checkout -b feat/your-change`）。
2. 确保全工作区测试通过（`cargo test --workspace --locked`）。
3. 提交 Pull Request，简要说明改动背景与验证方式。

本项目基于 **MIT License** 开源（[`LICENSE`](LICENSE)）。内置操作系统图标与开源编程字体的来源及授权说明见 [`assets/host-systems/README.md`](assets/host-systems/README.md) 与 [`assets/fonts/README.md`](assets/fonts/README.md)。致谢 **GPUI / gpui-kit**、**alacritty_terminal**、**russh**、**IronRDP**、**Argon2** 等 Rust 开源生态项目。
