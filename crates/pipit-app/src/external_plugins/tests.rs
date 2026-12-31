use super::*;

use pipit_core::external_tools::PLUGIN_FORMAT_VERSION;
use zip::write::SimpleFileOptions;

fn executable() -> Vec<u8> {
    let mut bytes = vec![0; 256];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
    bytes[64..68].copy_from_slice(b"PE\0\0");
    bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
    bytes
}

fn fixture() -> (tempfile::TempDir, PluginManager) {
    let directory = tempfile::tempdir().unwrap();
    let install = fs::canonicalize(directory.path())
        .unwrap()
        .join("PipitTerm 安装");
    fs::create_dir_all(&install).unwrap();
    let root = install.join("plugins");
    let manager = PluginManager::new(root).unwrap();
    (directory, manager)
}

fn manifest(tool: ToolId, version: &str) -> PluginManifest {
    PluginManifest {
        format_version: PLUGIN_FORMAT_VERSION,
        tool_id: tool,
        version: version.into(),
        purpose: tool.protocol(),
        executable: tool.executable_name().into(),
    }
}

fn unsigned_entries(
    manifest: &PluginManifest,
    exe: &[u8],
    with_legacy_signature: bool,
) -> Vec<(String, Vec<u8>)> {
    let mut entries = vec![
        (
            "manifest.json".into(),
            serde_json::to_vec(manifest).unwrap(),
        ),
        (manifest.executable.clone(), exe.to_vec()),
    ];
    if with_legacy_signature {
        entries.push(("manifest.sig".into(), b"ignored legacy signature".to_vec()));
    }
    entries
}

