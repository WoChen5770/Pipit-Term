# 快捷键、桌面集成与客户端迁移

[English](../shortcuts-and-desktop.md) · 简体中文 · [返回 README](../../README_zh.md)

---

## 快捷键一览

| 操作 | macOS | Windows / Linux |
| :--- | :--- | :--- |
| 快速连接 | <kbd>⌘</kbd> + <kbd>K</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>K</kbd> |
| 命令面板 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> |
| 新建本地终端标签 | <kbd>⌘</kbd> + <kbd>T</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>T</kbd> |
| 关闭当前标签 / 窗格 | <kbd>⌘</kbd> + <kbd>W</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>W</kbd> |
| 向右分屏 | <kbd>⌘</kbd> + <kbd>D</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> |
| 向下分屏 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> | <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> |
| 开关多窗格广播输入 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> |
| 打开 / 关闭远程文件（SFTP） | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> |
| 保存远程编辑器文件 | <kbd>⌘</kbd> + <kbd>S</kbd> | <kbd>Ctrl</kbd> + <kbd>S</kbd> |
| 打开快捷片段库 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>J</kbd> |
| 填充保险库凭据 | <kbd>⌘</kbd> + <kbd>⌥</kbd> + <kbd>P</kbd> | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>P</kbd> |
| 开始 / 停止会话录像 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd> |
| 锁定 / 解锁保险库 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>L</kbd> |
| 在终端中查找 | <kbd>⌘</kbd> + <kbd>F</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>F</kbd> |
| 开关侧边栏 | <kbd>⌘</kbd> + <kbd>B</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>B</kbd> |
| 返回主机首页 | <kbd>⌘</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>H</kbd> |
| 放大 / 缩小 / 重置字号 | <kbd>⌘</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> | <kbd>Ctrl</kbd> + <kbd>=</kbd> / <kbd>-</kbd> / <kbd>0</kbd> |
| 打开偏好设置 | <kbd>⌘</kbd> + <kbd>,</kbd> | <kbd>Ctrl</kbd> + <kbd>,</kbd> |
| 关闭窗口 / 退出 | <kbd>⌘</kbd> + <kbd>Q</kbd> | <kbd>Alt</kbd> + <kbd>F4</kbd> |

展开侧边栏后，“主机”“最近连接”“偏好设置”等菜单文字统一加粗，使用 14 px 基础字号，并跟随界面字号设置缩放。

在笔记库和快捷片段库中，左侧采用统一的混合目录树与紧凑筛选顶栏（搜索或按收藏/置顶/标签筛选时自动切换为扁平结果列表），通过右键置顶或收藏会保留未保存的编辑。如果记录已被其他操作更新，保存时会提示冲突并保留草稿，供用户确认。Markdown 导出支持中文、英文和 emoji 混合的笔记标题。

在“全部”视图清空搜索框后，可直接拖动目录树中的行。把文件夹或笔记本拖到同级分组的上半行或下半行，整组会移到目标之前或之后。将片段或笔记拖到分组名称上可移到该组末尾，拖到另一条记录的上半行或下半行可插到它之前或之后，也可以跨组插入。拖到“未归类”可移出分组，即使该区域为空，拖动时也会显示。

拖动片段或笔记后，列表自动切换到“手动排序”。点击排序按钮可轮换其他排序方式，再切回保存的顺序。手动顺序在每台设备上单独加密保存，分组归属随保险库同步。

同步后分组失效的记录会显示在“全部”视图的“未归类”中，可拖入现有分组。

笔记和片段列表行的悬停背景使用当前主题统一的列表悬停配色。

在终端输入快捷片段缩写并按 <kbd>Tab</kbd> 时：仅当非最后一行无占位符且最后一行最多出现 1 处占位符时（多行命令需终端启用安全粘贴且未勾选逐行发送），片段会直接原地展开并将光标落在该占位符位置（带默认值时落在默认值末尾）；多处或非末行占位符会在终端内弹出就地填参浮层（<kbd>Tab</kbd> 切换字段、<kbd>Enter</kbd> 填入、<kbd>Esc</kbd> 取消），无需跳离当前终端会话。

填参浮层在源会话内获得焦点时接收按键，切换到其他页面或会话会自动关闭。逐行发送的确认和实际发送会保留缩写前后的原有输入。

