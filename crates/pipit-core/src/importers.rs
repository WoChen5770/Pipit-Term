//! Unified third-party terminal config migration importers and duplicate resolution.

use std::collections::HashMap;
use std::path::Path;

use uuid::Uuid;

use crate::portable::PortableBundle;
#[cfg(test)]
use crate::vault_types::ProtocolConfig;

mod common;
mod crypto;
mod duplicates;
mod electerm;
mod export_crypto;
mod extended;
mod filezilla;
mod finalshell;
mod mobaxterm;
mod mremoteng;
mod motty;
mod netcatty;
mod nyaterm;
mod openssh;
mod putty;
mod securecrt;
mod termius;
mod uniterm;
mod windterm;
mod xpipe;
mod xshell;

#[cfg(test)]
mod native_clients_tests;
mod xterminal;

pub use common::{
    DuplicatePolicy, ImportInputMode, ImportOptions, ImportReport, ImportSourceKind,
    ImportSourceSpec, ImportTextEncoding, ImportWarning, decode_text_with_bom, host_has_password,
    strip_host_password,
};
pub use duplicates::{
    ImportAction, ImportCandidate, ImportPlan, ImportTarget, import_hosts_match,
    resolve_import_duplicates,
};
pub use extended::{RdmImporter, TabbyImporter, WinScpImporter};

/// Common trait implemented by single-buffer third-party terminal config importers.
pub trait ConfigImporter {
    fn source_name(&self) -> &'static str;
    fn parse(&self, raw_bytes: &[u8]) -> ImportReport;
}

/// Xshell `.xsh` / `.xts` importer (backward-compatible wrapper).
pub struct XshellImporter {
    pub session_name: String,
}

impl ConfigImporter for XshellImporter {
    fn source_name(&self) -> &'static str {
        "Xshell (.xsh)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        xshell::parse_xshell_bytes(&self.session_name, raw_bytes)
    }
}

/// WindTerm `.sessions` JSON importer (backward-compatible wrapper).
pub struct WindTermImporter;

impl ConfigImporter for WindTermImporter {
    fn source_name(&self) -> &'static str {
        "WindTerm (.sessions)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        windterm::parse_windterm_bytes(raw_bytes, &ImportOptions::default())
    }
}

/// Termius CSV/JSON importer (backward-compatible wrapper).
pub struct TermiusImporter;

impl ConfigImporter for TermiusImporter {
    fn source_name(&self) -> &'static str {
        "Termius (CSV/JSON)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        termius::parse_termius_bytes(raw_bytes)
    }
}

/// MobaXterm `.mxtsessions` INI importer (backward-compatible wrapper).
pub struct MobaXtermImporter;

impl ConfigImporter for MobaXtermImporter {
    fn source_name(&self) -> &'static str {
        "MobaXterm (.mxtsessions)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        mobaxterm::parse_mobaxterm_bytes(raw_bytes, &ImportOptions::default())
    }
}

/// Unified file-or-directory entrypoint supporting all 20 third-party clients plus Pipit PortableBundle.
pub fn import_from_path(
    source: ImportSourceKind,
    path: &Path,
    options: &ImportOptions<'_>,
) -> ImportReport {
    match source {
        ImportSourceKind::OpenSsh => openssh::parse_openssh_path(path),
        ImportSourceKind::Xshell => xshell::parse_xshell_path(path),
        ImportSourceKind::MobaXterm => mobaxterm::parse_mobaxterm_path(path, options),
        ImportSourceKind::WindTerm => windterm::parse_windterm_path(path, options),
        ImportSourceKind::FinalShell => finalshell::parse_finalshell_path(path),
        ImportSourceKind::SecureCrt => securecrt::parse_securecrt_path(path),
        ImportSourceKind::Putty => putty::parse_putty_path(path),
        ImportSourceKind::Electerm => electerm::parse_electerm_path(path),
        ImportSourceKind::Termius => termius::parse_termius_path(path),
        ImportSourceKind::Tabby => {
            match common::read_file_bounded(path, common::MAX_IMPORT_BYTES) {
                Ok(bytes) => TabbyImporter {
                    vault_password: options.master_password,
                }
                .parse(&bytes),
                Err(err) => {
                    let mut r = ImportReport::new("Tabby (YAML)");
                    r.push_warning(path.display().to_string(), err);
                    r
                }
            }
        }
        ImportSourceKind::WinScp => {
            match common::read_file_bounded(path, common::MAX_IMPORT_BYTES) {
                Ok(bytes) => WinScpImporter.parse(&bytes),
                Err(err) => {
                    let mut r = ImportReport::new("WinSCP (INI / REG)");
                    r.push_warning(path.display().to_string(), err);
                    r
                }
            }
        }
        ImportSourceKind::Rdm => match common::read_file_bounded(path, common::MAX_IMPORT_BYTES) {
            Ok(bytes) => RdmImporter.parse(&bytes),
            Err(err) => {
                let mut r = ImportReport::new("Remote Desktop Manager (XML / JSON)");
                r.push_warning(path.display().to_string(), err);
                r
            }
        },
        ImportSourceKind::FileZilla => filezilla::parse_filezilla_path(path),
        ImportSourceKind::MRemoteNg => mremoteng::parse_mremoteng_path(path, options),
        ImportSourceKind::Xterminal => xterminal::parse_xterminal_path(path),
        ImportSourceKind::Netcatty => netcatty::parse_netcatty_path(path),
        ImportSourceKind::XPipe => xpipe::parse_xpipe_path(path),
        ImportSourceKind::UniTerm => uniterm::parse_uniterm_path(path, options),
        ImportSourceKind::Motty => motty::parse_motty_path(path, options),
        ImportSourceKind::NyaTerm => nyaterm::parse_nyaterm_path(path, options),
        ImportSourceKind::PipitPortable => parse_portable_path(path),
    }
}

