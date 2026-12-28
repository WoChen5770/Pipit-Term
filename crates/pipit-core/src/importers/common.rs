use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use encoding_rs::GB18030;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::vault_types::{
    AuthMethod, HostProfile, ProtocolConfig, SecretText, SshHostConfig, VaultRecordMeta,
};
use crate::wave5_types::{RdpConfig, SerialConfig, TelnetConfig, VncConfig};

pub const MAX_IMPORT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_IMPORT_HOSTS: usize = 10_000;
pub const MAX_GROUP_DEPTH: usize = 16;
pub const MAX_WARNINGS: usize = 1_000;

/// Supported third-party and native configuration import sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImportSourceKind {
    OpenSsh,
    Xshell,
    MobaXterm,
    WindTerm,
    FinalShell,
    SecureCrt,
    Putty,
    Electerm,
    Termius,
    Tabby,
    WinScp,
    Rdm,
    FileZilla,
    MRemoteNg,
    Xterminal,
    Netcatty,
    XPipe,
    UniTerm,
    Motty,
    NyaTerm,
    PipitPortable,
}

/// Whether the importer accepts a file, a directory, or either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportInputMode {
    File,
    Directory,
    FileOrDirectory,
}

/// Text encoding override for BOM-less legacy Windows exports (e.g., MobaXterm).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportTextEncoding {
    #[default]
    Auto,
    Utf8,
    Gb18030,
}

/// Metadata describing an import source for UI rendering and picker configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportSourceSpec {
    pub kind: ImportSourceKind,
    pub id: &'static str,
    pub name_en: &'static str,
    pub name_zh: &'static str,
    pub format_hint_en: &'static str,
    pub format_hint_zh: &'static str,
    pub input_mode: ImportInputMode,
    pub supports_master_password: bool,
    pub supports_secondary_passwords_file: bool,
    pub supports_encoding_override: bool,
    pub supports_password_import: bool,
    pub tier: u8,
}

impl ImportSourceKind {
    pub const ALL: [Self; 21] = [
        Self::OpenSsh,
        Self::Xshell,
        Self::MobaXterm,
        Self::WindTerm,
        Self::FinalShell,
        Self::SecureCrt,
        Self::Putty,
        Self::Electerm,
        Self::Termius,
        Self::Tabby,
        Self::WinScp,
        Self::Rdm,
        Self::FileZilla,
        Self::MRemoteNg,
        Self::Xterminal,
        Self::Netcatty,
        Self::XPipe,
        Self::UniTerm,
        Self::Motty,
        Self::NyaTerm,
        Self::PipitPortable,
    ];

