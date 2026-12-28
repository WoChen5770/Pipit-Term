use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use zeroize::Zeroizing;

pub(super) fn derive_export_key(
    password: &str,
    salt: &[u8],
    memory_kib: u32,
    iterations: u32,
    lanes: u32,
) -> Result<Zeroizing<[u8; 32]>, &'static str> {
    if !(8..=262_144).contains(&memory_kib)
        || !(1..=16).contains(&iterations)
        || !(1..=16).contains(&lanes)
        || !(8..=64).contains(&salt.len())
        || u64::from(memory_kib) * u64::from(iterations) > 1_048_576
    {
        return Err("Unsupported export password derivation parameters.");
    }
    let params = Params::new(memory_kib, iterations, lanes, Some(32))
        .map_err(|_| "Invalid export password derivation parameters.")?;
    let mut key = Zeroizing::new([0; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|_| "Could not derive the export password key.")?;
    Ok(key)
}

pub(super) fn decrypt_export(
    key: &[u8],
    nonce: &[u8],
    ciphertext: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    if nonce.len() != 12 || ciphertext.len() < 16 {
        return Err("Invalid encrypted export envelope.");
    }
    Aes256Gcm::new_from_slice(key)
        .map_err(|_| "Invalid export key.")?
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| "Incorrect export password or damaged export file.")
}
