use std::io::{Cursor, Write};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{AuthMethod, ProtocolConfig, SecretText, SerialFlowControl, SerialParity};

use super::{ImportOptions, ImportSourceKind, import_from_bytes, import_from_path};

fn motty_catalog() -> Value {
    json!({
        "format": "motty-host-catalog", "version": 4,
        "groups": [{"name": "生产/应用"}, {"name": "Empty"}],
        "hosts": [
            {"id": "ssh-1", "label": "API", "address": "192.0.2.1", "port": 2222,
             "user": "ops", "group": "生产/应用", "tags": ["api"], "notes": "API node",
             "authentication": "agent", "proxy": {"command": "do-not-run"}, "login_command": "do-not-run"},
            {"label": "Desktop", "address": "192.0.2.2", "protocol": "rdp", "user": "admin"},
            {"label": "VNC", "address": "192.0.2.3", "protocol": "vnc"},
            {"label": "Console", "address": "192.0.2.4", "protocol": "telnet"},
            {"label": "Serial", "address": "COM4", "protocol": "serial", "line": "9600 7E2", "flow": "rtscts"},
            {"label": "Unsupported", "address": "example.org", "protocol": "web"},
            {"label": "Invalid", "address": "bad host"}
        ],
        "secrets": [{"name": "host:ssh-1:password", "value": "not-migrated"}]
    })
}

fn nya_sessions() -> Value {
    json!({
        "groups": [
            {"id": "root", "name": "生产"},
            {"id": "child", "name": "应用", "parent_id": "root"},
            {"id": "empty", "name": "Empty"}
        ],
        "connections": [
            {"id": "ssh-1", "name": "API", "type": "ssh", "host": "192.0.2.1", "port": 2222,
             "username": "ops", "group_id": "child", "tags": ["api"], "description": "API node",
             "auth": {"mode": "agent", "password": "encrypted-value"}},
            {"name": "SFTP", "type": "sftp", "host": "192.0.2.2", "username": "deploy", "auth": {"key_id": "key-1"}},
            {"name": "Desktop", "type": "rdp", "host": "192.0.2.3", "username": "admin", "domain": "ACME"},
            {"name": "VNC", "type": "vnc", "host": "192.0.2.4"},
            {"name": "Telnet", "type": "telnet", "host": "192.0.2.5"},
            {"name": "Serial", "type": "serial", "port_name": "COM4", "baud_rate": 9600,
             "data_bits": 7, "parity": "even", "stop_bits": 2, "flow_control": "hardware"},
            {"name": "Unsupported", "type": "local_terminal"},
            {"name": "Invalid", "type": "ssh", "host": "bad host"}
        ]
    })
}

fn snapshot_archive(schema: u64) -> Vec<u8> {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.redb");
    {
        let database = redb::Database::create(&path).unwrap();
        let transaction = database.begin_write().unwrap();
        {
            let mut meta = transaction
                .open_table(redb::TableDefinition::<&str, &str>::new("snapshot_meta"))
                .unwrap();
            meta.insert(
                "meta",
                json!({"schema_version": schema}).to_string().as_str(),
            )
            .unwrap();
            let table_name = if schema == 2 {
                "json_docs"
            } else {
                "entity_docs"
            };
            let mut entities = transaction
                .open_table(redb::TableDefinition::<&str, &str>::new(table_name))
                .unwrap();
            entities
                .insert("sessions", nya_sessions().to_string().as_str())
                .unwrap();
        }
        transaction.commit().unwrap();
    }
    let payload = std::fs::read(path).unwrap();
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    archive.start_file("manifest.json", options).unwrap();
    archive
        .write_all(
            br#"{"format":"nyaterm-portable-snapshot-zip","version":1,"payload":"snapshot.redb"}"#,
        )
        .unwrap();
    archive.start_file("snapshot.redb", options).unwrap();
    archive.write_all(&payload).unwrap();
    archive.finish().unwrap().into_inner()
}

