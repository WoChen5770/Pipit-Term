# 堡垒机外部工具适配器与在线插件中心

[English](../bastion-adapters.md) · 简体中文 · [返回 README](../../README_zh.md)

许多企业堡垒机与跳板门户只允许配置固定客户端程序路径（如 Xshell、PuTTY、SecureCRT、WinSCP 等）来拉起 SSH 或 SFTP 会话。**Pipit Term** 提供独立分发的轻量外部工具适配器插件，可将堡垒机传入的启动参数安全转换为本地 Pipit Term 会话——在不破坏企业认证网关与审计流程的前提下，彻底告别老旧桌面客户端。

---

## 支持的适配器（6 款）

| 适配工具 | 协议 | Windows 可执行文件 | macOS 可执行文件 |
| :--- | :--- | :--- | :--- |
| **Xshell** | SSH | `pipit-xshell.exe` | `pipit-xshell` |
| **PuTTY** | SSH | `pipit-putty.exe` | `pipit-putty` |
| **SecureCRT** | SSH | `pipit-securecrt.exe` | `pipit-securecrt` |
| **WinSCP** | SFTP | `pipit-winscp.exe` | `pipit-winscp` |
| **FileZilla** | SFTP | `pipit-filezilla.exe` | `pipit-filezilla` |
| **Xftp** | SFTP | `pipit-xftp.exe` | `pipit-xftp` |

> [!NOTE]
> Pipit Term 主程序安装包、便携包与自动更新包均默认**不包含**任何外部工具适配器，请按需在 **偏好设置 → 智能与系统 → 插件管理** 中单独安装。

---

## 安装与生命周期管理

打开 **偏好设置 → 智能与系统 → 插件管理**，界面提供双 Tab 视图：

- **已安装（Installed）**：按 SSH / SFTP 分组展示已装适配器，支持一键复制可执行文件路径（直接粘贴到堡垒机客户端配置中）、打开所在目录、启用/停用、在线更新与移除。
- **在线列表（Online）**：进入页面时在后台静默拉取官方静态插件索引，离线或网络失败时绝不阻塞本地已装插件管理；支持多工具不限并发的流式下载、实时百分比进度、随时取消，以及校验 SHA-256 后的原子安装。
- **本地导入（Import Local）**：支持在隔离内网环境下手动导入 `.pipit-plugin` 插件包并预览元信息。

### 固定安装路径

适配器安装在确定目录中，主程序升级不会变动路径，堡垒机配置一次即可长期生效：

- **Windows（安装版与便携版统一规则）**：`<Pipit Term 安装目录>\plugins\<tool>\pipit-<tool>.exe`
- **macOS**：`~/Library/Application Support/PipitTTY/plugins/<tool>/pipit-<tool>`

主程序升级会完整保留 `plugins` 目录，完整卸载时自动清理。停用某插件会保留文件与路径，仅阻止新的唤起请求，不影响已建立的会话。

---

## 在线插件索引与自定义加速源

在线列表默认拉取官方滚动 Release 静态索引：

```text
https://github.com/WoChen5770/Pipit-Term-plugins/releases/download/registry/registry.json
```

若当前网络访问 GitHub 较慢或处于企业内网，可在 **在线列表** 点击 **加速源（Mirror）** 配置以下任一形式：

1. **HTTPS 镜像加速前缀**（如 `https://gh-proxy.example.com`）：自动将 `registry.json` 与所有 GitHub Release 插件包地址重写为 `{prefix}/{original_url}`。
2. **企业自建完整索引地址**（以 `.json` 结尾，如 `https://mirror.corp.example/pipit/registry.json`）：直接拉取该索引，并按该地址解析相对路径的插件包。

配置仅接受合法的 `https://` 地址（拒绝含内嵌认证信息的 URL）。所有下载包均施加体积上限，并在落盘替换前严格校验字节数、64 位 SHA-256 摘要与清单 `tool_id` 一致性。

---

## 安全交接边界

适配器与主工作台之间基于 `pipit-plugin-ipc` 通信，严格遵循最小权限边界：

- **当前用户隔离的本地 IPC**：请求仅在当前用户与登录会话的本地管道传输，命令行参数与负载绝不写盘、不进日志。
- **解锁后人工确认**：工作台必须处于解锁状态，且由用户明确确认目标后才建立远端连接。
- **一次性临时凭据**：堡垒机传递的动态密码/令牌仅限内存有界使用，用完即清零（`zeroize`），绝不写入保险库或同步到云端。
- **协议隔离与指纹校验**：SSH 与 SFTP 分别建立会话，并继续执行标准 SSH 主机指纹校验。
- **不绕过企业审计**：不覆盖原厂二进制文件，不绕过堡垒机认证网关与操作审计。
