use super::*;

#[test]
fn test_deep_nested_combos_alternating_overrides_and_depth_limit() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p_deep', 'Deep Provider', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, context_length, active, custom) VALUES
            (301, 'p_deep', 'model-leaf-512k', 'openai', 512000, 1, 0),
            (302, 'p_deep', 'model-leaf-256k', 'openai', 256000, 1, 0);
         -- Combos hierarchy: 1 -> 2 -> 3 -> 4 -> 5 -> 6 (leaf)
         INSERT INTO combos (id, name, strategy, context_window) VALUES
            (1, 'level_1', 'priority', NULL),
            (2, 'level_2', 'priority', 1000000), -- override 1M (higher than natural 256k -> capped to 256k)
            (3, 'level_3', 'priority', NULL),
            (4, 'level_4', 'priority', 300000),  -- override 300k (higher than natural 256k -> capped to 256k)
            (5, 'level_5', 'priority', NULL),
            (6, 'level_6', 'priority', NULL);
         -- Targets connecting the chain
         INSERT INTO combo_targets (id, combo_id, provider_id, sub_combo_id, priority_order, active) VALUES
            (401, 1, 'p_deep', 2, 1, 1),
            (402, 2, 'p_deep', 3, 1, 1),
            (403, 3, 'p_deep', 4, 1, 1),
            (404, 4, 'p_deep', 5, 1, 1);
         -- Leaf targets on 5: model 256k and model 512k
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, priority_order, active) VALUES
            (405, 5, 'p_deep', 301, 1, 1),
            (406, 5, 'p_deep', 302, 2, 1);"
    ).unwrap();

    // Level 5 natural = min(512k, 256k) = 256k
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(5)).unwrap(),
        Some(256_000)
    );

    // Level 4 override = 300k, FORCED over natural 256k -> 300k
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(4)).unwrap(),
        Some(300_000)
    );

    // Level 3 natural = inherited from level 4 (300k) -> 300k
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(3)).unwrap(),
        Some(300_000)
    );

    // Level 2 override = 1M, FORCED over inherited 300k -> 1M
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(2)).unwrap(),
        Some(1_000_000)
    );

    // Level 1 top-level = inherited 1M (depth 0 to 4 within MAX_SUB_COMBO_DEPTH = 5)
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(1)).unwrap(),
        Some(1_000_000)
    );

    // Level 4 override 64k is forced at level 4, but level 2 still has its own
    // override (1M), which wins over the inherited 64k when bubbling up.
    conn.execute("UPDATE combos SET context_window = 64000 WHERE id = 4", [])
        .unwrap();
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(4)).unwrap(),
        Some(64_000)
    );
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(1)).unwrap(),
        Some(1_000_000)
    );

    // Reset level 4 override: level 4 falls back to its natural 256k leaf value,
    // but level 2's override still wins at the top.
    conn.execute("UPDATE combos SET context_window = NULL WHERE id = 4", [])
        .unwrap();
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(4)).unwrap(),
        Some(256_000)
    );
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(1)).unwrap(),
        Some(1_000_000)
    );

    // Clear level 2's override too: no override anywhere, so the natural
    // leaf minimum (256k) propagates up the whole chain.
    conn.execute("UPDATE combos SET context_window = NULL WHERE id = 2", [])
        .unwrap();
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(1)).unwrap(),
        Some(256_000)
    );

    // Now test depth limit: connect 5 -> 6 -> 7 and put models in 7, making chain 1->2->3->4->5->6->7 (depth 6 > MAX_SUB_COMBO_DEPTH = 5)
    conn.execute("DELETE FROM combo_targets WHERE id IN (405, 406)", [])
        .unwrap();
    conn.execute(
        "INSERT INTO combos (id, name, strategy) VALUES (7, 'level_7', 'priority')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO combo_targets (id, combo_id, provider_id, sub_combo_id, priority_order, active) VALUES (407, 5, 'p_deep', 6, 1, 1)",
        [],
    ).unwrap();
    conn.execute(
        "INSERT INTO combo_targets (id, combo_id, provider_id, sub_combo_id, priority_order, active) VALUES (408, 6, 'p_deep', 7, 1, 1)",
        [],
    ).unwrap();
    conn.execute(
        "INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, priority_order, active) VALUES (409, 7, 'p_deep', 302, 1, 1)",
        [],
    ).unwrap();

    let err = compute_effective_context_window(&conn, ComboId(1)).unwrap_err();
    assert!(err.to_string().contains("max sub-combo depth"));
}

