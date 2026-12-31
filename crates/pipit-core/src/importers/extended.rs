use std::collections::HashMap;

use aes::Aes256;
use base64::{Engine, engine::general_purpose::STANDARD};
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use serde::Deserialize;
use serde_json::Value;
use sha2::Sha512;
use zeroize::Zeroizing;

use crate::{
    AuthMethod, ProtocolConfig, RdpConfig, SecretText, SshHostConfig, TelnetConfig, VncConfig,
};

use super::ConfigImporter;
use super::common::{
    ImportReport, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, clean_import_label, decode_text_with_bom,
    has_control, percent_decode_bytes,
};
use super::crypto::{RDM_RDP_PASSWORD_KEY, RDM_SSH_PASSWORD_KEY, deobfuscate_rdm_password};

pub struct TabbyImporter<'a> {
    pub vault_password: Option<&'a SecretText>,
}

impl ConfigImporter for TabbyImporter<'_> {
    fn source_name(&self) -> &'static str {
        "Tabby (YAML)"
    }

    fn parse(&self, bytes: &[u8]) -> ImportReport {
        let mut report = ImportReport::new(self.source_name());
        let Some(text) = source_text(bytes, &mut report) else {
            return report;
        };
        let Ok(mut config) = serde_saphyr::from_str::<Value>(&text) else {
            report.push_warning("Tabby", "Invalid YAML.");
            return report;
        };
        let vault = config.get_mut("vault").map(Value::take).or_else(|| {
            config
                .get("contents")
                .is_some()
                .then(|| std::mem::take(&mut config))
        });
        let mut secrets = Vec::new();
        if let Some(vault) = vault.filter(|value| !value.is_null()) {
            match self.vault_password.filter(|p| !p.is_empty()) {
                Some(password) => match unlock_tabby(vault, password) {
                    Some(mut decoded) => {
                        if decoded.config.get("profiles").is_some() {
                            config = decoded.config.take();
                        }
                        secrets = decoded.secrets;
                    }
                    None => {
                        report.requires_master_password = true;
                        report.master_password_error = Some(
                            "Incorrect Tabby Vault password or unsupported vault format."
                                .to_string(),
                        );
                        report.push_warning(
                            "Tabby Vault",
                            "Unsupported vault, wrong password, or invalid contents.",
                        );
                    }
                },
                None => {
                    report.requires_master_password = true;
                    report.push_warning(
                        "Tabby Vault",
                        "Enter the optional vault password to include encrypted entries.",
                    );
                }
            }
        }
        let groups: HashMap<_, _> = config
            .get("groups")
            .or_else(|| config.get("profileGroups"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| Some((item.get("id")?.as_str()?, item.get("name")?.as_str()?)))
            .collect();
        for profile in config
            .get("profiles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(MAX_IMPORT_HOSTS)
        {
            let name = string(profile, &["name"]).unwrap_or("Tabby profile");
            let Some(options) = profile.get("options") else {
                report.skipped_count += 1;
                report.push_warning(name, "Missing profile connection settings.");
                continue;
            };
            let host = string(options, &["host", "hostname"]).unwrap_or_default();
            let user = string(options, &["user", "username"]).unwrap_or_default();
            let kind = string(profile, &["type"]).unwrap_or_default();
            let group = string(profile, &["group", "groupId"])
                .map(|key| groups.get(key).copied().unwrap_or(key));
            let port = value(options, &["port"]);
            match entry(kind, host, port, user, None) {
                Some(ProtocolConfig::Ssh(mut ssh)) => {
                    let auth = string(options, &["auth"]).unwrap_or_default();
                    let private_key_path = options
                        .get("privateKeys")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(Value::as_str)
                        .or_else(|| string(options, &["privateKey"]))
                        .map(str::trim)
                        .filter(|p| !p.is_empty() && p.len() <= 4096 && !has_control(p));

                    if matches!(auth, "" | "password" | "auto")
                        && let Some(secret) = secrets.iter().find(|secret| {
                            secret.kind == "ssh:password"
                                && string(&secret.key, &["host"]) == Some(host)
                                && string(&secret.key, &["user"]).unwrap_or_default() == user
                                && secret.key.get("port").and_then(number).unwrap_or(22) == ssh.port
                        })
                    {
                        ssh.auth = AuthMethod::Password {
                            password: SecretText::new(secret.value.as_str()),
                        };
                    } else if let Some(key_path) = private_key_path {
                        report.key_reference_count += 1;
                        ssh.auth = AuthMethod::PrivateKeyFile {
                            path: key_path.to_owned(),
                            passphrase: None,
                        };
                    } else if auth == "agent" {
                        ssh.auth = AuthMethod::Agent;
                    }
                    add(&mut report, name, group, ProtocolConfig::Ssh(ssh), "tabby");
                }
                Some(protocol) => add(&mut report, name, group, protocol, "tabby"),
                None => {
                    report.skipped_count += 1;
                    report.push_warning(name, "Unsupported protocol or invalid endpoint.");
                }
            }
        }
        report
    }
}

#[derive(Deserialize)]
struct TabbyVaultFile {
    version: u32,
    contents: String,
    #[serde(rename = "keySalt")]
    salt: String,
    iv: String,
}

#[derive(Deserialize)]
struct TabbyVault {
    #[serde(default)]
    config: Value,
    #[serde(default)]
    secrets: Vec<TabbySecret>,
}

#[derive(Deserialize)]
struct TabbySecret {
    #[serde(rename = "type")]
    kind: String,
    key: Value,
    #[serde(deserialize_with = "secret_string")]
    value: Zeroizing<String>,
}

fn secret_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}

