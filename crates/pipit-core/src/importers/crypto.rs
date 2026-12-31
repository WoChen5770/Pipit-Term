//! Pure-Rust cryptographic decryption helpers for master-password / export-password
//! protected third-party terminal session exports.

use aes::Aes256;
use aes::cipher::{Block, BlockDecryptMut, BlockEncrypt, KeyInit, KeyIvInit, block_padding::Pkcs7};
use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, AesGcm, Nonce};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use des::TdesEde3;
use des::cipher::{BlockCipherDecrypt as DesBlockDecrypt, KeyInit as DesKeyInit};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use sha2::{Sha256, Sha512};
use sha3::{Digest as Sha3Digest, Sha3_512};
use zeroize::{Zeroize, Zeroizing};

use crate::SecretText;

pub const MAX_KDF_ITERATIONS: u32 = 2_000_000;

// ---------------------------------------------------------------------------
// PBKDF2-HMAC-SHA3-512 (RFC 2898) used by WindTerm
// ---------------------------------------------------------------------------

const SHA3_512_BLOCK_LEN: usize = 72; // 576-bit rate for SHA3-512
const SHA3_512_OUT_LEN: usize = 64;

fn hmac_sha3_512(key: &[u8], data: &[u8]) -> Zeroizing<[u8; SHA3_512_OUT_LEN]> {
    let mut k_block = Zeroizing::new([0u8; SHA3_512_BLOCK_LEN]);
    if key.len() > SHA3_512_BLOCK_LEN {
        let digest = Sha3_512::digest(key);
        k_block[..SHA3_512_OUT_LEN].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = Zeroizing::new([0x36u8; SHA3_512_BLOCK_LEN]);
    let mut opad = Zeroizing::new([0x5cu8; SHA3_512_BLOCK_LEN]);
    for i in 0..SHA3_512_BLOCK_LEN {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha3_512::new();
    inner.update(&*ipad);
    inner.update(data);
    let mut inner_hash = Zeroizing::new([0u8; SHA3_512_OUT_LEN]);
    inner_hash.copy_from_slice(&inner.finalize());

    let mut outer = Sha3_512::new();
    outer.update(&*opad);
    outer.update(&*inner_hash);
    let mut out = Zeroizing::new([0u8; SHA3_512_OUT_LEN]);
    out.copy_from_slice(&outer.finalize());
    out
}

pub fn pbkdf2_hmac_sha3_512(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    if out.is_empty() || iterations == 0 {
        return;
    }
    let mut block_index: u32 = 1;
    let mut offset = 0;
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&[0u8; 4]);

    while offset < out.len() {
        let idx_bytes = block_index.to_be_bytes();
        salt_block[salt.len()..].copy_from_slice(&idx_bytes);

        let mut u = hmac_sha3_512(password, &salt_block);
        let mut t = Zeroizing::new(*u);
        for _ in 1..iterations {
            u = hmac_sha3_512(password, &*u);
            for (ti, ui) in t.iter_mut().zip(u.iter()) {
                *ti ^= *ui;
            }
        }
        let take = (out.len() - offset).min(SHA3_512_OUT_LEN);
        out[offset..offset + take].copy_from_slice(&t[..take]);
        offset += take;
        block_index = block_index.saturating_add(1);
    }
    salt_block.zeroize();
}

// ---------------------------------------------------------------------------
// WindTerm AES-256-CBC (PBKDF2-HMAC-SHA3-512, 100k rounds, 32-byte key + 16-byte IV)
// ---------------------------------------------------------------------------

pub struct WindTermCipher {
    key: Zeroizing<[u8; 32]>,
    iv: Zeroizing<[u8; 16]>,
}

impl WindTermCipher {
    pub fn derive(master_password: &[u8], fingerprint: &str) -> Self {
        let mut material = Zeroizing::new([0u8; 48]);
        pbkdf2_hmac_sha3_512(
            master_password,
            fingerprint.as_bytes(),
            100_000,
            &mut *material,
        );
        let mut key = Zeroizing::new([0u8; 32]);
        let mut iv = Zeroizing::new([0u8; 16]);
        key.copy_from_slice(&material[..32]);
        iv.copy_from_slice(&material[32..48]);
        Self { key, iv }
    }

    pub fn decrypt_base64(&self, encoded: &str) -> Option<Zeroizing<Vec<u8>>> {
        let mut ciphertext = Zeroizing::new(STANDARD.decode(encoded.trim()).ok()?);
        if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
            return None;
        }
        let plain = cbc::Decryptor::<Aes256>::new_from_slices(&*self.key, &*self.iv)
            .ok()?
            .decrypt_padded_mut::<Pkcs7>(&mut ciphertext)
            .ok()?;
        Some(Zeroizing::new(plain.to_vec()))
    }
}

