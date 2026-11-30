//! Admission and full-lifecycle tests for the prepaid-credit gate.
//!
//! The unit tests exercise the lane primitive; the lifecycle tests drive the
//! real `Pipeline::run` against a local HTTP upstream fixture, a real SQLite
//! ledger and the real usage journal, so the assertions cover what actually
//! reaches the database: billed amount, `credits_debited` marker, balance and
//! whether a lane is left held. Every pipeline call is wrapped in a timeout:
//! a regression in the gate must fail, never hang the suite.

use super::*;
use openproxy_types::CancelReason;
use openproxy_types::CoreError;
use openproxy_types::ids::{ApiKeyId, ComboId, ComboTargetId, RequestId};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Large enough for the conservative pre-dispatch quote of one fixture request
/// (`credit_budget` bounds the prompt by payload bytes at 1000 USD / 1M tokens),
/// yet still smaller than that request's real cost (1000 prompt tokens = 1 USD),
/// so one admitted request always drains the grant.
const KEY_GRANT_UNITS: i64 = 500_000;

// ── lane primitive ───────────────────────────────────────────────────

#[tokio::test]
async fn same_key_requests_are_serialized() {
    let gate = std::sync::Arc::new(CreditsAdmissionGate::new());
    let first = gate.acquire(0, 7).await;

    let waiting_gate = std::sync::Arc::clone(&gate);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let waiter = tokio::spawn(async move {
        let guard = waiting_gate.acquire(0, 7).await;
        let _ = tx.send(guard.key_id()).await;
        drop(guard);
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        rx.try_recv().is_err(),
        "a second request for the same key must wait for the lane"
    );

    drop(first);
    let acquired = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("dropping the guard must release the lane")
        .expect("waiter reports acquisition");
    assert_eq!(acquired, 7);
    waiter.await.unwrap();
}

#[tokio::test]
async fn different_keys_run_in_parallel() {
    let gate = std::sync::Arc::new(CreditsAdmissionGate::new());
    let a = gate.acquire(0, 1).await;
    let b = tokio::time::timeout(Duration::from_secs(1), gate.acquire(0, 2))
        .await
        .expect("a different key must not wait for another key's lane");
    assert_eq!(b.key_id(), 2);
    drop(a);
    drop(b);
}

// ── upstream fixture ────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub(crate) enum UpstreamMode {
    /// SSE completion: one content frame, a terminal `usage` frame, `[DONE]`.
    /// The harness advertises `streaming: true` for the fixture model, and the
    /// pipeline always streams upstream for such a model, so even a unary
    /// client request arrives here as a stream and is accumulated downstream.
    Ok,
    /// Chat Completions reports usage only if requested on the wire.
    OptInUsage,
    /// SSE completion with 100 prompt tokens for `openai/gpt-4o` budget tests.
    BudgetOk,
    /// 500 with a JSON error body.
    ServerError,
    /// One content frame, then silence: the client receives part of the
    /// response and the process is aborted, like a crash mid-stream.
    HangAfterFirstChunk,
    /// SSE headers, then silence: the client stays in flight until aborted.
    Hang,
}