fn archive(path: &Path, entries: &[(String, Vec<u8>)]) {
    let file = File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    for (name, bytes) in entries {
        writer
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

fn package(directory: &Path, tool: ToolId, version: &str) -> PathBuf {
    let path = directory.join(format!("{}-{version}.pipit-plugin", tool.as_str()));
    let exe = executable();
    archive(
        &path,
        &unsigned_entries(&manifest(tool, version), &exe, false),
    );
    path
}

fn package_with_signature(directory: &Path, tool: ToolId, version: &str) -> PathBuf {
    let path = directory.join(format!("{}-{version}-legacy.pipit-plugin", tool.as_str()));
    let exe = executable();
    archive(
        &path,
        &unsigned_entries(&manifest(tool, version), &exe, true),
    );
    path
}

fn install(manager: &PluginManager, path: &Path) {
    manager
        .install(manager.preview_package(path).unwrap())
        .unwrap();
}

fn status(manager: &PluginManager, tool: ToolId) -> PluginStatus {
    manager
        .list()
        .into_iter()
        .find(|info| info.tool == tool)
        .unwrap()
        .status
}

#[test]
fn a_clean_install_has_no_launchers_and_never_downloads_them() {
    let (_directory, manager) = fixture();
    assert_eq!(manager.list().len(), 6);
    assert!(
        manager
            .list()
            .iter()
            .all(|info| info.status == PluginStatus::NotInstalled)
    );
    assert!(
        ToolId::ALL
            .iter()
            .all(|tool| !manager.executable_path(*tool).exists())
    );
    assert!(!manager.root().exists());
}

#[test]
fn unsigned_and_legacy_signature_packages_install_enabled_by_default() {
    let (directory, manager) = fixture();
    install(
        &manager,
        &package_with_signature(directory.path(), ToolId::Putty, "1.0.0"),
    );
    let path = manager.usable_path(ToolId::Putty).unwrap();
    assert_eq!(path, manager.executable_path(ToolId::Putty));
    assert!(path.is_absolute());
    assert!(path.to_string_lossy().contains(&format!(
        "PipitTerm 安装{}plugins{}putty",
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR
    )));
    let installed = manager.verify_installed(ToolId::Putty).unwrap();
    assert_eq!(installed.manifest.version, "1.0.0");
    assert!(installed.state.enabled);
    let tool_dir = path.parent().unwrap();
    assert!(tool_dir.join("manifest.json").exists());
    assert!(tool_dir.join("state.json").exists());
    assert!(!tool_dir.join("manifest.sig").exists());
    assert!(!tool_dir.join("binding.json").exists());
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Enabled);

    install(
        &manager,
        &package(directory.path(), ToolId::Winscp, "2.0.0"),
    );
    assert_eq!(status(&manager, ToolId::Winscp), PluginStatus::Enabled);
}

#[test]
fn legacy_manifest_fields_and_arbitrary_executable_bytes_do_not_gate_import() {
    let (directory, manager) = fixture();
    let exe = b"not a PE executable from another platform";
    let manifest = manifest(ToolId::Xshell, "1.0.0");
    let mut legacy = serde_json::to_value(&manifest).unwrap();
    legacy["platform"] = "macos".into();
    legacy["architecture"] = "aarch64".into();
    legacy["app_version_range"] = ">=99.0.0".into();
    legacy["communication_version"] = 99.into();
    legacy["sha256"] = "not-a-digest".into();
    let path = directory.path().join("legacy.pipit-plugin");
    archive(
        &path,
        &[
            ("manifest.json".into(), serde_json::to_vec(&legacy).unwrap()),
            ("manifest.sig".into(), b"legacy".to_vec()),
            (manifest.executable.clone(), exe.to_vec()),
        ],
    );
    let package = manager.preview_package(&path).unwrap();
    assert_eq!(package.manifest.tool_id, ToolId::Xshell);
    manager.install(package).unwrap();
    assert_eq!(
        manager.usable_path(ToolId::Xshell).unwrap(),
        manager.executable_path(ToolId::Xshell)
    );
    assert_eq!(status(&manager, ToolId::Xshell), PluginStatus::Enabled);
}

#[test]
fn traversal_absolute_ads_unknown_and_duplicate_entries_cannot_write_files() {
    let (directory, manager) = fixture();
    let exe = executable();
    let manifest = manifest(ToolId::Putty, "1.0.0");
    let path = directory.path().join("unsafe.pipit-plugin");
    let executable = manifest.executable.clone();
    for name in [
        format!("../{executable}"),
        format!("/{executable}"),
        format!(r"C:\{executable}"),
        format!("{executable}:payload"),
        "install.ps1".into(),
        "manifest.json/child".into(),
    ] {
        let mut entries = unsigned_entries(&manifest, &exe, false);
        entries[1].0 = name.clone();
        if entries.len() < 3 {
            entries.push(("manifest.sig".into(), b"legacy".to_vec()));
        }
        archive(&path, &entries);
        assert_eq!(
            manager.preview_package(&path).unwrap_err(),
            PluginError::InvalidPackage,
            "entry {name}"
        );
    }
    let mut entries = unsigned_entries(&manifest, &exe, false);
    entries.push(("MANIFEST.JSON".into(), entries[0].1.clone()));
    archive(&path, &entries);
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
    assert!(!manager.executable_path(ToolId::Putty).exists());
    assert!(!manager.root().exists());
}

#[test]
fn symlink_archive_entries_extra_files_and_corrupt_archives_are_rejected() {
    let (directory, manager) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0");
    let mut bytes = fs::read(&path).unwrap();
    let central = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, chunk)| *chunk == b"PK\x01\x02")
        .map(|(at, _)| at)
        .last()
        .unwrap();
    bytes[central + 5] = 3;
    bytes[central + 38..central + 42].copy_from_slice(&(0o120777u32 << 16).to_le_bytes());
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
    let manifest = manifest(ToolId::Putty, "1.0.0");
    let exe = executable();
    let mut extra = unsigned_entries(&manifest, &exe, false);
    extra.push(("install.ps1".into(), b"never execute".to_vec()));
    let missing_manifest = vec![
        ("manifest.sig".into(), b"legacy".to_vec()),
        (manifest.executable.clone(), exe.clone()),
    ];
    let missing_executable = vec![
        (
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        ),
        ("manifest.sig".into(), b"legacy".to_vec()),
    ];
    let wrong_executable = vec![
        (
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        ),
        (ToolId::Winscp.executable_name().into(), exe.clone()),
    ];
    for invalid in [
        extra,
        missing_manifest,
        missing_executable,
        wrong_executable,
    ] {
        archive(&path, &invalid);
        assert_eq!(
            manager.preview_package(&path).unwrap_err(),
            PluginError::InvalidPackage
        );
    }
    fs::write(&path, b"not a zip").unwrap();
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
}

