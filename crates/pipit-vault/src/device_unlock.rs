//! Silent, device-bound Vault unlock key storage for the "workspace lock off"
//! mode. The token is protected by the OS credential store (macOS Keychain /
//! Windows Credential Manager) and never participates in Vault cloud sync.

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{VaultError, VaultResult};

/// Platform security boundary for the silent auto-unlock token.
pub trait DeviceUnlockStore: Send + Sync {
    fn save(&self, vault_id: Uuid, token: &[u8]) -> VaultResult<()>;
    fn load(&self, vault_id: Uuid) -> VaultResult<Option<Zeroizing<Vec<u8>>>>;
    fn revoke(&self, vault_id: Uuid) -> VaultResult<()>;
}

#[derive(Default)]
pub struct SystemDeviceUnlockStore;

const SERVICE: &str = "com.pipit.term.workspace-auto-unlock.v1";

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn entry(vault_id: Uuid) -> VaultResult<keyring::Entry> {
    keyring::Entry::new(SERVICE, &vault_id.to_string())
        .map_err(|error| VaultError::Storage(format!("device auto-unlock storage: {error}")))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn entry(_vault_id: Uuid) -> VaultResult<keyring::Entry> {
    Err(VaultError::Storage(
        "device auto-unlock is not available on this platform".into(),
    ))
}

fn hex_encode(bytes: &[u8]) -> Zeroizing<String> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = Zeroizing::new(String::with_capacity(bytes.len() * 2));
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let mut out = Zeroizing::new(Vec::with_capacity(text.len() / 2));
    for pair in text.as_bytes().chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

impl DeviceUnlockStore for SystemDeviceUnlockStore {
    fn save(&self, vault_id: Uuid, token: &[u8]) -> VaultResult<()> {
        let encoded = hex_encode(token);
        entry(vault_id)?
            .set_password(encoded.as_str())
            .map_err(|error| VaultError::Storage(format!("device auto-unlock save: {error}")))
    }

    fn load(&self, vault_id: Uuid) -> VaultResult<Option<Zeroizing<Vec<u8>>>> {
        match entry(vault_id)?.get_password() {
            Ok(text) => {
                let text = Zeroizing::new(text);
                let bytes = hex_decode(text.as_str()).ok_or_else(|| {
                    VaultError::Storage("device auto-unlock token is malformed".into())
                })?;
                Ok(Some(bytes))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(VaultError::Storage(format!(
                "device auto-unlock load: {error}"
            ))),
        }
    }

    fn revoke(&self, vault_id: Uuid) -> VaultResult<()> {
        match entry(vault_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(VaultError::Storage(format!(
                "device auto-unlock revoke: {error}"
            ))),
        }
    }
}