#[test]
fn test_zero_or_empty_subcombos_and_nonpositive_context_lengths() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p_val', 'Validation Provider', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, context_length, active, custom) VALUES
            (501, 'p_val', 'model-valid-256k', 'openai', 256000, 1, 0),
            (502, 'p_val', 'model-zero-cw', 'openai', 0, 1, 0),
            (503, 'p_val', 'model-neg-cw', 'openai', -100, 1, 0);
         INSERT INTO combos (id, name, strategy) VALUES
            (50, 'parent', 'priority'),
            (51, 'empty_sub', 'priority'),
            (52, 'valid_sub', 'priority'),
            (53, 'zero_cw_sub', 'priority');
         -- Sub-combo 52 (valid): active 256k
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, priority_order, active) VALUES
            (601, 52, 'p_val', 501, 1, 1);
         -- Sub-combo 53: zero and negative context lengths
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, priority_order, active) VALUES
            (602, 53, 'p_val', 502, 1, 1),
            (603, 53, 'p_val', 503, 2, 1);
         -- Parent combo 50: references empty_sub (51) and valid_sub (52)
         INSERT INTO combo_targets (id, combo_id, provider_id, sub_combo_id, priority_order, active) VALUES
            (604, 50, 'p_val', 51, 1, 1),
            (605, 50, 'p_val', 52, 2, 1);"
    ).unwrap();

    // 1. Empty sub-combo with 0 targets returns None
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(51)).unwrap(),
        None
    );

    // 2. Sub-combo with 0 or negative context length is filtered out, returns None (not 0 or negative)
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(53)).unwrap(),
        None
    );

    // 3. Parent combo ignores empty_sub (None) and correctly inherits from valid_sub (256k)
    assert_eq!(
        compute_effective_context_window(&conn, ComboId(50)).unwrap(),
        Some(256_000)
    );
}

#[test]
fn test_reconnect_orphan_targets_batch() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p1', 'P1', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, active, custom) VALUES
            (101, 'p1', 'gpt-4o', 'openai', 1, 0),
            (102, 'p1', 'claude-3-5-sonnet', 'openai', 1, 0);
         INSERT INTO combos (id, name, strategy) VALUES
            (1, 'c1', 'priority');
         -- Insert orphan targets with model_row_id = NULL
         INSERT INTO combo_targets (id, combo_id, provider_id, upstream_model_id, priority_order, active) VALUES
            (10, 1, 'p1', 'gpt-4o', 1, 1),
            (11, 1, 'p1', 'claude-3-5-sonnet', 2, 1),
            (12, 1, 'p1', 'gpt-4o', 3, 1);"
    ).unwrap();

    // Batch reconnect empty list
    let affected_empty =
        reconnect_orphan_targets_batch(&conn, &ProviderId::from("p1"), &[]).unwrap();
    assert_eq!(affected_empty, 0);

    // Batch reconnect gpt-4o and claude-3-5-sonnet
    let pairs = [
        (ModelRowId(101), "gpt-4o"),
        (ModelRowId(102), "claude-3-5-sonnet"),
    ];
    let affected = reconnect_orphan_targets_batch(&conn, &ProviderId::from("p1"), &pairs).unwrap();
    assert_eq!(affected, 3);

    let target10 = get_target(&conn, ComboTargetId(10)).unwrap().unwrap();
    assert_eq!(target10.model_row_id, Some(ModelRowId(101)));

    let target11 = get_target(&conn, ComboTargetId(11)).unwrap().unwrap();
    assert_eq!(target11.model_row_id, Some(ModelRowId(102)));

    let target12 = get_target(&conn, ComboTargetId(12)).unwrap().unwrap();
    assert_eq!(target12.model_row_id, Some(ModelRowId(101)));

    // Reconnect when no orphan targets remain
    let affected_no_orphans =
        reconnect_orphan_targets_batch(&conn, &ProviderId::from("p1"), &pairs).unwrap();
    assert_eq!(affected_no_orphans, 0);
}