#[test]
fn decompression_limits_and_central_attributes_are_enforced_before_installation() {
    let (directory, manager) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0");
    let mut entries = unsigned_entries(&manifest(ToolId::Putty, "1.0.0"), &executable(), false);
    entries[0].1 = vec![b'A'; MAX_MANIFEST as usize + 1];
    archive(&path, &entries);
    assert!(fs::metadata(&path).unwrap().len() < MAX_MANIFEST);
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::SizeLimit
    );
    archive(
        &path,
        &unsigned_entries(&manifest(ToolId::Putty, "1.0.0"), &executable(), false),
    );
    let mut bytes = fs::read(&path).unwrap();
    let central = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, chunk)| *chunk == b"PK\x01\x02")
        .map(|(at, _)| at)
        .last()
        .unwrap();
    bytes[central + 24..central + 28].copy_from_slice(&((MAX_EXECUTABLE + 1) as u32).to_le_bytes());
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::SizeLimit
    );
    for attribute in [0x400u32, 0x10] {
        archive(
            &path,
            &unsigned_entries(&manifest(ToolId::Putty, "1.0.0"), &executable(), false),
        );
        let mut bytes = fs::read(&path).unwrap();
        let central = bytes
            .windows(4)
            .enumerate()
            .filter(|(_, chunk)| *chunk == b"PK\x01\x02")
            .map(|(at, _)| at)
            .last()
            .unwrap();
        let original = u32::from_le_bytes(bytes[central + 38..central + 42].try_into().unwrap());
        bytes[central + 38..central + 42].copy_from_slice(&(original | attribute).to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            manager.preview_package(&path).unwrap_err(),
            PluginError::InvalidPackage
        );
    }
}

#[test]
fn a_traversal_local_header_cannot_hide_behind_a_valid_central_filename() {
    let (directory, manager) = fixture();
    let manifest = manifest(ToolId::Putty, "1.0.0");
    let path = package(directory.path(), ToolId::Putty, "1.0.0");
    let mut bytes = fs::read(&path).unwrap();
    let local = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, chunk)| *chunk == b"PK\x03\x04")
        .map(|(at, _)| at)
        .last()
        .unwrap();
    let entry_len = manifest.executable.len();
    assert_eq!(
        u16::from_le_bytes([bytes[local + 26], bytes[local + 27]]) as usize,
        entry_len
    );
    let replacement = format!("../{}", "x".repeat(entry_len - 3));
    bytes[local + 30..local + 30 + entry_len].copy_from_slice(replacement.as_bytes());
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
}

#[test]
fn two_upgrades_keep_the_absolute_path_and_enabled_state() {
    let (directory, manager) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Winscp, "1.0.0"),
    );
    let other = fs::read(manager.usable_path(ToolId::Winscp).unwrap()).unwrap();
    let expected = manager.executable_path(ToolId::Putty);
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        install(&manager, &package(directory.path(), ToolId::Putty, version));
        assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), expected);
        assert!(expected.is_absolute());
        let installed = manager.verify_installed(ToolId::Putty).unwrap();
        assert_eq!(installed.manifest.version, version);
        assert!(installed.state.enabled);
        assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Enabled);
        assert_eq!(
            fs::read(manager.usable_path(ToolId::Winscp).unwrap()).unwrap(),
            other
        );
    }
}

