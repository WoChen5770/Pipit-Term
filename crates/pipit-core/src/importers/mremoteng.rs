//! mRemoteNG `confCons.xml` importer with nested `Container` folders, SSH/RDP/VNC/Telnet,
//! and pure-Rust master-password decryption (AES-256-GCM 16-byte nonce / legacy AES-CBC,
//! supporting both custom master passwords and default `"mR3m"`, plus full-file encryption).

use std::path::Path;

use crate::SecretText;

use super::common::{
    ImportOptions, ImportReport, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS,
    build_rdp_protocol, build_ssh_protocol, build_telnet_protocol, build_vnc_protocol,
    check_import_size, clean_import_label, decode_text_with_bom, parse_import_port_str,
    read_file_bounded,
};
use super::crypto::{MREMOTENG_DEFAULT_MASTER, decrypt_mremoteng_value};

struct MRemoteCryptoState {
    master_password: String,
    kdf_iterations: u32,
    use_gcm: bool,
    unlocked: bool,
}

pub fn parse_mremoteng_path(path: &Path, options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("mRemoteNG (confCons.xml)");
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_mremoteng_into(&bytes, options, &mut report),
        Err(err) => report.push_warning(path.display().to_string(), err),
    }
    report
}

pub fn parse_mremoteng_bytes(raw_bytes: &[u8], options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("mRemoteNG (confCons.xml)");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    parse_mremoteng_into(raw_bytes, options, &mut report);
    report
}

fn parse_mremoteng_into(raw_bytes: &[u8], options: &ImportOptions<'_>, report: &mut ImportReport) {
    let text = decode_text_with_bom(raw_bytes);
    let parse_opts = roxmltree::ParsingOptions {
        nodes_limit: 250_000,
        ..Default::default()
    };
    let doc = match roxmltree::Document::parse_with_options(&text, parse_opts) {
        Ok(d) => d,
        Err(_) => {
            report.push_warning("mRemoteNG", "Invalid or unsupported confCons.xml document.");
            return;
        }
    };

    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("Connections") {
        report.push_warning("mRemoteNG", "XML root element is not <Connections>.");
        return;
    }

    let kdf_iterations = root
        .attribute("KdfIterations")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1_000);
    let block_mode = root
        .attribute("BlockCipherMode")
        .unwrap_or("GCM")
        .to_ascii_uppercase();
    let use_gcm = block_mode == "GCM";
    let full_file_encrypted = root
        .attribute("FullFileEncryption")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let protected = root.attribute("Protected").unwrap_or("").trim();

    let supplied_master = options
        .master_password
        .map(SecretText::expose)
        .filter(|s| !s.is_empty());

    // Determine effective master password: try supplied first, then built-in default "mR3m".
    let effective_master = if let Some(custom) = supplied_master {
        if protected.is_empty()
            || decrypt_mremoteng_value(protected, custom, kdf_iterations, use_gcm)
                .is_some_and(|v| v.expose() == "ThisIsProtected")
        {
            Some(custom.to_owned())
        } else {
            report.requires_master_password = true;
            report.master_password_error = Some("Incorrect mRemoteNG master password.".to_string());
            None
        }
    } else if protected.is_empty()
        || decrypt_mremoteng_value(protected, MREMOTENG_DEFAULT_MASTER, kdf_iterations, use_gcm)
            .is_some_and(|v| v.expose() == "ThisIsProtected")
    {
        Some(MREMOTENG_DEFAULT_MASTER.to_owned())
    } else {
        report.requires_master_password = true;
        report.push_note("Enter mRemoteNG master password to decrypt saved passwords.");
        None
    };

    if full_file_encrypted {
        let encrypted_body = root.text().unwrap_or("").trim();
        let Some(master) = effective_master.as_deref() else {
            report.requires_master_password = true;
            report.push_note(
                "This mRemoteNG file uses Full File Encryption; enter the master password to unlock connections.",
            );
            return;
        };
        let Some(decrypted_xml) =
            decrypt_mremoteng_value(encrypted_body, master, kdf_iterations, use_gcm)
        else {
            report.requires_master_password = true;
            report.master_password_error =
                Some("Could not decrypt full-file-encrypted mRemoteNG export.".to_string());
            return;
        };
        let wrapped = if decrypted_xml
            .expose()
            .trim_start()
            .starts_with("<Connections")
        {
            decrypted_xml.expose().to_owned()
        } else {
            format!("<Connections>{}</Connections>", decrypted_xml.expose())
        };
        let inner_opts = roxmltree::ParsingOptions {
            nodes_limit: 250_000,
            ..Default::default()
        };
        if let Ok(inner_doc) = roxmltree::Document::parse_with_options(&wrapped, inner_opts) {
            let crypto = MRemoteCryptoState {
                master_password: master.to_owned(),
                kdf_iterations,
                use_gcm,
                unlocked: true,
            };
            walk_mremoteng_nodes(inner_doc.root_element(), &[], 0, &crypto, report);
        } else {
            report.push_warning(
                "mRemoteNG",
                "Decrypted full-file payload did not contain valid connection XML.",
            );
        }
        return;
    }

    let crypto = MRemoteCryptoState {
        master_password: effective_master.clone().unwrap_or_default(),
        kdf_iterations,
        use_gcm,
        unlocked: effective_master.is_some(),
    };

    walk_mremoteng_nodes(root, &[], 0, &crypto, report);
}

