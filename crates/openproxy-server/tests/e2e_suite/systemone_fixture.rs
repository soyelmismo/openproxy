#![allow(clippy::expect_used)]

use super::{RecordedRequest, TestHarness};
use openproxy_core::admin::{self, AddTargetInput, CreateComboInput, CreateCustomModelInput};
use openproxy_types::ids::{ModelRowId, ProviderId};
use serde_json::{Value, json};

pub(super) const GEMINI_MODEL: &str = "gemini-decision-1";
const GEMINI_API_KEY: &str = "mock-gemini-key";
pub(super) const PUBLIC_COMBO: &str = "gemini-first";
pub(super) const FALLBACK_MODEL: &str = "mock-jev-fallback";

pub(super) fn priority_combo(name: &str, decision: Option<(String, u64)>) -> CreateComboInput {
    let (priority_mode, decision_model, decision_timeout_ms) = match decision {
        Some((model, timeout)) => (Some("decision".into()), Some(model), Some(timeout)),
        None => (None, None, None),
    };
    CreateComboInput {
        name: name.into(),
        strategy: "priority".into(),
        race_size: None,
        priority_mode,
        decision_model,
        decision_timeout_ms,
        pricing_input_per_1m: None,
        pricing_output_per_1m: None,
        pricing_cached_per_1m: None,
        pricing_schedule: None,
        pricing_discount_pct: None,
        timeout_overrides: None,
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        lkgp_exploration_rate: None,
        selection_window_secs: None,
    }
}

pub(super) async fn gemini_harness() -> (TestHarness, ModelRowId) {
    let harness = TestHarness::new_with_adapter_overrides(|addr, adapters| {
        let gemini = adapters
            .iter_mut()
            .find(|a| a.id().as_str() == "gemini")
            .expect("Gemini adapter");
        // The built-in adapter intentionally ignores the DB URL.
        gemini.config_mut().expect("Gemini config").base_url = format!("http://{addr}/v1beta");
    })
    .await;
    let model = {
        let w = harness.db_pool.writer();
        let provider = ProviderId::new("gemini");
        if openproxy_core::providers::get(&w, &provider)
            .expect("query Gemini provider")
            .is_none()
        {
            admin::create_provider(
                &w,
                admin::CreateProviderInput {
                    id: provider.to_string(),
                    name: "Mock Gemini".into(),
                    base_url: format!("http://{}/v1beta", harness.mock_addr),
                    auth_type: "goog-api-key".into(),
                    format: "gemini".into(),
                    extra_headers_json: None,
                    rate_limit_scope: None,
                    stream_mode: None,
                    prompt_cache_ttl: None,
                    allow_loopback: None,
                },
            )
            .expect("create Gemini provider row");
        }
        admin::create_account(
            &w,
            &harness.master_key,
            admin::CreateAccountInput {
                provider_id: provider.to_string(),
                api_key: Some(GEMINI_API_KEY.into()),
                label: Some("mock-gemini".into()),
                priority: Some(10),
                extra_config_json: None,
            },
        )
        .expect("create Gemini account");
        create_named_model(&w, &provider, GEMINI_MODEL, None, "gemini", "decision")
    };
    (harness, model)
}

pub(super) fn create_model(
    harness: &TestHarness,
    model: &str,
    format: &str,
    model_type: &str,
) -> ModelRowId {
    create_named_model(
        &harness.db_pool.writer(),
        &harness.provider_id,
        model,
        None,
        format,
        model_type,
    )
}

pub(super) fn create_named_model(
    conn: &rusqlite::Connection,
    provider: &ProviderId,
    model: &str,
    display_name: Option<&str>,
    format: &str,
    model_type: &str,
) -> ModelRowId {
    admin::create_custom_model(
        conn,
        CreateCustomModelInput {
            provider_id: provider.to_string(),
            model_id: model.into(),
            display_name: display_name.map(str::to_owned),
            target_format: format.into(),
            ttl_seconds: 3600,
            model_type: Some(model_type.into()),
        },
    )
    .expect("create mock model")
}

pub(super) fn target(
    provider: &ProviderId,
    model: ModelRowId,
    priority: i32,
    description: Option<&str>,
) -> AddTargetInput {
    AddTargetInput {
        provider_id: provider.to_string(),
        account_id: None,
        model_row_id: Some(model),
        sub_combo_id: None,
        priority_order: priority,
        description: description.map(str::to_owned),
        selected_accounts: None,
        reserve: false,
        client_profile: None,
    }
}

pub(super) async fn public_gemini_combo() -> TestHarness {
    let (harness, gemini) = gemini_harness().await;
    {
        let w = harness.db_pool.writer();
        let fallback = create_named_model(
            &w,
            &harness.provider_id,
            FALLBACK_MODEL,
            None,
            "systemone",
            "decision",
        );
        let combo =
            admin::create_combo(&w, &priority_combo(PUBLIC_COMBO, None)).expect("create combo");
        // Insert in reverse order so the test distinguishes priority from insertion order.
        admin::add_target_to_combo(&w, combo, target(&harness.provider_id, fallback, 2, None))
            .expect("add fallback");
        admin::add_target_to_combo(
            &w,
            combo,
            target(&ProviderId::new("gemini"), gemini, 1, None),
        )
        .expect("add Gemini");
    }
    harness
}

pub(super) fn public_gemini_payload() -> Value {
    json!({
        "model": PUBLIC_COMBO,
        "state": {"ticket": "OPS-1", "summary": "Database is down"},
        "questions": {
            "urgency": {"type": "choice", "instructions": "Classify urgency", "options": ["normal", "urgent"]},
            "impact": {"type": "score", "instructions": "Rate impact", "options": ["low", "high"]},
            "certainty": {"type": "noul", "instructions": "Assess certainty"}
        }
    })
}

pub(super) fn gemini_decision_response(answers: Value) -> Value {
    json!({"answers": answers, "usage": {
        "total_tokens": 73,
        "total_input_tokens": 73,
        "total_output_tokens": 0,
        "input_tokens_by_modality": [
            {"modality": "text", "tokens": 51},
            {"modality": "image", "tokens": 19}
        ]
    }})
}

pub(super) fn valid_gemini_answers() -> Value {
    json!({
        "urgency": {"type": "choice", "choice": "urgent"},
        "impact": {"type": "score", "score": 0.8},
        "certainty": {"type": "noul", "noul": 0.9}
    })
}

pub(super) fn assert_gemini_request(request: &RecordedRequest) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1beta/decisions");
    assert_eq!(request.body["model"], GEMINI_MODEL);
    assert!(
        request
            .headers
            .iter()
            .any(|(name, value)| name == "x-goog-api-key" && value == GEMINI_API_KEY)
    );
}