#[test]
fn disable_and_enable_preserve_path_and_existing_sessions_while_blocking_new_use() {
    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    let path = manager.usable_path(ToolId::Putty).unwrap();
    let active = manager.begin_use(ToolId::Putty).unwrap();
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::InUse);
    assert_eq!(manager.remove(ToolId::Putty), Err(PluginError::Busy));
    let new = package(directory.path(), ToolId::Putty, "1.1.0");
    assert_eq!(
        manager.install(manager.preview_package(&new).unwrap()),
        Err(PluginError::Busy)
    );

    manager.set_enabled(ToolId::Putty, false).unwrap();
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Disabled);
    assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), path);
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.0.0"
    );
    assert_eq!(
        manager.begin_use(ToolId::Putty).err(),
        Some(PluginError::Disabled)
    );
    drop(active);

    install(&manager, &package(directory.path(), ToolId::Putty, "1.1.0"));
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Disabled);
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.1.0"
    );
    assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), path);

    manager.set_enabled(ToolId::Putty, true).unwrap();
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Enabled);
    assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), path);
    let lease = manager.begin_use(ToolId::Putty).unwrap();
    drop(lease);
}

#[cfg(windows)]
#[test]
fn an_occupied_executable_preserves_every_old_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    let path = manager.executable_path(ToolId::Putty);
    let busy = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert_eq!(manager.remove(ToolId::Putty), Err(PluginError::Busy));
    let new = package(directory.path(), ToolId::Putty, "1.1.0");
    assert_eq!(
        manager.install(manager.preview_package(&new).unwrap()),
        Err(PluginError::Busy)
    );
    assert!(path.parent().unwrap().join("manifest.json").exists());
    assert!(path.parent().unwrap().join("state.json").exists());
    drop(busy);
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.0.0"
    );
}

#[test]
fn missing_or_corrupt_files_and_state_are_missing_and_reimport_repairs_the_same_path() {
    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    let path = manager.usable_path(ToolId::Putty).unwrap();
    let state = path.parent().unwrap().join("state.json");
    fs::write(&state, b"corrupt").unwrap();
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Missing);
    assert_eq!(
        manager.usable_path(ToolId::Putty),
        Err(PluginError::Missing)
    );
    assert_eq!(
        manager.begin_use(ToolId::Putty).err(),
        Some(PluginError::Missing)
    );
    assert_eq!(
        manager.set_enabled(ToolId::Putty, true),
        Err(PluginError::Missing)
    );
    install(&manager, &package(directory.path(), ToolId::Putty, "1.1.0"));
    assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), path);
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Enabled);
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.1.0"
    );

    fs::remove_file(&path).unwrap();
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Missing);
    install(&manager, &package(directory.path(), ToolId::Putty, "1.2.0"));
    assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), path);
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.2.0"
    );
}

#[test]
fn reimport_after_a_lost_state_defaults_to_enabled() {
    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    manager.set_enabled(ToolId::Putty, false).unwrap();
    fs::remove_file(
        manager
            .executable_path(ToolId::Putty)
            .parent()
            .unwrap()
            .join("state.json"),
    )
    .unwrap();
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Missing);
    install(&manager, &package(directory.path(), ToolId::Putty, "1.1.0"));
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Enabled);
}

#[test]
fn preview_is_reverified_and_cannot_install_another_tool() {
    use pipit_core::external_plugin_service::ExternalPluginService;
    let (directory, manager) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0");
    let preview = ExternalPluginService::preview_package(&manager, &path).unwrap();
    assert_eq!(preview.destination, manager.executable_path(ToolId::Putty));
    fs::copy(package(directory.path(), ToolId::Putty, "2.0.0"), &path).unwrap();
    assert_eq!(
        ExternalPluginService::install(&manager, &preview),
        Err(pipit_core::external_plugin_service::PluginError::InvalidPackage)
    );
    assert!(!manager.executable_path(ToolId::Putty).exists());

    let path = package(directory.path(), ToolId::Putty, "1.0.0");
    let mut preview = ExternalPluginService::preview_package(&manager, &path).unwrap();
    preview.manifest.tool_id = ToolId::Winscp;
    preview.manifest.purpose = ToolId::Winscp.protocol();
    preview.manifest.executable = ToolId::Winscp.executable_name().into();
    assert_eq!(
        ExternalPluginService::install(&manager, &preview),
        Err(pipit_core::external_plugin_service::PluginError::InvalidPackage)
    );
    assert!(!manager.executable_path(ToolId::Winscp).exists());
}

