use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use pipit_core::VaultRecordKind;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::{VaultError, VaultResult};

pub const VAULT_HEADER_VERSION: u32 = 1;
pub const NONCE_LEN: usize = 12;
pub const KEY_LEN: usize = 32;
pub const SALT_LEN: usize = 32;

/// Stored Argon2id parameters allowing future cost upgrades without breaking existing vaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self {
            m_cost_kib: 64 * 1024, // 64 MiB
            t_cost: 3,
            p_cost: 1,
        }
    }
}

impl KdfParams {
    /// Lightweight Argon2id parameters strictly for fast unit tests.
    pub const fn fast_for_test() -> Self {
        Self {
            m_cost_kib: 1024, // 1 MiB
            t_cost: 1,
            p_cost: 1,
        }
    }
}

/// Plaintext versioned envelope header persisted in SQLite.
/// Contains zero secrets: only KDF parameters, random salt, and AEAD-wrapped DEK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultHeader {
    pub version: u32,
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub kdf: KdfParams,
    pub salt: [u8; SALT_LEN],
    pub dek_nonce: [u8; NONCE_LEN],
    pub wrapped_dek: Vec<u8>,
}

/// Envelope Encryption primitives (`Argon2id` KEK + random 256-bit DEK + `AES-256-GCM`).
pub struct VaultCrypto;

impl VaultCrypto {
    pub fn random_bytes<const N: usize>() -> [u8; N] {
        let mut buf = [0_u8; N];
        rand::rngs::OsRng.fill_bytes(&mut buf);
        buf
    }

    pub fn generate_dek() -> Zeroizing<[u8; KEY_LEN]> {
        Zeroizing::new(Self::random_bytes::<KEY_LEN>())
    }