    pub const fn spec(self) -> ImportSourceSpec {
        match self {
            Self::OpenSsh => ImportSourceSpec {
                kind: self,
                id: "openssh",
                name_en: "OpenSSH Config",
                name_zh: "OpenSSH 配置",
                format_hint_en: "~/.ssh/config (resolves Include)",
                format_hint_zh: "~/.ssh/config（支持 Include）",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 1,
            },
            Self::Xshell => ImportSourceSpec {
                kind: self,
                id: "xshell",
                name_en: "Xshell",
                name_zh: "Xshell",
                format_hint_en: ".xsh / .xts archive / Sessions folder",
                format_hint_zh: ".xsh / .xts 归档包 / Sessions 目录",
                input_mode: ImportInputMode::FileOrDirectory,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 1,
            },
            Self::MobaXterm => ImportSourceSpec {
                kind: self,
                id: "mobaxterm",
                name_en: "MobaXterm",
                name_zh: "MobaXterm",
                format_hint_en: ".mxtsessions / .ini (+ Stored Passwords)",
                format_hint_zh: ".mxtsessions / .ini（可选密码文件 + 主密码）",
                input_mode: ImportInputMode::File,
                supports_master_password: true,
                supports_secondary_passwords_file: true,
                supports_encoding_override: true,
                supports_password_import: true,
                tier: 1,
            },
            Self::WindTerm => ImportSourceSpec {
                kind: self,
                id: "windterm",
                name_en: "WindTerm",
                name_zh: "WindTerm",
                format_hint_en: "user.sessions (+ master password)",
                format_hint_zh: "user.sessions（支持主密码解密）",
                input_mode: ImportInputMode::FileOrDirectory,
                supports_master_password: true,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 1,
            },
            Self::FinalShell => ImportSourceSpec {
                kind: self,
                id: "finalshell",
                name_en: "FinalShell",
                name_zh: "FinalShell",
                format_hint_en: "conn / data folder",
                format_hint_zh: "conn 或 FinalShell 数据目录",
                input_mode: ImportInputMode::Directory,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 1,
            },
            Self::SecureCrt => ImportSourceSpec {
                kind: self,
                id: "securecrt",
                name_en: "SecureCRT",
                name_zh: "SecureCRT",
                format_hint_en: ".xml export / Sessions .ini folder",
                format_hint_zh: ".xml 导出文件 / Sessions 目录",
                input_mode: ImportInputMode::FileOrDirectory,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 1,
            },
            Self::Putty => ImportSourceSpec {
                kind: self,
                id: "putty",
                name_en: "PuTTY",
                name_zh: "PuTTY",
                format_hint_en: ".reg export / Unix session file or folder",
                format_hint_zh: ".reg 注册表导出 / 会话文件或目录",
                input_mode: ImportInputMode::FileOrDirectory,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 1,
            },
            Self::Electerm => ImportSourceSpec {
                kind: self,
                id: "electerm",
                name_en: "Electerm",
                name_zh: "Electerm",
                format_hint_en: "Bookmarks .json (optional plaintext passwords)",
                format_hint_zh: "书签 .json（可选导入明文密码）",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 1,
            },
            Self::Termius => ImportSourceSpec {
                kind: self,
                id: "termius",
                name_en: "Termius",
                name_zh: "Termius",
                format_hint_en: "CSV / JSON export",
                format_hint_zh: "CSV / JSON 导出文件",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 1,
            },
            Self::Tabby => ImportSourceSpec {
                kind: self,
                id: "tabby",
                name_en: "Tabby",
                name_zh: "Tabby",
                format_hint_en: "config.yaml (+ Vault master password)",
                format_hint_zh: "config.yaml（支持 Vault 主密码解密）",
                input_mode: ImportInputMode::File,
                supports_master_password: true,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 1,
            },
            Self::WinScp => ImportSourceSpec {
                kind: self,
                id: "winscp",
                name_en: "WinSCP",
                name_zh: "WinSCP",
                format_hint_en: "WinSCP.ini / .reg export",
                format_hint_zh: "WinSCP.ini / .reg 注册表导出",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 1,
            },
            Self::Rdm => ImportSourceSpec {
                kind: self,
                id: "rdm",
                name_en: "Remote Desktop Manager",
                name_zh: "Remote Desktop Manager",
                format_hint_en: "JSON / XML export",
                format_hint_zh: "JSON / XML 导出（支持读取保存密码）",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 2,
            },
            Self::FileZilla => ImportSourceSpec {
                kind: self,
                id: "filezilla",
                name_en: "FileZilla",
                name_zh: "FileZilla",
                format_hint_en: "sitemanager.xml / recentservers.xml",
                format_hint_zh: "sitemanager.xml / recentservers.xml（SFTP→SSH）",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 2,
            },
            Self::MRemoteNg => ImportSourceSpec {
                kind: self,
                id: "mremoteng",
                name_en: "mRemoteNG",
                name_zh: "mRemoteNG",
                format_hint_en: "confCons.xml (+ optional master password)",
                format_hint_zh: "confCons.xml（支持主密码/默认密钥解密）",
                input_mode: ImportInputMode::File,
                supports_master_password: true,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 2,
            },
            Self::Xterminal => ImportSourceSpec {
                kind: self,
                id: "xterminal",
                name_en: "Xterminal",
                name_zh: "Xterminal",
                format_hint_en: "local-store.db / sqlite data folder",
                format_hint_zh: "local-store.db 或 Xterminal 数据目录",
                input_mode: ImportInputMode::FileOrDirectory,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 2,
            },
            Self::Netcatty => ImportSourceSpec {
                kind: self,
                id: "netcatty",
                name_en: "Netcatty",
                name_zh: "Netcatty",
                format_hint_en: "Vault CSV export (optional passwords)",
                format_hint_zh: "Vault CSV 导出（可选导入明文密码）",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 2,
            },
            Self::XPipe => ImportSourceSpec {
                kind: self,
                id: "xpipe",
                name_en: "XPipe",
                name_zh: "XPipe",
                format_hint_en: "storage / vault / Git sync folder",
                format_hint_zh: "XPipe storage 数据目录或 Git 同步仓库",
                input_mode: ImportInputMode::Directory,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 2,
            },
            Self::UniTerm => ImportSourceSpec {
                kind: self,
                id: "uniterm",
                name_en: "UniTerm",
                name_zh: "UniTerm",
                format_hint_en: ".utm export (+ export password)",
                format_hint_zh: ".utm 导出文件（支持导出密码解密）",
                input_mode: ImportInputMode::File,
                supports_master_password: true,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 2,
            },
            Self::Motty => ImportSourceSpec {
                kind: self,
                id: "motty",
                name_en: "MoTTY",
                name_zh: "MoTTY",
                format_hint_en: "Host catalog JSON (+ export password; saved login passwords)",
                format_hint_zh: "主机目录 JSON（加密导出可导入登录密码）",
                input_mode: ImportInputMode::File,
                supports_master_password: true,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: true,
                tier: 2,
            },
            Self::NyaTerm => ImportSourceSpec {
                kind: self,
                id: "nyaterm",
                name_en: "NyaTerm",
                name_zh: "NyaTerm",
                format_hint_en: ".nya backup (+ backup password) / sessions JSON",
                format_hint_zh: ".nya 备份（需备份密码）/ sessions JSON",
                input_mode: ImportInputMode::File,
                supports_master_password: true,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 2,
            },
            Self::PipitPortable => ImportSourceSpec {
                kind: self,
                id: "pipit-portable",
                name_en: "Pipit Portable JSON",
                name_zh: "Pipit 便携配置 (.json)",
                format_hint_en: "Credential-free Pipit host bundle",
                format_hint_zh: "Pipit 无凭证主机导出包 (.json)",
                input_mode: ImportInputMode::File,
                supports_master_password: false,
                supports_secondary_passwords_file: false,
                supports_encoding_override: false,
                supports_password_import: false,
                tier: 2,
            },
        }
    }
}

