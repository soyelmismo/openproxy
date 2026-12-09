//! Entrypoint tests for the pre-dispatch budget gate.
//!
//! These drive the real executors (`execute_embeddings`, `execute_transcribe`,
//! `execute_image_generation`, `execute_system_one`) against a real SQLite
//! ledger and a real HTTP upstream fixture, so they assert what the customer is
//! actually charged and whether the upstream was contacted at all — not the
//! shape of an internal call.
//!
//! Every rejection test asserts the same three things: the request fails, the
//! upstream saw **zero** hits, and the balance is untouched.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use bytes::Bytes;
use httpmock::prelude::*;
use openproxy_adapters::adapters::{AdapterFormat, MockAdapter, ProviderAdapterEnum};
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_types::CoreError;
use openproxy_types::config::CircuitBreakerConfig;
use openproxy_types::embeddings::{EmbeddingInput, EmbeddingRequest};
use openproxy_types::ids::{ApiKeyId, ModelRowId, ProviderId};
use openproxy_types::images::ImageGenerationRequest;
use openproxy_types::systemone::{SystemOneRequest, SystemOneResponse};

use crate::audio::ParsedAudioBody;
use crate::unary::{HostLocal, UnaryCharge, UnaryCreditLease, UnaryDeps, UnaryTarget};

/// Fresh key ids so the process-wide lane/marker tables never collide with a
/// previous test's pool address.
static NEXT_KEY_ID: AtomicI64 = AtomicI64::new(50_000);
static NEXT_COMBO_SEQ: AtomicI64 = AtomicI64::new(1);

struct Fixture {
    pool: DbPool,
    master_key: Arc<MasterKey>,
    adapters: Vec<ProviderAdapterEnum>,
    key_id: i64,
    /// Model name that routes to this fixture's combo.
    route: String,
    upstream: MockServer,
}

impl Fixture {
    /// `upstream_model` becomes `models.model_id`; `pricing` sets the combo's
    /// own rate (USD per 1M tokens / per 1M images); `grant` seeds the prepaid
    /// ledger (`None` = free/unlimited key).
    async fn new(
        upstream_model: &str,
        pricing: Option<(f64, f64)>,
        grant: Option<i64>,
        max_output_tokens: Option<i64>,
    ) -> Self {
        let upstream = MockServer::start_async().await;
        let pool = DbPool::test_pool_with_prefix("openproxy-unary-budget").expect("test db pool");
        let master_key = Arc::new(MasterKey::generate().expect("master key"));
        let seq = NEXT_COMBO_SEQ.fetch_add(1, Ordering::Relaxed);
        let route = format!("budget-combo-{seq}");
        let key_id = NEXT_KEY_ID.fetch_add(1, Ordering::Relaxed);

        {
            let conn = pool.writer();
            crate::providers::create(
                &conn,
                crate::providers::NewProvider {
                    id: &ProviderId::new("mock-openai"),
                    name: "Mock OpenAI",
                    base_url: &upstream.base_url(),
                    auth_type: crate::providers::AuthType::Bearer,
                    format: crate::providers::ProviderFormat::Openai,
                    extra_headers_json: None,
                    auto_activate_keyword: None,
                    rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
                },
            )
            .expect("seed provider");
            conn.execute(
                "INSERT INTO models (provider_id, model_id, target_format, max_output_tokens) \
                 VALUES ('mock-openai', ?1, 'openai', ?2)",
                rusqlite::params![upstream_model, max_output_tokens],
            )
            .expect("seed model");
            let model_row_id: i64 = conn
                .query_row("SELECT last_insert_rowid()", [], |row| row.get(0))
                .expect("model row id");
            let account_id = openproxy_db::accounts::create(
                &conn,
                &ProviderId::new("mock-openai"),
                Some("sk-test"),
                master_key.as_ref(),
                Some("budget"),
                10,
                None,
            )
            .expect("seed account");
            let combo_id = openproxy_db::combos::create_combo(
                &conn,
                &route,
                openproxy_types::combos::Strategy::Priority,
                1,
            )
            .expect("seed combo");
            if let Some((input, output)) = pricing {
                conn.execute(
                    "UPDATE combos SET pricing_input_per_1m = ?1, pricing_output_per_1m = ?2 \
                     WHERE id = ?3",
                    rusqlite::params![input, output, combo_id.0],
                )
                .expect("price combo");
            }
            openproxy_db::combos::add_target(
                &conn,
                openproxy_types::combos::AddTargetInput {
                    combo_id,
                    provider_id: ProviderId::new("mock-openai"),
                    account_id: Some(account_id),
                    model_row_id: Some(ModelRowId(model_row_id)),
                    sub_combo_id: None,
                    priority_order: 1,
                    description: None,
                    selected_accounts: None,
                    reserve: false,
                    client_profile: None,
                },
            )
            .expect("add target");
            conn.execute(
                "INSERT INTO api_keys (id, key_hash, label) VALUES (?1, ?2, 'budget')",
                rusqlite::params![key_id, format!("budget-fixture-{key_id}")],
            )
            .expect("seed api key");
            if let Some(units) = grant {
                conn.execute(
                    "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units) \
                     VALUES (?1, 'grant', ?2, ?2)",
                    rusqlite::params![key_id, units],
                )
                .expect("grant credit");
            }
        }

        // A pool address can be reused by a later test; the key id is unique per
        // fixture, so no lane or pending marker from another test can be hit.

        let adapter = MockAdapter::new("mock-openai", &upstream.base_url(), AdapterFormat::Openai);
        Self {
            pool,
            master_key,
            adapters: vec![ProviderAdapterEnum::Mock(Box::new(adapter))],
            key_id,
            route,
            upstream,
        }
    }

