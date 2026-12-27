//! FileZilla `sitemanager.xml` / `recentservers.xml` importer (SFTP -> SSH, nested folders,
//! optional non-master-password saved passwords).

use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};

use crate::SecretText;

use super::common::{
    ImportReport, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_ssh_protocol,
    check_import_size, clean_import_label, decode_text_with_bom, parse_import_port_str,
    read_file_bounded,
};

pub fn parse_filezilla_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("FileZilla (XML)");
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_filezilla_into(&bytes, &mut report),
        Err(err) => report.push_warning(path.display().to_string(), err),
    }
    report
}

pub fn parse_filezilla_bytes(raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("FileZilla (XML)");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    parse_filezilla_into(raw_bytes, &mut report);
    report
}

fn parse_filezilla_into(raw_bytes: &[u8], report: &mut ImportReport) {
    let text = decode_text_with_bom(raw_bytes);
    let options = roxmltree::ParsingOptions {
        nodes_limit: 250_000,
        ..Default::default()
    };
    let doc = match roxmltree::Document::parse_with_options(&text, options) {
        Ok(d) => d,
        Err(_) => {
            report.push_warning("FileZilla XML", "Invalid or unsupported XML document.");
            return;
        }
    };

    let root = doc.root_element();
    let mut found_container = false;
    for child in root.children().filter(|n| n.is_element()) {
        if child.has_tag_name("Servers") || child.has_tag_name("RecentServers") {
            found_container = true;
            walk_filezilla_node(child, &[], 0, report);
        }
    }
    if !found_container {
        report.push_warning(
            "FileZilla XML",
            "Not a FileZilla sitemanager.xml or recentservers.xml document.",
        );
    }
}

fn walk_filezilla_node(
    node: roxmltree::Node<'_, '_>,
    group_prefix: &[String],
    depth: usize,
    report: &mut ImportReport,
) {
    if depth > MAX_GROUP_DEPTH || report.hosts.len() >= MAX_IMPORT_HOSTS {
        return;
    }
    for child in node.children().filter(|n| n.is_element()) {
        if report.hosts.len() >= MAX_IMPORT_HOSTS {
            break;
        }
        if child.has_tag_name("Folder") {
            // FileZilla puts the folder's own text right inside `<Folder>Name<Server>...`
            let folder_name = child
                .children()
                .find(|c| c.is_text())
                .and_then(|c| c.text())
                .map(clean_import_label)
                .unwrap_or_default();
            let mut next_group = group_prefix.to_vec();
            if !folder_name.is_empty() {
                next_group.push(folder_name);
            }
            walk_filezilla_node(child, &next_group, depth + 1, report);
        } else if child.has_tag_name("Server") {
            parse_filezilla_server(child, group_prefix, report);
        }
    }
}

fn child_text<'a>(node: roxmltree::Node<'a, 'a>, tag_lower: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case(tag_lower))
        .and_then(|c| c.text())
        .map(str::trim)
}

fn parse_filezilla_server(
    node: roxmltree::Node<'_, '_>,
    group_prefix: &[String],
    report: &mut ImportReport,
) {
    let host = child_text(node, "host").unwrap_or("");
    let name = child_text(node, "name")
        .filter(|s| !s.is_empty())
        .unwrap_or(host);
    let protocol = child_text(node, "protocol").unwrap_or("0");

    // In FileZilla: Protocol 1 = SFTP (SSH File Transfer Protocol).
    // 0/3/4/6 are FTP/FTPS, 2 is HTTP, etc.
    if protocol != "1" && !protocol.eq_ignore_ascii_case("sftp") {
        report.skipped_count += 1;
        report.push_warning(
            name,
            "FileZilla non-SFTP site (FTP/FTPS) skipped; only SFTP sites map to SSH.",
        );
        return;
    }

    let port = child_text(node, "port")
        .map(|p| parse_import_port_str(p, 22))
        .unwrap_or(22);
    let user = child_text(node, "user").unwrap_or("");
    let logon_type = child_text(node, "logontype").unwrap_or("0");
    let key_file = child_text(node, "keyfile")
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if key_file.is_some() {
        report.key_reference_count += 1;
    }

    // LogonType 1 = Normal (saved password). 0 = Anonymous, 2 = Ask, 3 = Interactive, 5 = Key file.
    let mut password: Option<SecretText> = None;
    if logon_type == "1" {
        if let Some(pass_node) = node
            .children()
            .find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case("pass"))
        {
            let encoding = pass_node
                .attribute("encoding")
                .unwrap_or("")
                .to_ascii_lowercase();
            let raw_pass = pass_node.text().unwrap_or("").trim();
            if encoding == "crypt" {
                report.push_warning(
                    name,
                    "FileZilla master-password-encrypted site password cannot be decoded directly; re-enter on connect.",
                );
            } else if encoding == "base64" {
                if let Ok(decoded) = STANDARD.decode(raw_pass)
                    && let Ok(text) = String::from_utf8(decoded)
                    && !text.is_empty()
                {
                    password = Some(SecretText::new(text));
                }
            } else if !raw_pass.is_empty() {
                password = Some(SecretText::new(raw_pass));
            }
        }
    }

    let comments = child_text(node, "comments")
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| Some("Imported from FileZilla (SFTP)".to_string()));
    let group_opt = (!group_prefix.is_empty()).then_some(group_prefix);

    let usable_key = key_file.filter(|k| !k.to_ascii_lowercase().ends_with(".ppk"));
    if let Some(proto) = build_ssh_protocol(host, port, user, password, usable_key) {
        report.push_host(
            name,
            group_opt,
            proto,
            vec!["filezilla".to_string()],
            comments,
        );
    } else {
        report.skipped_count += 1;
    }
}
