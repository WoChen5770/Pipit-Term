use super::*;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use pipit_core::external_tools::PLUGIN_FORMAT_VERSION;
use zip::write::SimpleFileOptions;

fn executable(machine: u16) -> Vec<u8> {
    let mut bytes = vec![0; 256];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
    bytes[64..68].copy_from_slice(b"PE\0\0");
    bytes[68..70].copy_from_slice(&machine.to_le_bytes());
    bytes
}

fn fixture() -> (tempfile::TempDir, PluginManager, SigningKey) {
    let directory = tempfile::tempdir().unwrap();
    let app = directory.path().join("应用 路径.exe");
    fs::write(&app, executable(0x8664)).unwrap();
    let key = SigningKey::from_bytes(&[71; 32]);
    let manager = PluginManager::new(
        directory.path().join("中文 用户 插件"),
        app,
        "0.1.0".into(),
        "x86_64".into(),
        Some(STANDARD.encode(key.verifying_key().as_bytes())),
    )
    .unwrap();
    (directory, manager, key)
}

fn manifest(tool: ToolId, version: &str, exe: &[u8]) -> PluginManifest {
    PluginManifest {
        format_version: PLUGIN_FORMAT_VERSION,
        tool_id: tool,
        version: version.into(),
        purpose: tool.protocol(),
        platform: "windows".into(),
        architecture: "x86_64".into(),
        app_version_range: ">=0.1.0, <1.0.0".into(),
        communication_version: TOOL_COMMUNICATION_VERSION,
        executable: tool.executable_name().into(),
        sha256: format!("{:x}", Sha256::digest(exe)),
    }
}

fn signed_entries(
    manifest: &PluginManifest,
    exe: &[u8],
    key: &SigningKey,
) -> Vec<(String, Vec<u8>)> {
    let bytes = serde_json::to_vec(manifest).unwrap();
    let mut message = PLUGIN_SIGNING_CONTEXT.to_vec();
    message.extend_from_slice(&bytes);
    vec![
        ("manifest.json".into(), bytes),
        (
            "manifest.sig".into(),
            STANDARD.encode(key.sign(&message).to_bytes()).into_bytes(),
        ),
        (manifest.executable.clone(), exe.to_vec()),
    ]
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

fn package(directory: &Path, tool: ToolId, version: &str, key: &SigningKey) -> PathBuf {
    let path = directory.join(format!("{}-{version}.pipit-plugin", tool.as_str()));
    let exe = executable(0x8664);
    archive(
        &path,
        &signed_entries(&manifest(tool, version, &exe), &exe, key),
    );
    path
}

fn install(manager: &PluginManager, path: &Path) {
    manager
        .install(manager.preview_package(path).unwrap())
        .unwrap();
}

#[test]
fn a_clean_install_has_no_launchers_and_never_downloads_them() {
    let (_directory, manager, _key) = fixture();
    assert_eq!(manager.list().len(), 5);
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
}

#[test]
fn concurrent_initialization_waits_for_registration_and_reuses_the_instance() {
    let (_directory, manager, key) = fixture();
    let held = open_lease(&manager.root().join(".registration.lock"), true).unwrap();
    let expected_id = manager.installation_id();
    let root = manager.root().to_owned();
    let app = manager.app_path().to_owned();
    let public_key = STANDARD.encode(key.verifying_key().as_bytes());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let concurrent = std::thread::spawn(move || {
        ready_tx.send(()).unwrap();
        PluginManager::new(root, app, "0.1.0".into(), "x86_64".into(), Some(public_key))
    });
    ready_rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    drop(held);
    assert_eq!(
        concurrent.join().unwrap().unwrap().installation_id(),
        expected_id
    );
}

#[test]
fn offline_import_requires_an_explicit_trust_key_and_valid_signature() {
    let (directory, manager, key) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0", &key);
    let unconfigured = PluginManager::new(
        manager.root().to_owned(),
        manager.app_path().to_owned(),
        "0.1.0".into(),
        "x86_64".into(),
        None,
    )
    .unwrap();
    assert_eq!(
        unconfigured.preview_package(&path).unwrap_err(),
        PluginError::Unconfigured
    );
    let wrong = SigningKey::from_bytes(&[72; 32]);
    let path = package(directory.path(), ToolId::Putty, "1.0.1", &wrong);
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::Signature
    );
    assert!(!manager.executable_path(ToolId::Putty).exists());
}

