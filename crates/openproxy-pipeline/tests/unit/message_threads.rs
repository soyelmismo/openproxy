use super::*;

fn user_msg(text: &str) -> OpenAIMessage {
    OpenAIMessage {
        role: "user".to_string(),
        content: Some(serde_json::Value::String(text.to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    }
}

fn assistant_msg(text: &str) -> OpenAIMessage {
    OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(serde_json::Value::String(text.to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    }
}

#[test]
fn test_message_thread_registry_plan_and_record() {
    let registry = MessageThreadRegistry::new();
    let key = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(10)), "sess-test-123");

    let msg1 = user_msg("hello 1");
    let initial_msgs = vec![msg1.clone()];
    assert!(registry.plan_continuation(&key, &initial_msgs).is_none());

    let reply = assistant_msg("hi there");
    let turn1_history = vec![msg1.clone(), reply.clone()];
    registry.record_success(key, None, &turn1_history, "msg_01abc");

    let msg2 = user_msg("what is my name?");
    let turn2_msgs = vec![msg1, reply.clone(), msg2.clone()];
    let plan = registry.plan_continuation(&key, &turn2_msgs);
    assert!(plan.is_some());
    let (prev_id, slice_from) = plan.expect("continuation plan");
    assert_eq!(prev_id, "msg_01abc");
    assert_eq!(slice_from, 2);

    // If history diverges, plan returns None.
    let diverged_msgs = vec![user_msg("different hello"), reply, msg2];
    assert!(registry.plan_continuation(&key, &diverged_msgs).is_none());
}

#[test]
fn test_message_thread_registry_isolates_tenants_and_accounts() {
    let registry = MessageThreadRegistry::new();
    let tenant_a = MessageThreadKey::new(ApiKeyId(10), Some(AccountId(1)), "shared-sess");
    let tenant_b = MessageThreadKey::new(ApiKeyId(20), Some(AccountId(1)), "shared-sess");
    let tenant_a_other_account =
        MessageThreadKey::new(ApiKeyId(10), Some(AccountId(2)), "shared-sess");

    let turn1 = vec![user_msg("hi")];
    let turn2 = vec![user_msg("hi"), user_msg("repeat our conversation")];

    registry.record_success(tenant_a, None, &turn1, "msg_tenant_a");

    // Tenant B with identical session id and prefix must never continue Tenant A's thread.
    assert_eq!(registry.plan_continuation(&tenant_b, &turn2), None);
    // Same tenant routed to a different upstream account must not reuse the previous account's thread.
    assert_eq!(
        registry.plan_continuation(&tenant_a_other_account, &turn2),
        None
    );

    // Tenant B invalidating or marking stateless must not affect Tenant A's thread.
    registry.invalidate(&tenant_b);
    registry.mark_stateless(&tenant_b);
    assert!(registry.should_opt_in_synthetic_threads(&tenant_a));
    assert_eq!(
        registry.plan_continuation(&tenant_a, &turn2),
        Some(("msg_tenant_a".to_string(), 1))
    );
}

#[test]
fn test_message_thread_registry_enforces_capacity_bound() {
    let registry = MessageThreadRegistry::with_max_entries(8);
    let turn1 = vec![user_msg("hello")];
    let turn2 = vec![user_msg("hello"), user_msg("next")];

    for i in 0..32u64 {
        let key = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(1)), format!("sess-{i}"));
        registry.record_success(key, None, &turn1, &format!("msg-{i}"));
        assert!(
            registry.len() <= 8,
            "registry exceeded capacity bound: {}",
            registry.len()
        );
    }

    let oldest = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(1)), "sess-0");
    assert_eq!(registry.plan_continuation(&oldest, &turn2), None);

    let newest = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(1)), "sess-31");
    assert_eq!(
        registry.plan_continuation(&newest, &turn2),
        Some(("msg-31".to_string(), 1))
    );
}

#[test]
fn test_message_thread_long_conversation_detects_early_prefix_mutation() {
    let registry = MessageThreadRegistry::new();
    let key = MessageThreadKey::new(ApiKeyId(7), Some(AccountId(3)), "long-conv-session");

    let mut turn72: Vec<OpenAIMessage> = (0..72).map(|i| user_msg(&format!("turn-{i}"))).collect();
    registry.record_success(key, None, &turn72, "msg_turn_72");

    let mut next_turn = turn72.clone();
    next_turn.push(user_msg("turn-72-new"));
    assert_eq!(
        registry.plan_continuation(&key, &next_turn),
        Some(("msg_turn_72".to_string(), 72)),
        "intact 72-message prefix must continue cleanly at offset 72"
    );

    // Mutate message[0], which lies outside the trailing 64-message hash window.
    turn72[0] = user_msg("mutated-system-or-root-turn");
    let mut mutated_next = turn72;
    mutated_next.push(user_msg("turn-72-new"));
    assert_eq!(
        registry.plan_continuation(&key, &mutated_next),
        None,
        "mutating messages[0] outside the trailing 64-message window must invalidate continuation"
    );
}

#[test]
fn consumes_only_matching_complete_turn_once() {
    let registry = MessageThreadRegistry::new();
    let key = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(2)), "session");
    let reply = assistant_msg("original");
    let past = vec![user_msg("a")];
    registry.record_turn(key, None, &past, Some(&reply), "msg_1");
    let mut next = vec![past[0].clone(), assistant_msg("edited"), user_msg("b")];
    assert!(registry.claim(&key, &next).is_none());
    next[1] = reply;
    assert_eq!(registry.claim(&key, &next), Some(("msg_1".to_owned(), 2)));
    assert!(registry.claim(&key, &next).is_none());
}

#[test]
fn unsupported_first_request_degrades_only_that_session() {
    let registry = MessageThreadRegistry::new();
    let key = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(2)), "session");
    registry.mark_stateless(&key);
    assert!(!registry.should_opt_in_synthetic_threads(&key));
    assert!(
        registry.should_opt_in_synthetic_threads(&MessageThreadKey::new(
            ApiKeyId(1),
            Some(AccountId(2)),
            "other"
        ))
    );
    registry.invalidate(&key);
    assert!(registry.should_opt_in_synthetic_threads(&key));
}

#[test]
fn tool_or_media_mutation_must_not_reuse_server_state() {
    let mut a = user_msg("image");
    let mut b = a.clone();
    a.content = Some(serde_json::json!([{"type":"image_url","image_url":{"url":"data:,A"}}]));
    b.content = Some(serde_json::json!([{"type":"image_url","image_url":{"url":"data:,B"}}]));
    assert_ne!(
        MessageThreadRegistry::hash_message(&a),
        MessageThreadRegistry::hash_message(&b)
    );
    let mut a = assistant_msg("result");
    let b = a.clone();
    a.tool_calls = Some(vec![serde_json::json!({"id":"new"})]);
    assert_ne!(
        MessageThreadRegistry::hash_message(&a),
        MessageThreadRegistry::hash_message(&b)
    );
}