fn unlock_tabby(vault: Value, password: &SecretText) -> Option<TabbyVault> {
    let vault: TabbyVaultFile = serde_json::from_value(vault).ok()?;
    if vault.version != 1 || vault.salt.len() != 16 || vault.iv.len() != 32 {
        return None;
    }
    let salt = hex::decode(&vault.salt).ok()?;
    let iv = hex::decode(&vault.iv).ok()?;
    let mut key = Zeroizing::new([0u8; 32]);
    // Tabby Vault v1 derives an AES-256-CBC key using PBKDF2-HMAC-SHA512.
    pbkdf2::pbkdf2_hmac::<Sha512>(password.expose().as_bytes(), &salt, 100_000, &mut *key);
    let mut ciphertext = Zeroizing::new(STANDARD.decode(vault.contents).ok()?);
    let plaintext = cbc::Decryptor::<Aes256>::new_from_slices(&*key, &iv)
        .ok()?
        .decrypt_padded_mut::<Pkcs7>(&mut ciphertext)
        .ok()?;
    serde_json::from_slice(plaintext).ok()
}

pub struct WinScpImporter;

impl ConfigImporter for WinScpImporter {
    fn source_name(&self) -> &'static str {
        "WinSCP (INI / REG)"
    }

    fn parse(&self, bytes: &[u8]) -> ImportReport {
        let mut report = ImportReport::new(self.source_name());
        let Some(text) = source_text(bytes, &mut report) else {
            return report;
        };
        let mut session = None;
        let mut fields = HashMap::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                if let Some(session) = session.take() {
                    winscp_session(&mut report, session, &fields);
                }
                fields.clear();
                session = winscp_section(section);
            } else if session.is_some()
                && let Some((key, value)) = line.split_once('=')
            {
                let key = key.trim().trim_matches('"').to_ascii_lowercase();
                let value = value.trim();
                if [
                    "hostname",
                    "username",
                    "portnumber",
                    "fsprotocol",
                    "fsprotocol2",
                    "publickeyfile",
                ]
                .contains(&key.as_str())
                {
                    fields.insert(key, value);
                }
            }
        }
        if let Some(session) = session {
            winscp_session(&mut report, session, &fields);
        }
        if !report.hosts.is_empty() {
            report.push_note(
                "WinSCP saved passwords are not imported; configure credentials on connect.",
            );
        }
        report
    }
}

