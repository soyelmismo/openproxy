use super::*;

#[tokio::test]
async fn concurrent_requests_cannot_spend_the_same_balance() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    let harness = Harness::start(&upstream, Some(KEY_GRANT_UNITS), true);

    let first = harness.request().0;
    let second = harness.request().0;
    // Keep the two large pipeline futures off the test thread's stack.
    let (a, b) = tokio::join!(
        Box::pin(harness.run_with_timeout(first)),
        Box::pin(harness.run_with_timeout(second))
    );

    let mut codes = [a.status_code, b.status_code];
    codes.sort_unstable();
    assert_eq!(
        codes,
        [200, 402],
        "exactly one request may be admitted against the last of the balance: first={:?} second={:?}",
        a.error,
        b.error
    );
    let denied = if a.status_code == 402 { &a } else { &b };
    assert!(
        matches!(
            &denied.error,
            Some(CoreError::InsufficientCredits { balance_usd }) if *balance_usd == 0.0
        ),
        "the denied request must report an exhausted prepaid balance: {:?}",
        denied.error
    );
    assert_eq!(harness.balance(), 0, "the granted balance is fully spent");
    assert_eq!(harness.debited_rows(), 1, "only the admitted request bills");
    assert_eq!(harness.hits.load(Ordering::SeqCst), 1, "one dispatch only");
}

#[tokio::test]
async fn streaming_request_bills_before_releasing_its_lane() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    let harness = Harness::start(&upstream, Some(KEY_GRANT_UNITS), true);

    let (mut req, mut chunks, _cancel) = harness.streaming_request();
    // A prompt long enough that even a char-based token estimate costs more
    // than the seeded grant: the debit must happen whatever the usage parse.
    std::sync::Arc::make_mut(&mut req.openai_request).messages[0].content = Some(
        serde_json::json!("explain prepaid credit admission in one paragraph"),
    );
    let request_id = req.request_id.to_string();
    let result = harness.run_with_timeout(req).await;
    assert_eq!(
        result.status_code, 200,
        "streaming failed: {:?}",
        result.error
    );

    let mut wire = Vec::new();
    while let Ok(chunk) = chunks.try_recv() {
        wire.extend_from_slice(&chunk);
    }
    assert!(
        String::from_utf8_lossy(&wire).contains("[DONE]"),
        "the fixture stream must reach the client"
    );

    let (client_response, debited, cost) = harness
        .usage_row(&request_id)
        .expect("streaming request must record a usage row");
    assert_eq!(client_response, 1);
    assert_eq!(debited, 1, "the debit is persisted before `run` returns");
    assert!(cost > 0.0, "a priced stream must carry a cost");
    assert_eq!(harness.balance(), 0);
    harness.assert_lane_free().await;

    let next = harness.request().0;
    let denied = harness.run_with_timeout(next).await;
    assert_eq!(denied.status_code, 402);
    assert_eq!(harness.hits.load(Ordering::SeqCst), 1, "no second dispatch");
}

