use super::*;
use crate::FromDb;

#[test]
fn test_compression_mode_enum() {
    assert_eq!(CompressionMode::Off.as_str(), "off");
    assert_eq!(CompressionMode::Lite.as_str(), "lite");
    assert_eq!(CompressionMode::Rtk.as_str(), "rtk");
    assert_eq!(CompressionMode::LiteRtk.as_str(), "lite_rtk");
    assert_eq!(CompressionMode::parse("lite"), Ok(CompressionMode::Lite));
    assert_eq!(CompressionMode::parse("rtk"), Ok(CompressionMode::Rtk));
    assert!(CompressionMode::parse("invalid").is_err());
}

#[test]
fn test_encryption_key_source_enum() {
    assert_eq!(EncryptionKeySource::Env.as_str(), "env");
    assert_eq!(EncryptionKeySource::File.as_str(), "file");
    assert_eq!(
        EncryptionKeySource::parse("env"),
        Ok(EncryptionKeySource::Env)
    );
    assert_eq!(
        EncryptionKeySource::parse("file"),
        Ok(EncryptionKeySource::File)
    );
    assert!(EncryptionKeySource::parse("invalid").is_err());
}

#[test]
fn test_cooldown_mode_as_str() {
    assert_eq!(CooldownMode::Flat.as_str(), "flat");
    assert_eq!(CooldownMode::Exponential.as_str(), "exponential");
    assert_eq!(CooldownMode::None.as_str(), "none");
}

#[test]
fn test_cooldown_mode_parse() {
    assert_eq!(CooldownMode::parse("flat"), Ok(CooldownMode::Flat));
    assert_eq!(
        CooldownMode::parse("exponential"),
        Ok(CooldownMode::Exponential)
    );
    assert_eq!(CooldownMode::parse("none"), Ok(CooldownMode::None));
    assert_eq!(CooldownMode::parse("disabled"), Ok(CooldownMode::None));
    assert_eq!(CooldownMode::parse("off"), Ok(CooldownMode::None));
    assert!(CooldownMode::parse("unknown").is_err());
    assert_eq!(
        CooldownMode::parse("invalid"),
        Err("invalid cooldown_mode: invalid".to_string())
    );
}

#[test]
fn test_cooldown_mode_from_db() {
    assert_eq!(
        CooldownMode::from_db(Some("exponential")),
        CooldownMode::Exponential
    );
    assert_eq!(CooldownMode::from_db(Some("none")), CooldownMode::None);
    assert_eq!(CooldownMode::from_db(Some("disabled")), CooldownMode::None);
    assert_eq!(CooldownMode::from_db(Some("off")), CooldownMode::None);
    assert_eq!(CooldownMode::from_db(Some("flat")), CooldownMode::Flat);
    assert_eq!(CooldownMode::from_db(Some("unknown")), CooldownMode::Flat);
    assert_eq!(CooldownMode::from_db(None), CooldownMode::Flat);
}

#[test]
fn test_pii_entity_and_config() {
    assert_eq!(PiiEntity::Email.as_str(), "email");
    assert_eq!(PiiEntity::Email.placeholder_prefix(), "EMAIL");
    assert_eq!(PiiEntity::Phone.placeholder_prefix(), "PHONE");
    assert_eq!(PiiEntity::Ip.placeholder_prefix(), "IP");
    assert_eq!(PiiEntity::CreditCard.placeholder_prefix(), "CARD");
    assert_eq!(PiiEntity::Secret.placeholder_prefix(), "KEY");
    assert_eq!(PiiEntity::Person.placeholder_prefix(), "PERSON");

    assert_eq!(PiiEntity::parse("email").unwrap(), PiiEntity::Email);
    assert_eq!(PiiEntity::parse("card").unwrap(), PiiEntity::CreditCard);
    assert_eq!(
        PiiEntity::parse("credit_card").unwrap(),
        PiiEntity::CreditCard
    );
    assert_eq!(PiiEntity::parse("key").unwrap(), PiiEntity::Secret);
    assert_eq!(PiiEntity::parse("api_key").unwrap(), PiiEntity::Secret);

    let default_cfg = PiiConfig::default();
    assert!(!default_cfg.pii_enabled);
    assert!(default_cfg.pii_reversible);
    assert!(default_cfg.pii_redact_logs);
    assert_eq!(default_cfg.pii_entities.len(), 6);

    let json = serde_json::to_string(&default_cfg).unwrap();
    let parsed: PiiConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(default_cfg, parsed);

    let aliased_json = r#"{"enabled": true, "reversible": false, "redact_logs": false, "entities": ["email", "key"]}"#;
    let aliased: PiiConfig = serde_json::from_str(aliased_json).unwrap();
    assert!(aliased.pii_enabled);
    assert!(!aliased.pii_reversible);
    assert!(!aliased.pii_redact_logs);
    assert_eq!(
        aliased.pii_entities,
        vec![PiiEntity::Email, PiiEntity::Secret]
    );

    let dup_json =
        r#"{"pii_entities": ["credit_card", "person", "card", "person", "credit_card", "name"]}"#;
    let dup_cfg: PiiConfig = serde_json::from_str(dup_json).unwrap();
    assert_eq!(
        dup_cfg.pii_entities,
        vec![PiiEntity::CreditCard, PiiEntity::Person]
    );
}

