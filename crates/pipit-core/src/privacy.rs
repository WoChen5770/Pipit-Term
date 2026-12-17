use std::net::{Ipv4Addr, Ipv6Addr};

const MASK: &str = "•••";

/// Redacts a hostname or IP address for display, preserving its general shape.
pub fn privacy_mask_host(host: &str) -> String {
    if host.is_empty() {
        return String::new();
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        let [first, second, _, last] = ip.octets();
        return format!("{first}.{second}.{MASK}.{last}");
    }
    let ipv6 = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let ip = ipv6.split_once('%').map_or(ipv6, |(ip, _)| ip);
    if let Ok(ip) = ip.parse::<Ipv6Addr>() {
        let [first, second, _, _, _, _, _, last] = ip.segments();
        let masked = format!("{first:x}:{second:x}:{MASK}:{last:x}");
        return if host.starts_with('[') {
            format!("[{masked}]")
        } else {
            masked
        };
    }
    // Hide internal DNS labels, preserving only a short prefix and the final suffix.
    let name = host.trim_end_matches('.');
    let mut labels = name.split('.');
    let first = labels.next().unwrap_or_default();
    let prefix: String = first
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .take(first.chars().count().saturating_sub(1).min(2))
        .collect();
    match labels
        .next_back()
        .filter(|suffix| !suffix.is_empty() && suffix.chars().all(|ch| ch.is_alphabetic()))
    {
        Some(suffix) => format!("{prefix}{MASK}.{suffix}"),
        None => format!("{prefix}{MASK}"),
    }
}

pub fn privacy_mask_username(username: &str) -> String {
    let mut chars = username.chars();
    match chars.next() {
        Some(first) if chars.next().is_some() => format!("{first}{MASK}"),
        Some(_) => MASK.to_owned(),
        None => String::new(),
    }
}

/// Formats a redacted endpoint using the same shape as `connection_address`.
pub fn privacy_mask_connection_address(username: &str, hostname: &str, port: u16) -> String {
    crate::connection_address(
        &privacy_mask_username(username),
        &privacy_mask_host(hostname),
        port,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_addresses_and_internal_dns_labels() {
        assert_eq!(privacy_mask_host("192.168.115.178"), "192.168.•••.178");
        assert_eq!(privacy_mask_host("[fe80::baad:1%en0]"), "[fe80:0:•••:1]");
        assert_eq!(privacy_mask_host("example.com"), "ex•••.com");
        assert_eq!(privacy_mask_host("node.private.example.com."), "no•••.com");
        assert_eq!(privacy_mask_host("主机"), "主•••");
        assert_eq!(privacy_mask_host(""), "");
    }

    #[test]
    fn masks_usernames_and_preserves_endpoint_ports() {
        assert_eq!(privacy_mask_username("root"), "r•••");
        assert_eq!(privacy_mask_username("甲"), "•••");
        assert_eq!(privacy_mask_username(""), "");
        assert_eq!(
            privacy_mask_connection_address("root", "2001:db8::a", 2222),
            "r•••@[2001:db8:•••:a]:2222"
        );
    }
}