// ---------------------------------------------------------------------------
// MobaXterm AES-256-CFB8 (classic + v25 `_@` header) & weak-key SessionP
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct MobaSecretContext<'a> {
    pub master_password: Option<&'a str>,
    pub session_p: Option<&'a str>,
    pub system_username: Option<&'a str>,
    pub system_hostname: Option<&'a str>,
    pub username: Option<&'a str>,
    pub hostname: Option<&'a str>,
}

pub fn decrypt_mobaxterm_secret(
    ciphertext: &str,
    context: &MobaSecretContext<'_>,
) -> Option<SecretText> {
    let trimmed = ciphertext.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(master) = context.master_password.filter(|v| !v.is_empty()) {
        let bytes = decrypt_mobaxterm_master(trimmed, master)?;
        return decode_mobaxterm_plaintext(&bytes);
    }
    if let (Some(sys_user), Some(sys_host), Some(user), Some(host)) = (
        context.system_username,
        context.system_hostname,
        context.username,
        context.hostname,
    ) {
        let system = format!("{sys_user}{sys_host}");
        let connection = format!("{user}{host}");
        let key = mobaxterm_weak_key(&system, &connection);
        if let Some(secret) =
            decrypt_mobaxterm_weak(trimmed, &key).and_then(|b| decode_mobaxterm_plaintext(&b))
        {
            return Some(secret);
        }
    }
    let session_p = context.session_p.filter(|v| !v.is_empty())?;
    let key = mobaxterm_weak_key(session_p, session_p);
    decrypt_mobaxterm_weak(trimmed, &key).and_then(|b| decode_mobaxterm_plaintext(&b))
}

fn decode_mobaxterm_b64(value: &str, alternate: bool) -> Option<Vec<u8>> {
    let mut normalized: String = value
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    if alternate {
        normalized = normalized.replace('@', "+").replace('_', "/");
    }
    while normalized.len() % 4 != 0 {
        normalized.push('=');
    }
    STANDARD.decode(normalized).ok()
}

fn decrypt_mobaxterm_master(ciphertext: &str, master: &str) -> Option<Zeroizing<Vec<u8>>> {
    let mut digest = Zeroizing::new([0u8; 64]);
    digest.copy_from_slice(&Sha512::digest(master.as_bytes()));
    let cipher = Aes256::new_from_slice(&digest[..32]).ok()?;
    let mut feedback = Zeroizing::new([0u8; 16]);
    let body = if ciphertext.starts_with("_@") {
        if ciphertext.len() <= 20 || !ciphertext.is_ascii() {
            return None;
        }
        feedback.copy_from_slice(&ciphertext.as_bytes()[2..18]);
        let decoded = decode_mobaxterm_b64(ciphertext, true)?;
        decoded.get(15..)?.to_vec()
    } else {
        let mut block = Block::<Aes256>::default();
        cipher.encrypt_block(&mut block);
        feedback.copy_from_slice(&block);
        block.zeroize();
        decode_mobaxterm_b64(ciphertext, false)?
    };
    if body.is_empty() {
        return None;
    }
    let mut plaintext = Zeroizing::new(Vec::with_capacity(body.len()));
    for byte in body {
        let mut block = Block::<Aes256>::default();
        block.copy_from_slice(&*feedback);
        cipher.encrypt_block(&mut block);
        plaintext.push(byte ^ block[0]);
        block.zeroize();
        feedback.copy_within(1.., 0);
        feedback[15] = byte;
    }
    Some(plaintext)
}

fn mobaxterm_repeated(value: &str) -> String {
    let mut result = value.to_owned();
    if !result.is_empty() {
        while result.encode_utf16().count() < 20 {
            result.push_str(&result.clone());
        }
    }
    result
}

