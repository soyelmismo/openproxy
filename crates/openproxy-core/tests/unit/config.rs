use super::*;

#[test]
fn default_config_is_valid() {
    let cfg = AppConfig::default();
    assert_eq!(cfg.racing.max_race_size, 8);
    assert_eq!(cfg.timeouts.idle_chunk_ms, 120_000);
    assert_eq!(cfg.retries.max_attempts, 3);
    assert_eq!(cfg.server.admin_bind, None);
    assert_eq!(cfg.storage.reader_count, 0);
    assert!(cfg.validate().is_ok());
}

#[test]
fn separated_admin_and_reader_limits_are_validated() {
    let mut cfg = AppConfig::default();
    cfg.server.admin_bind = Some("127.0.0.1:8788".into());
    cfg.storage.reader_count = 4;
    assert!(cfg.validate().is_ok());
    cfg.storage.reader_count = 33;
    assert!(cfg.validate().is_err());
    cfg.storage.reader_count = 0;
    cfg.server.admin_bind = Some(cfg.server.bind.clone());
    assert!(cfg.validate().is_err());
}

/// A valid credits section passes; every money-path typo the matcher or
/// the scanner would otherwise silently absorb must fail the load
/// (audit round 2, V-02/A4-07).
#[test]
fn credits_money_path_numbers_are_validated_at_load() {
    let mut cfg = AppConfig {
        credits: Some(openproxy_types::config::CreditsConfig {
            rpc_url: "https://base.example".into(),
            usdc_address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".into(),
            collector_address: "0x12c7ab78f21ba0253a21d34a0151d44ddb824950".into(),
            payment_window_minutes: 15,
            scan_interval_secs: 30,
            ttl_days: vec![7, 30],
            chain_id: 8453,
            max_block_chunk: 500,
            payment_tolerance_units: 250_000,
            ignored_transfer_senders: Vec::new(),
            rpc_fallbacks: Vec::new(),
            checkout_order_creations_per_ip: 30,
            checkout_order_window_secs: 600,
            checkout_poll_per_ip_per_min: 240,
        }),
        ..AppConfig::default()
    };
    assert!(cfg.validate().is_ok(), "a sane credits section must load");

    // A giant tolerance would let one near-worthless transfer pay any
    // live order: rejected instead of silently repricing every plan.
    cfg.credits.as_mut().unwrap().payment_tolerance_units = i64::MAX;
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().payment_tolerance_units = -1;
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().payment_tolerance_units = 250_000;

    // A negative tolerance is clamped by the matcher, but a chunk the
    // node always rejects wedges the cursor: fail the load instead.
    cfg.credits.as_mut().unwrap().max_block_chunk = 0;
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().max_block_chunk = 1_000_000;
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().max_block_chunk = 500;

    // A truncated collector address becomes an eth_getLogs topic that
    // matches nothing: the funnel looks empty instead of broken.
    cfg.credits.as_mut().unwrap().collector_address = "0x1234".into();
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().collector_address =
        "0x12c7ab78f21ba0253a21d34a0151d44ddb824950".into();

    // Zero window / zero interval / zero admission budgets are typos.
    cfg.credits.as_mut().unwrap().payment_window_minutes = 0;
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().payment_window_minutes = 1_441;
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().payment_window_minutes = 15;
    cfg.credits.as_mut().unwrap().scan_interval_secs = 0;
    assert!(cfg.validate().is_err());
    cfg.credits.as_mut().unwrap().scan_interval_secs = 30;
    cfg.credits
        .as_mut()
        .unwrap()
        .checkout_order_creations_per_ip = 0;
    assert!(cfg.validate().is_err());
    cfg.credits
        .as_mut()
        .unwrap()
        .checkout_order_creations_per_ip = 30;

    assert!(cfg.validate().is_ok(), "restored values must load again");
}

#[test]
fn load_example_config() {
    let path =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config.example.toml");
    let cfg = AppConfig::load(&path).expect("config.example.toml must load");
    assert_eq!(cfg.racing.default_race_size, 1);
    assert_eq!(cfg.timeouts.ttft_ms, 6_000);
}

#[test]
fn expand_home_dir() {
    let cfg = AppConfig::default();
    let p = cfg.expanded_database_path();
    if let Ok(home) = std::env::var("HOME")
        && cfg.storage.database_path.starts_with("~/")
    {
        assert!(
            p.starts_with(&home),
            "expected to start with home dir, got {p:?}"
        );
    }
}
