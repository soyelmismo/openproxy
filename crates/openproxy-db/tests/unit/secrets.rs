use super::*;

#[test]
fn roundtrip() {
    let key = MasterKey::generate().unwrap();
    let blob = key.encrypt("sk-abc-123").unwrap();
    let pt = key.decrypt(&blob).unwrap();
    assert_eq!(pt, "sk-abc-123");
}

#[test]
fn encrypt_is_nonce_random() {
    let key = MasterKey::generate().unwrap();
    let a = key.encrypt("x").unwrap();
    let b = key.encrypt("x").unwrap();
    assert_ne!(a, b);
}

#[test]
fn wrong_key_fails_to_decrypt() {
    let a = MasterKey::generate().unwrap();
    let b = MasterKey::generate().unwrap();
    let blob = a.encrypt("sk-abc-123").unwrap();
    assert!(b.decrypt(&blob).is_err());
}

#[test]
fn from_env_missing() {
    let prev = std::env::var(ENV_VAR).ok();
    // SAFETY: tests are single-threaded; no other thread reads this env var.
    unsafe {
        std::env::remove_var(ENV_VAR);
    }
    let res = MasterKey::from_env();
    if let Some(v) = prev {
        // SAFETY: same single-threaded test context.
        unsafe {
            std::env::set_var(ENV_VAR, v);
        }
    }
    assert!(matches!(res, Err(CoreError::Config(_))));
}

#[test]
fn from_env_wrong_length() {
    // 16 bytes, not 32: base64 of the raw key, unpadded.
    let short = BASE64.encode([0u8; 16]);
    let prev = std::env::var(ENV_VAR).ok();
    // SAFETY: tests are single-threaded; no other thread reads this env var.
    unsafe {
        std::env::set_var(ENV_VAR, &short);
    }
    let res = MasterKey::from_env();
    // SAFETY: same single-threaded test context.
    unsafe {
        std::env::remove_var(ENV_VAR);
    }
    if let Some(v) = prev {
        // SAFETY: same single-threaded test context.
        unsafe {
            std::env::set_var(ENV_VAR, v);
        }
    }
    assert!(matches!(res, Err(CoreError::Config(_))));
}

#[test]
fn truncated_blob_fails() {
    let key = MasterKey::generate().unwrap();
    assert!(key.decrypt(&[0u8; 5]).is_err());
}

#[test]
fn rotation_fallback_decrypts_with_previous_key() {
    let old_key = MasterKey::generate().unwrap();
    let new_key = MasterKey::generate().unwrap();
    let rotated_key = MasterKey {
        current: new_key.current,
        previous: Some(old_key.current),
    };
    let blob = old_key.encrypt("secret-value").unwrap();
    let pt = rotated_key.decrypt(&blob).unwrap();
    assert_eq!(pt, "secret-value");
}

// ---- audit H-8: versioned, context-bound blobs ----

const CTX_A: &str = "accounts.oauth_provider_specific";
const CTX_B: &str = "accounts.api_key";

#[test]
fn v1_blob_round_trips_with_its_context() {
    let key = MasterKey::generate().unwrap();
    let blob = key.encrypt_ctx("secret-json", CTX_A).unwrap();
    assert_eq!(blob[0], BLOB_V1, "v1 marker byte");
    assert_eq!(blob[1], 0u8, "sealed with the current key");
    let pt = key.decrypt_ctx(&blob, CTX_A).unwrap();
    assert_eq!(pt, "secret-json");
}

#[test]
fn v1_blob_rejected_under_a_different_context() {
    // A blob copied from one column to another must NOT decrypt.
    let key = MasterKey::generate().unwrap();
    let blob = key.encrypt_ctx("secret-json", CTX_A).unwrap();
    let err = key.decrypt_ctx(&blob, CTX_B).unwrap_err();
    assert!(
        err.to_string().contains("wrong context"),
        "context mismatch must be reported as such: {err}"
    );
}

#[test]
fn v1_blob_is_not_decryptable_through_the_legacy_api() {
    // `decrypt` is `decrypt_ctx(blob, "")`: the empty context must not
    // open a blob sealed with a real one.
    let key = MasterKey::generate().unwrap();
    let blob = key.encrypt_ctx("secret-json", CTX_A).unwrap();
    assert!(key.decrypt(&blob).is_err());
}

#[test]
fn v1_blob_survives_rotation_with_slot_fallback() {
    // Blob sealed by the OLD current key; after rotation the new pair
    // (current=new, previous=old) must still open it via the slot
    // fallback order.
    let old_key = MasterKey::generate().unwrap();
    let new_key = MasterKey::generate().unwrap();
    let blob = old_key.encrypt_ctx("value", CTX_A).unwrap();
    let rotated = MasterKey {
        current: new_key.current,
        previous: Some(old_key.current),
    };
    let pt = rotated.decrypt_ctx(&blob, CTX_A).unwrap();
    assert_eq!(pt, "value");
}

#[test]
fn v1_blob_from_previous_key_slot_decrypts_first_try() {
    let old_key = MasterKey::generate().unwrap();
    let new_key = MasterKey::generate().unwrap();
    // Simulate a blob that was sealed while `old_key` was the previous
    // slot: slot byte 1 + AAD bound to CTX_A.
    let cipher = Aes256Gcm::new_from_slice(&old_key.current).unwrap();
    use aes_gcm::aead::Aead;
    let nonce = Nonce::try_from([7u8; 12].as_slice()).unwrap();
    let ct = cipher
        .encrypt(
            &nonce,
            aes_gcm::aead::Payload {
                msg: b"prev-slot-value",
                aad: CTX_A.as_bytes(),
            },
        )
        .unwrap();
    let mut blob = vec![BLOB_V1, 1u8];
    blob.extend_from_slice(&[7u8; 12]);
    blob.extend_from_slice(&ct);

    let rotated = MasterKey {
        current: new_key.current,
        previous: Some(old_key.current),
    };
    let pt = rotated.decrypt_ctx(&blob, CTX_A).unwrap();
    assert_eq!(pt, "prev-slot-value");
}

#[test]
fn legacy_v0_blob_with_first_nonce_byte_01_still_decrypts() {
    // Construct a v0 blob whose nonce starts with 0x01 so the decrypt
    // path first misreads it as v1; the legacy fallback must recover it.
    let key = MasterKey::generate().unwrap();
    let cipher = Aes256Gcm::new_from_slice(&key.current).unwrap();
    use aes_gcm::aead::Aead;
    let nonce_bytes = [0x01, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let nonce = Nonce::try_from(nonce_bytes.as_slice()).unwrap();
    let ct = cipher.encrypt(&nonce, "legacy-payload".as_bytes()).unwrap();
    let mut blob = nonce_bytes.to_vec();
    blob.extend_from_slice(&ct);

    let pt = key.decrypt(&blob).unwrap();
    assert_eq!(pt, "legacy-payload");
    // And through a context call: v0 blobs carry no AAD, so any context
    // still opens them (backward compatibility).
    assert_eq!(key.decrypt_ctx(&blob, CTX_B).unwrap(), "legacy-payload");
}

#[test]
fn truncated_v1_blob_fails() {
    let key = MasterKey::generate().unwrap();
    let blob = key.encrypt_ctx("x", CTX_A).unwrap();
    assert!(key.decrypt_ctx(&blob[..blob.len() - 1], CTX_A).is_err());
}
