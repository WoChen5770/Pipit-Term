//! WindTerm `user.sessions` importer with sibling `user.config` & `onekeys.config`
//! discovery and PBKDF2-HMAC-SHA3-512 + AES-256-CBC master-password decryption.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{SecretText, SerialFlowControl, SerialParity};

use super::common::{
    ImportOptions, ImportReport, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_serial_protocol,
    build_ssh_protocol, build_telnet_protocol, check_import_size, clean_import_label,
    decode_text_with_bom, json_lenient_u16, json_lenient_u32, read_file_bounded,
};
use super::crypto::WindTermCipher;

#[derive(Default)]
struct WindTermProfileConfig {
    fingerprint: String,
    master_enabled: bool,
}

#[derive(Default)]
struct WindTermLogin {
    user: Option<String>,
    password: Option<SecretText>,
    password_enabled: bool,
}

pub fn parse_windterm_path(path: &Path, options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("WindTerm (.sessions)");
    let sessions_path = match resolve_windterm_sessions_file(path) {
        Some(p) => p,
        None => {
            report.push_warning(
                path.display().to_string(),
                "No WindTerm user.sessions file found at selected path.",
            );
            return report;
        }
    };
    let raw = match read_file_bounded(&sessions_path, MAX_IMPORT_BYTES) {
        Ok(b) => b,
        Err(err) => {
            report.push_warning(sessions_path.display().to_string(), err);
            return report;
        }
    };
    let dir = sessions_path.parent();
    let profile_cfg = dir
        .and_then(load_windterm_profile_config)
        .unwrap_or_default();
    let onekeys = dir.and_then(load_windterm_onekeys_raw);
    parse_windterm_inner(&raw, &profile_cfg, onekeys.as_deref(), options, &mut report);
    report
}

pub fn parse_windterm_bytes(raw: &[u8], options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("WindTerm (.sessions)");
    if !check_import_size(raw, &mut report) {
        return report;
    }
    parse_windterm_inner(
        raw,
        &WindTermProfileConfig::default(),
        None,
        options,
        &mut report,
    );
    report
}

fn resolve_windterm_sessions_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if !path.is_dir() {
        return None;
    }
    for rel in [
        "user.sessions",
        "terminal/sessions/user.sessions",
        "profiles/default.v10/terminal/sessions/user.sessions",
    ] {
        let candidate = path.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_case_insensitive_file(dir: &Path, target_lower: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        if entry.path().is_file()
            && entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(target_lower)
        {
            return Some(entry.path());
        }
    }
    None
}

fn load_windterm_profile_config(sessions_dir: &Path) -> Option<WindTermProfileConfig> {
    // WindTerm places `user.config` either beside `user.sessions` or up 2 levels in the profile root.
    let candidates = [
        sessions_dir.to_path_buf(),
        sessions_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        sessions_dir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default(),
    ];
    for dir in candidates {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if let Some(cfg_path) = find_case_insensitive_file(&dir, "user.config")
            && let Ok(bytes) = read_file_bounded(&cfg_path, MAX_IMPORT_BYTES)
        {
            let text = decode_text_with_bom(&bytes);
            if let Ok(json) = serde_json::from_str::<Value>(&text) {
                let fingerprint = json
                    .get("application.fingerprint")
                    .or_else(|| json.get("application").and_then(|a| a.get("fingerprint")))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                let master_enabled = json_truthy(
                    json.get("application.masterPassword")
                        .or_else(|| json.get("masterPassword"))
                        .or_else(|| {
                            json.get("application")
                                .and_then(|a| a.get("masterPassword"))
                        }),
                );
                if !fingerprint.is_empty() {
                    return Some(WindTermProfileConfig {
                        fingerprint,
                        master_enabled,
                    });
                }
            }
        }
    }
    None
}

fn load_windterm_onekeys_raw(sessions_dir: &Path) -> Option<Vec<u8>> {
    let file = find_case_insensitive_file(sessions_dir, "onekeys.config")?;
    read_file_bounded(&file, MAX_IMPORT_BYTES).ok()
}

fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|v| v != 0),
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1"),
        _ => false,
    }
}

fn parse_windterm_inner(
    raw: &[u8],
    profile_cfg: &WindTermProfileConfig,
    onekeys_raw: Option<&[u8]>,
    options: &ImportOptions<'_>,
    report: &mut ImportReport,
) {
    let text = decode_text_with_bom(raw);
    let Ok(json) = serde_json::from_str::<Value>(&text) else {
        report.push_warning("root", "Invalid WindTerm JSON");
        return;
    };
    let items = json.as_array().cloned().unwrap_or_default();

    let master_bytes = options.master_password.map(|m| m.expose().as_bytes());
    let cipher = if !profile_cfg.fingerprint.is_empty() {
        if let Some(master) = master_bytes.filter(|m| !m.is_empty()) {
            Some(WindTermCipher::derive(master, &profile_cfg.fingerprint))
        } else if !profile_cfg.master_enabled {
            Some(WindTermCipher::derive(b"", &profile_cfg.fingerprint))
        } else {
            None
        }
    } else {
        None
    };

    let mut encrypted_found = false;
    let mut decrypted_count = 0usize;

    let onekey_map = parse_onekeys(
        onekeys_raw,
        cipher.as_ref(),
        &mut encrypted_found,
        &mut decrypted_count,
    );

    for item in items.into_iter().take(MAX_IMPORT_HOSTS) {
        let proto = item
            .get("session.protocol")
            .and_then(Value::as_str)
            .unwrap_or("SSH");
        let label = item
            .get("session.label")
            .and_then(Value::as_str)
            .unwrap_or("Unnamed")
            .to_string();

        let group_segments =
            parse_windterm_group(item.get("session.group").and_then(Value::as_str));
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        if proto.eq_ignore_ascii_case("SSH") {
            let target = item
                .get("session.target")
                .and_then(Value::as_str)
                .unwrap_or("");
            let port = json_lenient_u16(item.get("session.port")).unwrap_or(22);

            let mut user = item
                .get("session.user")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let mut password: Option<SecretText> = None;

            if let Some(auto_login) = item.get("session.autoLogin") {
                let (login, was_encrypted, was_decrypted) =
                    decode_windterm_login(auto_login, cipher.as_ref());
                if was_encrypted {
                    encrypted_found = true;
                }
                if was_decrypted {
                    decrypted_count += 1;
                }
                if let Some(login) = login {
                    if user.is_empty()
                        && let Some(u) = login.user
                    {
                        user = u;
                    }
                    if login.password_enabled {
                        password = login.password;
                    }
                }
            }

            if password.is_none()
                && let Some(onekey_uuid) = item
                    .get("session.oneKey")
                    .or_else(|| item.get("session.oneKeyUuid"))
                    .and_then(Value::as_str)
                && let Some(login) = onekey_map.get(onekey_uuid)
            {
                if user.is_empty()
                    && let Some(u) = &login.user
                {
                    user = u.clone();
                }
                if login.password_enabled {
                    password = login.password.clone();
                }
            }

            let key_path = item
                .get("session.privateKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if key_path.is_some() {
                report.key_reference_count += 1;
            }
            if let Some(proto_cfg) = build_ssh_protocol(target, port, &user, password, key_path) {
                report.push_host(
                    &label,
                    group_opt,
                    proto_cfg,
                    vec!["windterm".to_string()],
                    Some("Imported from WindTerm".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        } else if proto.eq_ignore_ascii_case("Telnet") {
            let target = item
                .get("session.target")
                .and_then(Value::as_str)
                .unwrap_or("");
            let port = json_lenient_u16(item.get("session.port")).unwrap_or(23);
            if let Some(proto_cfg) = build_telnet_protocol(target, port) {
                report.push_host(
                    &label,
                    group_opt,
                    proto_cfg,
                    vec!["windterm".to_string()],
                    Some("Imported from WindTerm".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        } else if proto.eq_ignore_ascii_case("Serial") {
            let device = item
                .get("session.target")
                .or_else(|| item.get("serial.portName"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let baud = json_lenient_u32(item.get("serial.baudRate")).unwrap_or(115_200);
            if let Some(proto_cfg) = build_serial_protocol(
                device,
                baud,
                8,
                SerialParity::None,
                1,
                SerialFlowControl::None,
            ) {
                report.push_host(
                    &label,
                    group_opt,
                    proto_cfg,
                    vec!["windterm".to_string()],
                    Some("Imported from WindTerm".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        } else {
            report.skipped_count += 1;
            report.push_warning(&label, format!("Unsupported WindTerm protocol: {proto}"));
        }
    }

    if encrypted_found && decrypted_count == 0 {
        if profile_cfg.fingerprint.is_empty() {
            report.push_note(
                "Encrypted WindTerm logins detected; select user.sessions inside its profile folder (beside user.config) to enable master-password decryption.",
            );
        } else {
            report.requires_master_password = true;
            if master_bytes.is_some_and(|m| !m.is_empty()) {
                report.master_password_error =
                    Some("Incorrect WindTerm master password.".to_string());
            } else {
                report
                    .push_note("Enter WindTerm master password to decrypt saved login passwords.");
            }
        }
    }
}

fn parse_windterm_group(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    raw.split(['>', '/', '\\'])
        .map(clean_import_label)
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_onekeys(
    raw: Option<&[u8]>,
    cipher: Option<&WindTermCipher>,
    encrypted_found: &mut bool,
    decrypted_count: &mut usize,
) -> HashMap<String, WindTermLogin> {
    let mut map = HashMap::new();
    let Some(raw) = raw else {
        return map;
    };
    let text = decode_text_with_bom(raw);
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return map;
    };
    let Some(arr) = val.as_array() else {
        return map;
    };
    for item in arr {
        let Some(uuid) = item
            .get("uuid")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let payload = item
            .get("oneKey")
            .or_else(|| item.get("autoLogin"))
            .unwrap_or(item);
        let (login, was_enc, was_dec) = decode_windterm_login(payload, cipher);
        if was_enc {
            *encrypted_found = true;
        }
        if was_dec {
            *decrypted_count += 1;
        }
        if let Some(login) = login {
            map.insert(uuid.to_owned(), login);
        }
    }
    map
}

fn decode_windterm_login(
    value: &Value,
    cipher: Option<&WindTermCipher>,
) -> (Option<WindTermLogin>, bool, bool) {
    if value.is_object() {
        return (parse_login_object(value), false, false);
    }
    let Some(raw) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, false, false);
    };
    if raw.starts_with('{') {
        if let Ok(obj) = serde_json::from_str::<Value>(raw) {
            return (parse_login_object(&obj), false, false);
        }
        return (None, false, false);
    }
    // Otherwise encrypted base64 payload.
    let Some(cipher) = cipher else {
        return (None, true, false);
    };
    let Some(plain) = cipher.decrypt_base64(raw) else {
        return (None, true, false);
    };
    let Ok(obj) = serde_json::from_slice::<Value>(&plain) else {
        return (None, true, false);
    };
    (parse_login_object(&obj), true, true)
}

fn parse_login_object(obj: &Value) -> Option<WindTermLogin> {
    let map = obj.as_object()?;
    let user = map
        .get("session.user")
        .or_else(|| map.get("user"))
        .or_else(|| map.get("username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let password_str = map
        .get("Password")
        .or_else(|| map.get("password"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let password_enabled = map
        .get("PasswordEnabled")
        .or_else(|| map.get("passwordEnabled"))
        .map(|v| json_truthy(Some(v)))
        .unwrap_or(password_str.is_some());
    Some(WindTermLogin {
        user,
        password: password_str.map(SecretText::new),
        password_enabled,
    })
}