#[test]
fn tampering_and_wrong_platform_architecture_or_app_range_are_rejected() {
    let (directory, manager, key) = fixture();
    let exe = executable(0x8664);
    let manifest = manifest(ToolId::Putty, "1.0.0", &exe);
    let path = directory.path().join("invalid.pipit-plugin");
    let mut entries = signed_entries(&manifest, &exe, &key);
    entries[2].1[100] = 1;
    archive(&path, &entries);
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::Integrity
    );
    for mutate in [0, 1, 2] {
        let mut invalid = manifest.clone();
        match mutate {
            0 => invalid.platform = "macos".into(),
            1 => invalid.architecture = "aarch64".into(),
            _ => invalid.app_version_range = ">=2.0.0".into(),
        }
        archive(&path, &signed_entries(&invalid, &exe, &key));
        assert_eq!(
            manager.preview_package(&path).unwrap_err(),
            PluginError::Incompatible
        );
    }
    let wrong_machine = executable(0xaa64);
    archive(
        &path,
        &signed_entries(
            &super::tests::manifest(ToolId::Putty, "1.0.0", &wrong_machine),
            &wrong_machine,
            &key,
        ),
    );
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::Incompatible
    );
}

#[test]
fn traversal_absolute_ads_unknown_and_duplicate_case_entries_cannot_write_files() {
    let (directory, manager, key) = fixture();
    let exe = executable(0x8664);
    let manifest = manifest(ToolId::Putty, "1.0.0", &exe);
    let path = directory.path().join("unsafe.pipit-plugin");
    for name in [
        "../pipit-putty.exe",
        "/pipit-putty.exe",
        r"C:\pipit-putty.exe",
        "pipit-putty.exe:payload",
        "install.ps1",
        "manifest.json/child",
    ] {
        let mut entries = signed_entries(&manifest, &exe, &key);
        entries[2].0 = name.into();
        archive(&path, &entries);
        assert_eq!(
            manager.preview_package(&path).unwrap_err(),
            PluginError::InvalidPackage
        );
    }
    let mut entries = signed_entries(&manifest, &exe, &key);
    entries[1].0 = "MANIFEST.JSON".into();
    archive(&path, &entries);
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
    assert!(!directory.path().join("pipit-putty.exe").exists());
    assert!(!manager.executable_path(ToolId::Putty).exists());
}

#[test]
fn symlink_archive_entries_and_extra_files_are_rejected() {
    let (directory, manager, key) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0", &key);
    let mut bytes = fs::read(&path).unwrap();
    let central = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, chunk)| *chunk == b"PK\x01\x02")
        .map(|(at, _)| at)
        .last()
        .unwrap();
    bytes[central + 5] = 3; // Unix creator, with symlink file type.
    bytes[central + 38..central + 42].copy_from_slice(&(0o120777u32 << 16).to_le_bytes());
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
    let exe = executable(0x8664);
    let mut entries = signed_entries(&manifest(ToolId::Putty, "1.0.0", &exe), &exe, &key);
    entries.push(("install.ps1".into(), b"never execute".to_vec()));
    archive(&path, &entries);
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
}

#[test]
fn decompression_and_advertised_size_limits_are_enforced_before_installation() {
    let (directory, manager, key) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0", &key);
    let exe = executable(0x8664);
    let mut entries = signed_entries(&manifest(ToolId::Putty, "1.0.0", &exe), &exe, &key);
    entries[0].1 = vec![b'A'; MAX_MANIFEST as usize + 1];
    archive(&path, &entries);
    assert!(fs::metadata(&path).unwrap().len() < MAX_MANIFEST);
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::SizeLimit
    );
    archive(
        &path,
        &signed_entries(&manifest(ToolId::Putty, "1.0.0", &exe), &exe, &key),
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
}

#[test]
fn windows_reparse_and_directory_attributes_are_rejected() {
    let (directory, manager, key) = fixture();
    for attribute in [0x400u32, 0x10] {
        let path = package(directory.path(), ToolId::Putty, "1.0.0", &key);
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
    let (directory, manager, key) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0", &key);
    let mut bytes = fs::read(&path).unwrap();
    let local = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, chunk)| *chunk == b"PK\x03\x04")
        .map(|(at, _)| at)
        .last()
        .unwrap();
    assert_eq!(
        u16::from_le_bytes([bytes[local + 26], bytes[local + 27]]),
        15
    );
    bytes[local + 30..local + 45].copy_from_slice(b"../evilfile.exe");
    fs::write(&path, bytes).unwrap();
    assert_eq!(
        manager.preview_package(&path).unwrap_err(),
        PluginError::InvalidPackage
    );
}