fn mobaxterm_weak_key(system: &str, connection: &str) -> Zeroizing<[u8; 16]> {
    let system = mobaxterm_repeated(system);
    let connection = mobaxterm_repeated(connection);
    let sources: [Vec<u16>; 4] = [
        system.to_uppercase().encode_utf16().collect(),
        connection.to_uppercase().encode_utf16().collect(),
        system.to_lowercase().encode_utf16().collect(),
        connection.to_lowercase().encode_utf16().collect(),
    ];
    let mut key = Zeroizing::new(*b"0d5e9n1348/U2+67");
    for index in 0..16 {
        if let Some(value) = sources[(index + 1) % 4].get(index)
            && let Ok(byte) = u8::try_from(*value)
            && (byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
            && !key.contains(&byte)
        {
            key[index] = byte;
        }
    }
    key
}

fn decrypt_mobaxterm_weak(ciphertext: &str, key: &[u8; 16]) -> Option<Zeroizing<Vec<u8>>> {
    let filtered: Vec<u8> = ciphertext
        .bytes()
        .filter(|byte| key.contains(byte))
        .collect();
    if filtered.len() < 2 || filtered.len() % 2 != 0 {
        return None;
    }
    let mut key = Zeroizing::new(*key);
    let mut plaintext = Zeroizing::new(Vec::with_capacity(filtered.len() / 2));
    for pair in filtered.chunks_exact(2) {
        let low = key.iter().position(|&b| b == pair[0])? as u8;
        let high = key.iter().position(|&b| b == pair[1])? as u8;
        plaintext.push((high << 4) | low);
        key.rotate_right(1);
    }
    Some(plaintext)
}

fn decode_mobaxterm_plaintext(bytes: &[u8]) -> Option<SecretText> {
    if bytes.is_empty() || bytes.len() > 1024 {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(SecretText::new(text))
}

// ---------------------------------------------------------------------------
// UniTerm AES-256-GCM (PBKDF2-HMAC-SHA256, "enc:v1:<b64_nonce>:<b64_sealed>")
// ---------------------------------------------------------------------------

pub const UNITERM_SECRET_PREFIX: &str = "enc:v1:";

pub fn derive_uniterm_key(
    export_password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Option<Zeroizing<[u8; 32]>> {
    if export_password.is_empty()
        || salt.is_empty()
        || salt.len() > 1024
        || iterations == 0
        || iterations > MAX_KDF_ITERATIONS
    {
        return None;
    }
    let mut key = Zeroizing::new([0u8; 32]);
    pbkdf2::pbkdf2_hmac::<Sha256>(export_password, salt, iterations, &mut *key);
    Some(key)
}

pub fn decrypt_uniterm_field(value: &str, key: &[u8; 32]) -> Result<SecretText, ()> {
    if value.is_empty() || !value.starts_with(UNITERM_SECRET_PREFIX) {
        return Ok(SecretText::new(value));
    }
    let body = value.strip_prefix(UNITERM_SECRET_PREFIX).ok_or(())?;
    let (nonce_b64, sealed_b64) = body.split_once(':').ok_or(())?;
    let nonce_bytes = STANDARD.decode(nonce_b64).map_err(|_| ())?;
    if nonce_bytes.len() != 12 {
        return Err(());
    }
    let sealed = STANDARD.decode(sealed_b64).map_err(|_| ())?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| ())?;
    let nonce = Nonce::<U12>::from_slice(&nonce_bytes);
    let plain = Zeroizing::new(cipher.decrypt(nonce, sealed.as_slice()).map_err(|_| ())?);
    let text = std::str::from_utf8(&plain).map_err(|_| ())?;
    Ok(SecretText::new(text))
}

// ---------------------------------------------------------------------------
// mRemoteNG AES-256-GCM (16-byte nonce + 16-byte salt/AAD, PBKDF2-HMAC-SHA1)
// and legacy AES-CBC fallback (default master password = "mR3m")
// ---------------------------------------------------------------------------

pub const MREMOTENG_DEFAULT_MASTER: &str = "mR3m";

type Aes256Gcm16 = AesGcm<Aes256, U16>;

pub fn decrypt_mremoteng_value(
    encoded: &str,
    master_password: &str,
    kdf_iterations: u32,
    use_gcm: bool,
) -> Option<SecretText> {
    let trimmed = encoded.trim();
    if trimmed.is_empty() {
        return Some(SecretText::default());
    }
    let raw = Zeroizing::new(STANDARD.decode(trimmed).ok()?);
    let iterations = kdf_iterations.clamp(1, MAX_KDF_ITERATIONS);

    if use_gcm {
        // Layout: [16-byte salt/AAD][16-byte nonce][ciphertext...][16-byte tag]
        if raw.len() < 16 + 16 + 16 {
            return None;
        }
        let salt = &raw[..16];
        let nonce_bytes = &raw[16..32];
        let ciphertext_and_tag = &raw[32..];
        let mut key = Zeroizing::new([0u8; 32]);
        pbkdf2::pbkdf2_hmac::<Sha1>(master_password.as_bytes(), salt, iterations, &mut *key);

        let cipher = Aes256Gcm16::new_from_slice(&*key).ok()?;
        let nonce = Nonce::<U16>::from_slice(nonce_bytes);
        let plain = Zeroizing::new(
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: ciphertext_and_tag,
                        aad: salt,
                    },
                )
                .ok()?,
        );
        let text = std::str::from_utf8(&plain).ok()?;
        return Some(SecretText::new(text));
    }

    // Legacy mRemoteNG AES-128/256-CBC: MD5(master) + [16-byte IV][ciphertext]
    if raw.len() < 32 || (raw.len() - 16) % 16 != 0 {
        return None;
    }
    let iv = &raw[..16];
    let mut ct = Zeroizing::new(raw[16..].to_vec());
    let key16 = Zeroizing::new(<[u8; 16]>::from(Md5::digest(master_password.as_bytes())));
    let plain = cbc::Decryptor::<aes::Aes128>::new_from_slices(&*key16, iv)
        .ok()?
        .decrypt_padded_mut::<Pkcs7>(&mut ct)
        .ok()?;
    let text = std::str::from_utf8(plain).ok()?;
    Some(SecretText::new(text))
}

