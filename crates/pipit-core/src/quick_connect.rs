use std::net::Ipv6Addr;

use uuid::Uuid;

use crate::{
    MoshConfig, ProtocolConfig, RdpConfig, SessionId, SshHostConfig, TelnetConfig, VncConfig,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickConnectTarget {
    Session(SessionId),
    SavedHost(Uuid),
    Snippet(Uuid),
    TemporarySsh(AdhocSshTarget),
    TemporaryAdb(crate::AdbConfig),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdhocSshTarget {
    pub username: String,
    pub hostname: String,
    pub port: u16,
}

impl AdhocSshTarget {
    pub fn to_ssh_config(&self) -> SshHostConfig {
        SshHostConfig::new(self.hostname.clone(), self.port, self.username.clone())
    }

    pub fn display_label(&self) -> String {
        connection_address(&self.username, &self.hostname, self.port)
    }
}

pub fn connection_address(username: &str, hostname: &str, port: u16) -> String {
    let address = if hostname.contains(':') && !hostname.starts_with('[') {
        format!("[{hostname}]:{port}")
    } else {
        format!("{hostname}:{port}")
    };
    if username.is_empty() {
        address
    } else {
        format!("{username}@{address}")
    }
}

/// Parse an explicit connection target entered in the Hosts Hub search field.
pub fn parse_quick_connect(input: &str, default_username: &str) -> Option<ProtocolConfig> {
    let input = input.trim();
    if input
        .split_once(' ')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("adb"))
    {
        return crate::AdbConfig::parse(input).map(ProtocolConfig::Adb);
    }
    let (scheme, endpoint) = input
        .split_once("://")
        .or_else(|| input.split_once(' '))
        .unwrap_or(("", input));
    let endpoint = endpoint.trim();
    let scheme = scheme.to_ascii_lowercase();
    let port = match scheme.as_str() {
        "" | "ssh" | "mosh" => 22,
        "rdp" => 3389,
        "vnc" => 5900,
        "telnet" => 23,
        _ => return None,
    };
    let needs_user = matches!(scheme.as_str(), "" | "ssh" | "mosh");
    let mut target = parse_temporary_ssh(
        endpoint,
        !scheme.is_empty(),
        if needs_user { default_username } else { "_" },
    )?;
    let host_port = endpoint.rsplit_once('@').map_or(endpoint, |(_, host)| host);
    let port_suffix = if host_port.starts_with('[') {
        host_port.split_once(']')?.1
    } else {
        host_port
    };
    if !port_suffix.contains(':') {
        target.port = port;
    }
    if !needs_user && !endpoint.contains('@') {
        target.username.clear();
    }
    let protocol = match scheme.as_str() {
        "mosh" => ProtocolConfig::Mosh(MoshConfig {
            ssh: target.to_ssh_config(),
            server_binary: "mosh-server".into(),
            prediction_policy: Default::default(),
            enable_auxiliary_ssh: false,
        }),
        "rdp" => ProtocolConfig::Rdp(RdpConfig {
            hostname: target.hostname,
            port: target.port,
            username: target.username,
            domain: None,
            password: None,
            enable_nla: true,
            scaling_mode: Default::default(),
            via_ssh_jump: None,
            clipboard_mode: None,
            clipboard_file_transfer: None,
            map_cmd_clipboard_shortcuts: None,
        }),
        "vnc" => ProtocolConfig::Vnc(VncConfig {
            hostname: target.hostname,
            port: target.port,
            password: None,
            scaling_mode: Default::default(),
            via_ssh_jump: None,
        }),
        "telnet" => ProtocolConfig::Telnet(TelnetConfig::new(target.hostname, target.port)),
        _ => ProtocolConfig::Ssh(target.to_ssh_config()),
    };
    Some(protocol)
}

/// A search can only yield a temporary target when the input explicitly identifies SSH.
pub fn parse_temporary_ssh(
    input: &str,
    temporary_mode: bool,
    default_username: &str,
) -> Option<AdhocSshTarget> {
    let input = input.trim();
    let prefixed = input
        .strip_prefix("ssh://")
        .or_else(|| input.strip_prefix("ssh "));
    let target = prefixed.unwrap_or(input).trim();
    if !temporary_mode && prefixed.is_none() && !target.contains(['@', ':']) {
        return None;
    }

    let (username, host_port) = target
        .split_once('@')
        .unwrap_or((default_username.trim(), target));
    if !valid_component(username) || host_port.is_empty() {
        return None;
    }

    let (hostname, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']')?;
        host.parse::<Ipv6Addr>().ok()?;
        let port = if suffix.is_empty() {
            22
        } else {
            suffix.strip_prefix(':')?.parse().ok()?
        };
        (host, port)
    } else {
        let (host, port) = match host_port.split_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (host_port, 22),
        };
        if host.len() > 254
            || !host
                .strip_suffix('.')
                .unwrap_or(host)
                .split('.')
                .all(valid_component)
        {
            return None;
        }
        (host, port)
    };
    (port != 0).then(|| AdhocSshTarget {
        username: username.to_owned(),
        hostname: hostname.to_owned(),
        port,
    })
}