#[test]
fn test_sqlite_synchronous_enum() {
    assert_eq!(SqliteSynchronous::default(), SqliteSynchronous::Full);
    assert_eq!(SqliteSynchronous::Full.as_str(), "full");
    assert_eq!(SqliteSynchronous::Normal.as_str(), "normal");
    assert_eq!(SqliteSynchronous::Full.as_pragma_str(), "FULL");
    assert_eq!(SqliteSynchronous::Normal.as_pragma_str(), "NORMAL");

    assert_eq!(
        SqliteSynchronous::parse("full"),
        Ok(SqliteSynchronous::Full)
    );
    assert_eq!(
        SqliteSynchronous::parse("FULL"),
        Ok(SqliteSynchronous::Full)
    );
    assert_eq!(
        SqliteSynchronous::parse("Full"),
        Ok(SqliteSynchronous::Full)
    );
    assert_eq!(
        SqliteSynchronous::parse("normal"),
        Ok(SqliteSynchronous::Normal)
    );
    assert_eq!(
        SqliteSynchronous::parse("NORMAL"),
        Ok(SqliteSynchronous::Normal)
    );
    assert_eq!(
        SqliteSynchronous::parse("Normal"),
        Ok(SqliteSynchronous::Normal)
    );
    assert!(SqliteSynchronous::parse("off").is_err());
    assert!(SqliteSynchronous::parse("invalid").is_err());
}

#[test]
fn test_storage_config_backward_compatibility_and_synchronous() {
    let def = StorageConfig::default();
    assert_eq!(def.synchronous, SqliteSynchronous::Full);

    // Deserializing without synchronous field defaults safely to Full
    let json_no_sync = r#"{"database_path": "/var/data.db", "encryption_key_source": "env"}"#;
    let parsed_no_sync: StorageConfig = serde_json::from_str(json_no_sync).unwrap();
    assert_eq!(parsed_no_sync.synchronous, SqliteSynchronous::Full);
    assert_eq!(parsed_no_sync.database_path, "/var/data.db");

    // Deserializing with synchronous = "normal"
    let json_normal = r#"{"database_path": "/var/data.db", "synchronous": "normal", "encryption_key_source": "env"}"#;
    let parsed_normal: StorageConfig = serde_json::from_str(json_normal).unwrap();
    assert_eq!(parsed_normal.synchronous, SqliteSynchronous::Normal);

    // Deserializing with synchronous = "full"
    let json_full = r#"{"database_path": "/var/data.db", "synchronous": "full", "encryption_key_source": "env"}"#;
    let parsed_full: StorageConfig = serde_json::from_str(json_full).unwrap();
    assert_eq!(parsed_full.synchronous, SqliteSynchronous::Full);

    // Deserializing with alias sqlite_synchronous = "normal"
    let json_alias = r#"{"database_path": "/var/data.db", "sqlite_synchronous": "normal", "encryption_key_source": "env"}"#;
    let parsed_alias: StorageConfig = serde_json::from_str(json_alias).unwrap();
    assert_eq!(parsed_alias.synchronous, SqliteSynchronous::Normal);

    // Roundtrip
    let serialized = serde_json::to_string(&parsed_normal).unwrap();
    let roundtripped: StorageConfig = serde_json::from_str(&serialized).unwrap();
    assert_eq!(roundtripped.synchronous, SqliteSynchronous::Normal);
}