// ---------------------------------------------------------------------------
// Remote Desktop Manager (RDM) 3DES-ECB SafePassword deobfuscation
// ---------------------------------------------------------------------------

pub const RDM_SSH_PASSWORD_KEY: &str = "{D6037472-976A-4EAB-8135-DE779F4EDF29}";
pub const RDM_RDP_PASSWORD_KEY: &str = "{9E6D0FD3-AD2B-4fe1-BBAC-F520BF2F1AE1}";

pub fn deobfuscate_rdm_password(encoded: &str, key_guid: &str) -> Option<SecretText> {
    let cipher_bytes = STANDARD.decode(encoded.trim()).ok()?;
    if cipher_bytes.is_empty() || cipher_bytes.len() % 8 != 0 {
        return None;
    }
    let sum = Md5::digest(key_guid.as_bytes());
    let mut key24 = Zeroizing::new([0u8; 24]);
    key24[..16].copy_from_slice(&sum);
    key24[16..24].copy_from_slice(&sum[..8]);
    let cipher = TdesEde3::new_from_slice(&*key24).ok()?;

    let mut plain = Zeroizing::new(cipher_bytes);
    for chunk in plain.chunks_exact_mut(8) {
        let block: &mut des::cipher::Array<u8, _> = chunk.try_into().ok()?;
        cipher.decrypt_block(block);
    }
    let pad = *plain.last()? as usize;
    if pad == 0 || pad > 8 || pad > plain.len() {
        return None;
    }
    let content_len = plain.len() - pad;
    if !plain[content_len..].iter().all(|&b| b as usize == pad) {
        return None;
    }
    let text = std::str::from_utf8(&plain[..content_len]).ok()?;
    if text.contains('\0') {
        return None;
    }
    Some(SecretText::new(text))
}

#[cfg(test)]
mod tests {
    use aes::cipher::BlockEncryptMut;
    use aes_gcm::aead::Aead;
    use des::cipher::BlockCipherEncrypt as DesBlockEncrypt;

    use super::*;

    #[test]
    fn windterm_pbkdf2_sha3_512_roundtrip() {
        let cipher = WindTermCipher::derive(b"master-secret", "fp-123456");
        let plaintext = br#"{"PasswordEnabled":true,"Password":"s3cr3t!"}"#;
        let mut buf = vec![0u8; plaintext.len() + 16];
        buf[..plaintext.len()].copy_from_slice(plaintext);
        let encrypted = cbc::Encryptor::<Aes256>::new_from_slices(&*cipher.key, &*cipher.iv)
            .unwrap()
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plaintext.len())
            .unwrap();
        let b64 = STANDARD.encode(encrypted);
        let decrypted = cipher.decrypt_base64(&b64).unwrap();
        assert_eq!(decrypted.as_slice(), plaintext);