/// Optional parameters supplied when parsing third-party exports.
#[derive(Default)]
pub struct ImportOptions<'a> {
    pub master_password: Option<&'a SecretText>,
    pub secondary_path: Option<&'a Path>,
    pub encoding: ImportTextEncoding,
}

/// How duplicate host entries are handled during third-party config migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DuplicatePolicy {
    #[default]
    Skip,
    Rename,
    Overwrite,
}

/// Non-fatal warning recorded during config import (e.g., unsupported protocol or malformed row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportWarning {
    pub source_item: String,
    pub reason: String,
}

/// Dry-run preview and result of parsing a third-party terminal config export.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub source_name: String,
    pub groups: Vec<String>,
    pub group_paths: BTreeMap<Uuid, Vec<String>>,
    pub hosts: Vec<HostProfile>,
    pub warnings: Vec<ImportWarning>,
    pub skipped_count: usize,
    pub password_candidates: usize,
    pub requires_master_password: bool,
    pub master_password_error: Option<String>,
    pub ambiguous_encoding: bool,
    pub key_reference_count: usize,
    pub notes: Vec<String>,
}

impl ImportReport {
    pub fn new(source_name: impl Into<String>) -> Self {
        Self {
            source_name: source_name.into(),
            ..Default::default()
        }
    }

