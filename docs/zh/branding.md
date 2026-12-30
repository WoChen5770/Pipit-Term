# PipitTerm 品牌调整

产品展示名统一为 `PipitTerm`，Windows 主程序为 `PipitTerm.exe`，macOS 应用包为 `PipitTerm.app`，仓库地址为 `https://github.com/WoChen5770/PipitTerm`。发行文件仅调整产品名前缀，保留版本、平台、架构和扩展名规则；本次不修改工作区版本号。

Windows 安装器使用原生向导侧栏与现有应用图标。原自定义侧栏将旧名称烘焙为位图文字，本次不再分发该图片。

## 应用路径

| 项目 | 新位置或标识 |
| --- | --- |
| Windows 主程序 | `<安装目录>/PipitTerm.exe` |
| macOS 主程序 | `/Applications/PipitTerm.app/Contents/MacOS/PipitTerm` |
| macOS Bundle Identifier | `com.pipit.term` |
| 保险库、录像和维护锁 | 平台本地数据根目录下的 `PipitTerm` |
| 偏好设置和自定义主题 | 平台配置根目录下的 `PipitTerm` |
| 更新缓存 | 平台缓存根目录下的 `PipitTerm/updates/<安装路径哈希>` |
| macOS 插件 | `~/Library/Application Support/PipitTerm/plugins` |
| Windows 插件 | `<安装目录>/plugins` |

Windows 本地数据位于 `%LOCALAPPDATA%/PipitTerm`，偏好设置位于 `%APPDATA%/PipitTerm`；macOS 两者均位于 `~/Library/Application Support/PipitTerm`。凭据服务标识使用 `com.pipit.term` 或 `PipitTerm`。Inno Setup 的不透明 AppId 不含品牌名称，继续保留以支持后续安装版更新。保险库格式、同步路径、命令行参数和环境变量不变。

## MCP 与插件

MCP HTTP 地址、令牌、工具名称、服务标识（`pipit-term`、`pipit-term-headless`）和 `pipit-mcp` 辅助程序继续使用现有技术名称。请从「偏好设置 → MCP 服务」重新导出外部客户端配置，以获得当前应用路径。macOS 辅助程序为 `/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp`，Windows 为 `<安装目录>/pipit-mcp.exe`。手工配置的桌面程序路径应更新为 `PipitTerm.exe` 或新的 macOS 主程序路径。

MCP 初始化响应通过 `serverInfo.title` 展示 `PipitTerm`，同时保留机器可读的 `serverInfo.name`。

独立的 [Pipit-Term-plugins 仓库](https://github.com/WoChen5770/Pipit-Term-plugins)和[注册表](https://github.com/WoChen5770/Pipit-Term-plugins/releases/download/registry/registry.json)保持原名。插件 ID、插件程序名、包格式、校验、状态结构、IPC 消息与对端鉴权不变。适配器构建需要使用更新后的 `pipit-plugin-ipc` 主程序布局；macOS 构建还需对齐 Bundle Identifier 和插件目录。硬编码旧主程序名的适配器需在独立仓库重建并发布后用于 PipitTerm。本次不修改其他仓库及其注册表。

## 自动更新与旧名称保留项

官方签名清单为 `https://github.com/WoChen5770/PipitTerm/releases/latest/download/update.json`。发布工作流、签名清单生成器、ZIP 白名单、安装器、应用包验证和重启路径均使用新名称。签名密钥和校验机制不变。发布前需在一次性安装环境验证后续 PipitTerm 版本间更新，详见[自动更新](auto-updates.md)。

全仓剩余旧名称按用途保留：插件仓库 URL、MCP 配置/服务 ID、内部 IPC 端点前缀、图标源文件名、更新签名消息域 `Pipit TTY update package SHA256`、历史发行说明和终端吞吐量测试样本。它们属于技术标识或历史记录，不用于当前产品展示。`pipit-terminal` 等 Rust crate 和模块名保持不变。

原 GitHub 仓库已改名为 `PipitTerm`，历史与原有资源保持不变。Git 远程地址应使用 `https://github.com/WoChen5770/PipitTerm.git`。
