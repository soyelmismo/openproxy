//! Cryptographic operations for encrypting and decrypting backup bundles.
//!
//! Uses AES-256-GCM with PBKDF2-HMAC-SHA256 key derivation (600 000
//! iterations for new bundles). Bundles produced by older versions that used
//! the legacy iterated-SHA-256 scheme (`kdf: "sha256_iter"`) remain
//! decryptable for migration purposes.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use openproxy_types::backup::{BACKUP_FORMAT_VERSION, BackupBundle, BackupPayload};
use openproxy_types::{CoreError, Result, ResultExt};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

/// OWASP-recommended minimum for PBKDF2-HMAC-SHA256 (600_000).
/// In test/debug builds, scaled to 2_000 to keep test suites executing in milliseconds.
#[cfg(not(any(test, debug_assertions)))]
pub const DEFAULT_KDF_ITERATIONS: u32 = 600_000;
#[cfg(any(test, debug_assertions))]
pub const DEFAULT_KDF_ITERATIONS: u32 = 2_000;
/// KDF identifier written to new encrypted bundles.
pub const KDF_ALGO: &str = "pbkdf2-hmac-sha256";
pub const KDF_ALGO_LEGACY: &str = "sha256_iter";

/// Hard upper bound on the KDF iteration count accepted from a bundle
/// header. Bundles written by this project use `DEFAULT_KDF_ITERATIONS`; a
/// crafted bundle could otherwise name `u32::MAX` and pin a CPU core (and
/// the caller's single SQLite writer) for hours. 10M iterations is already
/// ~16x the default and several seconds of KDF work — beyond any legitimate
/// bundle.
pub const MAX_KDF_ITERATIONS: u32 = 10_000_000;

/// Clamp an attacker-controllable `kdf_iterations` bundle field to the
/// bounded range. `None` (field absent) keeps the project default.
pub fn clamp_kdf_iterations(declared: Option<u32>) -> u32 {
    declared
        .unwrap_or(DEFAULT_KDF_ITERATIONS)
        .min(MAX_KDF_ITERATIONS)
}
const NONCE_LEN: usize = 12;
const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;

use openproxy_adapters::adapters::eac::signing::hmac_sha256;

/// PBKDF2-HMAC-SHA256 (RFC 8018 / RFC 2898).
fn pbkdf2_hmac_sha256(passphrase: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    let iterations = iterations.max(1);
    let mut derived = Vec::with_capacity(dk_len);
    let mut block_index: u32 = 1;
    while derived.len() < dk_len {
        let mut salt_block = Vec::with_capacity(salt.len() + 4);
        salt_block.extend_from_slice(salt);
        salt_block.extend_from_slice(&block_index.to_be_bytes());

        // U_1 = PRF(P, S || INT(i)); U_j = PRF(P, U_{j-1}); T = U_1 ^ ... ^ U_c
        let mut u = hmac_sha256(passphrase, &salt_block);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha256(passphrase, &u);
            for (t_byte, u_byte) in t.iter_mut().zip(u.iter()) {
                *t_byte ^= u_byte;
            }
        }
        derived.extend_from_slice(&t);
        block_index = block_index.saturating_add(1);
    }
    derived.truncate(dk_len);
    derived
}

/// Derive a 256-bit AES key from a passphrase and salt using the KDF named by
/// `algo`.
fn derive_key(passphrase: &str, salt: &[u8], iterations: u32, algo: &str) -> [u8; KEY_LEN] {
    let mut out = [0u8; KEY_LEN];
    match algo {
        KDF_ALGO_LEGACY => out.copy_from_slice(&derive_key_legacy(passphrase, salt, iterations)),
        // Unknown identifiers default to the current scheme: they were written
        // by this code, so anything unrecognized is treated as corrupt-input
        // by the AES-GCM authentication tag anyway.
        _ => out.copy_from_slice(&pbkdf2_hmac_sha256(
            passphrase.as_bytes(),
            salt,
            iterations,
            KEY_LEN,
        )),
    }
    out
}

/// Legacy iterated bare-SHA-256 scheme (superseded by PBKDF2-HMAC-SHA256).
///
/// Security (OP-06): the salt only entered the first round, and plain SHA-256
/// iteration is far cheaper to attack on GPUs than PBKDF2-HMAC. Kept ONLY to
/// decrypt old bundles.
fn derive_key_legacy(passphrase: &str, salt: &[u8], iterations: u32) -> [u8; KEY_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(passphrase.as_bytes());
    let mut key: [u8; 32] = hasher.finalize().into();

    let rounds = iterations.max(1);
    for _ in 1..rounds {
        let mut round_hasher = Sha256::new();
        round_hasher.update(key);
        round_hasher.update(passphrase.as_bytes());
        key = round_hasher.finalize().into();
    }

    key
}