fn winscp_section(section: &str) -> Option<&str> {
    if let Some(name) = section.strip_prefix("Sessions\\") {
        return Some(name);
    }
    let lower = section.to_ascii_lowercase();
    let prefix = lower.find("\\winscp 2\\sessions\\")?;
    Some(&section[prefix + "\\winscp 2\\sessions\\".len()..])
}

fn winscp_session(report: &mut ImportReport, encoded: &str, fields: &HashMap<String, &str>) {
    let label = percent_decode_bytes(encoded);
    if label == "Default Settings" || label.is_empty() {
        return;
    }
    let (group, label) = label
        .rsplit_once('/')
        .map_or((None, label.as_str()), |(parent, last)| {
            (Some(parent), last)
        });
    let field = |key| {
        fields
            .get(key)
            .and_then(|entry| winscp_value(entry))
            .unwrap_or_default()
    };
    let protocol = fields
        .get("fsprotocol2")
        .or_else(|| fields.get("fsprotocol"))
        .and_then(|entry| winscp_value(entry))
        .unwrap_or_else(|| "2".into());
    if !matches!(protocol.as_str(), "0" | "1" | "2" | "SFTP" | "SCP") {
        report.skipped_count += 1;
        report.push_warning(label, "WinSCP session does not use SFTP or SCP.");
        return;
    }
    let port = field("portnumber");
    let port = (!port.is_empty()).then(|| Value::String(port));
    let Some(ProtocolConfig::Ssh(mut ssh)) = entry(
        "ssh",
        &field("hostname"),
        port.as_ref(),
        &field("username"),
        None,
    ) else {
        report.skipped_count += 1;
        report.push_warning(label, "Missing host or invalid port.");
        return;
    };
    let key = field("publickeyfile");
    if !key.is_empty() {
        report.key_reference_count += 1;
        if key.len() > 4096 || key.chars().any(char::is_control) {
            report.push_warning(label, "Ignored invalid public key file path.");
        } else if !key.to_ascii_lowercase().ends_with(".ppk") {
            ssh.auth = AuthMethod::PrivateKeyFile {
                path: key,
                passphrase: None,
            };
        } else {
            report.push_warning(
                label,
                "Convert the PuTTY key to OpenSSH format before using it.",
            );
        }
    }
    add(report, label, group, ProtocolConfig::Ssh(ssh), "winscp");
}

fn winscp_value(value: &str) -> Option<String> {
    if let Some(hex) = value.strip_prefix("dword:") {
        return u32::from_str_radix(hex, 16)
            .ok()
            .map(|number| number.to_string());
    }
    if let Some(quoted) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Some(percent_decode_bytes(
            &quoted.replace("\\\\", "\\").replace("\\\"", "\""),
        ));
    }
    Some(percent_decode_bytes(value))
}

pub struct RdmImporter;

impl ConfigImporter for RdmImporter {
    fn source_name(&self) -> &'static str {
        "Remote Desktop Manager (XML / JSON)"
    }

    fn parse(&self, bytes: &[u8]) -> ImportReport {
        let mut report = ImportReport::new(self.source_name());
        let Some(text) = source_text(bytes, &mut report) else {
            return report;
        };
        if text.trim_start().starts_with('<') {
            let options = roxmltree::ParsingOptions {
                nodes_limit: 250_000,
                ..Default::default()
            };
            match roxmltree::Document::parse_with_options(&text, options) {
                Ok(document) => {
                    for connection in document
                        .descendants()
                        .filter(|node| node.has_tag_name("Connection"))
                        .take(MAX_IMPORT_HOSTS)
                    {
                        let fields = connection
                            .descendants()
                            .skip(1)
                            .filter(|node| node.is_element())
                            .filter_map(|node| {
                                node.text().map(|value| {
                                    (
                                        node.tag_name().name().to_ascii_lowercase(),
                                        Value::String(value.to_owned()),
                                    )
                                })
                            })
                            .collect::<serde_json::Map<_, _>>();
                        rdm_entry(&mut report, &Value::Object(fields));
                    }
                }
                Err(_) => report.push_warning("RDM", "Invalid or unsupported XML document."),
            }
        } else {
            match serde_json::from_str::<Value>(&text) {
                Ok(document) => {
                    let list = document.as_array().or_else(|| {
                        value(&document, &["connections", "entries"]).and_then(Value::as_array)
                    });
                    if let Some(list) = list {
                        for item in list.iter().take(MAX_IMPORT_HOSTS) {
                            rdm_entry(&mut report, item);
                        }
                    } else {
                        rdm_entry(&mut report, &document);
                    }
                }
                Err(_) => report.push_warning("RDM", "Invalid JSON document."),
            }
        }
        report
    }
}

