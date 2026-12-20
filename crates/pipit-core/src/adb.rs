use std::net::Ipv6Addr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdbTarget {
    Usb { serial: String },
    Wireless { hostname: String, port: u16 },
}

impl AdbTarget {
    pub fn usb(serial: &str) -> Option<Self> {
        let serial = serial.trim();
        valid_adb_serial(serial).then(|| Self::Usb {
            serial: serial.to_owned(),
        })
    }

    pub fn wireless(hostname: &str, port: u16) -> Option<Self> {
        let hostname = hostname.trim();
        let hostname = hostname
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(hostname);
        let valid_host = if hostname.contains(':') {
            hostname.parse::<Ipv6Addr>().is_ok()
        } else {
            !hostname.is_empty()
                && hostname.len() <= 254
                && hostname
                    .strip_suffix('.')
                    .unwrap_or(hostname)
                    .split('.')
                    .all(|label| {
                        !label.is_empty()
                            && !label.starts_with('-')
                            && !label.ends_with('-')
                            && label.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
                            })
                    })
        };
        (valid_host && port != 0).then(|| Self::Wireless {
            hostname: hostname.to_ascii_lowercase(),
            port,
        })
    }

    pub fn parse_wireless(address: &str) -> Option<Self> {
        let address = address.trim();
        let (hostname, port) = if let Some(bracketed) = address.strip_prefix('[') {
            let (hostname, suffix) = bracketed.split_once(']')?;
            (hostname, suffix.strip_prefix(':')?)
        } else {
            let (hostname, port) = address.split_once(':')?;
            if hostname.contains(':') || port.contains(':') {
                return None;
            }
            (hostname, port)
        };
        Self::wireless(hostname, port.parse().ok()?)
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Self::Usb { serial } => valid_adb_serial(serial),
            Self::Wireless { hostname, port } => Self::wireless(hostname, *port).is_some(),
        }
    }

    pub fn address(&self) -> String {
        match self {
            Self::Usb { serial } => serial.clone(),
            Self::Wireless { hostname, port } => crate::connection_address("", hostname, *port),
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match self {
            Self::Usb { .. } => "USB",
            Self::Wireless { .. } => "Wi-Fi",
        }
    }

    pub fn identity(&self) -> String {
        format!("{}:{}", self.mode_label(), self.address())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbConfig {
    pub target: AdbTarget,
}

impl AdbConfig {
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        let (scheme, endpoint) = input.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("adb") {
            return None;
        }
        let endpoint = endpoint.trim();
        let target = if let Some(serial) = endpoint.strip_prefix("usb:") {
            AdbTarget::usb(serial)?
        } else {
            AdbTarget::parse_wireless(endpoint.strip_prefix("tcp:")?)?
        };
        Some(Self { target })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdbSettings {
    pub program: Option<PathBuf>,
}

pub fn valid_adb_serial(serial: &str) -> bool {
    !serial.is_empty()
        && serial.len() <= 200
        && !serial.starts_with('-')
        && serial
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:%-[]".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_targets_reject_ambiguous_and_invalid_input() {
        assert_eq!(
            AdbConfig::parse("adb usb:R58M1234")
                .unwrap()
                .target
                .address(),
            "R58M1234"
        );
        assert_eq!(
            AdbConfig::parse("adb tcp:[2001:db8::7]:37123")
                .unwrap()
                .target
                .address(),
            "[2001:db8::7]:37123"
        );
        for invalid in [
            "R58M1234",
            "adb usb:",
            "adb usb:-s",
            "adb usb:a b",
            "adb tcp:host",
            "adb tcp:host:0",
            "adb tcp:host:65536",
            "adb tcp:user@host:22",
            "adb tcp:2001:db8::7:22",
        ] {
            assert!(AdbConfig::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn protocol_and_settings_round_trip_without_pairing_material() {
        let protocol =
            crate::ProtocolConfig::Adb(AdbConfig::parse("adb tcp:PHONE.local:37123").unwrap());
        let encoded = serde_json::to_string(&protocol).unwrap();
        assert_eq!(
            serde_json::from_str::<crate::ProtocolConfig>(&encoded).unwrap(),
            protocol
        );
        assert_eq!(protocol.protocol_label(), "ADB");
        assert!(!protocol.is_desktop());
        let settings: crate::AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.adb, AdbSettings::default());
        assert!(!encoded.contains("pair"));
    }

    #[test]
    fn portable_adb_profiles_require_local_authorization_and_exact_identity() {
        let profile = crate::HostProfile {
            meta: crate::VaultRecordMeta::new(uuid::Uuid::nil()),
            name: "Phone".into(),
            group_id: None,
            tags: vec!["android".into()],
            notes: Some("test phone".into()),
            appearance: Default::default(),
            protocol: crate::ProtocolConfig::Adb(AdbConfig::parse("adb usb:first").unwrap()),
        };
        let mut another = profile.clone();
        another.protocol = crate::ProtocolConfig::Adb(AdbConfig::parse("adb usb:second").unwrap());
        assert!(!crate::import_hosts_match(&profile, &another));
        assert!(crate::import_hosts_match(&profile, &profile));
        let bundle = crate::PortableBundle::new(Vec::new(), vec![profile.clone()], Vec::new());
        let encoded = serde_json::to_vec(&bundle).unwrap();
        let decoded = crate::PortableBundle::decode(&encoded).unwrap();
        assert!(decoded.hosts[0].authentication_required);
        assert_eq!(decoded.hosts[0].profile, profile);
        assert_ne!(profile.connection_identity(), another.connection_identity());
        let mut invalid = serde_json::to_value(bundle).unwrap();
        invalid["hosts"][0]["profile"]["protocol"]["Adb"]["target"]["Usb"]["serial"] =
            serde_json::json!("-s");
        assert!(crate::PortableBundle::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
    }
}