#[test]
fn test_resolve_combo_accounts_prioritizes_health() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p_health', 'P Health', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
            (500, 'p_health', 'model-a', 'openai', 1);
         INSERT INTO accounts (id, provider_id, label, health_status, priority, api_key_encrypted) VALUES
            (10, 'p_health', 'acc_unhealthy', 'unhealthy', 1, X'010203'),
            (20, 'p_health', 'acc_healthy', 'healthy', 2, X'010203'),
            (30, 'p_health', 'acc_degraded', 'degraded', 1, X'010203');
         INSERT INTO combos (id, name, strategy) VALUES
            (100, 'combo_health_test', 'priority');
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, upstream_model_id, priority_order, active) VALUES
            (1000, 100, 'p_health', 500, 'model-a', 1, 1);"
    ).unwrap();

    let mut visited = Vec::new();
    let targets = resolve_combo_to_targets(&conn, ComboId(100), &mut visited, 0).unwrap();
    let resolved = expand_account_rotation(&conn, targets).unwrap();
    assert_eq!(resolved.len(), 3);
    // Healthy should be first, degraded second, unhealthy third
    assert_eq!(resolved[0].account_id.map(|a| a.0), Some(20));
    assert_eq!(resolved[1].account_id.map(|a| a.0), Some(30));
    assert_eq!(resolved[2].account_id.map(|a| a.0), Some(10));
}

#[test]
fn test_resolve_combo_ignores_deactivated_paused_accounts() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p_pause', 'P Pause', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
            (600, 'p_pause', 'model-p', 'openai', 1);
         INSERT INTO accounts (id, provider_id, label, health_status, priority, api_key_encrypted, active) VALUES
            (201, 'p_pause', 'acc_active_1', 'healthy', 1, X'010203', 1),
            (202, 'p_pause', 'acc_paused', 'healthy', 2, X'010203', 0),
            (203, 'p_pause', 'acc_active_2', 'degraded', 3, X'010203', 1);
         INSERT INTO combos (id, name, strategy) VALUES
            (200, 'combo_pause_test', 'priority');
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, upstream_model_id, priority_order, active) VALUES
            (2000, 200, 'p_pause', 600, 'model-p', 1, 1);"
    ).unwrap();

    let mut visited = Vec::new();
    let targets = resolve_combo_to_targets(&conn, ComboId(200), &mut visited, 0).unwrap();
    let resolved = expand_account_rotation(&conn, targets).unwrap();
    // acc_paused (202) must be excluded from routing!
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].account_id.map(|a| a.0), Some(201));
    assert_eq!(resolved[1].account_id.map(|a| a.0), Some(203));

    // Re-activating account 202 brings it back into routing
    crate::accounts::set_active(&conn, openproxy_types::AccountId(202), true).unwrap();
    let mut visited2 = Vec::new();
    let targets2 = resolve_combo_to_targets(&conn, ComboId(200), &mut visited2, 0).unwrap();
    let resolved2 = expand_account_rotation(&conn, targets2).unwrap();
    assert_eq!(resolved2.len(), 3);
}