/// Unified in-memory byte buffer entrypoint for file-based import sources.
pub fn import_from_bytes(
    source: ImportSourceKind,
    file_name: &str,
    raw_bytes: &[u8],
    options: &ImportOptions<'_>,
) -> ImportReport {
    match source {
        ImportSourceKind::OpenSsh => openssh::parse_openssh_bytes(raw_bytes),
        ImportSourceKind::Xshell => xshell::parse_xshell_bytes(file_name, raw_bytes),
        ImportSourceKind::MobaXterm => mobaxterm::parse_mobaxterm_bytes(raw_bytes, options),
        ImportSourceKind::WindTerm => windterm::parse_windterm_bytes(raw_bytes, options),
        ImportSourceKind::SecureCrt => securecrt::parse_securecrt_bytes(file_name, raw_bytes),
        ImportSourceKind::Putty => putty::parse_putty_bytes(file_name, raw_bytes),
        ImportSourceKind::Electerm => electerm::parse_electerm_bytes(raw_bytes),
        ImportSourceKind::Termius => termius::parse_termius_bytes(raw_bytes),
        ImportSourceKind::Tabby => TabbyImporter {
            vault_password: options.master_password,
        }
        .parse(raw_bytes),
        ImportSourceKind::WinScp => WinScpImporter.parse(raw_bytes),
        ImportSourceKind::Rdm => RdmImporter.parse(raw_bytes),
        ImportSourceKind::FileZilla => filezilla::parse_filezilla_bytes(raw_bytes),
        ImportSourceKind::MRemoteNg => mremoteng::parse_mremoteng_bytes(raw_bytes, options),
        ImportSourceKind::Netcatty => netcatty::parse_netcatty_bytes(raw_bytes),
        ImportSourceKind::UniTerm => uniterm::parse_uniterm_bytes(raw_bytes, options),
        ImportSourceKind::Motty => motty::parse_motty_bytes(raw_bytes, options),
        ImportSourceKind::NyaTerm => nyaterm::parse_nyaterm_bytes(raw_bytes, options),
        ImportSourceKind::PipitPortable => parse_portable_bytes(raw_bytes),
        ImportSourceKind::FinalShell | ImportSourceKind::Xterminal | ImportSourceKind::XPipe => {
            let mut report = ImportReport::new(source.spec().name_en);
            report.push_warning(
                file_name,
                "This source requires selecting a local folder or database path on disk.",
            );
            report
        }
    }
}

fn parse_portable_path(path: &Path) -> ImportReport {
    match common::read_file_bounded(path, common::MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_portable_bytes(&bytes),
        Err(err) => {
            let mut r = ImportReport::new("Pipit Portable JSON");
            r.push_warning(path.display().to_string(), err);
            r
        }
    }
}

