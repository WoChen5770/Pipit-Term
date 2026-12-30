# Automatic updates

PipitTerm checks for signed releases in the background and can download them automatically. A verified download is kept in the current user's cache, separately for each installation path. The next launch installs it before opening the Vault. Clicking **Install and Restart** asks for confirmation before closing connections, transfers and editors. Closing to the tray does not install updates.

The official feed is `https://github.com/WoChen5770/PipitTerm/releases/latest/download/update.json`. Windows packages contain `PipitTerm.exe`; macOS packages contain `PipitTerm.app` with bundle identifier `com.pipit.term`. PipitTerm releases use the signed update path described below.

## Release configuration

The public key in `packaging/update-public-key.txt` is compiled into the client. The matching base64 Ed25519 private seed belongs in the repository's `PIPIT_UPDATE_SIGNING_KEY` Actions secret. Never commit this seed. The release tool rejects a private key that does not match the public key. `PIPIT_UPDATE_ED25519_KEY` remains available as a build-time override for private distributions.

Versions must match `workspace.package.version` and use semantic versioning. Push a new `vX.Y.Z` tag after committing the implementation and release notes at `.github/releases/vX.Y.Z.md`. The release workflow builds the Windows installer, portable ZIP and macOS DMG, signs the packages and `update.json`, uploads everything to a draft, then publishes it. Published versions must not be overwritten. Prereleases do not enter the stable update channel.

Generate a replacement key only as part of a planned key transition:

```text
cargo run -p pipit-updater --bin pipit-update-release -- keygen PRIVATE_PATH PUBLIC_PATH
```

An existing client must first receive a version trusting the replacement key before releases switch to it. Put the new public key in `packaging/update-public-key-next.txt`, release a bridge version signed with the old key, then promote the new public key and update the signing Secret for the subsequent release. Keep an offline backup of the signing seed in a password manager.

## Installation and recovery

Windows installer updates preserve the original installation directory and installation scope. Inno Setup owns the installation and may request administrator approval for a machine-wide installation. Silent upgrades do not launch the app through Inno's interactive post-install action; the helper launches the new app and waits for a startup acknowledgement. Busy executable files cause the update to fail rather than forcibly terminate other processes. Close external MCP clients if they are using `pipit-mcp.exe`.

Portable updates accept only the known main application files, reject duplicate or nested ZIP entries and preserve unrelated files and plugins. macOS stages the signed bundle on the installation volume and exchanges it atomically with the previous bundle. A read-only DMG or unwritable application directory cannot be updated in place.

The helper verifies the cached manifest and package again, waits for the parent process to exit, and acquires an exclusive maintenance lock shared by the desktop and MCP processes. An active MCP client or another running installation causes the update to stop before changing files. It then backs up the application files, encrypted SQLite Vault using SQLite's consistent backup API, and settings. If the new process exits before acknowledging startup, the helper restores the previous program and backed-up data. A running process that does not acknowledge startup is not forcibly killed or rolled back. The application records installation phases and recovers an interrupted replacement on a subsequent launch when the executable can still start. Backups retain the current package and up to two previous cache directories; this mechanism does not protect against application bugs discovered after startup was acknowledged.

Cache location: the platform cache directory followed by `PipitTerm/updates/<installation-path-hash>/`. `outcome.json`, `update.log` and the package directory's `installer.log` describe failures. Failed attempts are not automatically retried at startup; use the update page to retry. Download and check failures retry with backoff. Network requests use HTTPS and bounded manifest/package sizes. A signature or checksum failure prevents installation.

Windows Authenticode signing and macOS Developer ID/notarization are separate from the update manifest signature. They require the publisher's certificates; the current macOS packaging retains its existing ad-hoc signing behavior.

## Validation

```text
cargo test -p pipit-updater --locked
cargo test -p pipit-ui --lib titlebar --locked
python -m unittest discover -s scripts/tests -p test_distribution_contracts.py
```

Before publishing, test updates between two PipitTerm builds with different versions in a disposable installation, including paths with spaces, cancelled elevation, executable locks, download corruption and startup failure.
