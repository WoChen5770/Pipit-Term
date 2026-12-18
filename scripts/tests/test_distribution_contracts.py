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
from unittest.mock import patch
import warnings
import zipfile


ROOT = Path(__file__).resolve().parents[2]
POWERSHELL = shutil.which("pwsh") or shutil.which("powershell")
PLUGIN_WORKFLOW = (ROOT / ".github/workflows/plugin-release.yml").read_text(encoding="utf-8-sig")
MAIN_WORKFLOW = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8-sig")
INSTALLER = (ROOT / "packaging/windows/pipit-term.iss").read_text(encoding="utf-8-sig")
UPDATER_INSTALL = (ROOT / "crates/pipit-updater/src/install.rs").read_text(encoding="utf-8-sig")
PACKAGE_WINDOWS = (ROOT / "scripts/package-windows.ps1").read_text(encoding="utf-8-sig")
PACKAGE_PLUGIN = (ROOT / "scripts/package-plugin.ps1").read_text(encoding="utf-8-sig")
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
        cwd=ROOT, env={**os.environ, **(environment or {})}, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=20,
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
    def test_independent_tags_do_not_trigger_the_main_release_or_change_latest(self):
        plugin_triggers = PLUGIN_WORKFLOW.split("permissions:", 1)[0]
        main_triggers = MAIN_WORKFLOW.split("permissions:", 1)[0]
        self.assertEqual(re.findall(r"(?m)^\s+- ['\"]([^'\"]+)['\"]$", plugin_triggers), [f"plugin-{tool}-v*" for tool in TOOLS])
        self.assertEqual(re.findall(r"(?m)^\s+- ['\"]([^'\"]+)['\"]$", main_triggers), ["v*"])
        self.assertNotRegex(plugin_triggers, r"(?m)^\s*(?:release|workflow_run|repository_dispatch):")
        self.assertRegex(PLUGIN_WORKFLOW, r"(?m)^\s*environment:\s*plugin-release\s*$")
        self.assertRegex(PLUGIN_WORKFLOW, r"(?m)^\s*make_latest:\s*['\"]false['\"]\s*$")
        self.assertNotIn("update.json", PLUGIN_WORKFLOW)
        self.assertNotIn("package-windows.ps1", PLUGIN_WORKFLOW)
        self.assertNotIn("PIPIT_UPDATE_", PLUGIN_WORKFLOW)
        public = "$" + "{{ vars.PIPIT_PLUGIN_ED25519_KEY }}"
        self.assertGreaterEqual(PLUGIN_WORKFLOW.count(public), 2)
        self.assertIn(public, MAIN_WORKFLOW)
        self.assertIn("PIPIT_PLUGIN_SIGNING_KEY: " + "$" + "{{ secrets.PIPIT_PLUGIN_SIGNING_KEY }}", PLUGIN_WORKFLOW)
        updater = (ROOT / "crates/pipit-updater/src/lib.rs").read_text(encoding="utf-8-sig")
        self.assertIn("https://github.com/WoChen5770/Pipit-TTY/releases/latest/download/update.json", updater)
        self.assertIn('option_env!("PIPIT_UPDATE_ED25519_KEY")', updater)
        self.assertEqual(package_plugin.DOMAIN, b"Pipit Term plugin manifest v1\0")
        self.assertNotEqual(package_plugin.DOMAIN, b"Pipit TTY update package SHA256\0")

    @unittest.skipUnless(POWERSHELL, "PowerShell is required to execute the production tag resolver")
    def test_actual_tag_resolver_emits_exactly_one_tool_and_semantic_version(self):
        resolver = step_run(PLUGIN_WORKFLOW, "Resolve one tool and independent version")
        valid = [(tool, "1.2.3") for tool in TOOLS] + [("putty", "1.2.3-alpha.1"), ("xftp", "1.2.3+build.4")]
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary:
            output = Path(temporary) / "github-output.txt"
            for tool, version in valid:
                with self.subTest(tool=tool, version=version):
                    output.unlink(missing_ok=True)
                    result = powershell_script(resolver, {"PLUGIN_TAG": f"plugin-{tool}-v{version}", "GITHUB_OUTPUT": str(output)})
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(read_output(output), {"tool": tool, "version": version})

    @unittest.skipUnless(POWERSHELL, "PowerShell is required to execute the production tag resolver")
    def test_actual_tag_resolver_rejects_main_tags_ambiguous_versions_and_unsupported_tools(self):
        resolver = step_run(PLUGIN_WORKFLOW, "Resolve one tool and independent version")
        invalid = ("v1.2.3", "plugin-unknown-v1.2.3", "plugin-putty-v1x2x3", "plugin-putty-v01.2.3", "plugin-putty-v1.2.3-01", "plugin-putty-v1.2.3-alpha..1", "plugin-putty-v1.2.3+build.", "plugin-putty-v1.2.3;echo injected")
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary:
            output = Path(temporary) / "github-output.txt"
            for tag in invalid:
                with self.subTest(tag=tag):
                    output.unlink(missing_ok=True)
                    result = powershell_script(resolver, {"PLUGIN_TAG": tag, "GITHUB_OUTPUT": str(output)})
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse(output.exists())

    def test_inno_update_and_optional_uninstall_cleanup_leave_the_plugin_tree_outside_their_targets(self):
        setup = dict(line.split("=", 1) for line in section(INSTALLER, "Setup").splitlines() if "=" in line)
        self.assertEqual(setup["AppId"], "{{B8F7C2A1-4D9E-4B18-9F3C-7A6E2C1D8E50}")
        self.assertEqual(setup["DefaultDirName"], r"{autopf}\{#AppName}")
        self.assertEqual(setup["PrivilegesRequired"], "lowest")
        self.assertFalse(section(INSTALLER, "InstallDelete"))
        self.assertFalse(section(INSTALLER, "UninstallDelete"))
        code = section(INSTALLER, "Code")
        self.assertNotRegex(code, r"\b(?:DelTree|DeleteDirectory|RemoveDirectory)\s*\(")
        assignments = dict(re.findall(r"(VaultDir|SettingsDir) := ExpandConstant\('([^']+)'\)", code))
        deletions = re.findall(r"DeleteDataFile\((VaultDir|SettingsDir) \+ '([^']+)', Failed\)", code)
        self.assertGreaterEqual(len(deletions), 8)
        local = r"C:\Users\Distribution\AppData\Local"
        roaming = r"C:\Users\Distribution\AppData\Roaming"
        plugins = ntpath.join(local, "Pipit Term", "plugins")
        expand = lambda value: value.replace("{localappdata}", local).replace("{userappdata}", roaming)
        removal_targets = [expand(assignments[variable]) + suffix for variable, suffix in deletions]
        removal_targets += [expand(assignments[variable]) for variable in re.findall(r"RemoveDir\((VaultDir|SettingsDir)\)", code)]
        for target in removal_targets:
            with self.subTest(cleanup=target):
                self.assertNotEqual(ntpath.normcase(ntpath.commonpath((plugins, target))), ntpath.normcase(plugins))
                self.assertNotEqual(ntpath.normcase(ntpath.commonpath((plugins, target))), ntpath.normcase(target))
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
        for app in (ntpath.join(local, "Programs", "Pipit Term"), r"C:\Program Files\Pipit Term", ntpath.join(local, "Pipit Term")):
            for name in names:
                target = ntpath.join(app, name)
                self.assertNotEqual(ntpath.normcase(ntpath.commonpath((plugins, target))), ntpath.normcase(plugins))
        windows_launch = UPDATER_INSTALL.split('#[cfg(windows)]', 1)[1].split('#[cfg(', 1)[0]
        self.assertIn('directory.path().join("Pipit-Term-Setup.exe")', windows_launch)
        self.assertIn('Command::new(installer)', windows_launch)
        self.assertIn('.arg("/NORESTART")', windows_launch)
        self.assertNotRegex(windows_launch, r"remove_dir_all|Remove-Item|LOCALAPPDATA|plugins")

    def test_main_build_and_portable_selection_do_not_build_or_copy_a_launcher(self):
        cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8-sig"))
        self.assertIn("plugins/tool-adapters", cargo["workspace"]["exclude"])
        self.assertNotIn("plugins/tool-adapters", cargo["workspace"]["members"])
        self.assertIn('$BinName = "pipit-term"', PACKAGE_WINDOWS)
        self.assertIn('"--package", "pipit-app", "--package", "pipit-mcp"', PACKAGE_WINDOWS)
        self.assertIn('"--bin", $BinName, "--bin", "pipit-mcp"', PACKAGE_WINDOWS)
        self.assertIn(r'$payload = @($BinPath, $McpBinPath, (Join-Path $RootDir "packaging\windows\README.txt"))', PACKAGE_WINDOWS)
        self.assertIn('Compress-Archive -LiteralPath $payload', PACKAGE_WINDOWS)
        self.assertNotIn('pipit-tool-adapters', PACKAGE_WINDOWS)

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
                    result = subprocess.run([POWERSHELL, "-NoProfile", "-NonInteractive", "-File", str(checker), "-PortableZip", str(archive)], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=20)
                    self.assertEqual(result.returncode == 0, index == 0, result.stderr)
                    if index:
                        self.assertIn("The main portable payload contains an unexpected or duplicate file", result.stderr)

    def test_generated_manifest_fields_match_the_application_contract(self):
        core = (ROOT / "crates/pipit-core/src/external_tools.rs").read_text(encoding="utf-8-sig")
        body = re.search(r"pub struct PluginManifest \{(.*?)\n\}", core, re.S).group(1)
        fields = set(re.findall(r"pub (\w+):", body))
        default = re.search(r"\$AppVersionRange = '([^']+)'", PACKAGE_PLUGIN).group(1)
        self.assertEqual(default, ">=0.1.0, <1.0.0")
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary, patch.dict(os.environ, {"PIPIT_PLUGIN_SIGNING_KEY": "", "PIPIT_PLUGIN_ED25519_KEY": ""}):
            root = Path(temporary)
            executable = root / "fixture.exe"
            executable.write_bytes(native_fixture())
            for tool in TOOLS:
                output = root / f"{tool}.pipit-plugin"
                package_plugin.build_package(tool, "1.2.3", "x86_64", executable, output, default, test_key=True)
                with zipfile.ZipFile(output) as archive:
                    manifest = json.loads(archive.read("manifest.json"))
                    self.assertEqual(set(manifest), fields)
                    self.assertEqual(manifest["tool_id"], tool)
                    self.assertEqual(manifest["purpose"], "ssh" if tool in TOOLS[:2] else "sftp")
                    self.assertEqual(manifest["executable"], f"pipit-{tool}.exe")
                    self.assertEqual(manifest["app_version_range"], default)

    def test_package_signer_rejects_versions_and_ranges_the_application_cannot_import(self):
        invalid_versions = ("1.2.3-01", "1.2.3-alpha..1", "1.2.3+build.", "1.2.3+" + "b" * 64)
        invalid_ranges = ("", ">=oops", ">=0.1.0 || <1.0.0", " >=0.1.0", "a" * 129)
        with tempfile.TemporaryDirectory(prefix="pipit distribution ") as temporary, patch.dict(os.environ, {"PIPIT_PLUGIN_SIGNING_KEY": "", "PIPIT_PLUGIN_ED25519_KEY": ""}):
            root = Path(temporary)
            executable = root / "fixture.exe"
            executable.write_bytes(native_fixture())
            for version, version_range in [(value, ">=0.1.0") for value in invalid_versions] + [("1.2.3", value) for value in invalid_ranges]:
                with self.subTest(version=version, app_version_range=version_range):
                    output = root / "rejected.pipit-plugin"
                    output.unlink(missing_ok=True)
                    with self.assertRaises(ValueError):
                        package_plugin.build_package("putty", version, "x86_64", executable, output, version_range, test_key=True)
                    self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