使用 Shell 原生的 <kbd>Tab</kbd> 补全或 <kbd>↑</kbd>/<kbd>↓</kbd> 切换历史后，只要 Shell 回显了可识别的单行输入且光标位于末尾，快捷片段缩写、命令候选和本地行内历史提示便会自动恢复。Shell 重绘期间或光标后仍有文字时会等待同步；未知编辑操作和密码输入仍会暂停输入跟踪。

---

## 远程桌面（RDP）剪贴板与快捷键

RDP 会话支持基于 `CLIPRDR` 的文本、图片与延迟渲染文件复制粘贴（`Ctrl+C` / `Ctrl+V`）；暂不支持跨窗口原生 RDP 拖拽，请统一使用剪贴板复制粘贴。

### macOS 工作流与可选 `Cmd+C/X/V` 映射

- **默认模式（不拦截系统快捷键）**：
  - **本地 → 远端**：在 Finder 或任意 macOS 应用中按 <kbd>⌘</kbd> + <kbd>C</kbd>，切到 RDP 会话内按 <kbd>Ctrl</kbd> + <kbd>V</kbd>。
  - **远端 → 本地**：在 RDP 会话内按 <kbd>Ctrl</kbd> + <kbd>C</kbd>，切到 Finder 或任意 macOS 应用中按 <kbd>⌘</kbd> + <kbd>V</kbd>。
- **可选映射模式**：在 **偏好设置 → 连接与数据 → 远程桌面** 中开启 **macOS 下将 Cmd+C/X/V 映射为远端 Ctrl+C/X/V**（也可在 RDP 主机编辑表单按主机覆盖）。开启后，仅在 RDP 画布获得键盘焦点且未同时按住 `Ctrl`/`Alt`/`Shift` 时，将 <kbd>⌘</kbd> + <kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd> 转发为远端 <kbd>Ctrl</kbd> + <kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd>。

### 策略、兜底与安全上限