#[test]
fn two_upgrades_keep_the_absolute_path_and_other_plugins_unchanged() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Winscp, "1.0.0", &key),
    );
    let other = fs::read(manager.usable_path(ToolId::Winscp).unwrap()).unwrap();
    let expected = manager.executable_path(ToolId::Putty);
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        install(
            &manager,
            &package(directory.path(), ToolId::Putty, version, &key),
        );
        assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), expected);
        assert!(expected.is_absolute());
        assert_eq!(
            manager
                .verify_installed(ToolId::Putty)
                .unwrap()
                .manifest
                .version,
            version
        );
        assert_eq!(
            fs::read(manager.usable_path(ToolId::Winscp).unwrap()).unwrap(),
            other
        );
    }
}

#[test]
fn shared_usage_rejects_upgrades_and_removal_until_every_session_ends() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    install(
        &manager,
        &package(directory.path(), ToolId::Winscp, "1.0.0", &key),
    );
    let first = manager.begin_use(ToolId::Putty).unwrap();
    let second = manager.begin_use(ToolId::Putty).unwrap();
    let new = package(directory.path(), ToolId::Putty, "1.1.0", &key);
    assert_eq!(
        manager.install(manager.preview_package(&new).unwrap()),
        Err(PluginError::Busy)
    );
    assert_eq!(manager.remove(ToolId::Putty), Err(PluginError::Busy));
    manager.remove(ToolId::Winscp).unwrap();
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.0.0"
    );
    drop(first);
    assert_eq!(manager.remove(ToolId::Putty), Err(PluginError::Busy));
    drop(second);
    install(&manager, &new);
    manager.remove(ToolId::Putty).unwrap();
    assert!(!manager.executable_path(ToolId::Putty).exists());
}

#[cfg(windows)]
#[test]
fn an_occupied_executable_preserves_every_old_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    let path = manager.executable_path(ToolId::Putty);
    let busy = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert_eq!(manager.remove(ToolId::Putty), Err(PluginError::Busy));
    let new = package(directory.path(), ToolId::Putty, "1.1.0", &key);
    assert_eq!(
        manager.install(manager.preview_package(&new).unwrap()),
        Err(PluginError::Busy)
    );
    assert!(path.parent().unwrap().join("manifest.json").exists());
    assert!(path.parent().unwrap().join("manifest.sig").exists());
    assert!(path.parent().unwrap().join("binding.json").exists());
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
fn moving_a_portable_app_requires_explicit_binding_but_an_in_place_upgrade_does_not() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    let path = manager.usable_path(ToolId::Putty).unwrap();
    let upgraded = PluginManager::new(
        manager.root().to_owned(),
        manager.app_path().to_owned(),
        "0.2.0".into(),
        "x86_64".into(),
        Some(STANDARD.encode(key.verifying_key().as_bytes())),
    )
    .unwrap();
    assert_eq!(upgraded.usable_path(ToolId::Putty).unwrap(), path);
    let moved_app = directory.path().join("移动 应用.exe");
    fs::copy(manager.app_path(), &moved_app).unwrap();
    let moved = PluginManager::new(
        manager.root().to_owned(),
        moved_app,
        "0.2.0".into(),
        "x86_64".into(),
        Some(STANDARD.encode(key.verifying_key().as_bytes())),
    )
    .unwrap();
    assert_eq!(
        moved.usable_path(ToolId::Putty),
        Err(PluginError::NeedsRebind)
    );
    moved.rebind(ToolId::Putty).unwrap();
    assert_eq!(moved.usable_path(ToolId::Putty).unwrap(), path);
}

