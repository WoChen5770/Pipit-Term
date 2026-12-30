"""Exercise main application distribution contracts and packaging boundaries."""

from __future__ import annotations

import ntpath
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
import warnings
import zipfile

try:
    import tomllib
except ModuleNotFoundError:
    # Python 3.9/3.10 use the maintained backport; 3.11+ needs no dependency.
    import tomli as tomllib

ROOT = Path(__file__).resolve().parents[2]
POWERSHELL = shutil.which("pwsh") or shutil.which("powershell")
MAIN_WORKFLOW = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8-sig")
INSTALLER = (ROOT / "packaging/windows/PipitTerm.iss").read_text(encoding="utf-8-sig")
UPDATER_INSTALL = (ROOT / "crates/pipit-updater/src/install.rs").read_text(encoding="utf-8-sig")
PACKAGE_WINDOWS = (ROOT / "scripts/package-windows.ps1").read_text(encoding="utf-8-sig")


def section(source: str, name: str) -> str:
    match = re.search(r"(?ms)^\[" + re.escape(name) + r"\]\s*\n(.*?)(?=^\[|\Z)", source)
    return match.group(1) if match else ""


class DistributionContracts(unittest.TestCase):
    def test_branding_agrees_across_entrypoint_installer_updater_and_workflows(self):
        workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8-sig"))
        app = tomllib.loads((ROOT / "crates/pipit-app/Cargo.toml").read_text(encoding="utf-8-sig"))
        self.assertEqual(app["bin"][0]["name"], "PipitTerm")
        self.assertEqual(workspace["workspace"]["package"]["repository"], "https://github.com/WoChen5770/PipitTerm")
        macros = dict(re.findall(r'(?m)^#define (\w+) "([^"]+)"', INSTALLER))
        self.assertEqual(macros["AppName"], "PipitTerm")
        self.assertEqual(macros["AppExeName"], "PipitTerm.exe")
        setup = dict(line.split("=", 1) for line in section(INSTALLER, "Setup").splitlines() if "=" in line)
        self.assertEqual(setup["UninstallDisplayName"], "{#AppName}")
        macos = (ROOT / "scripts/package-macos.sh").read_text(encoding="utf-8-sig")
        bundle = re.search(r'^BUNDLE_ID="([^"]+)"', macos, re.MULTILINE).group(1)
        self.assertIn('APP_NAME="PipitTerm"', macos)
        self.assertIn('BIN_NAME="PipitTerm"', macos)
        self.assertIn(f'== Some("{bundle}")', UPDATER_INSTALL)
        self.assertIn(f'APP_BUNDLE_ID: &str = "{bundle}"', (ROOT / "crates/pipit-plugin-ipc/src/macos.rs").read_text(encoding="utf-8-sig"))
        for suffix in ("windows-x86_64-setup.exe", "windows-x86_64-portable.zip", "macos-*.dmg"):
            self.assertIn(f"dist/PipitTerm-*-{suffix}", MAIN_WORKFLOW)
            self.assertIn(f"dist/PipitTerm-*-{suffix}.sha256", MAIN_WORKFLOW)
        self.assertEqual(MAIN_WORKFLOW.count('--title "PipitTerm $RELEASE_TAG"'), 2)

    def test_fresh_install_data_paths_and_plugin_registry_remain_consistent(self):
        settings = (ROOT / "crates/pipit-core/src/settings.rs").read_text(encoding="utf-8-sig")
        vault = (ROOT / "crates/pipit-vault/src/service.rs").read_text(encoding="utf-8-sig")
        settings_path = settings.split("pub fn default_settings_path()", 1)[1].split("\n}", 1)[0]
        vault_path = vault.split("pub fn default_vault_path()", 1)[1].split("\n}", 1)[0]
        data_paths = UPDATER_INSTALL.split("fn data_paths()", 1)[1].split("\n}", 1)[0]
        self.assertIn('.join("PipitTerm")', settings_path)
        self.assertIn('.join("PipitTerm")', vault_path)
        self.assertEqual(data_paths.count('.join("PipitTerm")'), 2)
        self.assertIn(r"VaultDir := ExpandConstant('{localappdata}\PipitTerm')", INSTALLER)
        self.assertIn(r"SettingsDir := ExpandConstant('{userappdata}\PipitTerm')", INSTALLER)
        registry = (ROOT / "crates/pipit-core/src/online_plugin_registry.rs").read_text(encoding="utf-8-sig")
        self.assertIn("https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/registry/registry.json", registry)
        self.assertNotIn("Pipit-Term-plugins", registry)

    def test_main_release_only_triggers_on_application_tags_and_has_no_plugin_keys(self):
        on_block = MAIN_WORKFLOW.split("jobs:", 1)[0]
        tags = re.findall(r'(?m)^\s+- ["\']([^"\']+)["\']$', on_block)
        self.assertEqual(tags, ["v*"])
        self.assertNotIn("plugin-", on_block)
        self.assertNotIn("PIPIT_PLUGIN_", MAIN_WORKFLOW)
        self.assertIn("https://github.com/WoChen5770/PipitTerm/releases/latest/download/update.json", (ROOT / "crates/pipit-updater/src/lib.rs").read_text(encoding="utf-8-sig"))
        self.assertIn('option_env!("PIPIT_UPDATE_ED25519_KEY")', (ROOT / "crates/pipit-updater/src/lib.rs").read_text(encoding="utf-8-sig"))

    def test_inno_uninstall_cleans_app_plugins_but_upgrade_preserves_them(self):
        setup = dict(line.split("=", 1) for line in section(INSTALLER, "Setup").splitlines() if "=" in line)
        self.assertEqual(setup["AppId"], "{{B8F7C2A1-4D9E-4B18-9F3C-7A6E2C1D8E50}")
        self.assertEqual(setup["DefaultDirName"], r"{autopf}\{#AppName}")
        self.assertEqual(setup["PrivilegesRequired"], "lowest")
        self.assertFalse(section(INSTALLER, "InstallDelete"))
        self.assertFalse(section(INSTALLER, "UninstallDelete"))
        code = section(INSTALLER, "Code")
        uninstall = code.split("procedure CurUninstallStepChanged", 1)[1]
        guard = uninstall.index("if (CurUninstallStep <> usPostUninstall) or UninstallSilent then")
        plugins = uninstall.index(r"PluginsDir := ExpandConstant('{app}\plugins')")
        delete = uninstall.index("DelTree(PluginsDir, True, True, True)")
        self.assertLess(guard, plugins)
        self.assertLess(plugins, delete)
        self.assertIn("Automatic uninstall during an upgrade is silent", uninstall)

        local = r"C:\Users\Distribution\AppData\Local"
        roaming = r"C:\Users\Distribution\AppData\Roaming"
        unrelated_plugins = ntpath.join(local, "UnrelatedApp", "plugins")
        assignments = dict(re.findall(r"(VaultDir|SettingsDir) := ExpandConstant\('([^']+)'\)", code))
        deletions = re.findall(r"DeleteDataFile\((VaultDir|SettingsDir) \+ '([^']+)', Failed\)", code)
        self.assertGreaterEqual(len(deletions), 8)
        expand = lambda value: value.replace("{localappdata}", local).replace("{userappdata}", roaming)
        removal_targets = [expand(assignments[variable]) + suffix for variable, suffix in deletions]
        removal_targets += [expand(assignments[variable]) for variable in re.findall(r"RemoveDir\((VaultDir|SettingsDir)\)", code)]
        for target in removal_targets:
            with self.subTest(cleanup=target):
                self.assertNotEqual(ntpath.normcase(ntpath.commonpath((unrelated_plugins, target))), ntpath.normcase(unrelated_plugins))
                self.assertNotEqual(ntpath.normcase(ntpath.commonpath((unrelated_plugins, target))), ntpath.normcase(target))

        files = [dict(re.findall(r'(\w+):\s*"([^"]+)"', line)) for line in section(INSTALLER, "Files").splitlines() if line.startswith("Source:")]
        self.assertEqual(len(files), 6)
        macros = dict(re.findall(r'(?m)^#define (\w+) "([^"]+)"', INSTALLER))
        names = []
        for item in files:
            self.assertEqual(item["DestDir"], "{app}")
            name = item.get("DestName", item["Source"].replace("{#RepoRoot}", ""))
            name = re.sub(r"\{#(\w+)\}", lambda match: macros[match.group(1)], name)
            names.append(ntpath.basename(name))
        self.assertEqual(set(names), {"PipitTerm.exe", "pipit-mcp.exe", "README.txt", "README.md", "LICENSE", "LICENSE-MIT"})
        for name in names:
            self.assertFalse(name.endswith((".pipit-plugin", ".exe")) and name.startswith("pipit-") and name not in {"PipitTerm.exe", "pipit-mcp.exe"})

        windows_launch = UPDATER_INSTALL.split("fn platform_install(", 1)[1].split("#[cfg(", 1)[0]
        self.assertIn('directory.join("PipitTerm-Setup.exe")', windows_launch)
        self.assertIn("Command::new(installer)", windows_launch)
        self.assertIn('"/NORESTART"', windows_launch)
        self.assertIn('"/NOCLOSEAPPLICATIONS"', windows_launch)
        self.assertNotRegex(windows_launch, r"remove_dir_all|Remove-Item|LOCALAPPDATA|plugins")

    def test_main_build_and_portable_selection_do_not_build_or_copy_plugins(self):
        cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8-sig"))
        self.assertFalse((ROOT / "plugins/tool-adapters").exists())
        self.assertNotIn("plugins/tool-adapters", cargo["workspace"]["members"])
        self.assertNotIn("plugins/tool-adapters", cargo["workspace"].get("exclude", []))
        self.assertIn('$BinName = "PipitTerm"', PACKAGE_WINDOWS)
        self.assertIn('"--package", "pipit-app", "--package", "pipit-mcp"', PACKAGE_WINDOWS)
        self.assertIn('"--bin", $BinName, "--bin", "pipit-mcp"', PACKAGE_WINDOWS)
        self.assertIn(r'$payload = @($BinPath, $McpBinPath, (Join-Path $RootDir "packaging\windows\README.txt"))', PACKAGE_WINDOWS)
        self.assertIn("Compress-Archive -LiteralPath $payload", PACKAGE_WINDOWS)
        self.assertNotIn("pipit-tool-adapters", PACKAGE_WINDOWS)
        self.assertNotIn("plugins/tool-adapters", PACKAGE_WINDOWS)

    @unittest.skipUnless(POWERSHELL, "PowerShell is required to execute the production payload checker")
    def test_real_zip_checker_rejects_embedded_plugins_and_duplicate_or_nested_entries(self):
        checker = ROOT / "scripts/check-main-package-contents.ps1"
        valid = ("PipitTerm.exe", "pipit-mcp.exe", "README.txt")
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary:
            root = Path(temporary)
            cases = (valid, valid + ("pipit-putty.exe",), valid + ("putty.pipit-plugin",), valid + ("plugins/pipit-putty.exe",), valid + ("PipitTerm.exe",))
            for index, names in enumerate(cases):
                with self.subTest(entries=names):
                    archive = root / f"payload-{index}.zip"
                    with warnings.catch_warnings(), zipfile.ZipFile(archive, "w") as package:
                        warnings.simplefilter("ignore", UserWarning)
                        for name in names:
                            package.writestr(name, b"payload-fixture")
                    result = subprocess.run(
                        [POWERSHELL, "-NoProfile", "-NonInteractive", "-File", str(checker), "-PortableZip", str(archive)],
                        cwd=ROOT,
                        capture_output=True,
                        text=True,
                        encoding="utf-8",
                        errors="replace",
                        timeout=20,
                    )
                    self.assertEqual(result.returncode == 0, index == 0, result.stderr)
                    if index:
                        self.assertIn("The main portable payload contains an unexpected or duplicate file", result.stderr)

    def test_plugin_storage_uses_platform_directories_and_shared_relative_layout(self):
        manager = (ROOT / "crates/pipit-app/src/external_plugins.rs").read_text(encoding="utf-8-sig")
        self.assertNotIn("LOCALAPPDATA", manager)
        self.assertNotIn("registration.json", manager)
        self.assertNotIn("PluginBinding", manager)
        self.assertNotIn("installation_id", manager)
        self.assertIn("plugin_root(&app)", manager)
        self.assertIn("dirs::data_local_dir()", manager)
        self.assertIn("STATE_FILE_NAME", manager)
        layout = (ROOT / "crates/pipit-plugin-ipc/src/layout.rs").read_text(encoding="utf-8-sig")
        self.assertIn('PLUGINS_DIR_NAME: &str = "plugins"', layout)
        self.assertIn('APP_EXECUTABLE_NAME: &str = "PipitTerm.exe"', layout)
        self.assertIn('APP_EXECUTABLE_NAME: &str = "PipitTerm"', layout)
        self.assertIn("tool_layout_from_executable", layout)
        core = (ROOT / "crates/pipit-core/src/external_tools.rs").read_text(encoding="utf-8-sig")
        self.assertIn('Self::Putty => "pipit-putty.exe"', core)
        self.assertIn('Self::Putty => "pipit-putty"', core)
        handoff = (ROOT / "crates/pipit-app/src/external_handoff.rs").read_text(encoding="utf-8-sig")
        self.assertNotIn("installation_id", handoff)
        self.assertNotIn("UntrustedPlugin", handoff)
        self.assertNotIn("verify_plugin(tool, peer", handoff)
        self.assertIn("PluginChecker", handoff)

    def test_plugin_management_entry_and_service_are_available_on_macos(self):
        settings = (ROOT / "crates/pipit-ui/src/settings_window/mod.rs").read_text(encoding="utf-8-sig")
        self.assertEqual(settings.count('tr(lang, "Plugin Management", "插件管理")'), 1)
        self.assertNotIn("External Tool Adapters", settings)
        self.assertNotIn("外部工具兼容", settings)
        self.assertNotIn('#[cfg(any(target_os = "windows", test))]', settings)
        self.assertNotIn('#[cfg(not(any(target_os = "windows", test)))]', settings)
        self.assertIn("pub const ALL: [Self; 16]", settings)
        self.assertIn("Self::Ai | Self::Mcp | Self::ExternalTools => SettingsNavGroup::AiPlugins", settings)
        self.assertIn("Self::Keybindings | Self::About => SettingsNavGroup::System", settings)
        self.assertIn('tr(lang, "AI & Plugins", "智能与插件")', settings)
        self.assertIn('tr(lang, "Keybindings", "快捷键")', settings)
        self.assertIn('tr(lang, "About", "关于")', settings)
        panes = (ROOT / "crates/pipit-ui/src/settings_window/panes.rs").read_text(encoding="utf-8-sig")
        self.assertNotIn('#[cfg(any(target_os = "windows", test))]', panes)
        lib = (ROOT / "crates/pipit-ui/src/lib.rs").read_text(encoding="utf-8-sig")
        exported = re.search(r"pub use settings_window::external_plugins::\{([^}]*)\};", lib)
        self.assertIsNotNone(exported)
        self.assertIn("register_external_plugin_service", exported.group(1))
        self.assertIn("register_online_plugin_service", exported.group(1))
        self.assertNotIn('#[cfg(target_os = "windows")]\npub use settings_window::external_plugins', lib)
        main = (ROOT / "crates/pipit-app/src/main.rs").read_text(encoding="utf-8-sig")
        self.assertIn("use pipit_app::external_plugins::PluginManager;", main)
        self.assertNotIn("#[cfg(windows)]\nuse pipit_app::external_plugins::PluginManager;", main)
        self.assertIn("pipit_ui::register_external_plugin_service(local_plugins, cx);", main)
        self.assertIn("pipit_ui::register_online_plugin_service(Arc::new(online_plugins), cx);", main)
        panel = (ROOT / "crates/pipit-ui/src/settings_window/external_plugins.rs").read_text(encoding="utf-8-sig")
        for legacy in ("plugin-rebind", "已签名", "签名无效", "验证失败", "不兼容", "绑定当前主程序"):
            self.assertNotIn(legacy, panel)
        for required in ("Plugin Management", "插件管理", "Import local", "本地导入", "Upgrade", "升级", "Enable", "启用", "Disable", "停用", "Remove", "移除"):
            self.assertIn(required, panel)
        self.assertIn("No plugins imported yet.", panel)
        self.assertIn("plugin-empty", panel)
        self.assertNotIn("plugin-download", panel)
        self.assertNotIn("plugin-refresh", panel)
        self.assertNotIn("GitHub download", panel)
        self.assertNotIn("Refresh status", panel)
        self.assertNotIn("仅支持 Windows", panel)
        self.assertNotIn("Windows only", panel)


if __name__ == "__main__":
    unittest.main()