fn valid_component(component: &str) -> bool {
    !component.is_empty()
        && !component.starts_with('-')
        && component
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Case-insensitive fuzzy subsequence scoring with bonuses for adjacent matches and boundaries.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let query: Vec<char> = query.trim().to_lowercase().chars().collect();
    if query.is_empty() {
        return Some(0);
    }
    let candidate: Vec<char> = candidate.to_lowercase().chars().collect();
    let mut matched = 0;
    let mut score = 0;
    let mut consecutive = 0;
    for (index, &ch) in candidate.iter().enumerate() {
        if matched < query.len() && ch == query[matched] {
            score += 10 + consecutive * 5;
            if index == 0
                || matches!(
                    candidate[index - 1],
                    '-' | '_' | '.' | ' ' | '/' | '@' | ':'
                )
            {
                score += 12;
            }
            consecutive += 1;
            matched += 1;
        } else {
            consecutive = 0;
        }
    }
    (matched == query.len()).then_some(score - (candidate.len() as i32 / 4))
}

#[cfg(test)]
mod tests {
    #[test]
    fn omnibox_requires_connection_intent_and_applies_protocol_ports() {
        assert!(parse_quick_connect("prod", "ops").is_none());
        assert!(parse_quick_connect("depends on docs", "ops").is_none());
        assert!(
            matches!(parse_quick_connect("root@10.0.0.5:2222", ""), Some(ProtocolConfig::Ssh(config)) if config.username == "root" && config.port == 2222)
        );
        assert!(
            matches!(parse_quick_connect("rdp://192.168.123.3", ""), Some(ProtocolConfig::Rdp(config)) if config.port == 3389)
        );
        assert!(
            matches!(parse_quick_connect("vnc://[::1]:5901", ""), Some(ProtocolConfig::Vnc(config)) if config.hostname == "::1" && config.port == 5901)
        );
        assert!(
            matches!(parse_quick_connect("mosh ops@node", ""), Some(ProtocolConfig::Mosh(config)) if config.ssh.port == 22)
        );
    }

    use super::*;

    #[test]
    fn ordinary_queries_never_become_targets_and_temporary_mode_needs_a_username() {
        for query in ["unknown", "host.example", "group/names", "prod node"] {
            assert_eq!(parse_temporary_ssh(query, false, "ops"), None);
        }
        assert_eq!(parse_temporary_ssh("bastion", true, ""), None);
        assert_eq!(
            parse_temporary_ssh("bastion", true, "ops")
                .unwrap()
                .display_label(),
            "ops@bastion:22"
        );
    }

    #[test]
    fn explicit_ssh_syntax_validates_ports_and_delimits_ipv6() {
        let target = parse_temporary_ssh("ssh://admin@[2001:db8::7]:2222", false, "ops").unwrap();
        assert_eq!(target.hostname, "2001:db8::7");
        assert_eq!(target.display_label(), "admin@[2001:db8::7]:2222");
        assert_eq!(
            parse_temporary_ssh("ssh ops@bastion", false, "")
                .unwrap()
                .port,
            22
        );
        for query in [
            "ops@node:0",
            "ops@node:65536",
            "ops@[not-ip]",
            "ops@[::1]junk",
            "ssh -V",
            "ssh://ops@node/path",
            "ops@someone@node",
        ] {
            assert_eq!(parse_temporary_ssh(query, false, "ops"), None, "{query}");
        }
    }
}