fn parse_portable_bytes(raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("Pipit Portable JSON");
    if !common::check_import_size(raw_bytes, &mut report) {
        return report;
    }
    let bundle = match PortableBundle::decode(raw_bytes) {
        Ok(b) => b,
        Err(err) => {
            report.push_warning(
                "PortableBundle",
                format!("Invalid Pipit portable bundle: {err}"),
            );
            return report;
        }
    };

    let mut source_ids = std::collections::HashSet::new();
    if bundle
        .hosts
        .iter()
        .any(|entry| !source_ids.insert(entry.profile.meta.id))
    {
        report.push_warning("PortableBundle", "Duplicate host ID in portable bundle.");
        return report;
    }
    let groups_by_id: HashMap<Uuid, &crate::HostGroup> =
        bundle.groups.iter().map(|g| (g.meta.id, g)).collect();

    let mut auth_needed = 0usize;
    for entry in bundle.hosts.into_iter().take(common::MAX_IMPORT_HOSTS) {
        if entry.authentication_required {
            auth_needed += 1;
        }
        let mut chain = Vec::new();
        let mut visited = std::collections::HashSet::new();
        let mut cur = entry.profile.group_id;
        while let Some(gid) = cur {
            if chain.len() >= common::MAX_GROUP_DEPTH || !visited.insert(gid) {
                break;
            }
            let Some(group) = groups_by_id.get(&gid) else {
                break;
            };
            chain.push(group.name.clone());
            cur = group.parent_id;
        }
        chain.reverse();
        let group_opt = (!chain.is_empty()).then_some(chain.as_slice());
        // Keep the original identity until all jump references can be remapped together.
        let profile = entry.profile;
        report.push_host(
            &profile.name,
            group_opt,
            profile.protocol,
            profile.tags,
            profile.notes,
        );
        if let Some(host) = report.hosts.last_mut() {
            host.meta.id = profile.meta.id;
            host.appearance = profile.appearance;
        }
    }
    if auth_needed > 0 {
        report.push_note(format!(
            "{auth_needed} host(s) require configuring credentials after import (Pipit portable exports omit secrets)."
        ));
    }
    report
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use aes::Aes256;
    use aes::cipher::{
        Block, BlockEncrypt, BlockEncryptMut, KeyInit, KeyIvInit, block_padding::Pkcs7,
    };
    use aes_gcm::aead::consts::{U12, U16};
    use aes_gcm::aead::{Aead, Payload};
    use aes_gcm::{Aes256Gcm, AesGcm, Nonce};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha1::Sha1;
    use sha2::{Digest as _, Sha256, Sha512};

    use crate::{AuthMethod, SecretText};

    use super::*;

    #[test]
    fn xshell_utf16le_bom_xts_gbk_archive_and_folder() {
        let ini = "[CONNECTION]\r\nProtocol=SSH\r\nHost=10.0.1.5\r\nPort=2222\r\nUserName=ops\r\n";
        let mut utf16 = vec![0xFF_u8, 0xFE];
        for unit in ini.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let imp = XshellImporter {
            session_name: "prod-xsh".to_string(),
        };
        let report = imp.parse(&utf16);
        assert_eq!(report.hosts.len(), 1);
        assert_eq!(report.hosts[0].ssh_config().port, 2222);

        // Unsupported protocol warns cleanly.
        let rdp = imp.parse(b"[CONNECTION]\nProtocol=LOCAL\nHost=10.0.1.9\n");
        assert!(rdp.hosts.is_empty());
        assert_eq!(rdp.warnings.len(), 1);

        // .xts archive with nested Sessions/Prod/Core/api.xsh and RDP
        let tmp = tempfile::tempdir().unwrap();
        let xts_path = tmp.path().join("backup.xts");
        let file = std::fs::File::create(&xts_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("Sessions/Prod/Core/api.xsh", opts).unwrap();
        zip.write_all(b"[CONNECTION]\nProtocol=SSH\nHost=10.10.0.1\nPort=22\nUserName=admin\n")
            .unwrap();
        zip.start_file("Sessions/Windows/jump.xsh", opts).unwrap();
        zip.write_all(b"[CONNECTION]\nProtocol=RDP\nHost=10.10.0.2\nPort=3389\nUserName=rdpuser\n")
            .unwrap();
        zip.finish().unwrap();

        let archive_report = import_from_path(
            ImportSourceKind::Xshell,
            &xts_path,
            &ImportOptions::default(),
        );
        assert_eq!(archive_report.hosts.len(), 2);
        let api = archive_report
            .hosts
            .iter()
            .find(|h| h.name == "api")
            .unwrap();
        assert_eq!(
            archive_report.group_paths.get(&api.group_id.unwrap()),
            Some(&vec!["Prod".to_string(), "Core".to_string()])
        );
        let rdp_host = archive_report
            .hosts
            .iter()
            .find(|h| h.name == "jump")
            .unwrap();
        assert!(matches!(rdp_host.protocol, ProtocolConfig::Rdp(_)));
    }

    #[test]
    fn windterm_master_password_and_onekeys_decryption() {
        let tmp = tempfile::tempdir().unwrap();
        let fp = "test-fingerprint-999";
        let master = b"wt-master-pass";
        let mut material = [0u8; 48];
        crypto::pbkdf2_hmac_sha3_512(master, fp.as_bytes(), 100_000, &mut material);
        let mut key = [0u8; 32];
        let mut iv = [0u8; 16];
        key.copy_from_slice(&material[..32]);
        iv.copy_from_slice(&material[32..48]);

        let auto_plain =
            br#"{"session.user":"ubuntu","PasswordEnabled":true,"Password":"wt-secret-pw"}"#;
        let mut buf = vec![0u8; auto_plain.len() + 16];
        buf[..auto_plain.len()].copy_from_slice(auto_plain);
        let ct = cbc::Encryptor::<Aes256>::new_from_slices(&key, &iv)
            .unwrap()
            .encrypt_padded_mut::<Pkcs7>(&mut buf, auto_plain.len())
            .unwrap();
        let ct_b64 = STANDARD.encode(ct);

        std::fs::write(
            tmp.path().join("user.config"),
            format!(r#"{{"application.fingerprint":"{fp}","application.masterPassword":true}}"#),
        )
        .unwrap();
        let sessions_path = tmp.path().join("user.sessions");
        std::fs::write(
            &sessions_path,
            format!(
                r#"[{{"session.label":"wt-prod","session.protocol":"SSH","session.target":"10.1.1.1","session.port":2222,"session.group":"Prod>API","session.autoLogin":"{ct_b64}"}}]"#
            ),
        )
        .unwrap();

        // Without password: hosts imported, requires_master_password flagged
        let locked = import_from_path(
            ImportSourceKind::WindTerm,
            &sessions_path,
            &ImportOptions::default(),
        );
        assert_eq!(locked.hosts.len(), 1);
        assert!(locked.requires_master_password);
        assert_eq!(locked.password_candidates, 0);
        let gid = locked.hosts[0].group_id.unwrap();
        assert_eq!(
            locked.group_paths.get(&gid),
            Some(&vec!["Prod".to_string(), "API".to_string()])
        );

        // With master password: password decrypted cleanly
        let secret = SecretText::new("wt-master-pass");
        let unlocked = import_from_path(
            ImportSourceKind::WindTerm,
            &sessions_path,
            &ImportOptions {
                master_password: Some(&secret),
                ..Default::default()
            },
        );
        assert!(!unlocked.requires_master_password);
        assert_eq!(unlocked.password_candidates, 1);
        let ssh = unlocked.hosts[0].ssh_config();
        assert_eq!(ssh.username, "ubuntu");
        let AuthMethod::Password { password } = &ssh.auth else {
            panic!("expected decrypted WindTerm password");
        };
        assert_eq!(password.expose(), "wt-secret-pw");
    }

    #[test]
    fn mobaxterm_subrep_and_master_password_decryption() {
        let master = "moba-key";
        let secret = b"moba-ssh-pw";
        let digest = Sha512::digest(master.as_bytes());
        let cipher = Aes256::new_from_slice(&digest[..32]).unwrap();
        let mut feedback = Block::<Aes256>::default();
        cipher.encrypt_block(&mut feedback);
        let mut ct = Vec::new();
        for &b in secret {
            let mut ks = feedback;
            cipher.encrypt_block(&mut ks);
            let c = b ^ ks[0];
            ct.push(c);
            feedback.copy_within(1.., 0);
            feedback[15] = c;
        }
        let ct_b64 = STANDARD.encode(&ct);

        let content = format!(
            "[Bookmarks]\nSubRep=Prod\\Edge\nweb-01=#109#0%10.3.3.3%2222%admin%%\n\n[Sesspass]\ncheck=1\n\n[Passwords]\nssh2222:admin@10.3.3.3={ct_b64}\n"
        );
        let locked = import_from_bytes(
            ImportSourceKind::MobaXterm,
            "moba.mxtsessions",
            content.as_bytes(),
            &ImportOptions::default(),
        );
        assert_eq!(locked.hosts.len(), 1);
        assert!(locked.requires_master_password);
        assert_eq!(locked.password_candidates, 0);
        let gid = locked.hosts[0].group_id.unwrap();
        assert_eq!(
            locked.group_paths.get(&gid),
            Some(&vec!["Prod".to_string(), "Edge".to_string()])
        );

        let mp = SecretText::new(master);
        let unlocked = import_from_bytes(
            ImportSourceKind::MobaXterm,
            "moba.mxtsessions",
            content.as_bytes(),
            &ImportOptions {
                master_password: Some(&mp),
                ..Default::default()
            },
        );
        assert!(!unlocked.requires_master_password);
        assert_eq!(unlocked.password_candidates, 1);
        let AuthMethod::Password { password } = &unlocked.hosts[0].ssh_config().auth else {
            panic!("expected MobaXterm decrypted password");
        };
        assert_eq!(password.expose(), "moba-ssh-pw");
    }

    #[test]
    fn openssh_explicit_direct_route_and_auth_survive_password_opt_out() {
        let mut report = import_from_bytes(
            ImportSourceKind::OpenSsh,
            "config",
            b"Host direct\n  ProxyJump none\n  IdentityFile /fixture/key\nHost indirect\nHost *\n  ProxyJump bastion\n",
            &ImportOptions::default(),
        );
        assert_eq!(report.hosts.len(), 2);
        report.strip_passwords();
        let direct = report.hosts[0].ssh_config();
        assert!(direct.proxy_jump.is_empty());
        assert!(
            matches!(&direct.auth, AuthMethod::PrivateKeyFile { path, passphrase: None } if path == "/fixture/key")
        );
        let indirect = report.hosts[1].ssh_config();
        assert_eq!(indirect.proxy_jump.len(), 1);
        assert_eq!(indirect.auth, AuthMethod::Agent);

        let mut ssh = direct.clone();
        if let AuthMethod::PrivateKeyFile { passphrase, .. } = &mut ssh.auth {
            *passphrase = Some(SecretText::new("fixture"));
        }
        let mut mosh = ProtocolConfig::Mosh(crate::MoshConfig {
            ssh,
            server_binary: "mosh-server".into(),
            prediction_policy: Default::default(),
            enable_auxiliary_ssh: false,
        });
        strip_host_password(&mut mosh);
        let ProtocolConfig::Mosh(mosh) = mosh else {
            unreachable!()
        };
        assert_eq!(mosh.ssh.auth, direct.auth);
    }

    #[test]
    fn duplicate_plan_skips_only_accepted_matches_and_keeps_one_write_per_target() {
        let hosts = TermiusImporter
            .parse(b"A,one,22,ops\nA,two,22,ops\nB,two,22,ops")
            .hosts;
        let skip = ImportPlan::build(&hosts, &[], DuplicatePolicy::Skip, &HashMap::new());
        assert_eq!((skip.added, skip.overwritten, skip.duplicates), (2, 0, 1));
        assert_eq!(
            skip.actions,
            [ImportAction::Add, ImportAction::Skip, ImportAction::Add]
        );
        let overwrite = ImportPlan::build(&hosts, &[], DuplicatePolicy::Overwrite, &HashMap::new());
        assert_eq!(
            (overwrite.added, overwrite.overwritten, overwrite.duplicates),
            (1, 0, 2)
        );
        assert_eq!(
            overwrite.actions,
            [
                ImportAction::Superseded,
                ImportAction::Superseded,
                ImportAction::Add
            ]
        );
        let stored = resolve_import_duplicates(hosts.clone(), &[], DuplicatePolicy::Overwrite);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].meta.id, hosts[0].meta.id);
        assert_eq!(stored[0].name, "B");
        let renamed = resolve_import_duplicates(hosts, &[], DuplicatePolicy::Rename);
        assert_eq!(renamed[1].name, "A (Imported)");
        assert_eq!(renamed[2].name, "B (Imported)");
    }

    #[test]
    fn openssh_include_and_proxyjump() {
        let tmp = tempfile::tempdir().unwrap();
        let conf_d = tmp.path().join("conf.d");
        std::fs::create_dir_all(&conf_d).unwrap();
        std::fs::write(
            conf_d.join("prod.conf"),
            "Host bastion\n  HostName 203.0.113.10\n  User jump\n  Port 2200\n\nHost app-1\n  HostName 10.0.0.5\n  ProxyJump bastion\n",
        )
        .unwrap();
        let main_cfg = tmp.path().join("config");
        std::fs::write(
            &main_cfg,
            "Include conf.d/*.conf\n\nHost *\n  User defaultops\n  ServerAliveInterval 45\n",
        )
        .unwrap();

        let report = import_from_path(
            ImportSourceKind::OpenSsh,
            &main_cfg,
            &ImportOptions::default(),
        );
        assert_eq!(report.hosts.len(), 2);
        let app = report.hosts.iter().find(|h| h.name == "app-1").unwrap();
        let ssh = app.ssh_config();
        assert_eq!(ssh.username, "defaultops");
        assert_eq!(ssh.keepalive_secs, 45);
        assert_eq!(ssh.proxy_jump.len(), 1);
    }

    #[test]
    fn finalshell_securecrt_putty_electerm_filezilla_netcatty_xpipe_xterminal() {
        let tmp = tempfile::tempdir().unwrap();

        // FinalShell
        let fs_dir = tmp.path().join("finalshell/conn");
        std::fs::create_dir_all(fs_dir.join("g1")).unwrap();
        std::fs::write(
            fs_dir.join("g1/folder.json"),
            r#"{"id":"g1","name":"Cloud","parent_id":"root"}"#,
        )
        .unwrap();
        std::fs::write(
            fs_dir.join("g1/h1_connect_config.json"),
            r#"{"id":"h1","name":"fs-node","host":"10.4.0.1","port":22,"user_name":"root","conection_type":100,"parent_id":"g1"}"#,
        )
        .unwrap();
        let r_fs = import_from_path(
            ImportSourceKind::FinalShell,
            &fs_dir,
            &ImportOptions::default(),
        );
        assert_eq!(r_fs.hosts.len(), 1);
        assert_eq!(r_fs.groups, vec!["Cloud"]);

        // SecureCRT XML
        let crt_xml = br#"<VanDyke><key name="Sessions"><key name="Prod"><key name="api"><string name="Protocol Name">SSH2</string><string name="Hostname">10.5.0.1</string><dword name="[SSH2] Port">2222</dword><string name="Username">ops</string></key></key></key></VanDyke>"#;
        let r_crt = import_from_bytes(
            ImportSourceKind::SecureCrt,
            "crt.xml",
            crt_xml,
            &ImportOptions::default(),
        );
        assert_eq!(r_crt.hosts.len(), 1);
        assert_eq!(r_crt.hosts[0].ssh_config().port, 2222);
        assert_eq!(r_crt.groups, vec!["Prod"]);

        // PuTTY .reg
        let putty_reg = b"Windows Registry Editor Version 5.00\n\n[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\My%20Box]\n\"HostName\"=\"ops@10.6.0.1\"\n\"PortNumber\"=dword:000008ae\n\"Protocol\"=\"ssh\"\n";
        let r_putty = import_from_bytes(
            ImportSourceKind::Putty,
            "putty.reg",
            putty_reg,
            &ImportOptions::default(),
        );
        assert_eq!(r_putty.hosts.len(), 1);
        assert_eq!(r_putty.hosts[0].name, "My Box");
        assert_eq!(r_putty.hosts[0].ssh_config().username, "ops");
        assert_eq!(r_putty.hosts[0].ssh_config().port, 2222);

        // Electerm JSON (with plaintext password candidate + strip_passwords test)
        let electerm_json = br#"{"bookmarkGroups":[{"id":"g1","title":"Dev","bookmarkIds":["b1"]}],"bookmarks":[{"id":"b1","title":"dev-1","host":"10.7.0.1","port":22,"username":"dev","password":"plain-password"}]}"#;
        let mut r_elec = import_from_bytes(
            ImportSourceKind::Electerm,
            "electerm.json",
            electerm_json,
            &ImportOptions::default(),
        );
        assert_eq!(r_elec.hosts.len(), 1);
        assert_eq!(r_elec.password_candidates, 1);
        assert_eq!(r_elec.groups, vec!["Dev"]);
        r_elec.strip_passwords();
        assert_eq!(r_elec.password_candidates, 0);
        assert!(matches!(
            r_elec.hosts[0].ssh_config().auth,
            AuthMethod::Prompt
        ));

        // FileZilla XML (SFTP -> SSH, FTP skipped)
        let fz_xml = format!(
            "<FileZilla3><Servers><Folder>Prod<Server><Host>10.8.0.1</Host><Port>22</Port><Protocol>1</Protocol><User>sftpuser</User><Logontype>1</Logontype><Pass encoding=\"base64\">{}</Pass><Name>sftp-1</Name></Server><Server><Host>10.8.0.2</Host><Port>21</Port><Protocol>0</Protocol><Name>ftp-skip</Name></Server></Folder></Servers></FileZilla3>",
            STANDARD.encode("fz-secret")
        );
        let r_fz = import_from_bytes(
            ImportSourceKind::FileZilla,
            "sitemanager.xml",
            fz_xml.as_bytes(),
            &ImportOptions::default(),
        );
        assert_eq!(r_fz.hosts.len(), 1);
        assert_eq!(r_fz.skipped_count, 1);
        assert_eq!(r_fz.password_candidates, 1);
        assert_eq!(r_fz.groups, vec!["Prod"]);

        // Netcatty CSV
        let nc_csv = b"Groups,Label,Hostname/IP,Protocol,Port,Username,Password\nOps/Web,nc-1,10.9.0.1,SSH,2200,admin,nc-pass\n";
        let r_nc = import_from_bytes(
            ImportSourceKind::Netcatty,
            "netcatty.csv",
            nc_csv,
            &ImportOptions::default(),
        );
        assert_eq!(r_nc.hosts.len(), 1);
        assert_eq!(r_nc.password_candidates, 1);
        assert_eq!(r_nc.groups, vec!["Ops / Web"]);

        // XPipe storage directory
        let xp_dir = tmp.path().join("xpipe/storage");
        std::fs::create_dir_all(xp_dir.join("categories/c1")).unwrap();
        std::fs::create_dir_all(xp_dir.join("stores/s1")).unwrap();
        std::fs::write(
            xp_dir.join("categories/c1/category.json"),
            r#"{"uuid":"c1","name":"Infra","parentUuid":""}"#,
        )
        .unwrap();
        std::fs::write(
            xp_dir.join("stores/s1/entry.json"),
            r#"{"uuid":"s1","name":"xp-node","categoryUuid":"c1"}"#,
        )
        .unwrap();
        std::fs::write(
            xp_dir.join("stores/s1/store.json"),
            r#"{"type":"ssh","host":"10.11.0.1","port":22,"identity":{"type":"inPlace","identityStore":{"username":"xuser"}}}"#,
        )
        .unwrap();
        let r_xp = import_from_path(ImportSourceKind::XPipe, &xp_dir, &ImportOptions::default());
        assert_eq!(r_xp.hosts.len(), 1);
        assert_eq!(r_xp.hosts[0].ssh_config().username, "xuser");
        assert_eq!(r_xp.groups, vec!["Infra"]);

        // Xterminal SQLite database
        let xt_db = tmp.path().join("local-store.db");
        let conn = rusqlite::Connection::open(&xt_db).unwrap();
        conn.execute(
            "CREATE TABLE local_store (store_key TEXT, payload TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_store (store_key, payload) VALUES (?1, ?2)",
            [
                "u1-GeneralDatabaseLocalImp-SERVER",
                r#"{"_id":"fg1","name":"XTeam","parentId":""}"#,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_store (store_key, payload) VALUES (?1, ?2)",
            [
                "u1-GeneralDatabaseLocalImp-ServerDatabaseLocalImp",
                r#"{"title":"xt-1","host":"10.12.0.1","port":22,"username":"root","groupId":"fg1"}"#,
            ],
        )
        .unwrap();
        drop(conn);
        let r_xt = import_from_path(
            ImportSourceKind::Xterminal,
            &xt_db,
            &ImportOptions::default(),
        );
        assert_eq!(r_xt.hosts.len(), 1);
        assert_eq!(r_xt.groups, vec!["XTeam"]);
    }

    #[test]
    fn uniterm_and_mremoteng_master_password_decryption() {
        // UniTerm .utm
        let salt = b"0123456789abcdef";
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(b"utm-export-pw", salt, 1_000, &mut key);
        let nonce = [9u8; 12];
        let sealed = Aes256Gcm::new_from_slice(&key)
            .unwrap()
            .encrypt(
                Nonce::<U12>::from_slice(&nonce),
                b"utm-login-secret".as_ref(),
            )
            .unwrap();
        let enc_field = format!(
            "enc:v1:{}:{}",
            STANDARD.encode(nonce),
            STANDARD.encode(sealed)
        );
        let utm = format!(
            r#"{{"format":"uniterm","encrypted":true,"kdf":{{"algo":"pbkdf2-sha256","iterations":1000,"salt":"{}"}},"groups":[{{"id":"g1","name":"Lab"}}],"connections":[{{"name":"utm-1","type":"ssh","host":"10.13.0.1","port":22,"user":"ops","password":"{}","groupId":"g1"}}]}}"#,
            STANDARD.encode(salt),
            enc_field
        );
        let locked_utm = import_from_bytes(
            ImportSourceKind::UniTerm,
            "backup.utm",
            utm.as_bytes(),
            &ImportOptions::default(),
        );
        assert_eq!(locked_utm.hosts.len(), 1);
        assert!(locked_utm.requires_master_password);
        assert_eq!(locked_utm.password_candidates, 0);

        let utm_pw = SecretText::new("utm-export-pw");
        let unlocked_utm = import_from_bytes(
            ImportSourceKind::UniTerm,
            "backup.utm",
            utm.as_bytes(),
            &ImportOptions {
                master_password: Some(&utm_pw),
                ..Default::default()
            },
        );
        assert!(!unlocked_utm.requires_master_password);
        assert_eq!(unlocked_utm.password_candidates, 1);
        assert_eq!(unlocked_utm.groups, vec!["Lab"]);

        // mRemoteNG confCons.xml with custom master password
        type Aes256Gcm16 = AesGcm<Aes256, U16>;
        let encrypt_mrng = |plain: &[u8], master: &[u8]| {
            let salt = [0x33u8; 16];
            let nonce = [0x44u8; 16];
            let mut k = [0u8; 32];
            pbkdf2::pbkdf2_hmac::<Sha1>(master, &salt, 1_000, &mut k);
            let ct = Aes256Gcm16::new_from_slice(&k)
                .unwrap()
                .encrypt(
                    Nonce::<U16>::from_slice(&nonce),
                    Payload {
                        msg: plain,
                        aad: &salt,
                    },
                )
                .unwrap();
            let mut out = Vec::new();
            out.extend_from_slice(&salt);
            out.extend_from_slice(&nonce);
            out.extend_from_slice(&ct);
            STANDARD.encode(out)
        };
        let protected = encrypt_mrng(b"ThisIsProtected", b"mrng-master");
        let node_pwd = encrypt_mrng(b"mrng-ssh-pw", b"mrng-master");
        let xml = format!(
            r#"<Connections Name="Connections" Protected="{protected}" EncryptionEngine="AES" BlockCipherMode="GCM" KdfIterations="1000"><Node Name="Prod" Type="Container"><Node Name="m-ssh" Type="Connection" Protocol="SSH2" Hostname="10.14.0.1" Port="22" Username="admin" Password="{node_pwd}" /></Node></Connections>"#
        );
        let locked_m = import_from_bytes(
            ImportSourceKind::MRemoteNg,
            "confCons.xml",
            xml.as_bytes(),
            &ImportOptions::default(),
        );
        assert_eq!(locked_m.hosts.len(), 1);
        assert!(locked_m.requires_master_password);
        assert_eq!(locked_m.password_candidates, 0);

        let m_pw = SecretText::new("mrng-master");
        let unlocked_m = import_from_bytes(
            ImportSourceKind::MRemoteNg,
            "confCons.xml",
            xml.as_bytes(),
            &ImportOptions {
                master_password: Some(&m_pw),
                ..Default::default()
            },
        );
        assert!(!unlocked_m.requires_master_password);
        assert_eq!(unlocked_m.password_candidates, 1);
        assert_eq!(unlocked_m.groups, vec!["Prod"]);
        let AuthMethod::Password { password } = &unlocked_m.hosts[0].ssh_config().auth else {
            panic!("expected decrypted mRemoteNG password");
        };
        assert_eq!(password.expose(), "mrng-ssh-pw");
    }

    #[test]
    fn duplicate_policies_work_for_all_protocols() {
        let wt = br#"[{"session.label":"wt-01","session.protocol":"SSH","session.target":"10.1.1.1","session.port":22,"session.user":"ubuntu","session.group":"Prod"}]"#;
        let r_wt = WindTermImporter.parse(wt);
        assert_eq!(r_wt.hosts.len(), 1);
        assert_eq!(r_wt.groups, vec!["Prod"]);

        let tm_csv = b"Label,Address,Port,Username,Group\napi-01,10.2.2.2,2200,deploy,API\n";
        let r_tm = TermiusImporter.parse(tm_csv);
        assert_eq!(r_tm.hosts.len(), 1);
        assert_eq!(r_tm.hosts[0].ssh_config().port, 2200);

        let moba = b"[Bookmarks]\nSubRep=\nweb-01=#109#0%10.3.3.3%22%admin%%\nftp-01=#109#6%10.3.3.4%21%ftp%%\n";
        let r_moba = MobaXtermImporter.parse(moba);
        assert_eq!(r_moba.hosts.len(), 1);
        assert_eq!(r_moba.warnings.len(), 1);

        let existing = r_wt.hosts.clone();
        assert!(
            resolve_import_duplicates(r_wt.hosts.clone(), &existing, DuplicatePolicy::Skip)
                .is_empty()
        );
        let renamed =
            resolve_import_duplicates(r_wt.hosts.clone(), &existing, DuplicatePolicy::Rename);
        assert_eq!(renamed[0].name, "wt-01 (Imported)");
    }
}