fn transaction_fixture(manager: &PluginManager, tool: ToolId) -> (Transaction, PathBuf, PathBuf) {
    let nonce = Uuid::new_v4();
    let transaction = Transaction {
        schema_version: 1,
        tool,
        stage: format!(".stage-{}-{nonce}", tool.as_str()),
        backup: format!(".backup-{}-{nonce}", tool.as_str()),
    };
    let stage = manager
        .transaction_dir(&transaction.stage, tool, "stage")
        .unwrap();
    let backup = manager
        .transaction_dir(&transaction.backup, tool, "backup")
        .unwrap();
    (transaction, stage, backup)
}

fn write_staged(manager: &PluginManager, directory: &Path, tool: ToolId, version: &str) {
    fs::create_dir(directory).unwrap();
    let package = manager
        .preview_package(&package(directory.parent().unwrap(), tool, version))
        .unwrap();
    write_new(
        &directory.join("manifest.json"),
        &serde_json::to_vec(&package.manifest).unwrap(),
    )
    .unwrap();
    write_new(&directory.join(tool.executable_name()), &package.executable).unwrap();
    write_json_new(
        &directory.join(STATE_FILE_NAME),
        &PluginState {
            schema_version: PLUGIN_STATE_SCHEMA_VERSION,
            enabled: true,
        },
    )
    .unwrap();
}

#[test]
fn interruption_before_switching_or_after_moving_the_old_version_restores_it() {
    for moved_old in [false, true] {
        let (directory, manager) = fixture();
        install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
        let (transaction, stage, backup) = transaction_fixture(&manager, ToolId::Putty);
        fs::create_dir(&stage).unwrap();
        if moved_old {
            fs::rename(manager.tool_dir(ToolId::Putty), &backup).unwrap();
        }
        atomic_json(&manager.transaction_path(ToolId::Putty), &transaction).unwrap();
        manager.recover(ToolId::Putty).unwrap();
        assert_eq!(
            manager
                .verify_installed(ToolId::Putty)
                .unwrap()
                .manifest
                .version,
            "1.0.0"
        );
        assert!(!stage.exists());
        assert!(!backup.exists());
    }
}

#[test]
fn interrupted_activation_keeps_a_valid_new_version_or_restores_the_backup() {
    for tamper in [false, true] {
        let (directory, manager) = fixture();
        install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
        let (transaction, stage, backup) = transaction_fixture(&manager, ToolId::Putty);
        fs::rename(manager.tool_dir(ToolId::Putty), &backup).unwrap();
        fs::create_dir(manager.tool_dir(ToolId::Putty)).unwrap();
        let new = manager
            .preview_package(&package(directory.path(), ToolId::Putty, "2.0.0"))
            .unwrap();
        write_new(
            &manager.tool_dir(ToolId::Putty).join("manifest.json"),
            &serde_json::to_vec(&new.manifest).unwrap(),
        )
        .unwrap();
        write_new(
            &manager.tool_dir(ToolId::Putty).join(STATE_FILE_NAME),
            &serde_json::to_vec(&PluginState {
                schema_version: PLUGIN_STATE_SCHEMA_VERSION,
                enabled: true,
            })
            .unwrap(),
        )
        .unwrap();
        write_new(
            &manager.executable_path(ToolId::Putty),
            if tamper { b"bad" } else { &new.executable },
        )
        .unwrap();
        if tamper {
            fs::remove_file(&manager.executable_path(ToolId::Putty)).unwrap();
        }
        atomic_json(&manager.transaction_path(ToolId::Putty), &transaction).unwrap();
        manager.recover(ToolId::Putty).unwrap();
        assert_eq!(
            manager
                .verify_installed(ToolId::Putty)
                .unwrap()
                .manifest
                .version,
            if tamper { "1.0.0" } else { "2.0.0" }
        );
        assert!(!stage.exists());
        assert!(!backup.exists());
    }
}