#[test]
fn test_account_rotation_intersects_fixed_account_with_selected_accounts() {
    use openproxy_types::AccountId;

    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
            ('p_fixed', 'Fixed', 'https://example.com', 'bearer', 'openai');
         INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
            (500, 'p_fixed', 'model-a', 'openai', 1);
         INSERT INTO accounts (id, provider_id, label, health_status, priority, api_key_encrypted) VALUES
            (10, 'p_fixed', 'fixed', 'healthy', 1, X'010203'),
            (20, 'p_fixed', 'other', 'healthy', 2, X'010203');
         INSERT INTO combos (id, name, strategy) VALUES (100, 'fixed_selection', 'priority');
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, account_id, priority_order) VALUES
            (1000, 100, 'p_fixed', 500, 10, 1);",
    )
    .unwrap();

    for (selection, expected) in [
        (None, vec![Some(AccountId(10))]),
        (Some("[10,20]"), vec![Some(AccountId(10))]),
        (Some("[20]"), vec![]),
        (Some("[]"), vec![]),
    ] {
        update_target_selected_accounts(&conn, ComboTargetId(1000), selection).unwrap();
        let live =
            expand_account_rotation(&conn, list_targets(&conn, ComboId(100)).unwrap()).unwrap();
        let tester = expand_target_with_model_rotation(
            &conn,
            list_targets_with_model(&conn, ComboId(100)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            live.iter().map(|t| t.account_id).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            tester.iter().map(|t| t.account_id).collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn test_clone_combo() {
    let (pool, _path) = fresh_pool();
    let mut conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p_clone', 'P Clone', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
            (700, 'p_clone', 'model-clone', 'openai', 1);
         INSERT INTO combos (id, name, strategy, race_size, context_window) VALUES
            (300, 'my-combo', 'priority', 3, 4096);
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, upstream_model_id, priority_order, active) VALUES
            (3000, 300, 'p_clone', 700, 'model-clone', 1, 1);
         INSERT INTO combo_target_system_prefixes (id, target_id, name, criteria, system_text, active, priority_order) VALUES
            (4000, 3000, 'prefix-1', 'prefix', 'You are helpful', 1, 1);"
    ).unwrap();

    let cloned_id = clone_combo(&mut conn, ComboId(300), None).expect("clone");
    let cloned_combo = get_combo(&conn, cloned_id).unwrap().unwrap();
    assert_eq!(cloned_combo.name, "my-combo-copy");
    assert_eq!(cloned_combo.strategy, Strategy::Priority);
    assert_eq!(cloned_combo.race_size, 3);
    assert_eq!(cloned_combo.context_window, Some(4096));

    let targets = list_targets(&conn, cloned_id).unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].provider_id.as_str(), "p_clone");
    assert_eq!(targets[0].model_row_id.map(|m| m.0), Some(700));

    let prefixes = list_target_system_prefixes(&conn, targets[0].id).unwrap();
    assert_eq!(prefixes.len(), 1);
    assert_eq!(prefixes[0].name, "prefix-1");
    assert_eq!(prefixes[0].system_text, "You are helpful");

    // Cloning again without override should fail due to unique constraint on name
    let dup_err = clone_combo(&mut conn, ComboId(300), None).unwrap_err();
    assert!(
        matches!(dup_err, CoreError::Validation(ref msg) if msg.contains("combo name already exists"))
    );

    // Cloning with custom override name succeeds
    let custom_id =
        clone_combo(&mut conn, ComboId(300), Some("custom-clone")).expect("clone custom");
    let custom_combo = get_combo(&conn, custom_id).unwrap().unwrap();
    assert_eq!(custom_combo.name, "custom-clone");
}

#[test]
fn test_combo_purge_reasoning_crud() {
    let (pool, _path) = fresh_pool();
    let mut conn = pool.writer();
    let id = create_combo(&conn, "purge-test", Strategy::Priority, 1).expect("create");

    // Default is NULL: reasoning is preserved.
    let combo = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(combo.purge_reasoning, None);
    assert_eq!(combo.sanitize_response, None);

    update_sanitize_response(&conn, id, Some(true)).unwrap();
    update_real_model_id(&conn, id, Some("gemini-3.5-flash-lite")).unwrap();
    update_purge_reasoning(&conn, id, Some(true)).unwrap();

    let combo = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(combo.sanitize_response, Some(true));
    assert_eq!(
        combo.real_model_id.as_deref(),
        Some("gemini-3.5-flash-lite")
    );
    assert_eq!(combo.purge_reasoning, Some(true));
    assert_eq!(
        list_combos(&conn)
            .unwrap()
            .iter()
            .find(|c| c.id == id)
            .and_then(|c| c.purge_reasoning),
        Some(true)
    );

    // Cloning preserves the flag.
    let cloned = clone_combo(&mut conn, id, Some("purge-test-copy")).expect("clone");
    assert_eq!(
        get_combo(&conn, cloned).unwrap().unwrap().purge_reasoning,
        Some(true)
    );

    // Clearing writes NULL back: reasoning is passed through again.
    update_purge_reasoning(&conn, id, None).unwrap();
    assert_eq!(get_combo(&conn, id).unwrap().unwrap().purge_reasoning, None);

    // Explicit false is distinct from NULL.
    update_purge_reasoning(&conn, id, Some(false)).unwrap();
    assert_eq!(
        get_combo(&conn, id).unwrap().unwrap().purge_reasoning,
        Some(false)
    );
}