#[test]
fn test_credits_config_debug_redacts_rpc_url() {
    let cfg = CreditsConfig {
        rpc_url: "https://base-mainnet.g.alchemy.com/v2/secret_alchemy_key_123".to_string(),
        usdc_address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".to_string(),
        collector_address: "0x1111111111111111111111111111111111111111".to_string(),
        payment_window_minutes: 15,
        scan_interval_secs: 5,
        ttl_days: vec![7, 15, 30],
        chain_id: 8453,
        max_block_chunk: 500,
        payment_tolerance_units: 250_000,
        ignored_transfer_senders: Vec::new(),
        rpc_fallbacks: Vec::new(),
        checkout_order_creations_per_ip: 30,
        checkout_order_window_secs: 600,
        checkout_poll_per_ip_per_min: 240,
    };
    let debug_str = format!("{cfg:?}");
    assert!(debug_str.contains("CreditsConfig"));
    assert!(!debug_str.contains("secret_alchemy_key_123"));
    assert!(debug_str.contains("[REDACTED]"));
}

#[test]
fn test_checkout_rpc_uri_validation_redacts_endpoints() {
    let mut cfg: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": "https://base.example:443/v2/key?token=fake",
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111"
    }))
    .unwrap();
    assert!(cfg.validate().is_ok());
    for bad in [
        "/fake_secret",
        "https://?fake_secret",
        "ftp://example/fake_secret",
        "https://fake_secret@example/",
        "https://example:65536/fake_secret",
        "https://example/#fake_secret",
    ] {
        let good = std::mem::replace(&mut cfg.rpc_url, bad.into());
        let error = cfg.validate().unwrap_err();
        assert!(error.contains("credits.rpc_url"));
        assert!(!error.contains("fake_secret"));
        cfg.rpc_url = good;
        cfg.rpc_fallbacks.push(CreditsRpcFallback {
            url: bad.into(),
            max_block_chunk: 10,
        });
        let error = cfg.validate().unwrap_err();
        assert!(error.contains("credits.rpc_fallbacks[0].url"));
        assert!(!error.contains("fake_secret"));
        cfg.rpc_fallbacks.clear();
    }
    cfg.rpc_fallbacks.push(CreditsRpcFallback {
        url: "http://[::1]:8545/rpc".into(),
        max_block_chunk: 10,
    });
    assert!(cfg.validate().is_ok());
}

#[test]
fn test_credits_rpc_fallback_debug_and_serialize_redact_secrets() {
    let fallback = CreditsRpcFallback {
        url: "https://base-backup.g.alchemy.com/v2/secret_fallback_key_999".to_string(),
        max_block_chunk: 120,
    };
    let fallback_debug = format!("{fallback:?}");
    assert!(fallback_debug.contains("CreditsRpcFallback"));
    assert!(fallback_debug.contains("[REDACTED]"));
    assert!(!fallback_debug.contains("secret_fallback_key_999"));

    let fallback_json = serde_json::to_string(&fallback).unwrap();
    assert!(fallback_json.contains("[REDACTED]"));
    assert!(!fallback_json.contains("secret_fallback_key_999"));

    let cfg = CreditsConfig {
        rpc_url: "https://base-mainnet.g.alchemy.com/v2/secret_primary_key_888".to_string(),
        usdc_address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".to_string(),
        collector_address: "0x1111111111111111111111111111111111111111".to_string(),
        payment_window_minutes: 15,
        scan_interval_secs: 5,
        ttl_days: vec![7, 15, 30],
        chain_id: 8453,
        max_block_chunk: 500,
        payment_tolerance_units: 250_000,
        ignored_transfer_senders: Vec::new(),
        rpc_fallbacks: vec![fallback],
        checkout_order_creations_per_ip: 30,
        checkout_order_window_secs: 600,
        checkout_poll_per_ip_per_min: 240,
    };
    let debug_str = format!("{cfg:?}");
    assert!(!debug_str.contains("secret_primary_key_888"));
    assert!(!debug_str.contains("secret_fallback_key_999"));

    let json_str = serde_json::to_string(&cfg).unwrap();
    assert!(!json_str.contains("secret_primary_key_888"));
    assert!(!json_str.contains("secret_fallback_key_999"));
    assert!(json_str.contains("[REDACTED]"));

    let empty_fallback = CreditsRpcFallback {
        url: String::new(),
        max_block_chunk: 10,
    };
    let empty_json = serde_json::to_string(&empty_fallback).unwrap();
    assert!(empty_json.contains(r#""url":"""#));
}

#[test]
fn test_canonical_rpc_url_key_and_fallback_dedup() {
    assert_eq!(
        credits::canonical_rpc_url_key("https://MAINNET.BASE.ORG:443/"),
        credits::canonical_rpc_url_key("https://mainnet.base.org")
    );
    assert_eq!(
        credits::canonical_rpc_url_key("HTTP://LOCALHOST:80/rpc/?k=1"),
        Some("http://localhost/rpc?k=1".to_string())
    );
    assert_ne!(
        credits::canonical_rpc_url_key("https://mainnet.base.org/v2?k=1"),
        credits::canonical_rpc_url_key("https://mainnet.base.org/v2?k=2")
    );

    let mut cfg: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": "https://mainnet.base.org",
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111",
        "rpc_fallbacks": [
            { "url": "https://MAINNET.BASE.ORG:443/", "max_block_chunk": 100 }
        ]
    }))
    .unwrap();
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("credits.rpc_fallbacks[0].url"));

    cfg.rpc_fallbacks = vec![
        CreditsRpcFallback {
            url: "https://backup.base.org/v2/".into(),
            max_block_chunk: 100,
        },
        CreditsRpcFallback {
            url: "HTTPS://BACKUP.BASE.ORG:443/v2".into(),
            max_block_chunk: 100,
        },
    ];
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("credits.rpc_fallbacks[1].url"));
}

