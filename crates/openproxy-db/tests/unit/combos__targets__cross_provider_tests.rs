use super::*;
use crate::testing::open_in_memory;

#[test]
fn add_target_rejects_account_from_different_provider() {
    let conn = open_in_memory();
    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, rate_limit_scope) VALUES
            ('prov_a', 'Prov A', 'https://a.example', 'bearer', 'openai', 'account'),
            ('prov_b', 'Prov B', 'https://b.example', 'bearer', 'openai', 'account');
         INSERT INTO accounts (id, provider_id, label, auth_type, active) VALUES
            (10, 'prov_a', 'Acc A', 'api_key', 1),
            (20, 'prov_b', 'Acc B', 'api_key', 1);
         INSERT INTO models (id, provider_id, model_id, display_name, target_format) VALUES
            (100, 'prov_a', 'gpt-a', 'GPT A', 'openai');
         INSERT INTO combos (id, name, strategy) VALUES (1, 'combo-1', 'priority');",
    )
    .unwrap();

    let err = add_target(
        &conn,
        AddTargetInput {
            combo_id: ComboId(1),
            provider_id: ProviderId::from("prov_a"),
            account_id: Some(AccountId(20)),
            model_row_id: Some(ModelRowId(100)),
            sub_combo_id: None,
            priority_order: 1,
            description: None,
            selected_accounts: None,
            client_profile: None,
            reserve: false,
        },
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("belongs to provider 'prov_b'"),
        "expected cross-provider rejection, got: {err}"
    );

    let err_selected = add_target(
        &conn,
        AddTargetInput {
            combo_id: ComboId(1),
            provider_id: ProviderId::from("prov_a"),
            account_id: None,
            model_row_id: Some(ModelRowId(100)),
            sub_combo_id: None,
            priority_order: 1,
            description: None,
            selected_accounts: Some(vec![AccountId(10), AccountId(20)]),
            client_profile: None,
            reserve: false,
        },
    )
    .unwrap_err();
    assert!(
        err_selected
            .to_string()
            .contains("belongs to provider 'prov_b'"),
        "expected cross-provider selected_accounts rejection, got: {err_selected}"
    );

    let ok = add_target(
        &conn,
        AddTargetInput {
            combo_id: ComboId(1),
            provider_id: ProviderId::from("prov_a"),
            account_id: Some(AccountId(10)),
            model_row_id: Some(ModelRowId(100)),
            sub_combo_id: None,
            priority_order: 1,
            description: None,
            selected_accounts: Some(vec![AccountId(10)]),
            client_profile: None,
            reserve: false,
        },
    );
    assert!(ok.is_ok(), "same-provider account should succeed: {ok:?}");
}

#[test]
fn expand_account_rotation_skips_cross_provider_pinned_account() {
    let conn = open_in_memory();
    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, rate_limit_scope) VALUES
            ('prov_a', 'Prov A', 'https://a.example', 'bearer', 'openai', 'account'),
            ('prov_b', 'Prov B', 'https://b.example', 'bearer', 'openai', 'account');
         INSERT INTO accounts (id, provider_id, label, auth_type, active) VALUES
            (20, 'prov_b', 'Acc B', 'api_key', 1);
         INSERT INTO models (id, provider_id, model_id, display_name, target_format) VALUES
            (100, 'prov_a', 'gpt-a', 'GPT A', 'openai');
         INSERT INTO combos (id, name, strategy) VALUES (1, 'combo-1', 'priority');
         INSERT INTO combo_targets (id, combo_id, provider_id, account_id, model_row_id, priority_order) VALUES
            (500, 1, 'prov_a', 20, 100, 1);",
    )
    .unwrap();

    let targets = crate::combos::list_targets(&conn, ComboId(1)).unwrap();
    let expanded = crate::combos::expand_account_rotation(&conn, targets).unwrap();
    assert!(
        expanded.is_empty(),
        "cross-provider pinned account must be dropped during account rotation, got: {expanded:?}"
    );
}
