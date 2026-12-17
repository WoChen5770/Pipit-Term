//! Optional OS-presence protection for a master-password-derived unlock token.
//! This never stores the master password and is excluded from Vault sync.

#[cfg(target_os = "windows")]
use std::path::PathBuf;

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{VaultError, VaultResult};

/// Platform security boundary. A load must require fresh OS user verification.
pub trait BiometricStore: Send + Sync {
    fn save(&self, vault_id: Uuid, token: &[u8]) -> VaultResult<()>;
    fn load(&self, vault_id: Uuid) -> VaultResult<Zeroizing<Vec<u8>>>;
    fn revoke(&self, vault_id: Uuid) -> VaultResult<()>;
}

pub fn biometric_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Touch ID"
    } else {
        "Windows Hello"
    }
}

pub fn biometric_platform_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

#[derive(Default)]
pub(crate) struct SystemBiometricStore;

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::access_control::{ProtectionMode, SecAccessControl};
    use security_framework::passwords::{
        AccessControlOptions, PasswordOptions, delete_generic_password_options, generic_password,
        set_generic_password_options,
    };

    use super::*;

    const SERVICE: &str = "com.pipit.tty.biometric-unlock.v1";

    fn options(vault_id: Uuid) -> PasswordOptions {
        let mut options = PasswordOptions::new_generic_password(SERVICE, &vault_id.to_string());
        options.use_protected_keychain();
        options.set_access_synchronized(Some(false));
        options
    }

    fn failed() -> VaultError {
        VaultError::BiometricUnavailable
    }

    impl BiometricStore for SystemBiometricStore {
        fn save(&self, vault_id: Uuid, token: &[u8]) -> VaultResult<()> {
            self.revoke(vault_id)?;
            let access = SecAccessControl::create_with_protection(
                Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
                AccessControlOptions::BIOMETRY_CURRENT_SET.bits(),
            )
            .map_err(|_| failed())?;
            let mut query = options(vault_id);
            query.set_access_control(access);
            query.set_label("Pipit Term — Touch ID unlock");
            set_generic_password_options(token, query).map_err(|_| failed())?;
            // Enrollment is only successful if this hardware can enforce the ACL.
            let verified = self.load(vault_id)?;
            if verified.as_slice() != token {
                return Err(failed());
            }
            Ok(())
        }

        fn load(&self, vault_id: Uuid) -> VaultResult<Zeroizing<Vec<u8>>> {
            generic_password(options(vault_id))
                .map(Zeroizing::new)
                .map_err(|_| failed())
        }

        fn revoke(&self, vault_id: Uuid) -> VaultResult<()> {
            match delete_generic_password_options(options(vault_id)) {
                Ok(()) => Ok(()),
                Err(error) if error.code() == -25300 => Ok(()), // errSecItemNotFound
                Err(_) => Err(failed()),
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use sha2::{Digest, Sha256};
    use windows::Security::Credentials::{
        KeyCredential, KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus,
    };
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::HSTRING;

    use super::*;
    use crate::VaultCrypto;

    struct Apartment;
    impl Apartment {
        fn new() -> VaultResult<Self> {
            unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                .map_err(|_| VaultError::BiometricUnavailable)?;
            Ok(Self)
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() };
        }
    }

    fn credential_name(vault_id: Uuid) -> HSTRING {
        HSTRING::from(format!("PipitTTY.biometric.v1.{vault_id}"))
    }

    fn path(vault_id: Uuid) -> VaultResult<PathBuf> {
        let root = dirs::data_local_dir().ok_or(VaultError::BiometricUnavailable)?;
        Ok(root
            .join("PipitTTY")
            .join("biometric")
            .join(format!("{vault_id}.sealed")))
    }

    fn seal_key(credential: &KeyCredential, vault_id: Uuid) -> VaultResult<Zeroizing<[u8; 32]>> {
        let challenge = CryptographicBuffer::CreateFromByteArray(
            format!("PipitTTY unlock token v1 {vault_id}").as_bytes(),
        )
        .map_err(|_| VaultError::BiometricUnavailable)?;
        // Windows Hello keeps the signing key in the OS provider. Signing itself
        // requests presence; a separate UI-only verification cannot bypass it.
        let signed = credential
            .RequestSignAsync(&challenge)
            .and_then(|op| op.join())
            .map_err(|_| VaultError::BiometricUnavailable)?;
        if signed
            .Status()
            .map_err(|_| VaultError::BiometricUnavailable)?
            != KeyCredentialStatus::Success
        {
            return Err(VaultError::BiometricUnavailable);
        }
        let signature = signed
            .Result()
            .map_err(|_| VaultError::BiometricUnavailable)?;
        let mut bytes = windows::core::Array::<u8>::new();
        CryptographicBuffer::CopyToByteArray(&signature, &mut bytes)
            .map_err(|_| VaultError::BiometricUnavailable)?;
        let key = Sha256::digest(bytes.as_slice()).into();
        bytes.fill(0);
        Ok(Zeroizing::new(key))
    }

    impl BiometricStore for SystemBiometricStore {
        fn save(&self, vault_id: Uuid, token: &[u8]) -> VaultResult<()> {
            let _apartment = Apartment::new()?;
            if !KeyCredentialManager::IsSupportedAsync()
                .and_then(|op| op.join())
                .unwrap_or(false)
            {
                return Err(VaultError::BiometricUnavailable);
            }
            let result = KeyCredentialManager::RequestCreateAsync(
                &credential_name(vault_id),
                KeyCredentialCreationOption::ReplaceExisting,
            )
            .and_then(|op| op.join())
            .map_err(|_| VaultError::BiometricUnavailable)?;
            if result
                .Status()
                .map_err(|_| VaultError::BiometricUnavailable)?
                != KeyCredentialStatus::Success
            {
                return Err(VaultError::BiometricUnavailable);
            }
            let credential = result
                .Credential()
                .map_err(|_| VaultError::BiometricUnavailable)?;
            let key = seal_key(&credential, vault_id)?;
            // Refuse a provider with randomized signatures instead of saving an
            // unrecoverable token or weakening the OS verification boundary.
            if key != seal_key(&credential, vault_id)? {
                return Err(VaultError::BiometricUnavailable);
            }
            let ciphertext = VaultCrypto::encrypt_local_secret(&key, &vault_id.to_string(), token)?;
            let path = path(vault_id)?;
            std::fs::create_dir_all(path.parent().ok_or(VaultError::BiometricUnavailable)?)
                .map_err(|_| VaultError::BiometricUnavailable)?;
            let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
            let result = (|| {
                std::fs::write(&temporary, ciphertext)?;
                if path.exists() {
                    std::fs::remove_file(&path)?;
                }
                std::fs::rename(&temporary, &path)
            })();
            let _ = std::fs::remove_file(temporary);
            result.map_err(|_| VaultError::BiometricUnavailable)
        }

        fn load(&self, vault_id: Uuid) -> VaultResult<Zeroizing<Vec<u8>>> {
            let _apartment = Apartment::new()?;
            let result = KeyCredentialManager::OpenAsync(&credential_name(vault_id))
                .and_then(|op| op.join())
                .map_err(|_| VaultError::BiometricUnavailable)?;
            if result
                .Status()
                .map_err(|_| VaultError::BiometricUnavailable)?
                != KeyCredentialStatus::Success
            {
                return Err(VaultError::BiometricUnavailable);
            }
            let credential = result
                .Credential()
                .map_err(|_| VaultError::BiometricUnavailable)?;
            let key = seal_key(&credential, vault_id)?;
            let ciphertext =
                std::fs::read(path(vault_id)?).map_err(|_| VaultError::BiometricUnavailable)?;
            VaultCrypto::decrypt_local_secret(&key, &vault_id.to_string(), &ciphertext)
        }

        fn revoke(&self, vault_id: Uuid) -> VaultResult<()> {
            if let Ok(path) = path(vault_id) {
                let _ = std::fs::remove_file(path);
            }
            let _apartment = Apartment::new()?;
            KeyCredentialManager::DeleteAsync(&credential_name(vault_id))
                .and_then(|op| op.join())
                .map_err(|_| VaultError::BiometricUnavailable)
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl BiometricStore for SystemBiometricStore {
    fn save(&self, _: Uuid, _: &[u8]) -> VaultResult<()> {
        Err(VaultError::BiometricUnavailable)
    }
    fn load(&self, _: Uuid) -> VaultResult<Zeroizing<Vec<u8>>> {
        Err(VaultError::BiometricUnavailable)
    }
    fn revoke(&self, _: Uuid) -> VaultResult<()> {
        Ok(())
    }
}