#[test]
fn test_credits_config_validation_bounds() {
    let base: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": "https://mainnet.base.org",
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111"
    }))
    .unwrap();
    assert!(base.validate().is_ok());

    // scan_interval_secs: 1..=3_600
    let mut cfg = base.clone();
    cfg.scan_interval_secs = 0;
    assert!(cfg.validate().unwrap_err().contains("scan_interval_secs"));
    cfg.scan_interval_secs = 3_601;
    assert!(cfg.validate().unwrap_err().contains("scan_interval_secs"));
    cfg.scan_interval_secs = 3_600;
    assert!(cfg.validate().is_ok());

    // checkout_order_window_secs: 1..=86_400
    let mut cfg = base.clone();
    cfg.checkout_order_window_secs = 0;
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("checkout_order_window_secs")
    );
    cfg.checkout_order_window_secs = 86_401;
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("checkout_order_window_secs")
    );
    cfg.checkout_order_window_secs = 86_400;
    assert!(cfg.validate().is_ok());

    // ttl_days: non-empty and each in 1..=36_500
    let mut cfg = base.clone();
    cfg.ttl_days = Vec::new();
    assert!(cfg.validate().unwrap_err().contains("ttl_days"));
    cfg.ttl_days = vec![7, 0];
    assert!(cfg.validate().unwrap_err().contains("ttl_days[1]"));
    cfg.ttl_days = vec![36_501];
    assert!(cfg.validate().unwrap_err().contains("ttl_days[0]"));
    cfg.ttl_days = vec![1, 36_500];
    assert!(cfg.validate().is_ok());

    // ignored_transfer_senders: <= 64 and no case-insensitive duplicates
    let mut cfg = base;
    cfg.ignored_transfer_senders = vec![
        "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
    ];
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("ignored_transfer_senders[1]")
    );

    cfg.ignored_transfer_senders = (1u64..=65).map(|i| format!("0x{i:040x}")).collect();
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("ignored_transfer_senders")
    );

    cfg.ignored_transfer_senders.pop();
    assert!(cfg.validate().is_ok());
}

#[test]
fn test_credits_rpc_url_rejects_non_loopback_http() {
    assert!(credits::canonical_rpc_url_key("https://rpc.example.com/v1").is_some());
    assert!(credits::canonical_rpc_url_key("http://127.0.0.1:8545/rpc").is_some());
    assert!(credits::canonical_rpc_url_key("http://[::1]:8545/rpc").is_some());
    assert!(credits::canonical_rpc_url_key("http://localhost:8545/rpc").is_some());
    assert!(credits::canonical_rpc_url_key("http://rpc.example.com/v1").is_none());
    assert!(credits::canonical_rpc_url_key("http://10.0.0.5:8545/rpc").is_none());
}