#[test]
fn missing_or_incompatible_executables_are_never_returned_as_usable_paths() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    let upgraded = PluginManager::new(
        manager.root().to_owned(),
        manager.app_path().to_owned(),
        "2.0.0".into(),
        "x86_64".into(),
        Some(STANDARD.encode(key.verifying_key().as_bytes())),
    )
    .unwrap();
    assert_eq!(
        upgraded.usable_path(ToolId::Putty),
        Err(PluginError::Incompatible)
    );
    let info = upgraded
        .list()
        .into_iter()
        .find(|info| info.tool == ToolId::Putty)
        .unwrap();
    assert_eq!(info.version.as_deref(), Some("1.0.0"));
    fs::remove_file(manager.executable_path(ToolId::Putty)).unwrap();
    assert_eq!(
        manager.usable_path(ToolId::Putty),
        Err(PluginError::Missing)
    );
}

#[test]
fn reimport_repairs_a_registered_missing_executable_at_the_same_path() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    let path = manager.usable_path(ToolId::Putty).unwrap();
    fs::remove_file(&path).unwrap();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.1.0", &key),
    );
    assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), path);
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.1.0"
    );
}

#[test]
fn reimport_repairs_a_registered_tampered_executable_at_the_same_path() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    let path = manager.usable_path(ToolId::Putty).unwrap();
    fs::write(&path, b"tampered").unwrap();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.1.0", &key),
    );
    assert_eq!(manager.usable_path(ToolId::Putty).unwrap(), path);
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.1.0"
    );
}

#[test]
fn repair_preserves_binding_and_never_replaces_unregistered_or_extra_files() {
    for invalid in [0, 1, 2] {
        let (directory, manager, key) = fixture();
        install(
            &manager,
            &package(directory.path(), ToolId::Putty, "1.0.0", &key),
        );
        fs::remove_file(manager.executable_path(ToolId::Putty)).unwrap();
        let expected = match invalid {
            0 => {
                let mut binding = manager.current_binding();
                binding.installation_id = Uuid::new_v4();
                atomic_json(
                    &manager.tool_dir(ToolId::Putty).join("binding.json"),
                    &binding,
                )
                .unwrap();
                PluginError::NeedsRebind
            }
            1 => {
                fs::write(manager.tool_dir(ToolId::Putty).join("keep.txt"), b"keep").unwrap();
                PluginError::UnsafePath
            }
            _ => {
                manager.register_tool(ToolId::Putty, false).unwrap();
                PluginError::Missing
            }
        };
        let new = manager
            .preview_package(&package(directory.path(), ToolId::Putty, "1.1.0", &key))
            .unwrap();
        assert_eq!(manager.install(new), Err(expected));
        assert!(!manager.executable_path(ToolId::Putty).exists());
        if invalid == 1 {
            assert_eq!(
                fs::read(manager.tool_dir(ToolId::Putty).join("keep.txt")).unwrap(),
                b"keep"
            );
        }
    }
}

#[test]
fn preview_is_reverified_after_user_confirmation() {
    use pipit_core::external_plugin_service::ExternalPluginService;
    let (directory, manager, key) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0", &key);
    let preview = ExternalPluginService::preview_package(&manager, &path).unwrap();
    let replacement = package(directory.path(), ToolId::Putty, "2.0.0", &key);
    fs::copy(replacement, &path).unwrap();
    assert_eq!(
        ExternalPluginService::install(&manager, &preview),
        Err(pipit_core::external_plugin_service::PluginError::InvalidPackage)
    );
    assert!(!manager.executable_path(ToolId::Putty).exists());
}