    pub fn push_warning(&mut self, source_item: impl AsRef<str>, reason: impl Into<String>) {
        if self.warnings.len() < MAX_WARNINGS {
            self.warnings.push(ImportWarning {
                source_item: clean_import_label(source_item.as_ref()),
                reason: reason.into(),
            });
        }
    }

    pub fn push_note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !note.is_empty() && !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    /// Intern a nested group path (`["Prod", "Web"]`) and return its placeholder UUID.
    pub fn intern_group_path(&mut self, segments: &[String]) -> Option<Uuid> {
        let cleaned: Vec<String> = segments
            .iter()
            .map(|seg| clean_import_label(seg))
            .filter(|seg| !seg.is_empty())
            .take(MAX_GROUP_DEPTH)
            .collect();
        if cleaned.is_empty() {
            return None;
        }
        if let Some((&id, _)) = self
            .group_paths
            .iter()
            .find(|(_, existing)| **existing == cleaned)
        {
            return Some(id);
        }
        let id = Uuid::new_v4();
        let display = cleaned.join(" / ");
        if !self.groups.contains(&display) {
            self.groups.push(display);
        }
        self.group_paths.insert(id, cleaned);
        Some(id)
    }

    /// Split a slash- or backslash-delimited group path and intern it.
    pub fn intern_group_str(&mut self, raw: &str) -> Option<Uuid> {
        let segments: Vec<String> = raw
            .split(['/', '\\'])
            .map(clean_import_label)
            .filter(|s| !s.is_empty())
            .collect();
        self.intern_group_path(&segments)
    }

    /// Append a parsed host, keeping `password_candidates` and `hosts` limits accurate.
    pub fn push_host(
        &mut self,
        name: &str,
        group_segments: Option<&[String]>,
        protocol: ProtocolConfig,
        tags: Vec<String>,
        notes: Option<String>,
    ) {
        if self.hosts.len() >= MAX_IMPORT_HOSTS {
            return;
        }
        if host_has_password(&protocol) {
            self.password_candidates += 1;
        }
        let group_id = group_segments.and_then(|segs| self.intern_group_path(segs));
        let clean_name = clean_import_label(name);
        let fallback_name = match &protocol {
            ProtocolConfig::Ssh(c) => c.hostname.clone(),
            ProtocolConfig::Mosh(c) => c.ssh.hostname.clone(),
            ProtocolConfig::Telnet(c) => c.hostname.clone(),
            ProtocolConfig::Rdp(c) => c.hostname.clone(),
            ProtocolConfig::Vnc(c) => c.hostname.clone(),
            ProtocolConfig::Serial(c) => c.port_name.clone(),
            ProtocolConfig::Adb(c) => c.target.address(),
        };
        let name = if clean_name.is_empty() {
            clean_import_label(&fallback_name)
        } else {
            clean_name
        };
        self.hosts.push(HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name,
            group_id,
            tags,
            protocol,
            notes: notes.and_then(|n| clean_import_notes(&n)),
            appearance: Default::default(),
        });
    }

    /// Recompute `password_candidates` from the current hosts vector.
    pub fn refresh_password_count(&mut self) {
        self.password_candidates = self
            .hosts
            .iter()
            .filter(|h| host_has_password(&h.protocol))
            .count();
    }

    /// Zeroize and strip all embedded password candidates when the user declines saving passwords.
    pub fn strip_passwords(&mut self) {
        for host in &mut self.hosts {
            strip_host_password(&mut host.protocol);
        }
        self.password_candidates = 0;
    }

    /// Zeroize all secrets held by this report (called on modal dismiss or Vault lock).
    pub fn zeroize_secrets(&mut self) {
        for host in &mut self.hosts {
            host.zeroize();
        }
        self.hosts.clear();
        self.password_candidates = 0;
    }
}