fn argon_key(password: &str, salt: &[u8], memory: u32, iterations: u32, lanes: u32) -> [u8; 32] {
    let mut key = [0; 32];
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(memory, iterations, lanes, Some(32)).unwrap(),
    )
    .hash_password_into(password.as_bytes(), salt, &mut key)
    .unwrap();
    key
}

fn encrypted_motty_catalog(document: &Value, password: &str) -> Value {
    let salt = [7; 16];
    let nonce = [9; 12];
    let key = argon_key(password, &salt, 64, 2, 1);
    let mut aad = b"motty-host-catalog-encrypted/1/argon2id/2/64/1/".to_vec();
    aad.extend_from_slice(&salt);
    let plain = document.to_string();
    let ciphertext = Aes256Gcm::new_from_slice(&key)
        .unwrap()
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plain.as_bytes(),
                aad: &aad,
            },
        )
        .unwrap();
    json!({"format": "motty-host-catalog-encrypted", "version": 1,
        "kdf": {"name": "argon2id", "time": 2, "memory_kib": 64, "threads": 1, "salt": STANDARD.encode(salt)},
        "nonce": STANDARD.encode(nonce), "data": STANDARD.encode(ciphertext)})
}

#[test]
fn motty_catalog_preserves_groups_protocols_and_metadata() {
    let report = import_from_bytes(
        ImportSourceKind::Motty,
        "motty-hosts.json",
        motty_catalog().to_string().as_bytes(),
        &ImportOptions::default(),
    );
    assert_eq!(report.hosts.len(), 5);
    assert_eq!(report.skipped_count, 2);
    assert!(report.groups.contains(&"生产 / 应用".to_string()));
    assert!(report.groups.contains(&"Empty".to_string()));
    assert_eq!(report.hosts[0].ssh_config().hostname, "192.0.2.1");
    assert_eq!(report.hosts[0].ssh_config().port, 2222);
    assert_eq!(report.hosts[0].ssh_config().username, "ops");
    assert!(matches!(
        report.hosts[0].ssh_config().auth,
        AuthMethod::Agent
    ));
    assert!(report.hosts[0].ssh_config().proxy.is_none());
    assert_eq!(report.hosts[0].notes.as_deref(), Some("API node"));
    assert!(report.hosts[0].tags.contains(&"api".to_string()));
    assert_eq!(report.password_candidates, 0);
    let ProtocolConfig::Serial(serial) = &report.hosts[4].protocol else {
        panic!("expected serial")
    };
    assert_eq!(serial.baud_rate, 9600);
    assert_eq!(serial.data_bits, 7);
    assert_eq!(serial.parity, SerialParity::Even);
    assert_eq!(serial.stop_bits, 2);
    assert_eq!(serial.flow_control, SerialFlowControl::Hardware);
}

#[test]
fn motty_encrypted_catalog_requires_password_and_authenticates_envelope() {
    let password = SecretText::new("test-export-password");
    let mut envelope = encrypted_motty_catalog(&motty_catalog(), password.expose());
    let parse = |value: &Value, supplied| {
        import_from_bytes(
            ImportSourceKind::Motty,
            "encrypted.json",
            value.to_string().as_bytes(),
            &ImportOptions {
                master_password: supplied,
                ..Default::default()
            },
        )
    };
    assert!(parse(&envelope, None).requires_master_password);
    let wrong = SecretText::new("wrong");
    let report = parse(&envelope, Some(&wrong));
    assert!(report.requires_master_password);
    assert!(report.master_password_error.is_some());
    assert!(report.hosts.is_empty());
    let report = parse(&envelope, Some(&password));
    assert_eq!(report.hosts.len(), 5);
    assert_eq!(report.password_candidates, 1);
    let AuthMethod::Password {
        password: recovered,
    } = &report.hosts[0].ssh_config().auth
    else {
        panic!("expected recovered MoTTY password");
    };
    assert_eq!(recovered.expose(), "not-migrated");
    envelope["kdf"]["memory_kib"] = json!(u32::MAX);
    let report = parse(&envelope, Some(&password));
    assert!(report.hosts.is_empty());
    assert!(report.master_password_error.unwrap().contains("parameters"));
}