#[test]
fn an_interrupted_repair_uses_its_complete_stage_when_no_old_executable_survives() {
    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    fs::remove_file(manager.executable_path(ToolId::Putty)).unwrap();
    let (transaction, stage, backup) = transaction_fixture(&manager, ToolId::Putty);
    fs::rename(manager.tool_dir(ToolId::Putty), &backup).unwrap();
    write_staged(&manager, &stage, ToolId::Putty, "1.1.0");
    atomic_json(&manager.transaction_path(ToolId::Putty), &transaction).unwrap();
    manager.recover(ToolId::Putty).unwrap();
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.1.0"
    );
    assert!(!stage.exists());
    assert!(!backup.exists());
}

#[test]
fn opening_the_manager_after_an_interruption_recovers_the_old_version() {
    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    let (transaction, stage, backup) = transaction_fixture(&manager, ToolId::Putty);
    fs::rename(manager.tool_dir(ToolId::Putty), &backup).unwrap();
    fs::create_dir(&stage).unwrap();
    atomic_json(&manager.transaction_path(ToolId::Putty), &transaction).unwrap();
    let restarted = PluginManager::new(manager.root().to_owned()).unwrap();
    assert_eq!(
        restarted
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.0.0"
    );
    assert!(!stage.exists());
    assert!(!backup.exists());
}

#[test]
fn forged_transaction_paths_never_touch_anything_outside_the_plugin_root() {
    let (directory, manager) = fixture();
    fs::create_dir_all(manager.root()).unwrap();
    let outside = directory.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.txt"), b"keep").unwrap();
    let transaction = Transaction {
        schema_version: 1,
        tool: ToolId::Putty,
        stage: "../outside".into(),
        backup: "../outside".into(),
    };
    atomic_json(&manager.transaction_path(ToolId::Putty), &transaction).unwrap();
    assert_eq!(manager.recover(ToolId::Putty), Err(PluginError::UnsafePath));
    assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
}

#[test]
fn removing_one_plugin_preserves_unknown_files_and_all_other_plugins() {
    let (directory, manager) = fixture();
    for tool in [ToolId::Putty, ToolId::Winscp] {
        install(&manager, &package(directory.path(), tool, "1.0.0"));
    }
    let unknown = manager.tool_dir(ToolId::Putty).join("user-notes.txt");
    fs::write(&unknown, b"keep").unwrap();
    let _other_path = manager.usable_path(ToolId::Winscp).unwrap();
    manager.remove(ToolId::Putty).unwrap();
    assert_eq!(fs::read(&unknown).unwrap(), b"keep");
    assert!(!manager.executable_path(ToolId::Putty).exists());
    assert!(manager.usable_path(ToolId::Winscp).is_ok());

    install(&manager, &package(directory.path(), ToolId::Xftp, "1.0.0"));
    let extra = manager.tool_dir(ToolId::Xftp).join("keep.txt");
    fs::write(&extra, b"keep").unwrap();
    assert_eq!(
        manager.install(
            manager
                .preview_package(&package(directory.path(), ToolId::Xftp, "2.0.0"))
                .unwrap()
        ),
        Err(PluginError::UnsafePath)
    );
    assert_eq!(fs::read(&extra).unwrap(), b"keep");
    assert_eq!(
        manager
            .verify_installed(ToolId::Xftp)
            .unwrap()
            .manifest
            .version,
        "1.0.0"
    );
}

#[test]
fn a_missing_or_corrupt_tool_can_be_removed_without_affecting_others() {
    let (directory, manager) = fixture();
    for tool in [ToolId::Putty, ToolId::Winscp] {
        install(&manager, &package(directory.path(), tool, "1.0.0"));
    }
    fs::remove_file(manager.executable_path(ToolId::Putty)).unwrap();
    fs::write(
        manager.tool_dir(ToolId::Putty).join("manifest.json"),
        b"corrupt",
    )
    .unwrap();
    manager.remove(ToolId::Putty).unwrap();
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::NotInstalled);
    assert!(manager.usable_path(ToolId::Winscp).is_ok());
    manager.remove(ToolId::Xshell).unwrap();
}