pub fn host_has_password(protocol: &ProtocolConfig) -> bool {
    match protocol {
        ProtocolConfig::Ssh(cfg) => matches!(
            &cfg.auth,
            AuthMethod::Password { password } if !password.is_empty()
        ),
        ProtocolConfig::Mosh(cfg) => matches!(
            &cfg.ssh.auth,
            AuthMethod::Password { password } if !password.is_empty()
        ),
        ProtocolConfig::Rdp(cfg) => cfg.password.as_ref().is_some_and(|p| !p.is_empty()),
        ProtocolConfig::Vnc(cfg) => cfg.password.as_ref().is_some_and(|p| !p.is_empty()),
        ProtocolConfig::Serial(_) | ProtocolConfig::Telnet(_) | ProtocolConfig::Adb(_) => false,
    }
}

pub fn strip_host_password(protocol: &mut ProtocolConfig) {
    fn strip_ssh_password(ssh: &mut SshHostConfig) {
        match &mut ssh.auth {
            AuthMethod::Password { .. } => ssh.auth = AuthMethod::Prompt,
            AuthMethod::PrivateKeyFile { passphrase, .. }
            | AuthMethod::PrivateKey { passphrase, .. } => *passphrase = None,
            AuthMethod::Agent | AuthMethod::CredentialRef { .. } | AuthMethod::Prompt => {}
        }
        if let Some(proxy) = &mut ssh.proxy {
            match proxy {
                crate::SshProxyConfig::HttpConnect { password, .. }
                | crate::SshProxyConfig::Socks5 { password, .. } => *password = None,
            }
        }
    }
    match protocol {
        ProtocolConfig::Ssh(cfg) => strip_ssh_password(cfg),
        ProtocolConfig::Mosh(cfg) => strip_ssh_password(&mut cfg.ssh),
        ProtocolConfig::Rdp(cfg) => {
            if let Some(mut p) = cfg.password.take() {
                p.zeroize();
            }
        }
        ProtocolConfig::Vnc(cfg) => {
            if let Some(mut p) = cfg.password.take() {
                p.zeroize();
            }
        }
        ProtocolConfig::Serial(_) | ProtocolConfig::Telnet(_) | ProtocolConfig::Adb(_) => {}
    }
}

pub fn check_import_size(raw_bytes: &[u8], report: &mut ImportReport) -> bool {
    if raw_bytes.len() > MAX_IMPORT_BYTES {
        report.push_warning("File", "The export is larger than 16 MiB.");
        return false;
    }
    true
}

pub fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|e| format!("Cannot inspect file: {e}"))?;
    if !meta.is_file() {
        return Err("Selected path is not a regular file.".to_string());
    }
    if meta.len() as usize > max_bytes {
        return Err(format!(
            "File exceeds the {} MiB import limit.",
            max_bytes / (1024 * 1024)
        ));
    }
    fs::read(path).map_err(|e| format!("Cannot read file: {e}"))
}

pub fn parse_import_port_str(raw: &str, default_port: u16) -> u16 {
    raw.trim()
        .parse::<u16>()
        .ok()
        .filter(|&p| p != 0)
        .unwrap_or(default_port)
}

pub fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

pub fn valid_import_host(host: &str) -> bool {
    let trimmed = host.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 254
        && !trimmed.starts_with('-')
        && !has_control(trimmed)
        && !trimmed.chars().any(char::is_whitespace)
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
}

pub fn valid_import_user(user: &str) -> bool {
    user.len() <= 256 && !user.starts_with('-') && !has_control(user)
}

pub fn clean_import_label(label: &str) -> String {
    label
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(256)
        .collect()
}

pub fn clean_import_notes(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = normalized
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
        .take(2_000)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Decode UTF-8, UTF-8 with BOM, or UTF-16LE/BE with BOM into a Rust `String`.
pub fn decode_text_with_bom(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        text.to_owned()
    } else {
        let (decoded, _, _) = GB18030.decode(bytes);
        decoded.into_owned()
    }
}