#[test]
fn combo_pricing_is_a_pair_plus_cached_and_survives_a_clone() {
    let (pool, _path) = fresh_pool();
    let mut conn = pool.writer();
    let id = create_combo(&conn, "priced-combo", Strategy::Priority, 1).expect("create");

    update_combo_pricing(&conn, id, Some(0.15), Some(0.6), Some(0.03)).expect("set price");
    let combo = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(combo.pricing_input_per_1m, Some(0.15));
    assert_eq!(combo.pricing_output_per_1m, Some(0.6));
    assert_eq!(combo.pricing_cached_per_1m, Some(0.03));

    // Cloning a combo carries its price: a copy bills the same as the original.
    let cloned = clone_combo(&mut conn, id, Some("priced-combo-copy")).expect("clone");
    let copy = get_combo(&conn, cloned).unwrap().unwrap();
    assert_eq!(copy.pricing_input_per_1m, Some(0.15));
    assert_eq!(copy.pricing_output_per_1m, Some(0.6));
    assert_eq!(copy.pricing_cached_per_1m, Some(0.03));

    // Half a pair is rejected: one side would silently bill at the model rate.
    assert!(update_combo_pricing(&conn, id, Some(2.0), None, None).is_err());
    // A cached rate with no base pair to discount is rejected too.
    assert!(update_combo_pricing(&conn, id, None, None, Some(0.01)).is_err());
    // Negative and non-finite rates are rejected at the source.
    assert!(update_combo_pricing(&conn, id, Some(-1.0), Some(1.0), None).is_err());
    assert!(update_combo_pricing(&conn, id, Some(f64::NAN), Some(1.0), None).is_err());
    assert!(update_combo_pricing(&conn, id, Some(1.0), Some(1.0), Some(f64::INFINITY)).is_err());

    // Clearing the pair restores model-price inheritance and takes the cached
    // rate with it, so no orphaned discount survives.
    update_combo_pricing(&conn, id, None, None, None).expect("clear price");
    let cleared = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(cleared.pricing_input_per_1m, None);
    assert_eq!(cleared.pricing_output_per_1m, None);
    assert_eq!(cleared.pricing_cached_per_1m, None);
}

fn weekday_schedule() -> PricingSchedule {
    use openproxy_types::pricing_schedule::{PeakClock, PeakWindow, PricingRate};
    PricingSchedule {
        timezone: "UTC".to_string(),
        peak: PricingRate {
            input_per_1m: 6.0,
            output_per_1m: 24.0,
            cached_per_1m: Some(3.0),
        },
        off_peak: PricingRate {
            input_per_1m: 2.0,
            output_per_1m: 8.0,
            cached_per_1m: None,
        },
        peak_windows: vec![PeakWindow {
            days: vec![1, 2, 3, 4, 5],
            start: PeakClock::parse("01:00").expect("start"),
            end: PeakClock::parse("04:00").expect("end"),
        }],
        off_peak_dates: Vec::new(),
    }
}

