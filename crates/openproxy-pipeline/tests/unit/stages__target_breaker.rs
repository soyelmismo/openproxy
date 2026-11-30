use super::*;
use openproxy_adapters::adapters::devin::DevinQuotaKind;

fn devin_err(status: u16, body: &str) -> CoreError {
    CoreError::UpstreamError {
        status,
        provider: "devin".into(),
        model: "m".into(),
        body: body.into(),
        is_proxy_rotated: false,
        class: crate::error_classification::classify_upstream_error(status, body),
        is_hard_skip: false,
    }
}

#[test]
fn devin_quota_kind_matches_explicit_window_exhaustion() {
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(
                429,
                "devin upstream error (resource_exhausted): daily quota exhausted"
            ),
            429,
            "devin"
        ),
        Some(DevinQuotaKind::Daily)
    );
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(
                429,
                "devin upstream error (resource_exhausted): Weekly quota exhausted"
            ),
            429,
            "devin"
        ),
        Some(DevinQuotaKind::Weekly)
    );
    // Weekly wins when both periods are named.
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(
                429,
                "devin upstream error (resource_exhausted): daily and weekly quota exhausted"
            ),
            429,
            "devin"
        ),
        Some(DevinQuotaKind::Weekly)
    );
}

#[test]
fn devin_quota_kind_rejects_non_window_messages() {
    // Monthly ACU exhaustion is not a daily/weekly window.
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(
                429,
                "devin upstream error (resource_exhausted): monthly acu quota exhausted"
            ),
            429,
            "devin"
        ),
        None
    );
    // Generic rate limit: no "quota" word.
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(
                429,
                "devin upstream error (resource_exhausted): high demand"
            ),
            429,
            "devin"
        ),
        None
    );
    // The wrapper's code ("resource_exhausted") must not supply the
    // "exhausted" word: raw message lacks it.
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(
                429,
                "devin upstream error (resource_exhausted): weekly quota limit"
            ),
            429,
            "devin"
        ),
        None
    );
    // Non-429 status, non-devin provider, and RateLimited (explicit
    // retry_after_ms takes precedence upstream) never match.
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(400, "devin upstream error (x): daily quota exhausted"),
            400,
            "devin"
        ),
        None
    );
    assert_eq!(
        devin_quota_exhaustion_kind(
            &devin_err(429, "devin upstream error (x): daily quota exhausted"),
            429,
            "other"
        ),
        None
    );
    assert_eq!(
        devin_quota_exhaustion_kind(
            &CoreError::RateLimited {
                provider: "devin".into(),
                retry_after_ms: 1000,
                is_proxy_rotated: false,
            },
            429,
            "devin"
        ),
        None
    );
}

fn account_with_resets(session: Option<&str>, weekly: Option<&str>) -> rusqlite::Connection {
    let conn = openproxy_db::test_db::open_in_memory();
    openproxy_db::test_db::seed_antigravity_provider(&conn);
    conn.execute(
        "INSERT INTO accounts(provider_id, label) VALUES ('antigravity', 'a1')",
        [],
    )
    .expect("insert account");
    conn.execute(
        "UPDATE accounts SET quota_session_reset_at = ?1, quota_weekly_reset_at = ?2 \
         WHERE id = 1",
        rusqlite::params![session, weekly],
    )
    .expect("set resets");
    conn
}

#[test]
fn devin_quota_reset_until_uses_window_reset() {
    let future = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let weekly_future = (chrono::Utc::now() + chrono::Duration::days(3)).to_rfc3339();
    let conn = account_with_resets(Some(&future), Some(&weekly_future));
    let aid = openproxy_types::ids::AccountId(1);

    let daily = devin_quota_reset_until(&conn, aid, DevinQuotaKind::Daily).expect("daily");
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(&daily)
            .unwrap()
            .timestamp(),
        chrono::DateTime::parse_from_rfc3339(&future)
            .unwrap()
            .timestamp()
    );
    let weekly = devin_quota_reset_until(&conn, aid, DevinQuotaKind::Weekly).expect("weekly");
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(&weekly)
            .unwrap()
            .timestamp(),
        chrono::DateTime::parse_from_rfc3339(&weekly_future)
            .unwrap()
            .timestamp()
    );
}

#[test]
fn devin_quota_reset_until_rejects_unusable_resets() {
    let aid = openproxy_types::ids::AccountId(1);
    let future = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let far = (chrono::Utc::now() + chrono::Duration::days(9)).to_rfc3339();

    // Past timestamp.
    let conn = account_with_resets(Some(&past), Some(&future));
    assert_eq!(
        devin_quota_reset_until(&conn, aid, DevinQuotaKind::Daily),
        None
    );
    assert!(devin_quota_reset_until(&conn, aid, DevinQuotaKind::Weekly).is_some());

    // Beyond the 8-day plausibility cap.
    let conn = account_with_resets(Some(&far), None);
    assert_eq!(
        devin_quota_reset_until(&conn, aid, DevinQuotaKind::Daily),
        None
    );

    // Unparseable timestamp.
    let conn = account_with_resets(Some("not-a-date"), None);
    assert_eq!(
        devin_quota_reset_until(&conn, aid, DevinQuotaKind::Daily),
        None
    );

    // Window without a stored reset, and a missing account row.
    let conn = account_with_resets(None, Some(&future));
    assert_eq!(
        devin_quota_reset_until(&conn, aid, DevinQuotaKind::Daily),
        None
    );
    assert_eq!(
        devin_quota_reset_until(
            &conn,
            openproxy_types::ids::AccountId(999),
            DevinQuotaKind::Daily
        ),
        None
    );
}
