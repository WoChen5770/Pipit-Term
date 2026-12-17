use std::io::Read;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use pipit_vault::{KdfParams, VAULT_HEADER_VERSION, VaultCrypto, VaultHeader, VaultSyncSnapshot};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::{SyncError, SyncResult};

pub const CONTAINER_MAGIC: &[u8; 4] = b"PPTV";
pub const CONTAINER_FORMAT_VERSION: u16 = 1;

/// Plaintext versioned envelope header embedded in `vault.pipit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerHeader {
    pub vault_id: Uuid,
    pub kdf: KdfParams,
    pub salt: [u8; 32],
    pub dek_nonce: [u8; 12],
    pub wrapped_dek: Vec<u8>,
    pub payload_nonce: [u8; 12],
}

/// Encodes and decodes `vault.pipit` Scheme B+ single-file encrypted containers.
///
/// Layout: `[PPTV (4B)][version u16 BE][header_len u32 BE][header JSON][AES-256-GCM(zstd(snapshot))]`
pub struct VaultContainerCodec;

impl VaultContainerCodec {
    pub fn encode(
        vault_header: &VaultHeader,
        dek: &[u8; 32],
        snapshot: &VaultSyncSnapshot,
    ) -> SyncResult<Vec<u8>> {
        let json = Zeroizing::new(
            serde_json::to_vec(snapshot)
                .map_err(|e| SyncError::Codec(format!("serialize snapshot: {e}")))?,
        );
        let compressed = Zeroizing::new(
            zstd::encode_all(json.as_slice(), 3)
                .map_err(|e| SyncError::Codec(format!("zstd compress: {e}")))?,
        );

        let payload_nonce = VaultCrypto::random_bytes::<12>();
        let header = ContainerHeader {
            vault_id: vault_header.vault_id,
            kdf: vault_header.kdf,
            salt: vault_header.salt,
            dek_nonce: vault_header.dek_nonce,
            wrapped_dek: vault_header.wrapped_dek.clone(),
            payload_nonce,
        };
        let header_bytes = serde_json::to_vec(&header)
            .map_err(|e| SyncError::Codec(format!("serialize container header: {e}")))?;

        let cipher = Aes256Gcm::new_from_slice(dek)
            .map_err(|e| SyncError::Codec(format!("AES-256-GCM init: {e}")))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&payload_nonce),
                Payload {
                    msg: compressed.as_slice(),
                    aad: header_bytes.as_slice(),
                },
            )
            .map_err(|e| SyncError::Codec(format!("encrypt container payload: {e}")))?;

        let mut out = Vec::with_capacity(4 + 2 + 4 + header_bytes.len() + ciphertext.len());
        out.extend_from_slice(CONTAINER_MAGIC);
        out.extend_from_slice(&CONTAINER_FORMAT_VERSION.to_be_bytes());
        out.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    fn parts(bytes: &[u8]) -> SyncResult<(ContainerHeader, &[u8], &[u8])> {
        if bytes.len() < 10 || &bytes[0..4] != CONTAINER_MAGIC {
            return Err(SyncError::Codec("invalid vault.pipit magic".to_string()));
        }
        let version = u16::from_be_bytes([bytes[4], bytes[5]]);
        if version != CONTAINER_FORMAT_VERSION {
            return Err(SyncError::Codec(format!(
                "unsupported container format version {version}"
            )));
        }
        let header_len = u32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
        if header_len > 64 * 1024 || bytes.len() < 10 + header_len {
            return Err(SyncError::Codec("truncated container header".to_string()));
        }

        let header_bytes = &bytes[10..10 + header_len];
        let ciphertext = &bytes[10 + header_len..];
        let header: ContainerHeader = serde_json::from_slice(header_bytes)
            .map_err(|e| SyncError::Codec(format!("decode container header: {e}")))?;

        Ok((header, header_bytes, ciphertext))
    }

    pub fn encode_with_password(
        password: &str,
        snapshot: &VaultSyncSnapshot,
    ) -> SyncResult<Vec<u8>> {
        let dek = VaultCrypto::generate_dek();
        let salt = VaultCrypto::random_bytes::<32>();
        let kdf = KdfParams::default();
        let kek = VaultCrypto::derive_kek(password, &salt, kdf)?;
        let vault_id = Uuid::new_v4();
        let (dek_nonce, wrapped_dek) =
            VaultCrypto::wrap_dek(&kek, &dek, vault_id, VAULT_HEADER_VERSION)?;
        Self::encode(
            &VaultHeader {
                version: VAULT_HEADER_VERSION,
                vault_id,
                device_id: Uuid::nil(),
                kdf,
                salt,
                dek_nonce,
                wrapped_dek,
            },
            &dek,
            snapshot,
        )
    }

    pub fn decode_with_password(
        bytes: &[u8],
        password: &str,
    ) -> SyncResult<(VaultHeader, Zeroizing<[u8; 32]>, VaultSyncSnapshot)> {
        let (header, _, _) = Self::parts(bytes)?;
        if !(1024..=262_144).contains(&header.kdf.m_cost_kib)
            || !(1..=10).contains(&header.kdf.t_cost)
            || !(1..=8).contains(&header.kdf.p_cost)
            || header.wrapped_dek.len() != 48
        {
            return Err(SyncError::Codec(
                "Unsupported container key parameters".into(),
            ));
        }
        let kek = VaultCrypto::derive_kek(password, &header.salt, header.kdf)?;
        let dek = VaultCrypto::unwrap_dek(
            &kek,
            &header.dek_nonce,
            &header.wrapped_dek,
            header.vault_id,
            VAULT_HEADER_VERSION,
        )?;
        let (_, snapshot) = Self::decode(bytes, &dek)?;
        let restored = VaultHeader {
            version: VAULT_HEADER_VERSION,
            vault_id: header.vault_id,
            device_id: Uuid::nil(),
            kdf: header.kdf,
            salt: header.salt,
            dek_nonce: header.dek_nonce,
            wrapped_dek: header.wrapped_dek,
        };
        Ok((restored, dek, snapshot))
    }

    pub fn decode(
        bytes: &[u8],
        dek: &[u8; 32],
    ) -> SyncResult<(ContainerHeader, VaultSyncSnapshot)> {
        let (header, header_bytes, ciphertext) = Self::parts(bytes)?;
        let cipher = Aes256Gcm::new_from_slice(dek)
            .map_err(|e| SyncError::Codec(format!("AES-256-GCM init: {e}")))?;
        let compressed = Zeroizing::new(
            cipher
                .decrypt(
                    Nonce::from_slice(&header.payload_nonce),
                    Payload {
                        msg: ciphertext,
                        aad: header_bytes,
                    },
                )
                .map_err(|_| {
                    SyncError::Codec("container AEAD tag verification failed".to_string())
                })?,
        );

        const MAX_DECOMPRESSED: u64 = 64 * 1024 * 1024;
        let mut json = Zeroizing::new(Vec::new());
        zstd::stream::read::Decoder::new(compressed.as_slice())
            .and_then(|decoder| decoder.take(MAX_DECOMPRESSED + 1).read_to_end(&mut json))
            .map_err(|e| SyncError::Codec(format!("zstd decompress: {e}")))?;
        if json.len() as u64 > MAX_DECOMPRESSED {
            return Err(SyncError::Codec(
                "Decompressed container exceeded its size limit".into(),
            ));
        }
        let snapshot: VaultSyncSnapshot = serde_json::from_slice(&json)
            .map_err(|e| SyncError::Codec(format!("deserialize snapshot: {e}")))?;
        Ok((header, snapshot))
    }
}
