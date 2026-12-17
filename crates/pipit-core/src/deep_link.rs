use crate::{AdhocSshTarget, parse_temporary_ssh};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkProtocol {
    Ssh,
    Telnet,
}

impl LinkProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ssh => "SSH",
            Self::Telnet => "Telnet",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalConnection {
    pub protocol: LinkProtocol,
    pub target: AdhocSshTarget,
}

/// Only the authority is consumed. Paths, query strings, and fragments never
/// form part of session options, credentials, or a remote command.
pub fn parse_external_connection(url: &str, default_user: &str) -> Option<ExternalConnection> {
    if url.len() > 4096 || url.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let (protocol, rest) = match scheme.to_ascii_lowercase().as_str() {
        "ssh" => (LinkProtocol::Ssh, rest),
        "telnet" => (LinkProtocol::Telnet, rest),
        "pipit" => {
            let (protocol, rest) = rest.split_once('/')?;
            match protocol.to_ascii_lowercase().as_str() {
                "ssh" => (LinkProtocol::Ssh, rest),
                "telnet" => (LinkProtocol::Telnet, rest),
                _ => return None,
            }
        }
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.trim() != authority || authority.contains(['%', '\\']) {
        return None;
    }
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let explicit_port = if host.starts_with('[') {
        host.split_once(']')?.1.starts_with(':')
    } else {
        host.contains(':')
    };
    let mut target = parse_temporary_ssh(
        authority,
        true,
        if protocol == LinkProtocol::Ssh {
            default_user
        } else {
            "_"
        },
    )?;
    if protocol == LinkProtocol::Telnet {
        if !explicit_port {
            target.port = 23;
        }
        if !authority.contains('@') {
            target.username.clear();
        }
    }
    Some(ExternalConnection { protocol, target })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_links_accept_only_an_authority_and_ignore_untrusted_options() {
        let link = parse_external_connection(
            "ssh://ops@[2001:db8::7]:2222/remote-command?host=other&command=ignored#fragment",
            "",
        )
        .unwrap();
        assert_eq!(link.target.display_label(), "ops@[2001:db8::7]:2222");
        let link = parse_external_connection("pipit://telnet/server", "local").unwrap();
        assert_eq!(link.protocol, LinkProtocol::Telnet);
        assert_eq!(link.target.display_label(), "server:23");
        let link = parse_external_connection("ssh://node", "local").unwrap();
        assert_eq!(link.target.display_label(), "local@node:22");
        for invalid in [
            "file://node",
            "pipit://rdp/node",
            "ssh://user:secret@node",
            "ssh://-oProxy@node",
            "ssh://ops%40else@node",
            "ssh://ops@node%0a",
            "ssh://ops@node:0",
            "ssh://ops@node:65536",
            "ssh://ops@node:22\\else",
            "ssh:// ops@node",
            "ssh://ops@@node",
            "ssh://[fe80::1%en0]",
            "ssh://ops@node\r\n",
        ] {
            assert!(
                parse_external_connection(invalid, "local").is_none(),
                "{invalid}"
            );
        }
    }
}