pub(crate) struct Upstream {
    pub(crate) url: String,
    pub(crate) hits: std::sync::Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Upstream {
    pub(crate) async fn start(mode: UpstreamMode) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&hits);
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let counter = std::sync::Arc::clone(&counter);
                tokio::spawn(async move {
                    serve_connection(socket, mode, counter).await;
                });
            }
        });
        Self { url, hits, task }
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_connection(
    mut socket: tokio::net::TcpStream,
    mode: UpstreamMode,
    hits: std::sync::Arc<AtomicUsize>,
) {
    let Some(request) = read_http_request(&mut socket).await else {
        return;
    };
    hits.fetch_add(1, Ordering::SeqCst);

    let response = match mode {
        UpstreamMode::OptInUsage => {
            let header_end = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let request: serde_json::Value =
                serde_json::from_slice(&request[header_end..]).unwrap();
            let usage_frame = if request["stream"] == true
                && request["stream_options"]["include_usage"] == true
            {
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":78,\"completion_tokens\":161,\"total_tokens\":239,\"prompt_tokens_details\":{\"cached_tokens\":12}}}\n\n"
            } else {
                ""
            };
            let body = format!(
                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"ok\"}},\"finish_reason\":null}}]}}\n\n\
                 data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                 {usage_frame}data: [DONE]\n\n"
            );
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
        UpstreamMode::Ok => {
            let body = concat!(
                "data: {\"id\":\"credit-gate\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"credit-gate\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":0,\"total_tokens\":1000}}\n\n",
                "data: [DONE]\n\n"
            );
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
        UpstreamMode::BudgetOk => {
            let body = concat!(
                "data: {\"id\":\"budget\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"openai/gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"budget\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"openai/gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":0,\"total_tokens\":100}}\n\n",
                "data: [DONE]\n\n"
            );
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
        UpstreamMode::ServerError => {
            let body = "{\"error\":{\"message\":\"fixture upstream failure\"}}";
            format!(
                "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
        UpstreamMode::HangAfterFirstChunk => {
            let head =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            let chunk = "data: {\"id\":\"budget\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"openai/gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(chunk.as_bytes()).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            let _ = socket.shutdown().await;
            return;
        }
        UpstreamMode::Hang => {
            let _ = socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                )
                .await;
            let _ = socket.flush().await;
            // Hold the response open; the test aborts the pipeline future.
            tokio::time::sleep(Duration::from_secs(30)).await;
            let _ = socket.shutdown().await;
            return;
        }
    };
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.flush().await;
    let _ = socket.shutdown().await;
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        bytes.extend_from_slice(&buf[..n]);
        if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if bytes.len() > 1024 * 1024 {
            return None;
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]).to_ascii_lowercase();
    let length = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim() == "content-length")
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while bytes.len() < header_end + length {
        let n = socket.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    Some(bytes)
}

// ── harness ─────────────────────────────────────────────────────────

pub(crate) struct Harness {
    pub(crate) pipeline: crate::Pipeline,
    pub(crate) pool: openproxy_db::conn::DbPool,
    pub(crate) combo_id: ComboId,
    pub(crate) target_id: ComboTargetId,
    pub(crate) key_id: i64,
    pub(crate) hits: std::sync::Arc<AtomicUsize>,
    pub(crate) worker: Option<crate::worker::WorkerHandle>,
}

impl Harness {
    /// `grant_units = None` seeds a key with no ledger rows at all (not
    /// credit-governed). `with_worker = false` leaves the usage journal with
    /// nobody draining it, which lets a test observe admission's own drain.
    pub(crate) fn start(upstream: &Upstream, grant_units: Option<i64>, with_worker: bool) -> Self {
        Self::start_with_options(
            upstream,
            None,
            Some((1000.0, 0.0)),
            false,
            grant_units,
            with_worker,
        )
    }

    pub(crate) fn start_with_options(
        upstream: &Upstream,
        model_id: Option<&str>,
        combo_price: Option<(f64, f64)>,
        price_model_row: bool,
        grant_units: Option<i64>,
        with_worker: bool,
    ) -> Self {
        let (pool, seed_conn, _path) = crate::test_utils::fresh_pool();
        let master_key =
            std::sync::Arc::new(openproxy_db::secrets::MasterKey::generate().expect("master key"));

        let (combo_id, key_id, target_id) = {
            let conn = seed_conn.lock();
            let (combo_id, _account_id) = crate::test_utils::seed_solo_combo_at_url(
                &conn,
                "mock-openai",
                &upstream.url,
                master_key.as_ref(),
            );
            if let Some(model_id) = model_id {
                conn.execute(
                    "UPDATE models SET model_id = ?1, capabilities_json = '{\"streaming\":true}' \
                     WHERE provider_id = 'mock-openai'",
                    [model_id],
                )
                .expect("set fixture model");
            } else {
                conn.execute(
                    "UPDATE models SET capabilities_json = '{\"streaming\":true}' WHERE provider_id = 'mock-openai'",
                    [],
                )
                .expect("enable streaming capability");
            }
            match combo_price {
                Some((input, output)) => {
                    conn.execute(
                        "UPDATE combos SET pricing_input_per_1m = ?1, pricing_output_per_1m = ?2 WHERE id = ?3",
                        rusqlite::params![input, output, combo_id.0],
                    )
                    .expect("price combo");
                    if price_model_row && let Some(model_id) = model_id {
                        conn.execute(
                            "INSERT INTO model_capabilities_sync \
                             (provider_id, model_id, pricing_input_per_1m, pricing_output_per_1m) \
                             VALUES ('mock-openai', ?1, ?2, ?3) \
                             ON CONFLICT(provider_id, model_id) DO UPDATE SET \
                                 pricing_input_per_1m = excluded.pricing_input_per_1m, \
                                 pricing_output_per_1m = excluded.pricing_output_per_1m",
                            rusqlite::params![model_id, input, output],
                        )
                        .expect("price model row");
                    }
                }
                None => {
                    conn.execute(
                        "UPDATE combos SET pricing_input_per_1m = NULL, pricing_output_per_1m = NULL WHERE id = ?1",
                        [combo_id.0],
                    )
                    .expect("clear combo price");
                }
            }
            conn.execute(
                "INSERT INTO api_keys (key_hash, label) VALUES ('credit-gate-fixture', 'credit-gate')",
                [],
            )
            .expect("insert api key");
            let key_id: i64 = conn
                .query_row("SELECT last_insert_rowid()", [], |row| row.get(0))
                .expect("api key id");
            if let Some(units) = grant_units {
                conn.execute(
                    "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units) \
                     VALUES (?1, 'grant', ?2, ?2)",
                    rusqlite::params![key_id, units],
                )
                .expect("grant credit");
            }
            let target_id: i64 = conn
                .query_row(
                    "SELECT id FROM combo_targets WHERE combo_id = ?1",
                    [combo_id.0],
                    |row| row.get(0),
                )
                .expect("combo target id");
            (combo_id, key_id, ComboTargetId(target_id))
        };

        let mut config = crate::test_utils::test_config_with_mock(master_key, &upstream.url);
        config.max_attempts = 1;
        config.retries.max_attempts = 1;
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        config.background_tx = tx;
        let pipeline = crate::test_utils::test_pipeline_with_pool(pool.clone(), config);
        let worker = with_worker.then(|| crate::worker::spawn_worker(pool.writer_arc(), rx));

        Self {
            pipeline,
            pool,
            combo_id,
            target_id,
            key_id,
            hits: std::sync::Arc::clone(&upstream.hits),
            worker,
        }
    }

    pub(crate) fn request(
        &self,
    ) -> (
        crate::PipelineRequest,
        tokio::sync::watch::Sender<Option<CancelReason>>,
    ) {
        let (mut req, cancel) = crate::test_utils::make_request(self.combo_id);
        req.api_key_id = Some(ApiKeyId(self.key_id));
        (req, cancel)
    }

    pub(crate) fn request_with_max_tokens(
        &self,
        max_tokens: Option<u32>,
    ) -> crate::PipelineRequest {
        let (mut req, _cancel) = self.request();
        std::sync::Arc::make_mut(&mut req.openai_request).max_tokens = max_tokens;
        req
    }

    pub(crate) fn streaming_request(
        &self,
    ) -> (
        crate::PipelineRequest,
        tokio::sync::mpsc::Receiver<bytes::Bytes>,
        tokio::sync::watch::Sender<Option<CancelReason>>,
    ) {
        let (mut req, cancel) = self.request();
        std::sync::Arc::make_mut(&mut req.openai_request).stream = true;
        let (sink, rx) = tokio::sync::mpsc::channel(64);
        req.stream_sink = Some(crate::StreamSink::direct(sink));
        (req, rx, cancel)
    }

    pub(crate) fn streaming_request_with_max_tokens(
        &self,
        max_tokens: Option<u32>,
    ) -> (
        crate::PipelineRequest,
        tokio::sync::mpsc::Receiver<bytes::Bytes>,
    ) {
        let mut req = self.request_with_max_tokens(max_tokens);
        std::sync::Arc::make_mut(&mut req.openai_request).stream = true;
        let (sink, rx) = tokio::sync::mpsc::channel(64);
        req.stream_sink = Some(crate::StreamSink::direct(sink));
        (req, rx)
    }

    /// Identity the gate keys lanes by: the shared writer connection.
    pub(crate) fn db_id(&self) -> usize {
        std::sync::Arc::as_ptr(&self.pipeline.conn) as usize
    }

    pub(crate) fn balance(&self) -> i64 {
        let conn = self.pool.writer();
        openproxy_db::credits_ledger::balance_units(&conn, self.key_id).expect("balance")
    }

    pub(crate) fn usage_row(&self, request_id: &str) -> Option<(i64, i64, f64)> {
        use rusqlite::OptionalExtension;
        let conn = self.pool.writer();
        conn.query_row(
            "SELECT client_response, credits_debited, COALESCE(cost_usd, 0) FROM usage \
             WHERE request_id = ?1 ORDER BY id DESC LIMIT 1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .expect("usage lookup")
    }

    pub(crate) fn reservation(
        &self,
        request_id: &str,
    ) -> Option<(i64, i64, i64, String, Option<String>, i64)> {
        use rusqlite::OptionalExtension;
        let conn = self.pool.writer();
        conn.query_row(
            "SELECT generated_units, delivery_started, reserved_units, state, outcome, charged_units \
             FROM credit_reservations WHERE request_id = ?1 AND attempt = 1",
            [request_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .expect("reservation lookup")
    }

    pub(crate) fn debited_rows(&self) -> i64 {
        let conn = self.pool.writer();
        conn.query_row(
            "SELECT COUNT(*) FROM usage WHERE api_key_id = ?1 AND credits_debited = 1",
            [self.key_id],
            |row| row.get(0),
        )
        .expect("count debits")
    }

    pub(crate) async fn run_with_timeout(
        &self,
        req: crate::PipelineRequest,
    ) -> crate::PipelineResult {
        tokio::time::timeout(Duration::from_secs(10), self.pipeline.run(req))
            .await
            .expect("pipeline run timed out: the credit gate leaked a lane")
    }

    /// Proof that the key's lane is free right now, independent of balances.
    pub(crate) async fn assert_lane_free(&self) {
        let guard = tokio::time::timeout(
            Duration::from_secs(2),
            self.pipeline
                .credits_gate()
                .acquire(self.db_id(), self.key_id),
        )
        .await
        .expect("the credit lane is still held after the request finished");
        drop(guard);
    }

    /// Insert usage before the deferred winner mark. Recording a row already
    /// flagged CLIENT_RESPONSE debits synchronously and cannot model a pending charge.
    fn record_delivered_usage(&self, request_id: RequestId) {
        let usage = openproxy_types::usage::UsageInput {
            request_id,
            trace_id: "credit-gate-journal".into(),
            attempt: 1,
            provider_id: openproxy_types::ids::ProviderId::new("mock-openai"),
            account_id: None,
            combo_id: Some(self.combo_id),
            combo_target_id: Some(self.target_id),
            model_row_id: None,
            upstream_model_id: "m".into(),
            prompt_tokens: Some(1000),
            completion_tokens: Some(0),
            cached_tokens: None,
            connect_ms: None,
            ttft_ms: None,
            total_ms: 1,
            status_code: 200,
            error_msg: None,
            race_total: 1,
            api_key_id: Some(ApiKeyId(self.key_id)),
            request_body_json: None,
            response_body_json: None,
            request_headers: None,
            response_headers: None,
            error_message: None,
            race_attempts: 1,
            stop_reason: None,
            compression_savings_pct: None,
            compression_techniques: None,
            pii_redacted: None,
            endpoint_kind: openproxy_types::endpoint::EndpointKind::Chat,
            proxy_url: None,
            proxy_status: None,
            flags: 0,
            audio_ms: None,
            session_hash: None,
            max_chunk_gap_ms: None,
            avg_chunk_gap_ms: None,
        };
        let conn = self.pool.writer();
        openproxy_db::cost::record(&conn, &usage).expect("insert billable usage");
    }

    /// Queue the deferred debit for an already recorded row.
    fn journal_mark(&self, request_id: RequestId) {
        let writer = self.pool.writer_arc();
        crate::worker::admit_job(
            &writer,
            &crate::worker::BackgroundJob::MarkClientResponse {
                request_id: request_id.to_string(),
                attempt: 1,
                target_id: self.target_id,
            },
        )
        .expect("journal the deferred mark");
    }

    fn pending_debit(&self) -> Option<PendingDebit> {
        self.pipeline
            .credits_gate()
            .pending_debit(self.db_id(), self.key_id)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        drop(self.worker.take());
    }
}

// ── lifecycle ───────────────────────────────────────────────────────

#[tokio::test]
async fn settle_drains_journal_before_posting_debit_for_delivered_and_cancel() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    // Start without a background worker so journaled usage rows stay pending
    // until settle_credit_request explicitly drains the journal.
    let h = Harness::start(&upstream, Some(KEY_GRANT_UNITS), false);
    let (req, _cancel) = h.request();
    let request_id = req.request_id;
    let lane = match h.pipeline.admit_credit_request(&req).await {
        CreditAdmission::Open(Some(lane)) => lane,
        _ => panic!("expected open prepaid lane"),
    };

    let usage = openproxy_types::usage::UsageInput {
        request_id,
        trace_id: "credit-gate-drain-order".into(),
        attempt: 1,
        provider_id: openproxy_types::ids::ProviderId::new("mock-openai"),
        account_id: None,
        combo_id: Some(h.combo_id),
        combo_target_id: Some(h.target_id),
        model_row_id: None,
        upstream_model_id: "m".into(),
        prompt_tokens: Some(200),
        completion_tokens: Some(0),
        cached_tokens: None,
        connect_ms: None,
        ttft_ms: None,
        total_ms: 1,
        status_code: 200,
        error_msg: None,
        race_total: 1,
        api_key_id: Some(ApiKeyId(h.key_id)),
        request_body_json: None,
        response_body_json: None,
        request_headers: None,
        response_headers: None,
        error_message: None,
        race_attempts: 1,
        stop_reason: None,
        compression_savings_pct: None,
        compression_techniques: None,
        pii_redacted: None,
        endpoint_kind: openproxy_types::endpoint::EndpointKind::Chat,
        proxy_url: None,
        proxy_status: None,
        flags: 0,
        audio_ms: None,
        session_hash: None,
        max_chunk_gap_ms: None,
        avg_chunk_gap_ms: None,
    };
    let writer = h.pool.writer_arc();
    crate::worker::admit_job(
        &writer,
        &crate::worker::BackgroundJob::RecordUsage(Box::new(usage)),
    )
    .expect("journal usage row");

    let result = PipelineResult {
        status_code: 200,
        error: None,
        final_response: None,
        attempts: 1,
        usage_tuple: Some((request_id, 1, h.target_id)),
    };
    let before = h.balance();
    h.pipeline.settle_credit_request(lane, &result).await;
    assert!(
        h.balance() < before,
        "journaled usage row must be drained before post_debit so credits are debited"
    );
    let open = openproxy_db::reservations::open(&h.pool.writer(), h.key_id).unwrap();
    assert!(open.is_empty(), "debited reservation must close as settled");
}

#[tokio::test]
async fn settle_keeps_reservation_open_when_delivered_usage_row_is_missing() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    let h = Harness::start(&upstream, Some(KEY_GRANT_UNITS), false);
    let (req, _cancel) = h.request();
    let request_id = req.request_id;
    let lane = match h.pipeline.admit_credit_request(&req).await {
        CreditAdmission::Open(Some(lane)) => lane,
        _ => panic!("expected open prepaid lane"),
    };

    // Delivered 2xx with a usage_tuple whose row was never written to `usage`.
    let result = PipelineResult {
        status_code: 200,
        error: None,
        final_response: None,
        attempts: 1,
        usage_tuple: Some((request_id, 1, h.target_id)),
    };
    h.pipeline.settle_credit_request(lane, &result).await;
    let open = openproxy_db::reservations::open(&h.pool.writer(), h.key_id).unwrap();
    assert_eq!(
        open.len(),
        1,
        "delivered response without durable usage evidence must stay open for reconciliation"
    );
}

#[path = "credits_gate/recovery_tests.rs"]
mod recovery_tests;
#[path = "credits_gate_tests/serialization_tests.rs"]
mod serialization_tests;
#[path = "credits_gate_tests/settlement_tests.rs"]
mod settlement_tests;
