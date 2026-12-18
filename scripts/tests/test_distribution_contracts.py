"""Exercise distribution paths and the actual release-tag resolver without installing."""

from __future__ import annotations

import importlib.util
import json
import ntpath
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import textwrap
import tomllib
import unittest
import warnings
import zipfile

ROOT = Path(__file__).resolve().parents[2]
POWERSHELL = shutil.which("pwsh") or shutil.which("powershell")
PLUGIN_WORKFLOW = (ROOT / ".github/workflows/plugin-release.yml").read_text(encoding="utf-8-sig")
PLUGIN_CI = (ROOT / ".github/workflows/plugin-ci.yml").read_text(encoding="utf-8-sig")
MAIN_WORKFLOW = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8-sig")
INSTALLER = (ROOT / "packaging/windows/pipit-term.iss").read_text(encoding="utf-8-sig")
UPDATER_INSTALL = (ROOT / "crates/pipit-updater/src/install.rs").read_text(encoding="utf-8-sig")
PACKAGE_WINDOWS = (ROOT / "scripts/package-windows.ps1").read_text(encoding="utf-8-sig")
PACKAGE_PLUGIN = (ROOT / "scripts/package-plugin.ps1").read_text(encoding="utf-8-sig")
PACKAGE_PLUGIN_PY = (ROOT / "scripts/package-plugin.py").read_text(encoding="utf-8-sig")
TOOLS = ("xshell", "putty", "winscp", "filezilla", "xftp")
SPEC = importlib.util.spec_from_file_location("distribution_package_plugin", ROOT / "scripts/package-plugin.py")
package_plugin = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(package_plugin)


def section(source: str, name: str) -> str:
    match = re.search(r"(?ms)^\[" + re.escape(name) + r"\]\s*\n(.*?)(?=^\[|\Z)", source)
    return match.group(1) if match else ""


def step_run(source: str, name: str) -> str:
    lines = source.splitlines()
    start = next(i for i, line in enumerate(lines) if line.strip() == "- name: " + name)
    end = next((i for i in range(start + 1, len(lines)) if lines[i].lstrip().startswith("- name:")), len(lines))
    run = next(i for i in range(start + 1, end) if lines[i].strip() == "run: |")
    indentation = len(lines[run]) - len(lines[run].lstrip())
    body = []
    for line in lines[run + 1:end]:
        if line.strip() and len(line) - len(line.lstrip()) <= indentation:
            break
        body.append(line)
    return textwrap.dedent("\n".join(body))


def powershell_script(script: str, environment: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [POWERSHELL, "-NoProfile", "-NonInteractive", "-Command", script],
        cwd=ROOT,
        env={**os.environ, **(environment or {})},
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=20,
    )


def read_output(path: Path) -> dict[str, str]:
    data = path.read_bytes()
    text = data.decode("utf-16" if data.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig")
    return dict(line.split("=", 1) for line in text.splitlines() if "=" in line)


def native_fixture() -> bytes:
    data = bytearray(256)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 64)
    data[64:68] = b"PE\0\0"
    struct.pack_into("<H", data, 68, 0x8664)
    return bytes(data)


