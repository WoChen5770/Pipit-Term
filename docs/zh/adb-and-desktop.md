# Android ADB 与原生远程桌面（RDP / VNC）

[English](../adb-and-desktop.md) · 简体中文 · [返回 README](../../README_zh.md)

除命令行与串口协议外，Pipit Term 将原生 GPU 渲染的 **RDP / VNC 远程桌面** 与 **Android ADB** 设备管理纳入同一主机资产库与工作区。

---

## Android ADB 连接

### 前置依赖

请单独安装 [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools)。Pipit Term 不内置或自动下载 `adb`，也不会自动在设备上开启 `adb tcpip`。

默认按 `PIPIT_ADB` 环境变量、`PATH`、常见 Android SDK 目录及 Homebrew 自动定位 `adb`，也可在 **ADB 工具 → 选择路径** 手动指定本机可执行文件。

### 新建 ADB 主机

选择 **新建主机 → ADB**：

- **USB 连接**：填写或选择完整设备序列号，在 Android 设备上开启 **USB 调试** 并确认本机授权。
- **无线连接**：填写 Android **无线调试** 页面展示的主机地址与**连接端口**。
- **Android 11+ 首次无线配对**：展开 **配对设备**，填写单独的**配对端口**与六位**配对码**（配对端口与连接端口通常不同）。

保存 ADB 主机配置不要求设备当前在线。

### 快速连接语法

主机页搜索与快速连接均支持临时 ADB 地址（临时目标不会自动保存到资产库）：

```text
adb usb:R58M1234ABC
adb tcp:192.0.2.10:44643
adb tcp:[2001:db8::7]:37123
```

已保存的 ADB 主机支持历史重连与工作区布局恢复（恢复后的窗格需手动点击连接）。文件浏览入口复用 Android 设备面板，同时保留投屏镜像入口。

### 同步与降级提醒

- 本机 `adb` 路径、无线配对码与 ADB 密钥**不会**随云同步或配置导出离开本机。
- **同步 ADB 主机前请升级所有客户端**：低于 `v0.3.0` 的旧版客户端无法读取 ADB 主机记录。如需降级回滚，请先备份保险库并导出不含 ADB 主机的兼容配置，切勿用旧版客户端覆盖新版云端同步容器。

---

## 原生远程桌面（RDP & VNC）

- **RDP 引擎**：基于纯 Rust `IronRDP`（支持 NLA 网络级身份验证），由 GPUI 原生画布（`pipit-desktop-gpui`）直接渲染帧缓冲。
- **VNC 引擎**：内置原生 VNC 会话、BGRA 帧缓冲管线与完整键鼠转发。
- **SSH 跳板隧道**：RDP 与 VNC 均可透明穿透一级或多级 SSH 跳板机（`ProxyJump`），无需将远程桌面端口直接暴露在公网。
- **MCP 视觉协同**：已授权的 RDP/VNC 会话可通过 `desktop_screenshot` 与 `desktop_act` 供 AI Agent 辅助排障；一旦检测到人工键鼠接管，自动化操作会立即中止。
