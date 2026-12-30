# MCP 服务与 AI 助手指南

[English](../mcp-and-ai.md) · 简体中文 · [返回 README](../../README_zh.md)

PipitTerm 在同一套安全边界之上提供两层 AI 能力：面向工程师交互排障的**内置 AI 助手**，以及面向外部 Agent（Claude Code、Codex、Cursor、VS Code 等）的**原生 26 工具 MCP 服务**。

---

## 内置 AI 助手

可从标题栏右上角（位于 **MCP 任务** 右侧）随时呼出 AI 助手，既支持在活跃终端会话中使用，也支持在主机首页独立提问。

- **多模型服务商管理**：原生支持 **OpenAI Chat / 兼容网关**、**OpenAI Responses**、**Anthropic**、**Gemini**、**DeepSeek** 与本地 **Ollama**；支持添加/移除服务商、自动拉取并勾选启用模型、独立配置系统/直连/自定义代理、超时与自定义 HTTP 请求头。
- **密钥加密入库**：所有 API Key 与自定义请求头均加密保存在本地 Argon2id + AES-256-GCM 保险库中，移除服务商时自动清理。
- **多会话标签页**：对话标签按当前终端作用域组织（也支持未关联终端的独立对话），通过 **全部对话** 菜单可在其他主机与独立会话间快速切换。

---

## 纵深安全边界

内置 AI 助手与外部 MCP 调用共享同一套本地防护体系：

1. **敏感输出自动脱敏**：终端屏幕、远端文件读取、容器日志与审计记录中的私钥、Token 和常见凭据特征在离开本机前自动脱敏。
2. **四级命令风险分级**：执行前自动将命令划分为 `Low` → `Critical` 四个风险等级。
3. **逐主机授权与四种策略**：可精确指定向 MCP 开放哪些已保存主机与会话，并按场景切换四种访问策略：
   - **只读（Read-Only）**：仅允许读取终端、文件、遥测与元数据。
   - **每次询问（Ask Every Time）**：所有执行或变更操作均进入 **MCP 任务** 审批队列等待人工确认。
   - **AI 自动审批（AI Auto-Approve）**：低风险操作自动放行，中高风险命令升级为人工复核。
   - **全部允许（Allow All）**：在明确授权的主机范围内免交互直接执行。
4. **本地结构化审计日志**：完整记录调用方、目标主机/会话、脱敏命令及执行结果。

---

## MCP 工具清单（共 26 个）