#[test]
fn combo_pricing_schedule_persists_clones_and_clears() {
    let (pool, _path) = fresh_pool();
    let mut conn = pool.writer();
    let id = create_combo(&conn, "scheduled-combo", Strategy::Priority, 1).expect("create");

    update_combo_pricing_schedule(&conn, id, Some(&weekday_schedule())).expect("set schedule");
    let stored = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(stored.pricing_schedule, Some(weekday_schedule()));

    // A legacy flat price is independent of the calendar: setting one must not
    // disable the schedule, and clearing the schedule must reveal it again.
    update_combo_pricing(&conn, id, Some(1.0), Some(2.0), None).expect("set flat price");
    let both = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(both.pricing_schedule, Some(weekday_schedule()));
    assert_eq!(both.pricing_input_per_1m, Some(1.0));

    // Cloning carries the calendar, not a reference to the source row.
    let cloned = clone_combo(&mut conn, id, Some("scheduled-copy")).expect("clone");
    let copy = get_combo(&conn, cloned).unwrap().unwrap();
    assert_eq!(copy.pricing_schedule, Some(weekday_schedule()));
    update_combo_pricing_schedule(&conn, cloned, None).expect("clear copy schedule");
    assert_eq!(
        get_combo(&conn, cloned).unwrap().unwrap().pricing_schedule,
        None
    );
    assert_eq!(
        get_combo(&conn, id).unwrap().unwrap().pricing_schedule,
        Some(weekday_schedule()),
        "clearing the copy must not touch the source"
    );

    // An invalid calendar never reaches the database and never disturbs the
    // stored one: a partial or unbillable tariff would change the bill silently.
    let mut overlapping = weekday_schedule();
    overlapping
        .peak_windows
        .push(overlapping.peak_windows[0].clone());
    assert!(update_combo_pricing_schedule(&conn, id, Some(&overlapping)).is_err());
    assert_eq!(
        get_combo(&conn, id).unwrap().unwrap().pricing_schedule,
        Some(weekday_schedule())
    );

    // Clearing drops the calendar; the flat price stays as the fallback.
    update_combo_pricing_schedule(&conn, id, None).expect("clear schedule");
    let cleared = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(cleared.pricing_schedule, None);
    assert_eq!(cleared.pricing_input_per_1m, Some(1.0));
    assert_eq!(cleared.pricing_output_per_1m, Some(2.0));
}

#[test]
fn compute_effective_max_output_tokens_handles_overrides_cycles_and_depth_limit() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p_out', 'Out Provider', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, max_output_tokens, active, custom) VALUES
            (601, 'p_out', 'model-out-16k', 'openai', 16384, 1, 0),
            (602, 'p_out', 'model-out-64k', 'openai', 65536, 1, 0);
         INSERT INTO combos (id, name, strategy, max_output_tokens) VALUES
            (701, 'root', 'priority', NULL),
            (702, 'mid', 'priority', 8192),
            (703, 'leaf', 'priority', NULL);
         INSERT INTO combo_targets (id, combo_id, provider_id, sub_combo_id, priority_order, active) VALUES
            (710, 701, 'p_out', 702, 1, 1),
            (711, 702, 'p_out', 703, 1, 1);
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, priority_order, active) VALUES
            (712, 703, 'p_out', 601, 1, 1),
            (713, 703, 'p_out', 602, 2, 1);",
    )
    .unwrap();

    // Leaf natural minimum is min(16384, 65536) = 16384; mid override clamps to 8192.
    assert_eq!(
        compute_effective_max_output_tokens(&conn, ComboId(703)).unwrap(),
        Some(16_384)
    );
    assert_eq!(
        compute_effective_max_output_tokens(&conn, ComboId(701)).unwrap(),
        Some(8_192)
    );

    // Clearing mid override exposes natural leaf minimum through root.
    conn.execute(
        "UPDATE combos SET max_output_tokens = NULL WHERE id = 702",
        [],
    )
    .unwrap();
    assert_eq!(
        compute_effective_max_output_tokens(&conn, ComboId(701)).unwrap(),
        Some(16_384)
    );

    // Cycle detection: 703 -> 701 must return Err instead of infinite recursion.
    conn.execute(
        "INSERT INTO combo_targets (id, combo_id, provider_id, sub_combo_id, priority_order, active) VALUES (714, 703, 'p_out', 701, 3, 1)",
        [],
    )
    .unwrap();
    let cycle_err = compute_effective_max_output_tokens(&conn, ComboId(701)).unwrap_err();
    assert!(cycle_err.to_string().contains("cyclic combo detected"));

    // Depth limit: 801 -> 802 -> 803 -> 804 -> 805 -> 806 -> 807 exceeds MAX_SUB_COMBO_DEPTH (5).
    conn.execute_batch(
        "INSERT INTO combos (id, name, strategy) VALUES
            (801, 'd1', 'priority'), (802, 'd2', 'priority'), (803, 'd3', 'priority'),
            (804, 'd4', 'priority'), (805, 'd5', 'priority'), (806, 'd6', 'priority'),
            (807, 'd7', 'priority');
         INSERT INTO combo_targets (id, combo_id, provider_id, sub_combo_id, priority_order, active) VALUES
            (811, 801, 'p_out', 802, 1, 1), (812, 802, 'p_out', 803, 1, 1),
            (813, 803, 'p_out', 804, 1, 1), (814, 804, 'p_out', 805, 1, 1),
            (815, 805, 'p_out', 806, 1, 1), (816, 806, 'p_out', 807, 1, 1);
         INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, priority_order, active) VALUES
            (817, 807, 'p_out', 601, 1, 1);",
    )
    .unwrap();
    let depth_err = compute_effective_max_output_tokens(&conn, ComboId(801)).unwrap_err();
    assert!(depth_err.to_string().contains("max sub-combo depth"));
}