    /// Derive a 256-bit Key Encryption Key (KEK) from the user's Master Password via Argon2id.
    pub fn derive_kek(
        master_password: &str,
        salt: &[u8; SALT_LEN],
        kdf: KdfParams,
    ) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
        const MIN_M_COST_KIB: u32 = 8;
        const MAX_M_COST_KIB: u32 = 1024 * 1024; // 1 GiB upper bound against untrusted header DoS
        const MAX_T_COST: u32 = 32;
        const MAX_P_COST: u32 = 16;
        if !(MIN_M_COST_KIB..=MAX_M_COST_KIB).contains(&kdf.m_cost_kib)
            || !(1..=MAX_T_COST).contains(&kdf.t_cost)
            || !(1..=MAX_P_COST).contains(&kdf.p_cost)
        {
            return Err(VaultError::Crypto(
                "Argon2id parameters out of safe bounds".to_string(),
            ));
        }
        let params = Params::new(kdf.m_cost_kib, kdf.t_cost, kdf.p_cost, Some(KEY_LEN))
            .map_err(|e| VaultError::Crypto(format!("invalid Argon2id params: {e}")))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut kek = Zeroizing::new([0_u8; KEY_LEN]);
        argon2
            .hash_password_into(master_password.as_bytes(), salt, kek.as_mut())
            .map_err(|e| VaultError::Crypto(format!("Argon2id derivation failed: {e}")))?;
        Ok(kek)
    }

    /// Wrap the DEK with KEK using AES-256-GCM bound to `(version, vault_id)` AAD.
    pub fn wrap_dek(
        kek: &[u8; KEY_LEN],
        dek: &[u8; KEY_LEN],
        vault_id: Uuid,
        version: u32,
    ) -> VaultResult<([u8; NONCE_LEN], Vec<u8>)> {
        let cipher = Aes256Gcm::new_from_slice(kek)
            .map_err(|e| VaultError::Crypto(format!("AES-256-GCM init: {e}")))?;
        let nonce_bytes = Self::random_bytes::<NONCE_LEN>();
        let nonce = Nonce::from_slice(&nonce_bytes);
        let aad = header_aad(vault_id, version);
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: dek.as_slice(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|e| VaultError::Crypto(format!("DEK wrap failed: {e}")))?;
        Ok((nonce_bytes, ciphertext))
    }

    /// Unwrap the DEK with KEK; any tag mismatch returns `VaultError::InvalidPassword`.
    pub fn unwrap_dek(
        kek: &[u8; KEY_LEN],
        nonce_bytes: &[u8; NONCE_LEN],
        wrapped_dek: &[u8],
        vault_id: Uuid,
        version: u32,
    ) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
        let cipher = Aes256Gcm::new_from_slice(kek)
            .map_err(|e| VaultError::Crypto(format!("AES-256-GCM init: {e}")))?;
        let nonce = Nonce::from_slice(nonce_bytes);
        let aad = header_aad(vault_id, version);
        let plain = Zeroizing::new(
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: wrapped_dek,
                        aad: aad.as_bytes(),
                    },
                )
                .map_err(|_| VaultError::InvalidPassword)?,
        );
        if plain.len() != KEY_LEN {
            return Err(VaultError::InvalidPassword);
        }
        let mut dek = Zeroizing::new([0_u8; KEY_LEN]);
        dek.copy_from_slice(&plain);
        Ok(dek)
    }

    /// Encrypt a serialized record payload with DEK using a unique random 96-bit nonce and AAD.
    /// Output layout: `[12-byte nonce][ciphertext + 16-byte GCM tag]`.
    pub fn encrypt_record(
        dek: &[u8; KEY_LEN],
        record_id: Uuid,
        kind: VaultRecordKind,
        plaintext: &[u8],
    ) -> VaultResult<Vec<u8>> {
        Self::encrypt_blob(dek, &record_aad(record_id, kind), plaintext)
    }

    /// Decrypt an encrypted record blob with DEK, verifying GCM tag and AAD binding.
    pub fn decrypt_record(
        dek: &[u8; KEY_LEN],
        record_id: Uuid,
        kind: VaultRecordKind,
        blob: &[u8],
    ) -> VaultResult<Zeroizing<Vec<u8>>> {
        Self::decrypt_blob(dek, &record_aad(record_id, kind), blob)
    }

    pub fn encrypt_local_secret(
        dek: &[u8; KEY_LEN],
        name: &str,
        plaintext: &[u8],
    ) -> VaultResult<Vec<u8>> {
        Self::encrypt_blob(dek, &local_secret_aad(name), plaintext)
    }

    pub fn decrypt_local_secret(
        dek: &[u8; KEY_LEN],
        name: &str,
        blob: &[u8],
    ) -> VaultResult<Zeroizing<Vec<u8>>> {
        Self::decrypt_blob(dek, &local_secret_aad(name), blob)
    }

    fn encrypt_blob(dek: &[u8; KEY_LEN], aad: &str, plaintext: &[u8]) -> VaultResult<Vec<u8>> {
        let cipher = Aes256Gcm::new_from_slice(dek)
            .map_err(|e| VaultError::Crypto(format!("AES-256-GCM init: {e}")))?;
        let nonce_bytes = Self::random_bytes::<NONCE_LEN>();
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|e| VaultError::Crypto(format!("encrypt failed: {e}")))?;

        let mut blob = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ciphertext);
        Ok(blob)
    }

    fn decrypt_blob(
        dek: &[u8; KEY_LEN],
        aad: &str,
        blob: &[u8],
    ) -> VaultResult<Zeroizing<Vec<u8>>> {
        if blob.len() <= NONCE_LEN {
            return Err(VaultError::Crypto("truncated ciphertext blob".to_string()));
        }
        let cipher = Aes256Gcm::new_from_slice(dek)
            .map_err(|e| VaultError::Crypto(format!("AES-256-GCM init: {e}")))?;
        let nonce = Nonce::from_slice(&blob[..NONCE_LEN]);
        let plain = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &blob[NONCE_LEN..],
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| VaultError::Crypto("AEAD authentication failed".to_string()))?;
        Ok(Zeroizing::new(plain))
    }
}

fn header_aad(vault_id: Uuid, version: u32) -> String {
    format!("pipit-vault-header:v{version}:{vault_id}")
}

fn record_aad(record_id: Uuid, kind: VaultRecordKind) -> String {
    format!("pipit-record:{}:{record_id}", kind.as_str())
}

fn local_secret_aad(name: &str) -> String {
    format!("pipit-vault:local-secret:v1:{name}")
}
