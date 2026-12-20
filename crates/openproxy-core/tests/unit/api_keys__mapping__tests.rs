use super::*;
use openproxy_db::testing::open_in_memory;

#[test]
fn corrupt_provider_filter_json_fails_closed() {
    let conn = open_in_memory();
    conn.execute(
        "INSERT INTO api_keys (id, key_hash, key_prefix, label, scopes_json, is_active, blacklisted_providers_json) \
         VALUES (1, 'h1', 'op_', 'k1', '[\"chat\"]', 1, 'not-valid-json')",
        [],
    )
    .unwrap();

    let res = conn.query_row(
        "SELECT id, key_hash, key_prefix, label, scopes_json, allowed_models_json, allowed_combos_json, \
                is_active, revoked_at, expires_at, last_used_at, created_at, created_by, \
                blacklisted_providers_json, blacklisted_models_json, only_whitelisted, \
                allowed_providers_json, zdr \
         FROM api_keys WHERE id = 1",
        [],
        row_to_api_key,
    );
    assert!(
        res.is_err(),
        "corrupt blacklisted_providers_json must fail closed"
    );

    conn.execute(
        "UPDATE api_keys SET blacklisted_providers_json = NULL, allowed_providers_json = '{bad' WHERE id = 1",
        [],
    )
    .unwrap();
    let res2 = conn.query_row(
        "SELECT id, key_hash, key_prefix, label, scopes_json, allowed_models_json, allowed_combos_json, \
                is_active, revoked_at, expires_at, last_used_at, created_at, created_by, \
                blacklisted_providers_json, blacklisted_models_json, only_whitelisted, \
                allowed_providers_json, zdr \
         FROM api_keys WHERE id = 1",
        [],
        row_to_api_key,
    );
    assert!(
        res2.is_err(),
        "corrupt allowed_providers_json must fail closed"
    );
}