#[test]
fn motty_encrypted_fixture_recovers_passwords_from_an_independent_writer() {
    let password = SecretText::new("export-password");
    let report = import_from_bytes(
        ImportSourceKind::Motty,
        "motty-hosts-encrypted.json",
        include_bytes!("../../tests/fixtures/motty-hosts-encrypted.json"),
        &ImportOptions {
            master_password: Some(&password),
            ..Default::default()
        },
    );
    assert_eq!(report.password_candidates, 2);
    assert_eq!(report.hosts.len(), 2);
    for (index, expected) in [(0, "  own-test-password  "), (1, "shared-test-password")] {
        let AuthMethod::Password { password } = &report.hosts[index].ssh_config().auth else {
            panic!("expected password for host {index}");
        };
        assert_eq!(password.expose(), expected);
    }
    assert_eq!(report.hosts[1].ssh_config().username, "deploy");
}

#[test]
fn motty_encrypted_passwords_follow_host_ids_and_shared_credential_references() {
    let document = json!({
        "format":"motty-host-catalog", "version":5,
        "credentials":[
            {"id":"shared","name":"Shared account","user":"shared-user"},
            {"id":"key","name":"Key account","auth":"key","key":"fingerprint"},
            {"id":"missing","name":"Missing password"}
        ],
        "hosts":[
            {"id":"own","label":"Same label","address":"192.0.2.1","user":"ops"},
            {"id":"shared-host","label":"Same label","address":"192.0.2.2","credential":"shared"},
            {"id":"rdp","label":"RDP","address":"192.0.2.3","protocol":"rdp","credential":"shared","user":"explicit-user"},
            {"id":"vnc","label":"VNC","address":"192.0.2.4","protocol":"vnc"},
            {"id":"key-host","label":"Key","address":"192.0.2.5","credential":"key"},
            {"id":"no-password","label":"Missing","address":"192.0.2.6","credential":"missing"},
            {"id":"scoped","label":"Scoped","address":"192.0.2.7","user":"ops"},
            {"id":"other","label":"Unrelated","address":"192.0.2.8"}
        ],
        "secrets":[
            {"name":"host:own:password","value":"  own-password  "},
            {"name":"credential:shared","value":"shared-password"},
            {"name":"host:shared-host:password","value":"stale-own-password"},
            {"name":"host:vnc:password","value":"vnc-password"},
            {"name":"credential:key","value":"must-not-use-key-secret"},
            {"name":"host:key-host:password","value":"key-host-password"},
            {"name":"host:no-password:password","value":"must-not-fall-back"},
            {"name":"host:scoped:password:ops","value":"scoped-password"},
            {"name":"host:scoped:password","value":"stale-base-password"},
            {"name":"host:other:login-password","value":"must-not-import"},
            {"name":"host:other:otp","value":"must-not-import"},
            {"name":"host:another:password","value":"must-not-import"}
        ]
    });
    let password = SecretText::new("export-password");
    let envelope = encrypted_motty_catalog(&document, password.expose());
    let mut report = import_from_bytes(
        ImportSourceKind::Motty,
        "encrypted.json",
        envelope.to_string().as_bytes(),
        &ImportOptions {
            master_password: Some(&password),
            ..Default::default()
        },
    );
    assert_eq!(report.hosts.len(), 8);
    assert_eq!(report.password_candidates, 6);
    for (index, expected) in [
        (0, "  own-password  "),
        (1, "shared-password"),
        (4, "key-host-password"),
        (6, "scoped-password"),
    ] {
        let AuthMethod::Password { password } = &report.hosts[index].ssh_config().auth else {
            panic!("expected password for host {index}");
        };
        assert_eq!(password.expose(), expected);
    }
    assert_eq!(report.hosts[1].ssh_config().username, "shared-user");
    let ProtocolConfig::Rdp(rdp) = &report.hosts[2].protocol else {
        panic!("expected RDP")
    };
    assert_eq!(rdp.username, "explicit-user");
    assert_eq!(rdp.password.as_ref().unwrap().expose(), "shared-password");
    let ProtocolConfig::Vnc(vnc) = &report.hosts[3].protocol else {
        panic!("expected VNC")
    };
    assert_eq!(vnc.password.as_ref().unwrap().expose(), "vnc-password");
    assert!(matches!(
        report.hosts[5].ssh_config().auth,
        AuthMethod::Prompt
    ));
    assert!(matches!(
        report.hosts[7].ssh_config().auth,
        AuthMethod::Prompt
    ));
    report.strip_passwords();
    assert_eq!(report.password_candidates, 0);
    assert!(
        report
            .hosts
            .iter()
            .all(|host| !super::host_has_password(&host.protocol))
    );
}

