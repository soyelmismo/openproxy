use super::*;

use openproxy_db::MasterKey;
use rusqlite::Connection;

fn fresh_conn() -> Connection {
    // private in-memory DB: bypasses DbPool's long-held writer guard
    let mut conn = Connection::open_in_memory().expect("in-memory rusqlite conn");
    openproxy_db::migrations::run(&mut conn).expect("migrations");
    conn
}

fn sample_dar(device_code: &str, user_code: &str) -> crate::oauth::DeviceAuthorizationResponse {
    crate::oauth::DeviceAuthorizationResponse {
        device_code: device_code.into(),
        user_code: user_code.into(),
        verification_uri: "https://example.com/activate".into(),
        verification_uri_complete: None,
        expires_in: Some(60),
        interval: Some(5),
    }
}

#[test]
fn hash_is_deterministic_and_opaque() {
    let a = device_code_hash("DEV-1");
    let b = device_code_hash("DEV-1");
    assert_eq!(a, b);
    assert_ne!(a, "DEV-1", "the hash must not contain the code");
    assert_eq!(a.len(), 64, "sha256 hex");
}

#[test]
fn seal_round_trips_and_binds_to_the_column() {
    let mk = MasterKey::generate().unwrap();
    let sealed = seal_device_code("DEV-SECRET", &mk).unwrap();
    assert_eq!(
        reveal_device_code(&sealed, &mk).as_deref(),
        Some("DEV-SECRET")
    );
    // A blob replayed into another column must not open.
    let other = mk.encrypt_ctx("DEV-SECRET", "some.other.column").unwrap();
    let other_b64 = base64::engine::general_purpose::STANDARD.encode(other);
    assert_eq!(reveal_device_code(&other_b64, &mk), None);
}

#[test]
fn stored_row_never_contains_the_plaintext() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    create_ticket(
        &conn,
        &mk,
        "kiro",
        &sample_dar("DEV-PLAINTEXT-CHECK", "U-1"),
    )
    .expect("create");
    let raw: String = conn
        .query_row(
            "SELECT provider || '|' || device_code_hash || '|' || device_code_encrypted
                   || '|' || user_code
                FROM oauth_device_tickets LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !raw.contains("DEV-PLAINTEXT-CHECK"),
        "no column may hold the plaintext device code: {raw}"
    );
}

#[test]
fn create_then_lookup_is_active_and_recovers_the_code() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    let id = create_ticket(&conn, &mk, "kiro", &sample_dar("DEV-1", "USER-1")).expect("create");
    assert!(id > 0);
    let status = lookup_active(&conn, &mk, "DEV-1").expect("lookup");
    let TicketStatus::Active(t) = status else {
        panic!("expected Active, got {status:?}");
    };
    assert_eq!(t.provider, "kiro");
    assert_eq!(t.user_code, "USER-1");
    assert_eq!(t.device_code, "DEV-1", "sealed blob must be recoverable");
    assert!(t.account_id.is_none());
    assert!(t.consumed_at.is_none());
}

#[test]
fn create_is_idempotent_on_device_code() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    let id1 = create_ticket(&conn, &mk, "kiro", &sample_dar("DEV-2", "USER-A")).expect("create");
    let id2 = create_ticket(&conn, &mk, "kiro", &sample_dar("DEV-2", "USER-B")).expect("create");
    assert_eq!(id1, id2, "same device_code must yield same row id");
}

#[test]
fn lookup_unknown_returns_unknown() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    let status = lookup_active(&conn, &mk, "NEVER-EXISTED").expect("lookup");
    let TicketStatus::Unknown = status else {
        panic!("expected Unknown, got {status:?}");
    };
}

#[test]
fn mark_consumed_blocks_subsequent_lookup() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    create_ticket(&conn, &mk, "kiro", &sample_dar("DEV-3", "USER-3")).expect("create");
    mark_consumed(&conn, "DEV-3").expect("consume");
    let status = lookup_active(&conn, &mk, "DEV-3").expect("lookup");
    let TicketStatus::Consumed = status else {
        panic!("expected Consumed, got {status:?}");
    };
}

#[test]
fn mark_consumed_twice_errors() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    create_ticket(&conn, &mk, "kiro", &sample_dar("DEV-4", "USER-4")).expect("create");
    mark_consumed(&conn, "DEV-4").expect("first consume");
    let res = mark_consumed(&conn, "DEV-4");
    // The raw OAuth body reaches these helpers, so a missing parameter must
    // reach the caller as a typed error rather than a panic.
    let Err(CoreError::NotFound { .. }) = res else {
        panic!("expected NotFound on double consume, got {res:?}");
    };
}

#[test]
fn expired_ticket_returns_expired_status() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    // bypass the create_ticket clamp by inserting directly with an
    // expires_at in the past (hash + sealed blob, like the real writer)
    let sealed = seal_device_code("DEV-EXPIRED", &mk).unwrap();
    conn.execute(
        "INSERT INTO oauth_device_tickets
             (provider, device_code_hash, device_code_encrypted, user_code, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            "kiro",
            device_code_hash("DEV-EXPIRED"),
            sealed,
            "USER-X",
            "2000-01-01T00:00:00Z"
        ],
    )
    .expect("insert expired");
    let status = lookup_active(&conn, &mk, "DEV-EXPIRED").expect("lookup");
    let TicketStatus::Expired = status else {
        panic!("expected Expired, got {status:?}");
    };
}