fn rdm_entry(report: &mut ImportReport, record: &Value) {
    let name = string(record, &["name", "title"]).unwrap_or("RDM connection");
    let options = value(record, &["data", "settings", "options"]).unwrap_or(record);
    let raw_kind_val = value(record, &["connectiontype", "type", "protocol"])
        .or_else(|| value(options, &["connectiontype", "type", "protocol"]));

    let kind = match raw_kind_val {
        Some(Value::Number(n)) => match n.as_u64() {
            Some(1) => "rdp",
            Some(77) => "ssh",
            Some(25 | 26 | 31 | 32 | 33 | 45 | 52 | 55 | 69 | 81 | 92 | 101 | 109 | 113) => return,
            _ => "",
        },
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "ssh" | "ssh2" | "sshshell" | "sshterminal" | "ssh_shell" | "sftp" | "77" => "ssh",
            "rdp" | "remote desktop" | "remotedesktop" | "1" => "rdp",
            "vnc" => "vnc",
            "telnet" => "telnet",
            "folder" | "group" | "credential" | "25" | "26" => return,
            _ => "",
        },
        _ => "",
    };

    let protocol_options = match kind {
        "ssh" => value(options, &["terminal", "ssh"]).unwrap_or(options),
        _ => value(options, &[kind]).unwrap_or(options),
    };
    let find = |keys: &[&str]| {
        value(protocol_options, keys)
            .or_else(|| value(options, keys))
            .or_else(|| value(record, keys))
    };
    let host = find(&["host", "hostname", "computer", "server", "url"])
        .and_then(Value::as_str)
        .unwrap_or_default();
    let port = find(&["hostport", "port", "portnumber"]);
    let username = find(&["username", "user"])
        .and_then(Value::as_str)
        .unwrap_or_default();
    let domain = find(&["domain"]).and_then(Value::as_str);

    let uses_key = protocol_options.as_object().is_some_and(|map| {
        map.iter().any(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            !lower.contains("prompt")
                && (lower.contains("privatekey") || lower.contains("keyfile"))
                && v.as_str().is_some_and(|s| !s.trim().is_empty())
        })
    });
    if uses_key {
        report.key_reference_count += 1;
    }

    let safe_password = find(&["safepassword"]).and_then(Value::as_str);
    let plain_password = find(&["password"]).and_then(Value::as_str);
    let recovered_password = if uses_key {
        None
    } else if let Some(sp) = safe_password.filter(|s| !s.trim().is_empty()) {
        let key_guid = if kind == "rdp" {
            RDM_RDP_PASSWORD_KEY
        } else {
            RDM_SSH_PASSWORD_KEY
        };
        let dec = deobfuscate_rdm_password(sp, key_guid);
        if dec.is_none() {
            report.push_warning(
                name,
                "RDM SafePassword could not be decoded and was skipped.",
            );
        }
        dec
    } else {
        plain_password
            .filter(|s| !s.trim().is_empty())
            .map(SecretText::new)
    };

    if let Some(mut protocol) = entry(kind, host, port, username, domain) {
        if let Some(pwd) = recovered_password {
            match &mut protocol {
                ProtocolConfig::Ssh(cfg) => cfg.auth = AuthMethod::Password { password: pwd },
                ProtocolConfig::Rdp(cfg) => cfg.password = Some(pwd),
                ProtocolConfig::Vnc(cfg) => cfg.password = Some(pwd),
                _ => {}
            }
        }
        add(
            report,
            name,
            string(record, &["group", "folder", "grouppath"]),
            protocol,
            "rdm",
        );
    } else {
        report.skipped_count += 1;
        report.push_warning(name, "Unsupported RDM connection type or invalid endpoint.");
    }
}