#[test]
fn nyaterm_sessions_preserve_hierarchy_and_supported_protocols() {
    let report = import_from_bytes(
        ImportSourceKind::NyaTerm,
        "sessions.json",
        nya_sessions().to_string().as_bytes(),
        &ImportOptions::default(),
    );
    assert_eq!(report.hosts.len(), 6);
    assert_eq!(report.skipped_count, 2);
    assert_eq!(report.key_reference_count, 1);
    assert_eq!(report.password_candidates, 0);
    assert!(report.groups.contains(&"生产 / 应用".to_string()));
    assert!(report.groups.contains(&"Empty".to_string()));
    let group = report.hosts[0].group_id.unwrap();
    assert_eq!(report.group_paths[&group], ["生产", "应用"]);
    assert!(matches!(
        report.hosts[0].ssh_config().auth,
        AuthMethod::Agent
    ));
    let ProtocolConfig::Rdp(rdp) = &report.hosts[2].protocol else {
        panic!("expected RDP")
    };
    assert_eq!(rdp.domain.as_deref(), Some("ACME"));
    assert_eq!(rdp.port, 3389);
    let ProtocolConfig::Serial(serial) = &report.hosts[5].protocol else {
        panic!("expected serial")
    };
    assert_eq!(serial.baud_rate, 9600);
    assert_eq!(serial.parity, SerialParity::Even);
    assert_eq!(serial.flow_control, SerialFlowControl::Hardware);
}

#[test]
fn nyaterm_native_backups_support_current_and_legacy_schemas() {
    for schema in [2, 3, 4] {
        let archive = snapshot_archive(schema);
        let report = import_from_bytes(
            ImportSourceKind::NyaTerm,
            "backup.nya",
            &archive,
            &ImportOptions::default(),
        );
        assert_eq!(
            report.hosts.len(),
            6,
            "schema {schema}: {:?}",
            report.warnings
        );
        let mut zip = zip::ZipArchive::new(Cursor::new(&archive)).unwrap();
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name("snapshot.redb").unwrap(), &mut raw).unwrap();
        let report = import_from_bytes(
            ImportSourceKind::NyaTerm,
            "backup.nya",
            &raw,
            &ImportOptions::default(),
        );
        assert_eq!(
            report.hosts.len(),
            6,
            "raw schema {schema}: {:?}",
            report.warnings
        );
    }
}

