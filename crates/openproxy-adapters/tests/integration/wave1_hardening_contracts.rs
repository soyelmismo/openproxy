//! Dedicated Wave 3 regression contracts for Wave 1 hardening in `openproxy-adapters`.

use openproxy_adapters::adapters::kiro_ai::kiro_runtime_url;
use openproxy_adapters::adapters::thought_signature_cache::{
    cache_thought_signature_scoped, get_cached_thought_signature_scoped,
};
use openproxy_adapters::schema_cleaner::clean_json_schema;
use serde_json::json;

#[test]
fn kiro_runtime_url_rejects_region_injection_and_falls_back_safely() {
    let valid = kiro_runtime_url("us-west-2");
    assert!(
        valid.starts_with("https://") && valid.contains(".us-west-2.amazonaws.com/"),
        "got {valid}"
    );

    for evil in [
        "us-east-1.attacker.example#",
        "../evil",
        "us-east-1?x=1",
        "us-east-1/foo",
        "US-EAST-1",
        "",
    ] {
        let url = kiro_runtime_url(evil);
        assert!(
            url.starts_with("https://")
                && url.contains(".us-east-1.amazonaws.com/")
                && !url.contains("attacker")
                && !url.contains("evil"),
            "evil region {evil:?} produced unexpected url {url}"
        );
    }
}

#[test]
fn thought_signature_cache_isolates_distinct_scopes() {
    let call_id = "call_wave3_scope_isolation_test";
    let sig_a = "real_sig_account_alpha_1234567890";
    let sig_b = "real_sig_account_beta_0987654321";

    cache_thought_signature_scoped("acct-alpha", call_id, sig_a);
    cache_thought_signature_scoped("acct-beta", call_id, sig_b);

    assert_eq!(
        get_cached_thought_signature_scoped("acct-alpha", call_id).as_deref(),
        Some(sig_a)
    );
    assert_eq!(
        get_cached_thought_signature_scoped("acct-beta", call_id).as_deref(),
        Some(sig_b)
    );
    assert_eq!(
        get_cached_thought_signature_scoped("acct-gamma", call_id),
        None
    );
}

#[test]
fn schema_cleaner_breaks_ref_cycles_without_overflow() {
    let mut schema = json!({
        "$defs": {
            "NodeA": {
                "type": "object",
                "properties": { "b": { "$ref": "#/$defs/NodeB" } }
            },
            "NodeB": {
                "type": "object",
                "properties": { "a": { "$ref": "#/$defs/NodeA" } }
            }
        },
        "$ref": "#/$defs/NodeA"
    });
    clean_json_schema(&mut schema);
    assert!(schema.is_object());
}

#[test]
fn schema_cleaner_bounds_exponential_ref_fanout() {
    let mut defs = serde_json::Map::new();
    for i in 0..18 {
        let next = format!("#/$defs/L{}", i + 1);
        defs.insert(
            format!("L{i}"),
            json!({
                "type": "object",
                "properties": {
                    "left": { "$ref": next },
                    "right": { "$ref": format!("#/$defs/L{}", i + 1) }
                }
            }),
        );
    }
    defs.insert("L18".to_string(), json!({ "type": "string" }));

    let mut schema = json!({
        "$defs": defs,
        "$ref": "#/$defs/L0"
    });
    clean_json_schema(&mut schema);
    assert!(schema.is_object());
}
