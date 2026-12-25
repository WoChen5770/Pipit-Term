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

---

## 协议深链接

Pipit Term 自动注册以下系统 URL 协议：

- `pipit://`
- `ssh://`
- `telnet://`

可直接从浏览器、运维手册、监控告警或工单系统中一键唤起连接。若主窗口当前隐藏在 Windows 系统托盘中，通过深链接或堡垒机适配器唤起时会自动恢复显示。

---

## Windows 系统托盘

在 **系统配置 → 通用** 开启 **关闭窗口时最小化到系统托盘**（仅 Windows，默认关闭，修改后立即生效）：

- 点击主窗口关闭按钮或按 **Alt+F4** 时隐藏主窗口，活跃终端会话与文件传输在后台继续运行。
- 左键点击托盘图标可恢复工作台；右键菜单提供 **显示主窗口** 与 **退出 Pipit Term**。
- 关闭该选项会立即恢复已隐藏的主窗口并移除托盘图标。

---

## 从主流客户端一键迁移

内置 **7 款第三方配置导入器**，支持导入前预览、保留多级分组目录，并可选重复主机处理策略（**跳过 / 重命名 / 覆盖**）：

1. **Xshell**
2. **WindTerm**
3. **Termius**
4. **MobaXterm**
5. **Tabby**
6. **WinSCP**
7. **Remote Desktop Manager (RDM)**

导入流程严格校验文件体积与条数上限（最大 16 MiB / 10,000 台主机），并兼容 UTF-8 与 UTF-16 BOM 编码解析。

---

## 多目标端到端加密云同步与备份

在 **偏好设置 → 数据与云同步** 中，可同时配置多个独立的加密云端目标：

- **支持 6 大后端**：WebDAV、GitHub Gist、GitLab、Gitea / Forgejo / Gogs、S3 / Cloudflare R2 / MinIO 与 Google Drive。
- **双模式按目标配置**：每个目标均可独立选择 **双向同步**（三路合并 + 冲突可视化处理）或 **仅推送备份**，并独立设置启用开关、备注名与自动同步间隔，支持一键 **全部同步**。
- **7 类同步范围精细开关**：可分别控制 **主机与隧道**、**凭据密钥**、**Known Hosts**、**快捷片段**、**运维笔记**、**AI 服务商与密钥** 及 **MCP 令牌** 是否同步（支持继承全局默认或按目标覆盖）。