    // Deliberately `Option`: the APIs under test take `Option<ApiKeyId>`.
    #[allow(clippy::unnecessary_wraps)]
    fn key(&self) -> Option<ApiKeyId> {
        Some(ApiKeyId(self.key_id))
    }

    fn free_key(&self) -> Option<ApiKeyId> {
        None
    }

    fn deps<'a>(
        &'a self,
        client: &'a Arc<UpstreamClient>,
        breaker: &'a CircuitBreakerRegistry,
    ) -> UnaryDeps<'a> {
        UnaryDeps {
            db_pool: &self.pool,
            adapters: &self.adapters,
            upstream_client: client,
            circuit_breaker: breaker,
            master_key: self.master_key.as_ref(),
        }
    }

    fn balance(&self) -> i64 {
        let conn = self.pool.reader();
        openproxy_db::credits_ledger::balance_units(&conn, self.key_id).expect("balance")
    }

    fn usage_rows(&self) -> i64 {
        let conn = self.pool.reader();
        conn.query_row(
            "SELECT COUNT(*) FROM usage WHERE api_key_id = ?1",
            [self.key_id],
            |row| row.get(0),
        )
        .expect("count usage")
    }

    /// `(prompt_tokens, completion_tokens, audio_ms, cost_usd, credits_debited)`
    /// of the newest usage row for this key.
    fn last_usage(&self) -> (Option<i64>, Option<i64>, Option<i64>, f64, i64) {
        let conn = self.pool.reader();
        conn.query_row(
            "SELECT prompt_tokens, completion_tokens, audio_ms, COALESCE(cost_usd, -1), \
                    credits_debited \
             FROM usage WHERE api_key_id = ?1 ORDER BY id DESC LIMIT 1",
            [self.key_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .expect("last usage row")
    }

    /// The upstream mock answering `path`; created lazily per test.
    async fn respond(&self, path: &str, body: &str) -> httpmock::Mock<'_> {
        self.upstream
            .mock_async(|when, then| {
                when.method(POST).path(path);
                then.status(200)
                    .header("content-type", "application/json")
                    .body(body);
            })
            .await
    }
}

fn embedding_request(model: &str, text: &str) -> EmbeddingRequest {
    EmbeddingRequest {
        model: model.to_string(),
        input: EmbeddingInput::Single(text.to_string()),
        encoding_format: None,
        dimensions: None,
        user: None,
    }
}

