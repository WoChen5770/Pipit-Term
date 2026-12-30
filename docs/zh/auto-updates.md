# 自动更新

PipitTerm 在后台检查签名发行版本，并可自动下载更新。已验证的更新按安装路径分别缓存在当前用户目录中，下次启动时会在打开保险库前安装。「安装重启」会先确认是否关闭连接、传输和编辑器；关闭到托盘不会安装更新。

官方清单地址为 `https://github.com/WoChen5770/PipitTerm/releases/latest/download/update.json`。Windows 更新包包含 `PipitTerm.exe`，macOS 更新包包含 `PipitTerm.app`，Bundle Identifier 为 `com.pipit.term`。PipitTerm 版本之间使用签名更新流程。

## 发布配置

`packaging/update-public-key.txt` 中的公钥编译进客户端；匹配的 Ed25519 私钥种子通过仓库的 `PIPIT_UPDATE_SIGNING_KEY` Actions Secret 提供。不得提交私钥。`PIPIT_UPDATE_ED25519_KEY` 保留为私有分发的编译时覆盖项，`packaging/update-public-key-next.txt` 继续用于密钥轮换。品牌调整不更换密钥、签名消息域或验签算法。

发行版本必须与根目录 `Cargo.toml` 的工作区版本一致。发布工作流构建 Windows 安装版、便携 ZIP 与 macOS DMG，对发行包和 `update.json` 签名，将完整产物上传到草稿后发布。已发布版本不可覆盖；预发行版不进入稳定更新渠道。完整密钥轮换和发布命令见[英文说明](../auto-updates.md)。

## 安装与恢复

Windows 安装版保留后续更新所需的安装位置与用户/系统安装范围；系统安装可能需要管理员授权。便携版仅接受主程序白名单文件，拒绝嵌套路径、重复 ZIP 项和插件文件。macOS 校验 Bundle Identifier、可执行文件、版本和代码签名后，在同一卷中原子交换应用包。应用目录只读时无法原地更新。

更新助手重新验证缓存清单和发行包，等待父进程退出并获取维护锁；其他窗口或 MCP 客户端占用时停止更新。替换前备份应用、SQLite 保险库与设置。新进程在确认启动前退出时恢复备份；不会强制杀死未确认启动的运行进程。

缓存目录为平台缓存根目录下的 `PipitTerm/updates/<安装路径哈希>/`。可通过 `outcome.json`、`update.log` 和包目录中的 `installer.log` 排查失败。签名、SHA256 或大小校验失败时禁止安装。Windows Authenticode 与 macOS Developer ID/公证独立于更新签名；当前 macOS 打包继续使用临时签名。

## 验证

```text
cargo test -p pipit-updater --locked
python -m unittest discover -s scripts/tests -v
```

发布前应在一次性安装目录中使用两个不同版本的 PipitTerm 构建验证安装版、便携版与 macOS 更新，包括带空格路径、取消提权、文件占用、下载损坏和启动失败。
