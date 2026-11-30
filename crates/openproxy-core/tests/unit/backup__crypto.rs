use super::*;

/// RFC 8018-style PBKDF2-HMAC-SHA256 test vectors (the de-facto standard
/// set used across implementations).
#[test]
fn test_pbkdf2_hmac_sha256_vectors() {
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    assert_eq!(
        hex(&pbkdf2_hmac_sha256(b"password", b"salt", 1, 32)),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    assert_eq!(
        hex(&pbkdf2_hmac_sha256(b"password", b"salt", 2, 32)),
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
    assert_eq!(
        hex(&pbkdf2_hmac_sha256(b"password", b"salt", 4096, 32)),
        "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
    );
}

#[test]
fn test_hmac_sha256_vector() {
    // RFC 4231 test case 1
    let out = hmac_sha256(&[0x0b; 20], b"Hi There");
    let hex: String = out.iter().map(|x| format!("{x:02x}")).collect();
    assert_eq!(
        hex,
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
}

#[test]
fn test_encrypt_decrypt_roundtrip() {
    let payload = BackupPayload {
        providers: vec![],
        accounts: vec![],
        models: vec![],
        combos: vec![],
        combo_targets: vec![],
        proxy_sources: vec![],
        api_keys: vec![],
        app_config: vec![],
        extra_tables: std::collections::BTreeMap::new(),
    };

    let bundle = encrypt_bundle_payload(&payload, "super-secret-key").unwrap();
    assert!(bundle.encrypted);
    assert_eq!(bundle.kdf.as_deref(), Some(KDF_ALGO));
    assert_eq!(bundle.kdf_iterations, Some(DEFAULT_KDF_ITERATIONS));
    assert!(bundle.ciphertext.is_some());
    assert!(bundle.payload.is_none());

    // Decrypt with correct passphrase
    let decrypted = decrypt_bundle_payload(&bundle, Some("super-secret-key")).unwrap();
    assert_eq!(decrypted, payload);

    // Decrypt with wrong passphrase fails cleanly
    let wrong_err = decrypt_bundle_payload(&bundle, Some("wrong-key"));
    assert!(wrong_err.is_err());

    // Decrypt without passphrase fails cleanly
    let no_pass_err = decrypt_bundle_payload(&bundle, None);
    assert!(no_pass_err.is_err());
}

#[test]
fn test_legacy_sha256_iter_bundle_still_decrypts() {
    // A bundle written by the pre-OP-06 code (iterated bare SHA-256) must
    // remain readable so operators can migrate old backups.
    let payload = BackupPayload {
        providers: vec![],
        accounts: vec![],
        models: vec![],
        combos: vec![],
        combo_targets: vec![],
        proxy_sources: vec![],
        api_keys: vec![],
        app_config: vec![],
        extra_tables: std::collections::BTreeMap::new(),
    };
    let salt: [u8; SALT_LEN] = rand::random();
    let nonce_bytes: [u8; NONCE_LEN] = rand::random();
    let legacy_iterations = 1_000u32;
    let mut key = derive_key_legacy("old-pass", &salt, legacy_iterations);
    let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
    key.zeroize();
    let json_bytes = serde_json::to_vec(&payload).unwrap();
    let nonce = Nonce::try_from(nonce_bytes.as_slice()).unwrap();
    let ciphertext = cipher.encrypt(&nonce, json_bytes.as_slice()).unwrap();

    let legacy_bundle = BackupBundle {
        version: BACKUP_FORMAT_VERSION,
        exported_at: chrono::Utc::now().to_rfc3339(),
        openproxy_version: env!("CARGO_PKG_VERSION").to_string(),
        encrypted: true,
        kdf: Some(KDF_ALGO_LEGACY.to_string()),
        kdf_salt: Some(BASE64.encode(salt)),
        kdf_iterations: Some(legacy_iterations),
        nonce: Some(BASE64.encode(nonce_bytes)),
        ciphertext: Some(BASE64.encode(ciphertext)),
        payload: None,
    };

    let decrypted = decrypt_bundle_payload(&legacy_bundle, Some("old-pass")).unwrap();
    assert_eq!(decrypted, payload);
    assert!(decrypt_bundle_payload(&legacy_bundle, Some("wrong")).is_err());
}

#[test]
fn test_clamp_kdf_iterations_bounds_attacker_controlled_count() {
    assert_eq!(clamp_kdf_iterations(None), DEFAULT_KDF_ITERATIONS);
    assert_eq!(
        clamp_kdf_iterations(Some(u32::MAX)),
        MAX_KDF_ITERATIONS,
        "u32::MAX must never reach the KDF"
    );
    assert_eq!(
        clamp_kdf_iterations(Some(MAX_KDF_ITERATIONS + 1)),
        MAX_KDF_ITERATIONS
    );
    // Legit counts (including the debug default) pass through untouched.
    assert_eq!(
        clamp_kdf_iterations(Some(DEFAULT_KDF_ITERATIONS)),
        DEFAULT_KDF_ITERATIONS
    );
}