#[test]
fn cleanup_expired_deletes_old_rows() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    let seal = |dc: &str| seal_device_code(dc, &mk).unwrap();
    conn.execute(
        "INSERT INTO oauth_device_tickets
             (provider, device_code_hash, device_code_encrypted, user_code, expires_at, created_at)
         VALUES ('kiro', ?1, ?2, 'U-1', '2000-01-01T00:00:00Z', '2000-01-01T00:00:00Z'),
                ('kiro', ?3, ?4, 'U-2', '2000-01-01T00:00:00Z', '2000-01-01T00:00:00Z'),
                ('kiro', ?5, ?6, 'U-3', '2099-01-01T00:00:00Z',
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        params![
            device_code_hash("OLD-1"),
            seal("OLD-1"),
            device_code_hash("OLD-2"),
            seal("OLD-2"),
            device_code_hash("FUT-1"),
            seal("FUT-1"),
        ],
    )
    .expect("insert");
    let n = cleanup_expired(&conn).expect("cleanup");
    assert_eq!(n, 2, "expected exactly the 2 expired rows deleted");
    assert!(matches!(
        lookup_active(&conn, &mk, "FUT-1").expect("lookup"),
        TicketStatus::Active(_)
    ));
}

#[test]
fn expires_in_above_hard_ttl_is_clamped() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    // expires_in = 24h must clamp to HARD_TTL_SECS (10 min).
    let dar = crate::oauth::DeviceAuthorizationResponse {
        device_code: "DEV-CLAMP".into(),
        user_code: "USER-CLAMP".into(),
        verification_uri: "https://example.com".into(),
        verification_uri_complete: None,
        expires_in: Some(86_400),
        interval: Some(5),
    };
    create_ticket(&conn, &mk, "kiro", &dar).expect("create");
    let status = lookup_active(&conn, &mk, "DEV-CLAMP").expect("lookup");
    let TicketStatus::Active(t) = status else {
        panic!("expected Active, got {status:?}");
    };
    let dt = openproxy_types::timestamp::parse_timestamp(&t.expires_at)
        .expect("parse expires_at")
        .with_timezone(&chrono::Utc);
    let lifetime_secs = (dt - chrono::Utc::now()).num_seconds();
    assert!(
        lifetime_secs <= HARD_TTL_SECS + 2, // +2 for clock skew
        "expires_in=86400 must clamp to <= {HARD_TTL_SECS} sec; got {lifetime_secs}"
    );
}

#[test]
fn tampered_blob_fails_closed_but_state_survives() {
    // A row whose sealed blob was corrupted must not break the poll
    // state machine: the ticket still classifies, the code field is
    // simply not recoverable.
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    let other_key = MasterKey::generate().unwrap();
    let sealed_with_other_key = seal_device_code("DEV-5", &other_key).unwrap();
    conn.execute(
        "INSERT INTO oauth_device_tickets
             (provider, device_code_hash, device_code_encrypted, user_code, expires_at)
         VALUES ('kiro', ?1, ?2, 'U-5', '2099-01-01T00:00:00Z')",
        params![device_code_hash("DEV-5"), sealed_with_other_key],
    )
    .unwrap();
    let status = lookup_active(&conn, &mk, "DEV-5").expect("lookup");
    let TicketStatus::Active(t) = status else {
        panic!("expected Active, got {status:?}");
    };
    assert_eq!(
        t.device_code, "",
        "an unopenable blob must not surface the plaintext"
    );
}

#[test]
fn expires_in_overflow_values_clamp_without_panic() {
    let conn = fresh_conn();
    let mk = MasterKey::generate().unwrap();
    for (idx, huge_expires_in) in [u64::MAX, 10_000_000_000_000_000_000u64]
        .into_iter()
        .enumerate()
    {
        let dev_code = format!("DEV-OVERFLOW-{idx}");
        let dar = crate::oauth::DeviceAuthorizationResponse {
            device_code: dev_code.clone(),
            user_code: format!("USER-OVF-{idx}"),
            verification_uri: "https://example.com".into(),
            verification_uri_complete: None,
            expires_in: Some(huge_expires_in),
            interval: Some(5),
        };
        create_ticket(&conn, &mk, "kiro", &dar).expect("create must not panic on huge u64");
        let status = lookup_active(&conn, &mk, &dev_code).expect("lookup");
        let TicketStatus::Active(t) = status else {
            panic!("expected Active for {dev_code}, got {status:?}");
        };
        let dt = openproxy_types::timestamp::parse_timestamp(&t.expires_at)
            .expect("parse expires_at")
            .with_timezone(&chrono::Utc);
        let lifetime_secs = (dt - chrono::Utc::now()).num_seconds();
        assert!(
            (0..=HARD_TTL_SECS + 2).contains(&lifetime_secs),
            "huge expires_in ({huge_expires_in}) must clamp to 0..={HARD_TTL_SECS}; got {lifetime_secs}"
        );
    }
}
