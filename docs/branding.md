# PipitTerm branding

The product, desktop executable and application bundle are named `PipitTerm`, `PipitTerm.exe` on Windows and `PipitTerm.app` on macOS. The repository is `https://github.com/WoChen5770/PipitTerm`. Release filenames use `PipitTerm-<version>-<platform>-<architecture>-<format>` with the existing platform-specific extensions. The workspace version is unchanged by this rename.

The Windows installer uses its native wizard sidebar and the existing app icon. The previous custom sidebar contained the old product name as rasterized text and is no longer shipped.

## Application paths

| Item | New location or identity |
| --- | --- |
| Windows executable | `<install>/PipitTerm.exe` |
| macOS executable | `/Applications/PipitTerm.app/Contents/MacOS/PipitTerm` |
| macOS Bundle Identifier | `com.pipit.term` |
| Vault, recordings and maintenance lock | `PipitTerm` under the platform local data directory |
| Preferences and custom themes | `PipitTerm` under the platform config directory |
| Update cache | `PipitTerm/updates/<installation-path-hash>` under the platform cache directory |
| macOS plugins | `~/Library/Application Support/PipitTerm/plugins` |
| Windows plugins | `<install>/plugins` |

Windows uses `%LOCALAPPDATA%/PipitTerm` for local data and `%APPDATA%/PipitTerm` for preferences. macOS uses `~/Library/Application Support/PipitTerm` for both. Credential service names use `com.pipit.term` or `PipitTerm`. The opaque Inno Setup AppId stays unchanged because it carries no brand name and is needed for subsequent installer updates. Existing vault formats, sync paths, CLI flags and environment variables remain unchanged.

## MCP and plugins

MCP HTTP URLs, tokens, tool names, service identifiers (`pipit-term`, `pipit-term-headless`) and the `pipit-mcp` helper keep their existing technical names. Export external client configuration again from **Preferences → MCP Service** to obtain the current application path. On macOS the helper is `/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp`; on Windows it is `<install>/pipit-mcp.exe`. Update any manually configured desktop executable path to `PipitTerm.exe` or the new macOS executable.

The MCP initialization response advertises `PipitTerm` through `serverInfo.title` while retaining the machine-readable `serverInfo.name`.

The separate [Pipit-Term-plugins repository](https://github.com/WoChen5770/Pipit-Term-plugins) and its [registry](https://github.com/WoChen5770/Pipit-Term-plugins/releases/download/registry/registry.json) retain their names. Plugin IDs, executables, package formats, checksums, state schemas, IPC wire formats and peer authentication remain unchanged. Adapter builds must use the updated `pipit-plugin-ipc` executable layout and, on macOS, the Bundle Identifier and plugin data directory. Adapters that hardcode the previous executable name need rebuilding and publishing in the separate repository before use with PipitTerm; this change does not modify that repository or its registry.

## Updates and retained names

The official signed update feed is `https://github.com/WoChen5770/PipitTerm/releases/latest/download/update.json`. The release workflow, signed manifest generator, ZIP allowlist, installer, app bundle validation and restart paths use the new names. Signature keys and verification mechanisms are unchanged. Test subsequent PipitTerm updates in a disposable installation before publishing; see [automatic updates](auto-updates.md).

Remaining old-name references are intentional: the plugin repository URLs; MCP configuration/service IDs and private IPC endpoint prefixes; internal icon source filenames; the update signature domain `Pipit TTY update package SHA256`; historical release notes; and a terminal throughput fixture. These are technical identifiers or historical records, not current product display names. Rust crate and module names such as `pipit-terminal` also remain unchanged.

The existing GitHub repository was renamed to `PipitTerm`, preserving its history and resources. Git remotes should use `https://github.com/WoChen5770/PipitTerm.git`.