#[test]
fn test_combo_target_reserve_crud_and_clone() {
    let (pool, _path) = fresh_pool();
    let mut conn = pool.writer();

    conn.execute_batch(
        "INSERT INTO providers (id, name, base_url, auth_type, format, active) VALUES
            ('p_res', 'P Res', 'https://example.com', 'none', 'openai', 1);
         INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
            (701, 'p_res', 'm-prim', 'openai', 1),
            (702, 'p_res', 'm-res', 'openai', 1);
         INSERT INTO combos (id, name, strategy, race_size) VALUES
            (301, 'res-combo', 'priority', 1);",
    )
    .unwrap();

    let prim_id = add_target(
        &conn,
        AddTargetInput {
            combo_id: ComboId(301),
            provider_id: ProviderId::new("p_res"),
            account_id: None,
            model_row_id: Some(ModelRowId(701)),
            sub_combo_id: None,
            priority_order: 1,
            description: None,
            selected_accounts: None,
            reserve: false,
            client_profile: None,
        },
    )
    .unwrap();

    let res_id = add_target(
        &conn,
        AddTargetInput {
            combo_id: ComboId(301),
            provider_id: ProviderId::new("p_res"),
            account_id: None,
            model_row_id: Some(ModelRowId(702)),
            sub_combo_id: None,
            priority_order: 2,
            description: None,
            selected_accounts: None,
            reserve: true,
            client_profile: None,
        },
    )
    .unwrap();

    let targets = list_targets(&conn, ComboId(301)).unwrap();
    assert!(!targets.iter().find(|t| t.id == prim_id).unwrap().reserve);
    assert!(targets.iter().find(|t| t.id == res_id).unwrap().reserve);

    update_target_reserve(&conn, prim_id, true).unwrap();
    update_target_reserve(&conn, res_id, false).unwrap();
    let with_models = list_targets_with_model(&conn, ComboId(301)).unwrap();
    assert!(
        with_models
            .iter()
            .find(|t| t.id == prim_id)
            .unwrap()
            .reserve
    );
    assert!(!with_models.iter().find(|t| t.id == res_id).unwrap().reserve);

    let cloned_id = clone_combo(&mut conn, ComboId(301), Some("res-combo-copy")).unwrap();
    let cloned_targets = list_targets(&conn, cloned_id).unwrap();
    assert!(cloned_targets.iter().any(|t| t.reserve));
    assert!(cloned_targets.iter().any(|t| !t.reserve));
}
