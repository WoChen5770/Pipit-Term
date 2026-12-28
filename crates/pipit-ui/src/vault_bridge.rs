use std::sync::Arc;

use pipit_core::{CoreError, CoreResult, HostProfile};
use pipit_transport::{HostKeyStore, StoredHostKey};
use pipit_vault::VaultService;

/// Bridges `pipit-vault`'s encrypted `KnownHostRecord` storage into `pipit-transport`'s `HostKeyStore`.
pub struct VaultHostKeyStore {
    vault: Arc<VaultService>,
}

impl VaultHostKeyStore {
    pub fn new(vault: Arc<VaultService>) -> Self {
        Self { vault }
    }
}

impl HostKeyStore for VaultHostKeyStore {
    fn lookup(&self, host: &str, port: u16) -> Option<StoredHostKey> {
        self.vault
            .find_known_host(host, port)
            .ok()
            .flatten()
            .map(|r| StoredHostKey {
                key_type: r.key_type,
                public_key_base64: r.public_key_base64,
                fingerprint_sha256: r.fingerprint_sha256,
            })
    }

    fn save(&self, host: &str, port: u16, key: StoredHostKey) -> CoreResult<()> {
        self.vault
            .upsert_known_host(
                host,
                port,
                key.key_type,
                key.public_key_base64,
                key.fingerprint_sha256,
            )
            .map(|_| ())
            .map_err(|e| CoreError::Transport(format!("failed to persist known host: {e}")))
    }
}

pub use pipit_core::{AdhocSshTarget, fuzzy_score};

pub fn parse_adhoc_ssh(input: &str) -> Option<AdhocSshTarget> {
    let default_user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "root".into());
    pipit_core::parse_temporary_ssh(input, true, &default_user)
}

/// Extract searchable metadata for any `HostProfile` protocol variant without panicking.
fn host_search_haystack(host: &HostProfile) -> String {
    use pipit_core::ProtocolConfig;

    let (proto, target, user) = match &host.protocol {
        ProtocolConfig::Ssh(cfg) => ("ssh", cfg.hostname.as_str(), cfg.username.as_str()),
        ProtocolConfig::Mosh(cfg) => ("mosh", cfg.ssh.hostname.as_str(), cfg.ssh.username.as_str()),
        ProtocolConfig::Rdp(cfg) => ("rdp", cfg.hostname.as_str(), cfg.username.as_str()),
        ProtocolConfig::Vnc(cfg) => ("vnc", cfg.hostname.as_str(), ""),
        ProtocolConfig::Telnet(cfg) => ("telnet", cfg.hostname.as_str(), ""),
        ProtocolConfig::Serial(cfg) => ("serial", cfg.port_name.as_str(), ""),
        ProtocolConfig::Adb(cfg) => {
            return format!(
                "{} adb {} {} {}",
                host.name,
                cfg.target.mode_label(),
                cfg.target.address(),
                host.tags.join(" ")
            );
        }
    };

    format!(
        "{} {} {} {} {}",
        host.name,
        proto,
        target,
        user,
        host.tags.join(" ")
    )
}

/// The existing metadata match, without cloning/ranking a host, for page-local path search.
pub(crate) fn host_matches_query(query: &str, host: &HostProfile) -> bool {
    fuzzy_score(query, &host_search_haystack(host)).is_some()
}