#[test]
fn nyaterm_encrypted_backup_verifies_password_and_header() {
    let archive = snapshot_archive(3);
    let password = SecretText::new("backup-password");
    let salt = [7; 16];
    let nonce = [9; 12];
    let mut header = b"NYASNAP\0".to_vec();
    header.extend_from_slice(&[2, 1]);
    for parameter in [19 * 1024_u32, 2, 1] {
        header.extend_from_slice(&parameter.to_le_bytes());
    }
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce);
    let key = argon_key(password.expose(), &salt, 19 * 1024, 2, 1);
    let data = Aes256Gcm::new_from_slice(&key)
        .unwrap()
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &archive,
                aad: &header,
            },
        )
        .unwrap();
    let mut envelope = header;
    envelope.extend_from_slice(&data);
    let parse = |bytes: &[u8], supplied| {
        import_from_bytes(
            ImportSourceKind::NyaTerm,
            "backup.nya",
            bytes,
            &ImportOptions {
                master_password: supplied,
                ..Default::default()
            },
        )
    };
    assert!(parse(&envelope, None).requires_master_password);
    let wrong = SecretText::new("wrong");
    assert!(
        parse(&envelope, Some(&wrong))
            .master_password_error
            .is_some()
    );
    assert_eq!(parse(&envelope, Some(&password)).hosts.len(), 6);
    envelope[22] ^= 1;
    assert!(parse(&envelope, Some(&password)).hosts.is_empty());
    envelope[10..14].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(
        parse(&envelope, Some(&password))
            .master_password_error
            .unwrap()
            .contains("parameters")
    );
}

#[test]
fn nyaterm_legacy_encrypted_backups_remain_readable() {
    let archive = snapshot_archive(2);
    let password = SecretText::new("backup-password");
    for prefix in ["nyaterm-cloud-snapshot-v1:", "dragonfly-cloud-snapshot-v1:"] {
        let key = Sha256::digest(format!("{prefix}{}", password.expose()).as_bytes());
        let mut nonce = [9; 12];
        nonce[0] = b'{';
        nonce[1] = 0xff;
        let mut envelope = nonce.to_vec();
        envelope.extend_from_slice(
            &Aes256Gcm::new_from_slice(&key)
                .unwrap()
                .encrypt(Nonce::from_slice(&nonce), archive.as_slice())
                .unwrap(),
        );
        let report = import_from_bytes(
            ImportSourceKind::NyaTerm,
            "backup.nya",
            &envelope,
            &ImportOptions {
                master_password: Some(&password),
                ..Default::default()
            },
        );
        assert_eq!(report.hosts.len(), 6, "{prefix}: {:?}", report.warnings);
    }
}

#[test]
fn native_client_path_entrypoints_and_invalid_inputs() {
    let directory = tempfile::tempdir().unwrap();
    for (kind, document, expected) in [
        (ImportSourceKind::Motty, motty_catalog(), 5),
        (ImportSourceKind::NyaTerm, nya_sessions(), 6),
    ] {
        let path = directory.path().join(format!("{}.json", kind.spec().id));
        std::fs::write(&path, document.to_string()).unwrap();
        let report = import_from_path(kind, &path, &ImportOptions::default());
        assert_eq!(report.hosts.len(), expected);
        for invalid in [
            b"{}".as_slice(),
            b"{broken",
            br#"{"connections":false,"hosts":false}"#,
        ] {
            let report =
                import_from_bytes(kind, "invalid.json", invalid, &ImportOptions::default());
            assert!(report.hosts.is_empty());
            assert!(!report.warnings.is_empty());
        }
        assert!(
            !import_from_path(
                kind,
                &directory.path().join("missing"),
                &ImportOptions::default()
            )
            .warnings
            .is_empty()
        );
    }
}

#[test]
fn nyaterm_group_cycles_and_legacy_sessions_alias_are_bounded() {
    let document = json!({"groups": [{"id":"a","name":"A","parent_id":"b"},{"id":"b","name":"B","parent_id":"a"}],
        "sessions": [{"name":"cyclic","type":"ssh","host":"192.0.2.1","group_id":"a"}]});
    let report = import_from_bytes(
        ImportSourceKind::NyaTerm,
        "sessions.json",
        document.to_string().as_bytes(),
        &ImportOptions::default(),
    );
    assert_eq!(report.hosts.len(), 1);
    assert_eq!(
        report.group_paths[&report.hosts[0].group_id.unwrap()],
        ["B", "A"]
    );
}