fn image_request(model: &str, images: u32) -> ImageGenerationRequest {
    ImageGenerationRequest {
        prompt: "a cat".to_string(),
        model: model.to_string(),
        n: Some(images),
        quality: None,
        response_format: None,
        output_format: None,
        output_compression: None,
        background: None,
        moderation: None,
        size: None,
        style: None,
        user: None,
        safety_identifier: None,
        stream: None,
        partial_images: None,
        aspect_ratio: None,
        seed: None,
        negative_prompt: None,
        post_processing: None,
    }
}

fn system_one_request(model: &str) -> SystemOneRequest {
    SystemOneRequest {
        state: serde_json::json!({ "ticket": "x" }),
        model: Some(model.to_string()),
        questions: BTreeMap::new(),
    }
}

fn audio_body(model: &str, bytes: Vec<u8>) -> ParsedAudioBody {
    ParsedAudioBody {
        endpoint: crate::audio::AudioEndpointKind::Transcription,
        model_name: model.to_string(),
        file_bytes: Bytes::from(bytes),
        file_name: "clip.wav".to_string(),
        file_content_type: "audio/wav".to_string(),
        form_fields: Vec::new(),
    }
}

fn breaker() -> CircuitBreakerRegistry {
    CircuitBreakerRegistry::new(&CircuitBreakerConfig::default())
}

const EMBEDDING_OK: &str = r#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.1]}],
    "model":"mock-model","usage":{"prompt_tokens":0,"total_tokens":0}}"#;

// ── embeddings ──────────────────────────────────────────────────────

#[tokio::test]
async fn prepaid_embedding_over_the_balance_runs_the_last_draw() {
    // "hello" is a 5-byte input: the bound is 5 + 8 framing = 13 tokens, i.e.
    // 13_000 micro-USD at 1000 USD/1M. The grant is 1_000: the LAST-DRAW
    // policy admits it anyway and the debit clamps to the grant, closing the
    // balance at exactly 0 instead of stranding an unspendable remainder.
    let fx = Fixture::new("mock-model", Some((1000.0, 0.0)), Some(1_000), None).await;
    let mock = fx.respond("/embeddings", EMBEDDING_OK).await;
    let client = UpstreamClient::new();
    let cb = breaker();

    crate::embeddings::execute_embeddings(
        fx.deps(&client, &cb),
        embedding_request(&fx.route, "hello"),
        fx.key(),
        false,
        false,
    )
    .await
    .expect("a positive balance is admitted (last-draw)");
    assert_eq!(mock.calls_async().await, 1, "the request dispatched");
    assert_eq!(fx.balance(), 0, "the debit consumed the whole grant");

    // The balance is gone: a second attempt is refused with a clean 402 and
    // the lane is not wedged.
    let again = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::embeddings::execute_embeddings(
            fx.deps(&client, &cb),
            embedding_request(&fx.route, "hello"),
            fx.key(),
            false,
            false,
        ),
    )
    .await
    .expect("the refusal must not leave the key lane held");
    let error = again.expect_err("an exhausted balance must be refused");
    assert!(
        matches!(error, CoreError::InsufficientCredits { .. }),
        "expected 402, got {error:?}"
    );
}

#[tokio::test]
async fn prepaid_embedding_within_budget_bills_the_bound_when_usage_is_zero() {
    let fx = Fixture::new("mock-model", Some((1000.0, 0.0)), Some(20_000), None).await;
    let mock = fx.respond("/embeddings", EMBEDDING_OK).await;
    let client = UpstreamClient::new();
    let cb = breaker();

    crate::embeddings::execute_embeddings(
        fx.deps(&client, &cb),
        embedding_request(&fx.route, "hello"),
        fx.key(),
        false,
        false,
    )
    .await
    .expect("an affordable request dispatches");

    assert_eq!(mock.calls_async().await, 1);
    let (prompt, completion, audio, cost, debited) = fx.last_usage();
    assert_eq!(
        prompt,
        Some(13),
        "the upstream reported zero tokens; the row must bill the admitted bound"
    );
    assert_eq!(completion, None);
    assert_eq!(audio, None);
    assert!(cost > 0.0, "a bound-billed row can never cost zero");
    assert_eq!(debited, 1);
    assert_eq!(fx.balance(), 7_000, "exactly the bound was debited");
}

#[path = "unary__budget_tests_extra.rs"]
mod extra;