class DistributionContracts(unittest.TestCase):
    def test_independent_plugin_workflow_has_no_signing_and_manual_dispatch_is_artifact_only(self):
        on_block = PLUGIN_WORKFLOW.split("permissions:", 1)[0]
        for tool in TOOLS:
            self.assertIn(f"- 'plugin-{tool}-v*'", on_block)
        self.assertIn("workflow_dispatch:", on_block)
        self.assertRegex(on_block, r"type:\s*choice")
        self.assertRegex(on_block, r"description:.*artifact only")
        self.assertRegex(PLUGIN_WORKFLOW, r"(?m)^\s*environment:\s*plugin-release\s*$")
        self.assertRegex(PLUGIN_WORKFLOW, r"(?m)^\s*make_latest:\s*['\"]false['\"]\s*$")
        self.assertIn("if: github.event_name == 'push'", PLUGIN_WORKFLOW)
        self.assertIn("actions/upload-artifact@v4", PLUGIN_WORKFLOW)
        self.assertIn("PIPIT_PLUGIN_VERSION: ${{ steps.plugin.outputs.version }}", PLUGIN_WORKFLOW)
        self.assertNotIn("PIPIT_PLUGIN_SIGNING_KEY", PLUGIN_WORKFLOW)
        self.assertNotIn("PIPIT_PLUGIN_ED25519_KEY", PLUGIN_WORKFLOW)
        self.assertNotIn("secrets.", PLUGIN_WORKFLOW)
        self.assertNotIn("cryptography", PLUGIN_WORKFLOW)
        self.assertNotIn("update.json", PLUGIN_WORKFLOW)
        self.assertNotIn("package-windows.ps1", PLUGIN_WORKFLOW)
        self.assertNotIn("PIPIT_UPDATE_", PLUGIN_WORKFLOW)
        self.assertIn("Plugin Management", PLUGIN_WORKFLOW)
        self.assertNotIn("External tool compatibility", PLUGIN_WORKFLOW)

    def test_main_release_only_triggers_on_application_tags_and_has_no_plugin_keys(self):
        on_block = MAIN_WORKFLOW.split("jobs:", 1)[0]
        tags = re.findall(r'(?m)^\s+- ["\']([^"\']+)["\']$', on_block)
        self.assertEqual(tags, ["v*"])
        self.assertNotIn("plugin-", on_block)
        self.assertNotIn("PIPIT_PLUGIN_", MAIN_WORKFLOW)
        self.assertIn("https://github.com/WoChen5770/Pipit-TTY/releases/latest/download/update.json", (ROOT / "crates/pipit-updater/src/lib.rs").read_text(encoding="utf-8-sig"))
        self.assertIn('option_env!("PIPIT_UPDATE_ED25519_KEY")', (ROOT / "crates/pipit-updater/src/lib.rs").read_text(encoding="utf-8-sig"))

    def test_plugin_ci_tests_and_builds_all_five_adapters_on_plugin_or_protocol_changes(self):
        for path in (
            "plugins/tool-adapters/**",
            "crates/pipit-core/src/external_tools.rs",
            "crates/pipit-core/src/external_plugin_service.rs",
            "crates/pipit-plugin-ipc/**",
            "scripts/package-plugin.py",
            "scripts/package-plugin.ps1",
        ):
            self.assertGreaterEqual(PLUGIN_CI.count(path), 2, path)
        self.assertIn("cargo test --locked --manifest-path plugins/tool-adapters/Cargo.toml --lib", PLUGIN_CI)
        self.assertIn("--bins", PLUGIN_CI)
        self.assertIn("PIPIT_PLUGIN_VERSION: 0.0.0-ci", PLUGIN_CI)
        for tool in TOOLS:
            self.assertIn(tool, PLUGIN_CI)
        self.assertIn("./scripts/package-plugin.ps1 -Tool $pluginTool -Version '0.0.0-ci'", PLUGIN_CI)

    @unittest.skipUnless(POWERSHELL, "PowerShell is required to execute the production tag resolver")
    def test_actual_resolver_emits_exactly_one_tool_and_semantic_version(self):
        resolver = step_run(PLUGIN_WORKFLOW, "Resolve one tool and independent version")
        valid_tags = [(tool, "1.2.3") for tool in TOOLS] + [("putty", "1.2.3-alpha.1"), ("xftp", "1.2.3+build.4")]
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary:
            output = Path(temporary) / "github-output.txt"
            for tool, version in valid_tags:
                with self.subTest(tool=tool, version=version):
                    output.unlink(missing_ok=True)
                    result = powershell_script(
                        resolver,
                        {
                            "PLUGIN_EVENT": "push",
                            "PLUGIN_TAG": f"plugin-{tool}-v{version}",
                            "GITHUB_OUTPUT": str(output),
                        },
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(read_output(output), {"tool": tool, "version": version})
            for tool, version, input_version in [("putty", "1.2.3", "1.2.3"), ("xftp", "2.0.0-rc.1", "v2.0.0-rc.1")]:
                with self.subTest(dispatch_tool=tool, dispatch_version=version):
                    output.unlink(missing_ok=True)
                    result = powershell_script(
                        resolver,
                        {
                            "PLUGIN_EVENT": "workflow_dispatch",
                            "PLUGIN_TAG": "",
                            "INPUT_TOOL": tool,
                            "INPUT_VERSION": input_version,
                            "GITHUB_OUTPUT": str(output),
                        },
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(read_output(output), {"tool": tool, "version": version})

    @unittest.skipUnless(POWERSHELL, "PowerShell is required to execute the production tag resolver")
    def test_actual_resolver_rejects_invalid_tags_and_manual_inputs(self):
        resolver = step_run(PLUGIN_WORKFLOW, "Resolve one tool and independent version")
        invalid_tags = ("v1.2.3", "plugin-unknown-v1.2.3", "plugin-putty-v1x2x3", "plugin-putty-v01.2.3", "plugin-putty-v1.2.3-01", "plugin-putty-v1.2.3-alpha..1", "plugin-putty-v1.2.3+build.", "plugin-putty-v1.2.3;echo injected", "plugin-putty-v" + "1" * 65)
        invalid_dispatches = (("unknown", "1.2.3"), ("putty", ""), ("putty", "1.2"), ("putty", "v1.2.3-01"), ("putty", "1.2.3;echo injected"))
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary:
            output = Path(temporary) / "github-output.txt"
            for tag in invalid_tags:
                with self.subTest(tag=tag):
                    output.unlink(missing_ok=True)
                    result = powershell_script(
                        resolver,
                        {"PLUGIN_EVENT": "push", "PLUGIN_TAG": tag, "GITHUB_OUTPUT": str(output)},
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse(output.exists())
            for tool, version in invalid_dispatches:
                with self.subTest(tool=tool, version=version):
                    output.unlink(missing_ok=True)
                    result = powershell_script(
                        resolver,
                        {
                            "PLUGIN_EVENT": "workflow_dispatch",
                            "PLUGIN_TAG": "",
                            "INPUT_TOOL": tool,
                            "INPUT_VERSION": version,
                            "GITHUB_OUTPUT": str(output),
                        },
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse(output.exists())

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
        legacy_plugins = ntpath.join(local, "Pipit Term", "plugins")
        assignments = dict(re.findall(r"(VaultDir|SettingsDir) := ExpandConstant\('([^']+)'\)", code))
        deletions = re.findall(r"DeleteDataFile\((VaultDir|SettingsDir) \+ '([^']+)', Failed\)", code)
        self.assertGreaterEqual(len(deletions), 8)
        expand = lambda value: value.replace("{localappdata}", local).replace("{userappdata}", roaming)
        removal_targets = [expand(assignments[variable]) + suffix for variable, suffix in deletions]
        removal_targets += [expand(assignments[variable]) for variable in re.findall(r"RemoveDir\((VaultDir|SettingsDir)\)", code)]
        for target in removal_targets:
            with self.subTest(cleanup=target):
                self.assertNotEqual(ntpath.normcase(ntpath.commonpath((legacy_plugins, target))), ntpath.normcase(legacy_plugins))
                self.assertNotEqual(ntpath.normcase(ntpath.commonpath((legacy_plugins, target))), ntpath.normcase(target))

        files = [dict(re.findall(r'(\w+):\s*"([^"]+)"', line)) for line in section(INSTALLER, "Files").splitlines() if line.startswith("Source:")]
        self.assertEqual(len(files), 6)
        macros = dict(re.findall(r'(?m)^#define (\w+) "([^"]+)"', INSTALLER))
        names = []
        for item in files:
            self.assertEqual(item["DestDir"], "{app}")
            name = item.get("DestName", item["Source"].replace("{#RepoRoot}", ""))
            name = re.sub(r"\{#(\w+)\}", lambda match: macros[match.group(1)], name)
            names.append(ntpath.basename(name))
        self.assertEqual(set(names), {"pipit-term.exe", "pipit-mcp.exe", "README.txt", "README.md", "LICENSE", "LICENSE-MIT"})
        for name in names:
            self.assertFalse(name.endswith((".pipit-plugin", ".exe")) and name.startswith("pipit-") and name not in {"pipit-term.exe", "pipit-mcp.exe"})

        windows_launch = UPDATER_INSTALL.split("#[cfg(windows)]", 1)[1].split("#[cfg(", 1)[0]
        self.assertIn('directory.path().join("Pipit-Term-Setup.exe")', windows_launch)
        self.assertIn("Command::new(installer)", windows_launch)
        self.assertIn('.arg("/NORESTART")', windows_launch)
        self.assertNotRegex(windows_launch, r"remove_dir_all|Remove-Item|LOCALAPPDATA|plugins")

    def test_plugin_version_metadata_is_injected_from_the_tag_not_hardcoded_resources(self):
        resources = sorted((ROOT / "plugins/tool-adapters/resources").glob("*.rc"))
        self.assertEqual({path.stem for path in resources}, set(TOOLS))
        for path in resources:
            text = path.read_text(encoding="utf-8-sig")
            self.assertNotRegex(text, r"FILEVERSION\s+\d")
            self.assertNotRegex(text, r"PRODUCTVERSION\s+\d")
            self.assertNotRegex(text, r'VALUE "FileVersion", "\d')
            self.assertNotRegex(text, r'VALUE "ProductVersion", "\d')
            self.assertIn("@FILEVERSION@", text)
            self.assertIn("@FILEVERSION_STRING@", text)
            self.assertIn("@PRODUCTVERSION@", text)
        build = (ROOT / "plugins/tool-adapters/build.rs").read_text(encoding="utf-8-sig")
        self.assertIn('const VERSION_ENV: &str = "PIPIT_PLUGIN_VERSION";', build)
        self.assertIn(".replace(\"@FILEVERSION@\", &numeric)", build)
        self.assertIn(".replace(\"@PRODUCTVERSION@\", &version)", build)
        for tool in TOOLS:
            self.assertIn(f'("pipit-{tool}", "{tool}")', build)
        self.assertIn("$env:PIPIT_PLUGIN_VERSION = $Version", PACKAGE_PLUGIN)
        self.assertIn(".VersionInfo.ProductVersion", PACKAGE_PLUGIN)
        self.assertNotIn("PIPIT_PLUGIN_SIGNING_KEY", PACKAGE_PLUGIN)
        self.assertNotIn("PIPIT_PLUGIN_ED25519_KEY", PACKAGE_PLUGIN)
        self.assertNotIn("TestKey", PACKAGE_PLUGIN)
        self.assertNotIn("AppVersionRange", PACKAGE_PLUGIN)
        self.assertNotIn("cryptography", PACKAGE_PLUGIN_PY)
        self.assertNotIn("base64", PACKAGE_PLUGIN_PY)
        self.assertNotIn("ed25519", PACKAGE_PLUGIN_PY.lower())

    def test_main_build_and_portable_selection_do_not_build_or_copy_a_launcher(self):
        cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8-sig"))
        self.assertIn("plugins/tool-adapters", cargo["workspace"]["exclude"])
        self.assertNotIn("plugins/tool-adapters", cargo["workspace"]["members"])
        self.assertIn('$BinName = "pipit-term"', PACKAGE_WINDOWS)
        self.assertIn('"--package", "pipit-app", "--package", "pipit-mcp"', PACKAGE_WINDOWS)
        self.assertIn('"--bin", $BinName, "--bin", "pipit-mcp"', PACKAGE_WINDOWS)
        self.assertIn(r'$payload = @($BinPath, $McpBinPath, (Join-Path $RootDir "packaging\windows\README.txt"))', PACKAGE_WINDOWS)
        self.assertIn("Compress-Archive -LiteralPath $payload", PACKAGE_WINDOWS)
        self.assertNotIn("pipit-tool-adapters", PACKAGE_WINDOWS)
        self.assertNotIn("plugins/tool-adapters", PACKAGE_WINDOWS)

    @unittest.skipUnless(POWERSHELL, "PowerShell is required to execute the production payload checker")
    def test_real_zip_checker_rejects_embedded_plugins_and_duplicate_or_nested_entries(self):
        checker = ROOT / "scripts/check-main-package-contents.ps1"
        valid = ("pipit-term.exe", "pipit-mcp.exe", "README.txt")
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary:
            root = Path(temporary)
            cases = (valid, valid + ("pipit-putty.exe",), valid + ("putty.pipit-plugin",), valid + ("plugins/pipit-putty.exe",), valid + ("pipit-term.exe",))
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

    def test_generated_manifest_fields_match_the_application_contract(self):
        core = (ROOT / "crates/pipit-core/src/external_tools.rs").read_text(encoding="utf-8-sig")
        body = re.search(r"pub struct PluginManifest \{(.*?)\n\}", core, re.S).group(1)
        fields = set(re.findall(r"pub (\w+):", body))
        self.assertEqual(fields, {"format_version", "tool_id", "version", "purpose", "executable"})
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary:
            root = Path(temporary)
            executable = root / "fixture.exe"
            executable.write_bytes(native_fixture())
            for tool in TOOLS:
                output = root / f"{tool}.pipit-plugin"
                package_plugin.build_package(tool, "1.2.3", "x86_64", executable, output)
                with zipfile.ZipFile(output) as archive:
                    self.assertEqual(archive.namelist(), ["manifest.json", f"pipit-{tool}.exe"])
                    manifest = json.loads(archive.read("manifest.json"))
                    self.assertEqual(set(manifest), fields)
                    self.assertEqual(manifest["tool_id"], tool)
                    self.assertEqual(manifest["purpose"], "ssh" if tool in TOOLS[:2] else "sftp")
                    self.assertEqual(manifest["executable"], f"pipit-{tool}.exe")
                self.assertTrue(output.with_name(output.name + ".sha256").exists())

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
        self.assertIn('APP_EXECUTABLE_NAME: &str = "pipit-term.exe"', layout)
        self.assertIn('APP_EXECUTABLE_NAME: &str = "pipit-term"', layout)
        self.assertIn("tool_layout_from_executable", layout)
        core = (ROOT / "crates/pipit-core/src/external_tools.rs").read_text(encoding="utf-8-sig")
        self.assertIn('Self::Putty => "pipit-putty.exe"', core)
        self.assertIn('Self::Putty => "pipit-putty"', core)
        adapter = (ROOT / "plugins/tool-adapters/src/lib.rs").read_text(encoding="utf-8-sig")
        self.assertIn("validate_plugin_state", adapter)
        self.assertIn("read_plugin_state", adapter)
        self.assertIn("PluginUnavailable", adapter)
        adapter_windows = (ROOT / "plugins/tool-adapters/src/windows.rs").read_text(encoding="utf-8-sig")
        self.assertIn("validate_plugin_state(request.tool_id, &executable)", adapter_windows)
        self.assertNotIn("read_verified_binding", adapter_windows)
        self.assertNotIn("installation_id", adapter_windows)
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
        self.assertIn("pub const ALL: [Self; 13]", settings)
        self.assertIn("Self::Ai | Self::Mcp | Self::ExternalTools | Self::KeybindingsAbout", settings)
        panes = (ROOT / "crates/pipit-ui/src/settings_window/panes.rs").read_text(encoding="utf-8-sig")
        self.assertNotIn('#[cfg(any(target_os = "windows", test))]', panes)
        lib = (ROOT / "crates/pipit-ui/src/lib.rs").read_text(encoding="utf-8-sig")
        self.assertIn("pub use settings_window::external_plugins::register_external_plugin_service;", lib)
        self.assertNotIn('#[cfg(target_os = "windows")]\npub use settings_window::external_plugins', lib)
        main = (ROOT / "crates/pipit-app/src/main.rs").read_text(encoding="utf-8-sig")
        self.assertIn("use pipit_app::external_plugins::PluginManager;", main)
        self.assertNotIn("#[cfg(windows)]\nuse pipit_app::external_plugins::PluginManager;", main)
        self.assertIn("pipit_ui::register_external_plugin_service(plugins, cx);", main)
        panel = (ROOT / "crates/pipit-ui/src/settings_window/external_plugins.rs").read_text(encoding="utf-8-sig")
        for legacy in ("plugin-rebind", "已签名", "签名无效", "验证失败", "不兼容", "绑定当前主程序"):
            self.assertNotIn(legacy, panel)
        for required in ("Plugin Management", "插件管理", "Import plugin", "导入插件", "Upgrade", "升级", "Enable", "启用", "Disable", "停用", "Remove", "移除"):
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