/// Decode bytes honoring explicit UTF-8 / GB18030 choice, and report whether
/// a BOM-less non-ASCII payload is valid under both UTF-8 and GB18030.
pub fn decode_text_with_encoding(bytes: &[u8], encoding: ImportTextEncoding) -> (String, bool) {
    if bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
        || bytes.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        return (decode_text_with_bom(bytes), false);
    }
    match encoding {
        ImportTextEncoding::Utf8 => (String::from_utf8_lossy(bytes).into_owned(), false),
        ImportTextEncoding::Gb18030 => {
            let (decoded, _, _) = GB18030.decode(bytes);
            (decoded.into_owned(), false)
        }
        ImportTextEncoding::Auto => {
            if let Ok(utf8_text) = std::str::from_utf8(bytes) {
                let has_non_ascii = bytes.iter().any(|&b| b >= 0x80);
                let ambiguous = if has_non_ascii {
                    let (gb_text, _, had_errors) = GB18030.decode(bytes);
                    !had_errors && gb_text != utf8_text
                } else {
                    false
                };
                (utf8_text.to_owned(), ambiguous)
            } else {
                let (decoded, _, _) = GB18030.decode(bytes);
                (decoded.into_owned(), false)
            }
        }
    }
}

/// Decode raw ZIP entry filename bytes (UTF-8 first, then GB18030 for Chinese Windows archives).
pub fn decode_archive_path_bytes(raw: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(raw) {
        text.to_owned()
    } else {
        let (decoded, _, _) = GB18030.decode(raw);
        decoded.into_owned()
    }
}

/// Percent-decode Windows/PuTTY/WinSCP session names (`%20` -> space), falling back to GB18030 for non-UTF-8 bytes.
pub fn percent_decode_bytes(value: &str) -> String {
    let mut output = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut lookahead = bytes.clone();
            if let (Some(h), Some(l)) = (lookahead.next(), lookahead.next())
                && let (Some(hi), Some(lo)) = ((h as char).to_digit(16), (l as char).to_digit(16))
            {
                bytes = lookahead;
                output.push((hi * 16 + lo) as u8);
                continue;
            }
        }
        output.push(byte);
    }
    if let Ok(text) = String::from_utf8(output.clone()) {
        text
    } else {
        let (decoded, _, _) = GB18030.decode(&output);
        decoded.into_owned()
    }
}

/// Parse a single RFC 4180 CSV row, supporting quoted fields, embedded commas, and doubled-quote escapes.
pub fn parse_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '"' if current.trim().is_empty() => {
                    current.clear();
                    in_quotes = true;
                }
                ',' => {
                    fields.push(current.trim().to_string());
                    current.clear();
                }
                _ => current.push(ch),
            }
        }
    }
    fields.push(current.trim().to_string());
    fields
}

/// Build an SSH `ProtocolConfig` with optional password or private-key path.
pub fn build_ssh_protocol(
    host: &str,
    port: u16,
    user: &str,
    password: Option<SecretText>,
    key_path: Option<String>,
) -> Option<ProtocolConfig> {
    let host = host.trim().trim_matches(['[', ']']);
    if !valid_import_host(host) || !valid_import_user(user) {
        return None;
    }
    let username = if user.trim().is_empty() {
        "root".to_string()
    } else {
        user.trim().to_string()
    };
    let mut cfg = SshHostConfig::new(host, if port == 0 { 22 } else { port }, username);
    if let Some(pwd) = password.filter(|p| !p.is_empty()) {
        cfg.auth = AuthMethod::Password { password: pwd };
    } else if let Some(path) = key_path
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty() && p.len() <= 4096 && !has_control(p))
    {
        cfg.auth = AuthMethod::PrivateKeyFile {
            path,
            passphrase: None,
        };
    } else {
        cfg.auth = AuthMethod::Prompt;
    }
    Some(ProtocolConfig::Ssh(cfg))
}

pub fn build_telnet_protocol(host: &str, port: u16) -> Option<ProtocolConfig> {
    let host = host.trim().trim_matches(['[', ']']);
    if !valid_import_host(host) {
        return None;
    }
    Some(ProtocolConfig::Telnet(TelnetConfig::new(
        host,
        if port == 0 { 23 } else { port },
    )))
}