fn walk_mremoteng_nodes(
    parent: roxmltree::Node<'_, '_>,
    group_prefix: &[String],
    depth: usize,
    crypto: &MRemoteCryptoState,
    report: &mut ImportReport,
) {
    if depth > MAX_GROUP_DEPTH || report.hosts.len() >= MAX_IMPORT_HOSTS {
        return;
    }
    for node in parent
        .children()
        .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Node"))
    {
        if report.hosts.len() >= MAX_IMPORT_HOSTS {
            break;
        }
        let node_type = node.attribute("Type").unwrap_or("Connection");
        let name = clean_import_label(node.attribute("Name").unwrap_or(""));
        if node_type.eq_ignore_ascii_case("Container") {
            let mut next_group = group_prefix.to_vec();
            if !name.is_empty() {
                next_group.push(name);
            }
            walk_mremoteng_nodes(node, &next_group, depth + 1, crypto, report);
            continue;
        }
        if !node_type.eq_ignore_ascii_case("Connection") {
            continue;
        }

        let protocol = node
            .attribute("Protocol")
            .unwrap_or("RDP")
            .trim()
            .to_ascii_uppercase();
        let host = node.attribute("Hostname").unwrap_or("").trim();
        let user = node.attribute("Username").unwrap_or("").trim();
        let domain = node
            .attribute("Domain")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let raw_pass = node.attribute("Password").unwrap_or("").trim();
        let description = node
            .attribute("Descr")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let password = if !raw_pass.is_empty() {
            if crypto.unlocked {
                decrypt_mremoteng_value(
                    raw_pass,
                    &crypto.master_password,
                    crypto.kdf_iterations,
                    crypto.use_gcm,
                )
                .filter(|p| !p.is_empty())
            } else {
                None
            }
        } else {
            None
        };

        let port_raw = node.attribute("Port").unwrap_or("");
        let group_opt = (!group_prefix.is_empty()).then_some(group_prefix);
        let label = if name.is_empty() { host } else { &name };

        let proto = match protocol.as_str() {
            "SSH2" | "SSH1" | "SSH" => {
                let port = parse_import_port_str(port_raw, 22);
                build_ssh_protocol(host, port, user, password, None)
            }
            "RDP" => {
                let port = parse_import_port_str(port_raw, 3389);
                build_rdp_protocol(host, port, user, domain, password)
            }
            "VNC" => {
                let port = parse_import_port_str(port_raw, 5900);
                build_vnc_protocol(host, port, password)
            }
            "TELNET" => {
                let port = parse_import_port_str(port_raw, 23);
                build_telnet_protocol(host, port)
            }
            other => {
                report.skipped_count += 1;
                report.push_warning(label, format!("Unsupported mRemoteNG protocol: {other}"));
                continue;
            }
        };

        if let Some(proto_cfg) = proto {
            report.push_host(
                label,
                group_opt,
                proto_cfg,
                vec!["mremoteng".to_string()],
                description.or_else(|| Some("Imported from mRemoteNG".to_string())),
            );
        } else {
            report.skipped_count += 1;
        }
    }
}