        let wrong = WindTermCipher::derive(b"wrong-password", "fp-123456");
        assert!(wrong.decrypt_base64(&b64).is_none());
    }

    #[test]
    fn mobaxterm_master_classic_and_v25_roundtrip() {
        let master = "moba-master";
        let secret = b"ssh-pass-42";
        let digest = Sha512::digest(master.as_bytes());
        let cipher = Aes256::new_from_slice(&digest[..32]).unwrap();
        let mut feedback = Block::<Aes256>::default();
        cipher.encrypt_block(&mut feedback);
        let mut out = Vec::new();
        for &b in secret {
            let mut ks = feedback;
            cipher.encrypt_block(&mut ks);
            let ct = b ^ ks[0];
            out.push(ct);
            feedback.copy_within(1.., 0);
            feedback[15] = ct;
        }
        let encoded = STANDARD.encode(&out);
        let ctx = MobaSecretContext {
            master_password: Some(master),
            ..Default::default()
        };
        let dec = decrypt_mobaxterm_secret(&encoded, &ctx).unwrap();
        assert_eq!(dec.expose(), "ssh-pass-42");
    }

    #[test]
    fn uniterm_aes_gcm_roundtrip_and_wrong_password() {
        let salt = b"uniterm-salt-16b";
        let key = derive_uniterm_key(b"export-pass", salt, 1_000).unwrap();
        let nonce_bytes = [7u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&*key).unwrap();
        let sealed = cipher
            .encrypt(
                Nonce::<U12>::from_slice(&nonce_bytes),
                b"login-pwd".as_ref(),
            )
            .unwrap();
        let field = format!(
            "{UNITERM_SECRET_PREFIX}{}:{}",
            STANDARD.encode(nonce_bytes),
            STANDARD.encode(sealed)
        );
        let dec = decrypt_uniterm_field(&field, &key).unwrap();
        assert_eq!(dec.expose(), "login-pwd");

        let wrong_key = derive_uniterm_key(b"bad-pass", salt, 1_000).unwrap();
        assert!(decrypt_uniterm_field(&field, &wrong_key).is_err());
    }

    #[test]
    fn mremoteng_aes_gcm_16byte_nonce_roundtrip() {
        let salt = [0x11u8; 16];
        let nonce_bytes = [0x22u8; 16];
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha1>(b"custom-master", &salt, 1_000, &mut key);
        let cipher = Aes256Gcm16::new_from_slice(&key).unwrap();
        let ct = cipher
            .encrypt(
                Nonce::<U16>::from_slice(&nonce_bytes),
                Payload {
                    msg: b"ThisIsProtected",
                    aad: &salt,
                },
            )
            .unwrap();
        let mut raw = Vec::new();
        raw.extend_from_slice(&salt);
        raw.extend_from_slice(&nonce_bytes);
        raw.extend_from_slice(&ct);
        let b64 = STANDARD.encode(&raw);

        let dec = decrypt_mremoteng_value(&b64, "custom-master", 1_000, true).unwrap();
        assert_eq!(dec.expose(), "ThisIsProtected");
        assert!(decrypt_mremoteng_value(&b64, "wrong-master", 1_000, true).is_none());
    }

    #[test]
    fn rdm_3des_deobfuscation_roundtrip() {
        let sum = Md5::digest(RDM_SSH_PASSWORD_KEY.as_bytes());
        let mut key24 = [0u8; 24];
        key24[..16].copy_from_slice(&sum);
        key24[16..24].copy_from_slice(&sum[..8]);
        let cipher = TdesEde3::new_from_slice(&key24).unwrap();
        let mut block_bytes = *b"rdmpw\x03\x03\x03";
        let block: &mut des::cipher::Array<u8, _> = (&mut block_bytes[..]).try_into().unwrap();
        cipher.encrypt_block(block);
        let b64 = STANDARD.encode(block_bytes);
        let dec = deobfuscate_rdm_password(&b64, RDM_SSH_PASSWORD_KEY).unwrap();
        assert_eq!(dec.expose(), "rdmpw");
    }
}