pub fn build_rdp_protocol(
    host: &str,
    port: u16,
    user: &str,
    domain: Option<String>,
    password: Option<SecretText>,
) -> Option<ProtocolConfig> {
    let host = host.trim().trim_matches(['[', ']']);
    if !valid_import_host(host) || !valid_import_user(user) {
        return None;
    }
    Some(ProtocolConfig::Rdp(RdpConfig {
        hostname: host.to_string(),
        port: if port == 0 { 3389 } else { port },
        domain: domain.and_then(|d| {
            let d = clean_import_label(&d);
            (!d.is_empty()).then_some(d)
        }),
        username: user.trim().to_string(),
        password: password.filter(|p| !p.is_empty()),
        enable_nla: true,
        scaling_mode: Default::default(),
        via_ssh_jump: None,
        clipboard_mode: None,
        clipboard_file_transfer: None,
        map_cmd_clipboard_shortcuts: None,
    }))
}

pub fn build_vnc_protocol(
    host: &str,
    port: u16,
    password: Option<SecretText>,
) -> Option<ProtocolConfig> {
    let host = host.trim().trim_matches(['[', ']']);
    if !valid_import_host(host) {
        return None;
    }
    Some(ProtocolConfig::Vnc(VncConfig {
        hostname: host.to_string(),
        port: if port == 0 { 5900 } else { port },
        password: password.filter(|p| !p.is_empty()),
        scaling_mode: Default::default(),
        via_ssh_jump: None,
    }))
}

pub fn build_serial_protocol(
    port_name: &str,
    baud_rate: u32,
    data_bits: u8,
    parity: crate::SerialParity,
    stop_bits: u8,
    flow_control: crate::SerialFlowControl,
) -> Option<ProtocolConfig> {
    let port_name = clean_import_label(port_name);
    if port_name.is_empty() || port_name.starts_with('-') {
        return None;
    }
    Some(ProtocolConfig::Serial(SerialConfig {
        port_name,
        baud_rate: if baud_rate == 0 { 115_200 } else { baud_rate },
        data_bits: if matches!(data_bits, 5..=8) {
            data_bits
        } else {
            8
        },
        parity,
        stop_bits: if matches!(stop_bits, 1 | 2) {
            stop_bits
        } else {
            1
        },
        flow_control,
    }))
}

/// Split an `host:port` or `[ipv6]:port` string into `(host, Option<port>)`.
pub fn split_host_port(raw: &str) -> (String, Option<u16>) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((addr, after)) = rest.split_once(']') {
            let port = after
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|&p| p != 0);
            return (addr.to_string(), port);
        }
    }
    // Only treat as host:port when there is exactly one colon (avoid splitting bare IPv6).
    if trimmed.matches(':').count() == 1
        && let Some((host, port_str)) = trimmed.rsplit_once(':')
        && let Ok(port) = port_str.parse::<u16>()
        && port != 0
    {
        return (host.to_string(), Some(port));
    }
    (trimmed.to_string(), None)
}

/// Normalize a JSON field that may be either an integer or a stringified integer.
pub fn json_lenient_u16(value: Option<&serde_json::Value>) -> Option<u16> {
    let value = value?;
    if let Some(n) = value.as_u64() {
        return u16::try_from(n).ok().filter(|&p| p != 0);
    }
    if let Some(s) = value.as_str() {
        return s.trim().parse::<u16>().ok().filter(|&p| p != 0);
    }
    None
}

pub fn json_lenient_u32(value: Option<&serde_json::Value>) -> Option<u32> {
    let value = value?;
    if let Some(n) = value.as_u64() {
        return u32::try_from(n).ok();
    }
    if let Some(s) = value.as_str() {
        return s.trim().parse::<u32>().ok();
    }
    None
}

pub fn json_lenient_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    let value = value?;
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    if let Some(s) = value.as_str() {
        return s.trim().parse::<i64>().ok();
    }
    None
}