- 全局默认值与受保护上限位于 **偏好设置 → 连接与数据 → 远程桌面**（文本 `256–16384 KiB`、图片 `1–64 MiB`、文件数 `10–5000`、批次总大小 `10–2048 MiB`、「模拟键入粘贴」`256–65536` 字符）。
- 已保存的 RDP 主机默认 **跟随全局默认** 并遵循方向单调收敛（总剪贴板禁用则文件复制强制禁用；总剪贴板仅本地 → 远端则文件复制上限收敛至仅本地 → 远端）。
- 连接时已启用 `CLIPRDR` 的会话支持顶栏即时切换模式无需重连；远端组策略禁用 `CLIPRDR` 时可使用顶栏 **模拟键入** 发送本地纯文本。完整说明与安全边界见 [Android ADB 与原生远程桌面](adb-and-desktop.md#rdp-剪贴板与文件复制粘贴)。

---

## 协议深链接

PipitTerm 自动注册以下系统 URL 协议：

- `pipit://`
- `ssh://`
- `telnet://`

可直接从浏览器、运维手册、监控告警或工单系统中一键唤起连接。若主窗口当前隐藏在 Windows 系统托盘中，通过深链接或堡垒机适配器唤起时会自动恢复显示。

---

## Windows 系统托盘

在 **系统配置 → 通用** 开启 **关闭窗口时最小化到系统托盘**（仅 Windows，默认关闭，修改后立即生效）：

- 点击主窗口关闭按钮或按 **Alt+F4** 时隐藏主窗口，活跃终端会话与文件传输在后台继续运行。
- 左键点击托盘图标可恢复工作台；右键菜单提供 **显示主窗口** 与 **退出 PipitTerm**。
- 关闭该选项会立即恢复已隐藏的主窗口并移除托盘图标。

---

## 从主流客户端一键迁移

在已解锁的主机页顶部点击 **导入**（空库状态亦可直接点击 **导入主机**），内置 **20 款第三方配置导入器 + Pipit 无凭证便携包导入/导出**，支持只读导入前预览、多级分组目录还原、归入新建根分组、重复主机处理策略（**跳过 / 重命名 / 覆盖**）与密码保存显式开关：

- **支持主密码 / 导出密码解密（纯 Rust 本地解密）**：
  1. **WindTerm**（`user.sessions` + `user.config` / `onekeys.config`，支持主密码解密自动登录与共享账号）
  2. **MobaXterm**（`.mxtsessions` / `.ini`，支持 `SubRep` 分组、UTF-8/GB18030 编码切换与可选 `Stored Passwords.txt` 主密码解密）
  3. **Tabby**（`config.yaml`，支持 Vault 主密码解密与本地私钥路径）
  4. **UniTerm**（`.utm` JSON，支持导出密码解密登录密码）
  5. **mRemoteNG**（`confCons.xml`，支持默认密钥与自定义主密码解密，含全文件加密解锁）
  6. **MoTTY**（`motty-hosts.json` 主机目录 v1–v5；加密目录输入导出密码解锁，支持恢复 SSH/SFTP、RDP、VNC 的主机密码及共享凭据密码，可在预览页选择是否保存）
- **支持可选明文 / 可读密码候选导入**：
  7. **Electerm**（书签 `.json` 嵌套分组）
  8. **Netcatty**（Vault CSV）
  9. **FileZilla**（`sitemanager.xml` / `recentservers.xml`，SFTP 转 SSH）
  10. **Remote Desktop Manager (RDM)**（JSON / XML，支持可读密码反混淆）
  11. **Termius**（CSV / JSON）
- **仅导入主机、分组与用户名（不破解第三方私有/机密绑定加密）**：
  12. **OpenSSH**（`~/.ssh/config`，支持 `Include`、`ProxyJump` 与 `IdentityFile`）
  13. **Xshell**（`.xsh` 单文件、`.xts` 归档包兼容 GBK 文件名、以及整个 `Sessions` 目录树）
  14. **FinalShell**（`conn` / 数据目录）
  15. **SecureCRT**（`.xml` 导出及 `Config/Sessions` `.ini` 目录树 + `Credentials` 用户名关联）
  16. **PuTTY**（Unix 会话文件/目录与 Windows `.reg` 导出）
  17. **WinSCP**（`.ini` / `.reg`）
  18. **Xterminal**（只读解析本地 SQLite `local-store.db`）
  19. **XPipe**（`storage` / Vault / Git 同步目录）
  20. **NyaTerm**（`.nya` 原生备份 schema 2–4，支持当前及旧版备份密码解锁；也可读取 sessions JSON，保留多级分组和备注）

MoTTY 和 NyaTerm 支持 SSH/SFTP、Telnet、RDP、VNC 与串口；SFTP 按 SSH 主机导入。MoTTY 的加密目录支持导入登录密码（共享凭据展开到对应主机）；明文目录不读取密码。NyaTerm 的凭据，以及两者的私钥、代理路由和登录命令需在导入后配置。MoTTY 的 Telnet 密码、登录命令密码及 VNC 系统账号凭据不迁移；请选择主机目录导出文件，完整应用备份不在支持范围内。重新导入已存在的主机补充密码时，请选择“覆盖”并开启密码保存。

导入向导不会为主机添加标签。预览页的重复策略、分组设置和密码保存选项统一显示在主机列表下方。

导入流程严格校验文件体积与条数上限（单文件最大 16 MiB / 归档与目录最大 64 MiB / 最多 10,000 台主机），并兼容 UTF-8、UTF-16 BOM 与 GB18030/GBK 编码解析。

---

## 多目标端到端加密云同步与备份

在 **偏好设置 → 数据与云同步** 中，可同时配置多个独立的加密云端目标：

- **支持 6 大后端**：WebDAV、GitHub Gist、GitLab、Gitea / Forgejo / Gogs、S3 / Cloudflare R2 / MinIO 与 Google Drive。
- **双模式按目标配置**：每个目标均可独立选择 **双向同步**（三路合并 + 冲突可视化处理）或 **仅推送备份**，并独立设置启用开关、备注名与自动同步间隔，支持一键 **全部同步**。
- **7 类同步范围精细开关**：可分别控制 **主机与隧道**、**凭据密钥**、**Known Hosts**、**快捷片段**、**运维笔记**、**AI 服务商与密钥** 及 **MCP 令牌** 是否同步（支持继承全局默认或按目标覆盖）。