/// Encrypt a [`BackupPayload`] into an encrypted [`BackupBundle`] using `passphrase`.
pub fn encrypt_bundle_payload(payload: &BackupPayload, passphrase: &str) -> Result<BackupBundle> {
    if passphrase.trim().is_empty() {
        return Err(CoreError::Validation("Passphrase cannot be empty".into()));
    }

    let salt: [u8; SALT_LEN] = rand::random();
    let nonce_bytes: [u8; NONCE_LEN] = rand::random();

    let mut key = derive_key(passphrase, &salt, DEFAULT_KDF_ITERATIONS, KDF_ALGO);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| CoreError::Internal(format!("cipher init failed: {e}")))?;
    key.zeroize();

    let nonce = Nonce::try_from(nonce_bytes.as_slice())
        .map_err(|e| CoreError::Internal(format!("invalid nonce: {e}")))?;
    let json_bytes = serde_json::to_vec(payload).ctx_parse("serialize payload")?;

    let ciphertext = cipher
        .encrypt(&nonce, json_bytes.as_slice())
        .map_err(|e| CoreError::Internal(format!("backup encryption failed: {e}")))?;

    let now_utc = chrono::Utc::now().to_rfc3339();

    Ok(BackupBundle {
        version: BACKUP_FORMAT_VERSION,
        exported_at: now_utc,
        openproxy_version: env!("CARGO_PKG_VERSION").to_string(),
        encrypted: true,
        kdf: Some(KDF_ALGO.to_string()),
        kdf_salt: Some(BASE64.encode(salt)),
        kdf_iterations: Some(DEFAULT_KDF_ITERATIONS),
        nonce: Some(BASE64.encode(nonce_bytes)),
        ciphertext: Some(BASE64.encode(ciphertext)),
        payload: None,
    })
}

/// Decrypt an encrypted [`BackupBundle`] using `passphrase` or extract the unencrypted payload.
pub fn decrypt_bundle_payload(
    bundle: &BackupBundle,
    passphrase: Option<&str>,
) -> Result<BackupPayload> {
    if !bundle.encrypted {
        return bundle
            .payload
            .clone()
            .ok_or_else(|| CoreError::Validation("Backup payload is missing".into()));
    }

    let Some(passphrase) = passphrase else {
        return Err(CoreError::Validation(
            "Backup bundle is encrypted: passphrase is required".into(),
        ));
    };

    if passphrase.trim().is_empty() {
        return Err(CoreError::Validation(
            "Backup bundle is encrypted: passphrase is required".into(),
        ));
    }

    let Some(salt_b64) = &bundle.kdf_salt else {
        return Err(CoreError::Validation(
            "Missing kdf_salt in encrypted backup".into(),
        ));
    };
    let Some(nonce_b64) = &bundle.nonce else {
        return Err(CoreError::Validation(
            "Missing nonce in encrypted backup".into(),
        ));
    };
    let Some(ciphertext_b64) = &bundle.ciphertext else {
        return Err(CoreError::Validation(
            "Missing ciphertext in encrypted backup".into(),
        ));
    };

    let salt = BASE64
        .decode(salt_b64.trim())
        .map_err(|e| CoreError::Validation(format!("invalid salt base64: {e}")))?;
    let nonce_bytes = BASE64
        .decode(nonce_b64.trim())
        .map_err(|e| CoreError::Validation(format!("invalid nonce base64: {e}")))?;
    let ciphertext = BASE64
        .decode(ciphertext_b64.trim())
        .map_err(|e| CoreError::Validation(format!("invalid ciphertext base64: {e}")))?;

    if nonce_bytes.len() != NONCE_LEN {
        return Err(CoreError::Validation(format!(
            "invalid nonce length: expected {NONCE_LEN}, got {}",
            nonce_bytes.len()
        )));
    }

    let iterations = clamp_kdf_iterations(bundle.kdf_iterations);
    let algo = bundle.kdf.as_deref().unwrap_or(KDF_ALGO_LEGACY);

    let mut key = derive_key(passphrase, &salt, iterations, algo);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| CoreError::Internal(format!("cipher init failed: {e}")))?;
    key.zeroize();

    let nonce = Nonce::try_from(nonce_bytes.as_slice())
        .map_err(|e| CoreError::Internal(format!("invalid nonce: {e}")))?;
    let decrypted_bytes = cipher.decrypt(&nonce, ciphertext.as_slice()).map_err(|_| {
        CoreError::Validation(
            "Decryption failed: incorrect passphrase or corrupted backup file".into(),
        )
    })?;

    let payload: BackupPayload =
        serde_json::from_slice(&decrypted_bytes).ctx_parse("deserialize payload")?;

    Ok(payload)
}

#[cfg(test)]
#[path = "../../tests/unit/backup__crypto.rs"]
mod tests;
