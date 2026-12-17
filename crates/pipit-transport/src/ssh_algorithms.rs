use std::borrow::Cow;

use pipit_core::{CoreError, CoreResult, SshAlgorithms};
use russh::{Preferred, cipher, kex, mac};

pub fn preferred_ssh_algorithms(algorithms: &SshAlgorithms, legacy: bool) -> CoreResult<Preferred> {
    let mut preferred = Preferred::default();
    if legacy {
        preferred.kex.to_mut().push(kex::DH_G14_SHA1);
        preferred
            .cipher
            .to_mut()
            .extend([cipher::AES_128_CBC, cipher::AES_256_CBC]);
    }
    if let Some(mut methods) = parse_list(&algorithms.kex, "Kex", |name| {
        kex::Name::try_from(name).ok()
    })? {
        methods.extend([
            kex::EXTENSION_SUPPORT_AS_CLIENT,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
        ]);
        preferred.kex = Cow::Owned(methods);
    }
    if let Some(methods) = parse_list(&algorithms.cipher, "Cipher", |name| {
        cipher::Name::try_from(name).ok()
    })? {
        preferred.cipher = Cow::Owned(methods);
    }
    if let Some(methods) = parse_list(&algorithms.mac, "MAC", |name| {
        mac::Name::try_from(name).ok()
    })? {
        preferred.mac = Cow::Owned(methods);
    }
    if let Some(methods) = parse_list(&algorithms.host_key, "HostKey", |name| {
        Preferred::DEFAULT
            .key
            .iter()
            .find(|key| key.as_str() == name)
            .cloned()
    })? {
        preferred.key = Cow::Owned(methods);
    }
    Ok(preferred)
}

fn parse_list<T>(
    names: &[String],
    category: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> CoreResult<Option<Vec<T>>> {
    if names.is_empty() {
        return Ok(None);
    }
    let methods = names
        .iter()
        .map(|name| {
            let name = name.trim();
            if name == "none" || name.starts_with("ext-info-") || name.starts_with("kex-strict-") {
                return Err(CoreError::Transport(format!(
                    "Unsupported {category} override: {name}"
                )));
            }
            parse(name).ok_or_else(|| {
                CoreError::Transport(format!("Unsupported {category} override: {name}"))
            })
        })
        .collect::<CoreResult<Vec<_>>>()?;
    Ok(Some(methods))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_overrides_select_only_supported_methods_for_this_connection() {
        let algorithms = SshAlgorithms {
            kex: vec!["diffie-hellman-group14-sha1".into()],
            cipher: vec!["aes128-cbc".into()],
            mac: vec!["hmac-sha1".into()],
            host_key: vec!["ssh-rsa".into()],
        };
        let preferred = preferred_ssh_algorithms(&algorithms, false).unwrap();
        assert_eq!(preferred.kex[0], kex::DH_G14_SHA1);
        assert_eq!(preferred.cipher.as_ref(), [cipher::AES_128_CBC]);
        assert_eq!(preferred.mac.as_ref(), [mac::HMAC_SHA1]);
        assert_eq!(preferred.key[0].as_str(), "ssh-rsa");
        assert!(!Preferred::default().kex.contains(&kex::DH_G14_SHA1));
        let algorithms = SshAlgorithms {
            cipher: vec!["none".into()],
            ..SshAlgorithms::default()
        };
        assert!(preferred_ssh_algorithms(&algorithms, false).is_err());
    }
}