/// Rank saved Vault hosts against a Quick Connect or Hosts Gallery fuzzy query.
pub fn rank_hosts(query: &str, hosts: &[HostProfile]) -> Vec<HostProfile> {
    let mut scored: Vec<(i32, HostProfile)> = hosts
        .iter()
        .filter_map(|h| {
            let hay = host_search_haystack(h);
            fuzzy_score(query, &hay).map(|s| (s, h.clone()))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored.into_iter().map(|(_, h)| h).collect()
}

#[cfg(test)]
mod tests {
    use pipit_core::{ProtocolConfig, SshHostConfig, VaultRecordMeta};
    use uuid::Uuid;

    use super::*;

    #[test]
    fn adhoc_ssh_parser_handles_variants() {
        let a = parse_adhoc_ssh("ubuntu@10.0.1.25:2222").unwrap();
        assert_eq!(a.username, "ubuntu");
        assert_eq!(a.hostname, "10.0.1.25");
        assert_eq!(a.port, 2222);

        let b = parse_adhoc_ssh("prod.example.com").unwrap();
        assert_eq!(b.hostname, "prod.example.com");
        assert_eq!(b.port, 22);

        assert!(parse_adhoc_ssh("").is_none());
        assert!(parse_adhoc_ssh("bad host name").is_none());
    }

    #[test]
    fn quick_connect_fuzzy_ranking_prefers_boundary_match() {
        let make = |name: &str, host: &str| HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: name.to_string(),
            group_id: None,
            tags: vec![],
            protocol: ProtocolConfig::Ssh(SshHostConfig::new(host, 22, "ubuntu")),
            appearance: Default::default(),
            notes: None,
        };
        let hosts = vec![
            make("staging-worker-02", "10.0.2.10"),
            make("prod-api-01", "10.0.1.11"),
            make("db-backup-01", "10.0.3.12"),
        ];
        let ranked = rank_hosts("papi1", &hosts);
        assert_eq!(ranked.first().map(|h| h.name.as_str()), Some("prod-api-01"));
    }

    #[test]
    fn rank_hosts_supports_all_protocols_without_panicking() {
        use pipit_core::{DesktopScalingMode, RdpConfig, SerialConfig, TelnetConfig, VncConfig};

        let hosts = vec![
            HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "linux-box".to_string(),
                group_id: None,
                tags: vec!["prod".to_string()],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("10.0.0.1", 22, "root")),
                appearance: Default::default(),
                notes: None,
            },
            HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "win-desktop".to_string(),
                group_id: None,
                tags: vec![],
                protocol: ProtocolConfig::Rdp(RdpConfig {
                    hostname: "192.168.123.3".to_string(),
                    port: 3389,
                    username: "administrator".to_string(),
                    password: None,
                    domain: None,
                    enable_nla: true,
                    scaling_mode: DesktopScalingMode::FitToPane,
                    via_ssh_jump: None,
                    clipboard_mode: None,
                    clipboard_file_transfer: None,
                    map_cmd_clipboard_shortcuts: None,
                }),
                appearance: Default::default(),
                notes: None,
            },
            HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "mac-vnc".to_string(),
                group_id: None,
                tags: vec![],
                protocol: ProtocolConfig::Vnc(VncConfig {
                    hostname: "192.168.123.4".to_string(),
                    port: 5900,
                    password: None,
                    scaling_mode: DesktopScalingMode::FitToPane,
                    via_ssh_jump: None,
                }),
                appearance: Default::default(),
                notes: None,
            },
            HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "router-tty".to_string(),
                group_id: None,
                tags: vec![],
                protocol: ProtocolConfig::Serial(SerialConfig {
                    port_name: "/dev/tty.usbserial-01".to_string(),
                    baud_rate: 115200,
                    data_bits: 8,
                    parity: pipit_core::SerialParity::None,
                    stop_bits: 1,
                    flow_control: pipit_core::SerialFlowControl::None,
                }),
                appearance: Default::default(),
                notes: None,
            },
            HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "switch-telnet".to_string(),
                group_id: None,
                tags: vec![],
                protocol: ProtocolConfig::Telnet(TelnetConfig {
                    hostname: "10.0.0.254".to_string(),
                    port: 23,
                    terminal_type: "xterm-256color".to_string(),
                }),
                appearance: Default::default(),
                notes: None,
            },
        ];

        assert_eq!(rank_hosts("", &hosts).len(), 5);
        assert_eq!(
            rank_hosts("ssh", &hosts).first().map(|h| h.name.as_str()),
            Some("linux-box")
        );
        assert_eq!(
            rank_hosts("rdp", &hosts).first().map(|h| h.name.as_str()),
            Some("win-desktop")
        );
        assert_eq!(
            rank_hosts("192.168.123.3", &hosts)
                .first()
                .map(|h| h.name.as_str()),
            Some("win-desktop")
        );
        assert_eq!(
            rank_hosts("vnc", &hosts).first().map(|h| h.name.as_str()),
            Some("mac-vnc")
        );
    }
}