#[tokio::test]
async fn upstream_error_is_not_billed_and_releases_the_lane() {
    let upstream = Upstream::start(UpstreamMode::ServerError).await;
    let harness = Harness::start(&upstream, Some(KEY_GRANT_UNITS), true);

    let req = harness.request().0;
    let request_id = req.request_id.to_string();
    let result = harness.run_with_timeout(req).await;
    assert!(result.status_code >= 500, "fixture must fail upstream");
    let (_client_response, _debited, cost) =
        harness.usage_row(&request_id).expect("failure is recorded");
    assert!(
        cost.abs() < f64::EPSILON,
        "a failed attempt has no billable cost, got {cost}"
    );
    assert_eq!(
        harness.balance(),
        KEY_GRANT_UNITS,
        "an upstream error must not spend prepaid credit"
    );
    harness.assert_lane_free().await;

    // The upstream failure deliberately opens health/cooldown gates. Reset
    // those independent protections so the retry tests CREDIT admission,
    // rather than expecting a known-unhealthy target to dispatch again.
    {
        let conn = harness.pool.writer();
        conn.execute("DELETE FROM target_cooldowns", []).unwrap();
        let account: i64 = conn
            .query_row(
                "SELECT account_id FROM combo_targets WHERE id = ?1",
                [harness.target_id.0],
                |r| r.get(0),
            )
            .unwrap();
        harness.pipeline.circuit_breaker.record_success(
            crate::circuit_breaker::CircuitBreakerKey::Account(openproxy_types::ids::AccountId(
                account,
            )),
        );
    }
    // A later request is dispatched again, not rejected by a stale balance.
    let retry = harness.run_with_timeout(harness.request().0).await;
    assert!(retry.status_code >= 500);
    assert_eq!(harness.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cancelled_request_releases_the_lane_without_billing() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    let harness = Harness::start(&upstream, Some(KEY_GRANT_UNITS), true);

    let (req, cancel) = harness.request();
    let request_id = req.request_id.to_string();
    cancel.send(Some(CancelReason::ClientDisconnected)).unwrap();
    let result = harness.run_with_timeout(req).await;

    assert_eq!(result.status_code, 499, "client disconnect is a 499");
    assert_eq!(
        harness.hits.load(Ordering::SeqCst),
        0,
        "nothing was dispatched"
    );
    assert!(harness.usage_row(&request_id).is_none(), "nothing to bill");
    assert_eq!(harness.balance(), KEY_GRANT_UNITS);
    harness.assert_lane_free().await;
}

/// Un cancel del cliente CON fila de usage parcial (stream cortado en vuelo)
/// SÍ factura: el seller no aborta su upstream y reclama input completo por
/// NeedAuth, así que el usuario asume lo entregado + prompt a precio uncached.
/// La fila 499 se cobra con cached_tokens = None (no llegó el bloque de usage).
#[tokio::test]
async fn client_cancel_with_partial_usage_row_bills_the_key() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    let harness = Harness::start(&upstream, Some(KEY_GRANT_UNITS), true);

    let request_id = RequestId::new();
    // Fila parcial de un stream cortado: status 499, prompt estimado completo
    // (uncached: sin bloque final de usage), tokens entregados en vuelo.
    let usage = openproxy_types::usage::UsageInput {
        request_id,
        trace_id: "credit-gate-cancel".into(),
        attempt: 1,
        provider_id: openproxy_types::ids::ProviderId::new("mock-openai"),
        account_id: None,
        combo_id: Some(harness.combo_id),
        combo_target_id: Some(harness.target_id),
        model_row_id: None,
        upstream_model_id: "m".into(),
        prompt_tokens: Some(1000),
        completion_tokens: Some(500),
        cached_tokens: None,
        connect_ms: None,
        ttft_ms: None,
        total_ms: 1,
        status_code: 499,
        error_msg: None,
        race_total: 1,
        api_key_id: Some(ApiKeyId(harness.key_id)),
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
    {
        let conn = harness.pool.writer();
        openproxy_db::cost::record(&conn, &usage).expect("insert partial cancel usage");
    }
    let row = harness
        .usage_row(&request_id.to_string())
        .expect("partial cancel usage row exists");
    assert!(
        row.2 > 0.0,
        "a 499 row with estimated tokens must carry a real cost_usd, got {}",
        row.2
    );

    let crate::credits_gate::CreditAdmission::Open(Some(lane)) = harness
        .pipeline
        .admit_credit_request(&harness.request().0)
        .await
    else {
        panic!("a granted key with a fresh balance must admit");
    };
    let result = crate::PipelineResult {
        status_code: 499,
        error: Some(openproxy_types::error::CoreError::Cancelled(
            openproxy_types::CancelReason::ClientDisconnected,
        )),
        final_response: None,
        attempts: 1,
        usage_tuple: Some((request_id, 1, harness.target_id)),
    };
    harness.pipeline.settle_credit_request(lane, &result).await;
    harness.assert_lane_free().await;
    assert_eq!(
        harness.balance(),
        0,
        "the partial-cancel debit must be posted against the key"
    );
    assert_eq!(
        harness.usage_row(&request_id.to_string()).map(|row| row.1),
        Some(1),
        "the 499 usage row is now debited"
    );
}