#[cfg(unix)]
#[test]
fn read_only_installation_directory_returns_permission_error_without_fallback() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(directory.path()).unwrap().join("plugins");
    fs::create_dir(&root).unwrap();
    let manager = PluginManager::new(root.clone()).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o500)).unwrap();
    let fallback = directory.path().join("local-app-data");
    let package = package(directory.path(), ToolId::Putty, "1.0.0");
    let result = manager.install(manager.preview_package(&package).unwrap());
    assert_eq!(result, Err(PluginError::PermissionDenied));
    assert!(!fallback.exists());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_read_only_installation_still_allows_use_but_rejects_changes() {
    use std::os::unix::fs::PermissionsExt;
    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    let root = manager.root().to_owned();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o500)).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let active = manager.begin_use(ToolId::Putty).unwrap();
        assert_eq!(status(&manager, ToolId::Putty), PluginStatus::InUse);
        assert!(manager.usable_path(ToolId::Putty).is_ok());
        drop(active);
        assert_eq!(status(&manager, ToolId::Putty), PluginStatus::Enabled);
        assert_eq!(
            manager.set_enabled(ToolId::Putty, false),
            Err(PluginError::PermissionDenied)
        );
        assert_eq!(
            manager.remove(ToolId::Putty),
            Err(PluginError::PermissionDenied)
        );
        let new = package(directory.path(), ToolId::Putty, "1.1.0");
        assert_eq!(
            manager.install(manager.preview_package(&new).unwrap()),
            Err(PluginError::PermissionDenied)
        );
    }));
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_ok());
}

#[test]
fn moving_a_portable_installation_keeps_enabled_state_under_the_new_relative_root() {
    let directory = tempfile::tempdir().unwrap();
    let old_install = fs::canonicalize(directory.path()).unwrap().join("old");
    fs::create_dir_all(&old_install).unwrap();
    let old_root = old_install.join("plugins");
    let manager = PluginManager::new(old_root.clone()).unwrap();
    let package = package(directory.path(), ToolId::Putty, "1.0.0");
    manager
        .install(manager.preview_package(&package).unwrap())
        .unwrap();
    manager.set_enabled(ToolId::Putty, false).unwrap();

    let moved_install = old_install.parent().unwrap().join("moved");
    fs::rename(&old_install, &moved_install).unwrap();
    let moved_root = moved_install.join("plugins");
    let moved = PluginManager::new(moved_root.clone()).unwrap();
    assert_eq!(status(&moved, ToolId::Putty), PluginStatus::Disabled);
    assert_eq!(
        moved.usable_path(ToolId::Putty).unwrap(),
        moved_root
            .join("putty")
            .join(ToolId::Putty.executable_name())
    );
    moved.set_enabled(ToolId::Putty, true).unwrap();
    assert_eq!(status(&moved, ToolId::Putty), PluginStatus::Enabled);
}

#[test]
fn a_new_nested_plugin_root_is_resolved_without_creating_anything() {
    let directory = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(directory.path())
        .unwrap()
        .join("PipitTerm")
        .join("plugins");
    let manager = PluginManager::new(root.clone()).unwrap();
    assert_eq!(manager.root(), root);
    assert!(!root.exists());
    assert_eq!(status(&manager, ToolId::Putty), PluginStatus::NotInstalled);
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    assert!(manager.executable_path(ToolId::Putty).exists());
}

#[cfg(not(windows))]
#[test]
fn default_plugin_root_uses_the_application_data_directory() {
    let root = PluginManager::configured_root().unwrap();
    assert!(root.ends_with(Path::new("PipitTerm").join("plugins")));
    assert_ne!(root, PathBuf::new());
}

#[cfg(not(windows))]
#[test]
fn installed_plugins_keep_their_executable_permission() {
    use std::os::unix::fs::PermissionsExt;

    let (directory, manager) = fixture();
    install(&manager, &package(directory.path(), ToolId::Putty, "1.0.0"));
    let path = manager.usable_path(ToolId::Putty).unwrap();
    let mode = fs::metadata(path).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0);
}

#[test]
fn no_plugin_code_falls_back_to_the_legacy_user_directory() {
    let source = include_str!("../external_plugins.rs");
    assert!(!source.contains("LOCALAPPDATA"));
    assert!(source.contains("plugin_root"));
    assert!(source.contains("data_local_dir"));
}