#[test]
fn changing_a_preview_cannot_install_another_tool_under_the_signed_identity() {
    let (directory, manager, key) = fixture();
    let path = package(directory.path(), ToolId::Putty, "1.0.0", &key);
    let mut verified = manager.preview_package(&path).unwrap();
    verified.manifest.tool_id = ToolId::Winscp;
    verified.manifest.purpose = ToolId::Winscp.protocol();
    verified.manifest.executable = ToolId::Winscp.executable_name().into();
    assert_eq!(manager.install(verified), Err(PluginError::InvalidPackage));
    assert!(!manager.executable_path(ToolId::Putty).exists());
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

#[test]
fn interruption_before_switching_or_after_moving_the_old_version_restores_it() {
    for moved_old in [false, true] {
        let (directory, manager, key) = fixture();
        install(
            &manager,
            &package(directory.path(), ToolId::Putty, "1.0.0", &key),
        );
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
fn interrupted_activation_keeps_a_valid_new_version_or_recovers_a_signed_backup() {
    for tamper in [false, true] {
        let (directory, manager, key) = fixture();
        install(
            &manager,
            &package(directory.path(), ToolId::Putty, "1.0.0", &key),
        );
        let (transaction, stage, backup) = transaction_fixture(&manager, ToolId::Putty);
        fs::rename(manager.tool_dir(ToolId::Putty), &backup).unwrap();
        fs::create_dir(manager.tool_dir(ToolId::Putty)).unwrap();
        let new = manager
            .preview_package(&package(directory.path(), ToolId::Putty, "2.0.0", &key))
            .unwrap();
        write_new(
            &manager.tool_dir(ToolId::Putty).join("manifest.json"),
            &new.manifest_bytes,
        )
        .unwrap();
        write_new(
            &manager.tool_dir(ToolId::Putty).join("manifest.sig"),
            &new.signature,
        )
        .unwrap();
        write_new(
            &manager.executable_path(ToolId::Putty),
            if tamper { b"bad" } else { &new.executable },
        )
        .unwrap();
        write_json_new(
            &manager.tool_dir(ToolId::Putty).join("binding.json"),
            &manager.current_binding(),
        )
        .unwrap();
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
fn opening_the_manager_after_an_interruption_recovers_the_old_registration() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    let (transaction, stage, backup) = transaction_fixture(&manager, ToolId::Putty);
    fs::rename(manager.tool_dir(ToolId::Putty), &backup).unwrap();
    fs::create_dir(&stage).unwrap();
    atomic_json(&manager.transaction_path(ToolId::Putty), &transaction).unwrap();
    let restarted = PluginManager::new(
        manager.root().to_owned(),
        manager.app_path().to_owned(),
        "0.1.0".into(),
        "x86_64".into(),
        Some(STANDARD.encode(key.verifying_key().as_bytes())),
    )
    .unwrap();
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
fn an_interrupted_repair_uses_its_complete_signed_stage_when_no_old_executable_survives() {
    let (directory, manager, key) = fixture();
    install(
        &manager,
        &package(directory.path(), ToolId::Putty, "1.0.0", &key),
    );
    fs::remove_file(manager.executable_path(ToolId::Putty)).unwrap();
    let (transaction, stage, backup) = transaction_fixture(&manager, ToolId::Putty);
    fs::rename(manager.tool_dir(ToolId::Putty), &backup).unwrap();
    fs::create_dir(&stage).unwrap();
    let new = manager
        .preview_package(&package(directory.path(), ToolId::Putty, "1.1.0", &key))
        .unwrap();
    write_new(&stage.join("manifest.json"), &new.manifest_bytes).unwrap();
    write_new(&stage.join("manifest.sig"), &new.signature).unwrap();
    write_new(
        &stage.join(ToolId::Putty.executable_name()),
        &new.executable,
    )
    .unwrap();
    write_json_new(&stage.join("binding.json"), &manager.current_binding()).unwrap();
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
fn unregistering_a_tool_preserves_unknown_files_and_all_other_plugins() {
    let (directory, manager, key) = fixture();
    for tool in [ToolId::Putty, ToolId::Winscp] {
        install(&manager, &package(directory.path(), tool, "1.0.0", &key));
    }
    let unknown = manager.tool_dir(ToolId::Putty).join("user-notes.txt");
    fs::write(&unknown, b"keep").unwrap();
    manager.remove(ToolId::Putty).unwrap();
    assert_eq!(fs::read(unknown).unwrap(), b"keep");
    assert!(manager.usable_path(ToolId::Winscp).is_ok());
}

#[test]
fn a_registered_missing_or_tampered_tool_can_be_removed_without_deleting_other_files() {
    let (directory, manager, key) = fixture();
    for tool in [ToolId::Putty, ToolId::Winscp] {
        install(&manager, &package(directory.path(), tool, "1.0.0", &key));
    }
    fs::remove_file(manager.executable_path(ToolId::Putty)).unwrap();
    fs::write(
        manager.tool_dir(ToolId::Putty).join("manifest.sig"),
        b"tampered",
    )
    .unwrap();
    manager.remove(ToolId::Putty).unwrap();
    assert!(!manager.tool_registered(ToolId::Putty).unwrap());
    assert!(manager.usable_path(ToolId::Winscp).is_ok());
}

#[test]
fn forged_transaction_paths_never_touch_anything_outside_the_plugin_root() {
    let (directory, manager, _key) = fixture();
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