| 类别 | 工具名 | 能力说明 |
| :--- | :--- | :--- |
| **核心发现** | `list_sessions` | 列出已授权的活跃终端、远程桌面与文件会话及其协议与支持能力。 |
| | `list_hosts` | 列出明确开放给 MCP 的主机安全元数据（绝不暴露密码、私钥或 TOTP 密钥）。 |
| | `session_open` | 打开或复用已授权主机会话（推荐 `mode='reuse_or_create'`，支持 `idempotency_key`）。 |
| | `tool_output_read` | 按 `output_id` 分段读取保留的脱敏大输出（有效期 10 分钟）。 |
| **终端交互** | `terminal_read` | 读取脱敏后的可见终端屏幕、回滚缓冲或结构化 OSC 133 命令块。 |
| | `terminal_exec` | 在授权会话/主机执行单条命令（活跃会话默认 `inline_pty`，已保存主机默认 `ssh_exec`），超过 `wait_ms` 自动转为后台 `job_id`。 |
| | `terminal_exec_many` | 在 2–16 个已授权会话或主机上并发执行同一命令，合并为单次审批。 |
| | `terminal_start` | 启动后台长运行命令并立即返回 `job_id`。 |
| | `terminal_poll` | 按偏移量增量读取脱敏输出并检查任务状态（`running` / `exit_confirmed` / `unknown`）。 |
| | `terminal_stop` | 向运行中的后台任务发送中断/停止信号。 |
| | `terminal_send` | 向活跃终端、串口或 Telnet 控制台发送原始字节或控制键（如 Ctrl-C `\u0003`、回车）。 |
| **文件与传输** | `sftp_list` | 列出远端目录条目（类型、大小、权限、mtime）。 |
| | `sftp_read` | 读取脱敏 UTF-8 文本文件（上限 64 KiB）或静态 PNG/JPEG/WebP 图片（上限 1 MiB，内联返回）。 |
| | `sftp_write` | 写入远端 UTF-8 文本文件（上限 256 KiB），支持 `expected_mtime` 乐观并发检查。 |
| | `sftp_manage` | 执行远端目录/文件管理（`mkdir`、`rename`、`chmod`、`delete`）。 |
| | `file_transfer_start` | 发起流式 SFTP 上传或下载（允许任意本机绝对路径，拒绝相对路径、目录与符号链接）。 |
| | `file_transfer_control` | 查询进度、列出近期传输记录或按 `transfer_id` 取消活动传输。 |
| **远程运维** | `remote_metrics` | 获取结构化主机 CPU、内存、磁盘、网络以及 GPU/NPU 加速器遥测。 |
| | `remote_system` | 查询远端进程、监听端口、进程详情，或发送受保护信号（`TERM`/`HUP`/`KILL`，防 PID 复用误杀）。 |
| | `remote_containers` | 查看 Docker/Podman 容器清单、详情、脱敏日志或执行 `start`/`stop`/`restart`。 |
| | `tunnel_list` | 查看已配置的 SSH 端口转发规则（本地 / 远端 / 动态）与运行状态。 |
| **工作区资产** | `note_query` | 搜索或读取关联主机的本地 Markdown 笔记、目录与标签（含版本号）。 |
| | `note_edit` | 创建、更新或替换本地笔记（更新时校验 `expected_revision`）。 |
| | `snippet_query` | 按关键词或标签检索已保存的运维命令片段与分组。 |
| **远程桌面** | `desktop_screenshot` | 对已授权 RDP/VNC 桌面截屏（支持 `0..1000` 归一化区域与清晰度选择）。 |
| | `desktop_act` | 使用 `0..1000` 坐标执行 1–12 步键鼠操作，检测到人工接管立即中止。 |

---

## 接入主流 AI 客户端

在 **偏好设置 → MCP 服务** 启用本地桥接后，PipitTerm 会在 `http://127.0.0.1:19222/mcp` 提供带 256 位可轮换 Bearer Token 的 Streamable HTTP 服务，并支持一键生成 **Claude Code**、**Codex CLI**、**Cursor**、**VS Code**、**Windsurf** 与 **OpenCode** 配置片段。

### Claude Code（Streamable HTTP）

```bash
claude mcp add --transport http \
  --header "Authorization: Bearer <你的-pipit-token>" \
  pipit-term http://127.0.0.1:19222/mcp
```

### Codex CLI（`~/.codex/config.toml`）

```toml
[mcp_servers.pipit-term]
url = "http://127.0.0.1:19222/mcp"
http_headers = { Authorization = "Bearer <你的-pipit-token>" }
```

### Cursor / VS Code / Windsurf / Claude Desktop（Stdio 桥接）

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

### 无头服务模式（`pipit-mcp serve`）

无需启动桌面图形界面，直接以无头模式运行（适合自动化巡检或纯 CLI 环境）：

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

Stdio 示例使用 macOS 辅助程序路径。Windows 请使用实际 PipitTerm 安装目录中的 `pipit-mcp.exe`，或从偏好设置导出配置。

`serve` 常用参数：

- `--mode <read-only | low-risk | allow-all>`：执行安全模式（兼容 `read_only`、`low_risk_commands`、`allow_all`）。
- `--host <filter>`：仅开放匹配的主机 ID/名称（可重复指定）。
- `--settings <path>` / `--vault <path>`：指定自定义配置或保险库数据库路径。

> [!NOTE]
> 依赖活跃桌面界面的交互工具（`terminal_read`、`terminal_send`、`session_open`、`desktop_screenshot`、`desktop_act`）在无头模式下不可用。