fn source_text(bytes: &[u8], report: &mut ImportReport) -> Option<Zeroizing<String>> {
    if bytes.len() > MAX_IMPORT_BYTES {
        report.push_warning("File", "The export is larger than 16 MiB.");
        return None;
    }
    Some(Zeroizing::new(decode_text_with_bom(bytes)))
}

fn add(
    report: &mut ImportReport,
    name: &str,
    group: Option<&str>,
    protocol: ProtocolConfig,
    tag: &str,
) {
    let group_segments = group.map(|g| {
        g.split(['\\', '/'])
            .map(clean_import_label)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
    });
    let group_opt = group_segments.as_deref().filter(|segs| !segs.is_empty());
    report.push_host(name, group_opt, protocol, vec![tag.to_owned()], None);
}

fn value<'a>(record: &'a Value, fields: &[&str]) -> Option<&'a Value> {
    let fields_map = record.as_object()?;
    fields.iter().find_map(|key| {
        fields_map.iter().find_map(|(name, value)| {
            (name.eq_ignore_ascii_case(key) && !value.is_null()).then_some(value)
        })
    })
}

fn string<'a>(record: &'a Value, fields: &[&str]) -> Option<&'a str> {
    value(record, fields)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn number(value: &Value) -> Option<u16> {
    value
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn entry(
    kind: &str,
    endpoint: &str,
    port: Option<&Value>,
    user: &str,
    domain: Option<&str>,
) -> Option<ProtocolConfig> {
    let default_port = match kind {
        "ssh" => 22,
        "telnet" => 23,
        "rdp" => 3389,
        "vnc" => 5900,
        _ => return None,
    };
    let endpoint = endpoint.trim();
    let hostname = endpoint
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(endpoint);
    let hostname = if hostname.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{hostname}]")
    } else {
        hostname.to_string()
    };
    let explicit = match port {
        Some(port) => Some(number(port)?),
        None => None,
    };
    let target = crate::parse_temporary_ssh(&hostname, true, "_")?;
    let port = explicit.unwrap_or(
        if target.port != 22 || (hostname.ends_with(":22") && !hostname.ends_with(']')) {
            target.port
        } else {
            default_port
        },
    );
    if port == 0 || user.chars().any(char::is_control) {
        return None;
    }
    let hostname = target.hostname;
    Some(match kind {
        "ssh" => {
            let mut config = SshHostConfig::new(hostname, port, user);
            config.auth = AuthMethod::Prompt;
            ProtocolConfig::Ssh(config)
        }
        "telnet" => ProtocolConfig::Telnet(TelnetConfig::new(hostname, port)),
        "rdp" => ProtocolConfig::Rdp(RdpConfig {
            hostname,
            port,
            domain: domain.map(str::to_owned),
            username: user.to_owned(),
            password: None,
            enable_nla: true,
            scaling_mode: Default::default(),
            via_ssh_jump: None,
            clipboard_mode: None,
            clipboard_file_transfer: None,
            map_cmd_clipboard_shortcuts: None,
        }),
        "vnc" => ProtocolConfig::Vnc(VncConfig {
            hostname,
            port,
            password: None,
            scaling_mode: Default::default(),
            via_ssh_jump: None,
        }),
        _ => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use cbc::cipher::BlockEncryptMut;

    use super::*;

    #[test]
    fn imported_tabby_profiles_contain_only_matching_vault_passwords() {
        let salt = [3u8; 8];
        let iv = [5u8; 16];
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha512>(b"synthetic", &salt, 100_000, &mut key);
        let plaintext = br#"{"secrets":[{"type":"ssh:password","key":{"host":"node","user":"ops","port":2222},"value":"example"}]}"#;
        let mut buffer = vec![0u8; plaintext.len() + 16];
        buffer[..plaintext.len()].copy_from_slice(plaintext);
        let encrypted = cbc::Encryptor::<Aes256>::new(&key.into(), &iv.into())
            .encrypt_padded_mut::<Pkcs7>(&mut buffer, plaintext.len())
            .unwrap();
        let source = format!(
            "groups:\n- id: test\n  name: Team/Production\n\
            profiles:\n- name: Primary\n  type: ssh\n  group: test\n  options:\n    host: node\n    user: ops\n    port: 2222\n\
            - name: Unsupported\n  type: local\n  options: {{}}\n\
            vault:\n  version: 1\n  contents: '{}'\n  keySalt: '{}'\n  iv: '{}'\n",
            STANDARD.encode(encrypted),
            hex::encode(salt),
            hex::encode(iv),
        );
        let report = TabbyImporter {
            vault_password: None,
        }
        .parse(source.as_bytes());
        assert_eq!(report.hosts.len(), 1);
        assert!(report.requires_master_password);
        assert_eq!(report.password_candidates, 0);
        assert!(matches!(
            report.hosts[0].try_ssh_config().unwrap().auth,
            AuthMethod::Prompt
        ));
        let password = SecretText::new("synthetic");
        let report = TabbyImporter {
            vault_password: Some(&password),
        }
        .parse(source.as_bytes());
        assert!(!report.requires_master_password);
        assert_eq!(report.groups, ["Team / Production"]);
        assert_eq!(report.password_candidates, 1);
        let AuthMethod::Password { password } = &report.hosts[0].try_ssh_config().unwrap().auth
        else {
            panic!("matching Tabby password was not imported");
        };
        assert_eq!(password.expose(), "example");
    }

    #[test]
    fn winscp_and_rdm_import_ports_groups_and_report_unsupported_rows() {
        let ini = b"[Sessions\\Ops%2FServer%20A]\nHostName=192.0.2.7\nUserName=ops\nPortNumber=2222\nFSProtocol=2\n\
                     [Sessions\\FTP]\nHostName=ftp.example\nFSProtocol=5\n";
        let report = WinScpImporter.parse(ini);
        assert_eq!(report.hosts[0].name, "Server A");
        assert_eq!(report.hosts[0].try_ssh_config().unwrap().port, 2222);
        assert_eq!(report.groups, ["Ops"]);
        assert_eq!(report.warnings.len(), 1);
        let registry = b"[HKEY_CURRENT_USER\\Software\\Martin Prikryl\\WinSCP 2\\Sessions\\Work]\n\
                         \"HostName\"=\"node\"\n\"PortNumber\"=dword:000008ae\n";
        assert_eq!(
            WinScpImporter.parse(registry).hosts[0]
                .try_ssh_config()
                .unwrap()
                .port,
            2222
        );
        let xml = br#"<Connections><Connection><Name>Desktop</Name><ConnectionType>RDP</ConnectionType>
                      <Group>Office\Internal</Group><RDP><Computer>[2001:db8::8]:3390</Computer><UserName>ops</UserName></RDP>
                      </Connection></Connections>"#;
        let report = RdmImporter.parse(xml);
        let ProtocolConfig::Rdp(config) = &report.hosts[0].protocol else {
            panic!("missing RDP data");
        };
        assert_eq!(config.port, 3390);
        assert_eq!(config.hostname, "2001:db8::8");
        assert_eq!(report.groups, ["Office / Internal"]);
        assert_eq!(
            RdmImporter
                .parse(br#"[{"Name":"Shell","ConnectionType":"SSH","Data":{"Host":"node"}}]"#)
                .hosts
                .len(),
            1
        );
    }
}
