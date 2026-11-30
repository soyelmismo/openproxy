use super::*;

fn sample_journal_usage(
    h: &Harness,
    request_id: RequestId,
    status_code: u16,
    upstream_model_id: &str,
    prompt_tokens: Option<u32>,
) -> openproxy_types::usage::UsageInput {
    openproxy_types::usage::UsageInput {
        request_id,
        trace_id: "credit-gate-wave3".into(),
        attempt: 1,
        provider_id: openproxy_types::ids::ProviderId::new("mock-openai"),
        account_id: None,
        combo_id: Some(h.combo_id),
        combo_target_id: Some(h.target_id),
        model_row_id: None,
        upstream_model_id: upstream_model_id.into(),
        prompt_tokens,
        completion_tokens: Some(0),
        cached_tokens: None,
        connect_ms: None,
        ttft_ms: None,
        total_ms: 1,
        status_code,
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
    }
}

#[tokio::test]
async fn settle_499_client_cancel_drains_journal_before_debit_and_closes_billed() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    let h = Harness::start(&upstream, Some(KEY_GRANT_UNITS), false);
    let (req, _cancel) = h.request();
    let request_id = req.request_id;
    let lane = match h.pipeline.admit_credit_request(&req).await {
        CreditAdmission::Open(Some(lane)) => lane,
        _ => panic!("expected open prepaid lane"),
    };

    // Simulate a 499 disconnect whose RecordAttempt is only in usage_journal
    // (no MarkClientResponse is ever enqueued for 499).
    let usage = sample_journal_usage(&h, request_id, 499, "m", Some(200));
    let writer = h.pool.writer_arc();
    crate::worker::admit_job(
        &writer,
        &crate::worker::BackgroundJob::RecordUsage(Box::new(usage)),
    )
    .expect("journal 499 usage row");

    let result = PipelineResult {
        status_code: 499,
        error: Some(CoreError::Cancelled(CancelReason::ClientDisconnected)),
        final_response: None,
        attempts: 1,
        usage_tuple: Some((request_id, 1, h.target_id)),
    };
    let before = h.balance();
    h.pipeline.settle_credit_request(lane, &result).await;
    assert!(
        h.balance() < before,
        "499 cancel must drain journal before post_debit and charge uncached input"
    );
    let (debited, client_resp, _) = h
        .usage_row(&request_id.to_string())
        .expect("499 usage row materialized");
    assert_eq!(debited, 1);
    assert_eq!(client_resp, 1);
    let open = openproxy_db::reservations::open(&h.pool.writer(), h.key_id).unwrap();
    assert!(open.is_empty(), "billed 499 reservation must close");
    let res = h.reservation(&request_id.to_string()).expect("reservation");
    assert_eq!(res.3, openproxy_db::reservations::STATE_SETTLED);
    assert_eq!(
        res.4.as_deref(),
        Some(openproxy_db::reservations::OUTCOME_BILLED)
    );
}

#[tokio::test]
async fn settle_2xx_zero_cost_row_closes_reservation_as_billed() {
    let upstream = Upstream::start(UpstreamMode::Ok).await;
    let h = Harness::start(&upstream, Some(KEY_GRANT_UNITS), false);
    let (req, _cancel) = h.request();
    let request_id = req.request_id;
    let lane = match h.pipeline.admit_credit_request(&req).await {
        CreditAdmission::Open(Some(lane)) => lane,
        _ => panic!("expected open prepaid lane"),
    };

    // Unpriced / 0-token 2xx response => cost_usd is NULL/0.0, credits_debited stays 0,
    // client_response becomes 1: must still close cleanly instead of stranding the hold.
    let usage = sample_journal_usage(&h, request_id, 200, "free-zero-model", Some(0));
    let writer = h.pool.writer_arc();
    crate::worker::admit_job(
        &writer,
        &crate::worker::BackgroundJob::RecordUsage(Box::new(usage)),
    )
    .expect("journal zero-cost usage row");

    let result = PipelineResult {
        status_code: 200,
        error: None,
        final_response: None,
        attempts: 1,
        usage_tuple: Some((request_id, 1, h.target_id)),
    };
    let before = h.balance();
    h.pipeline.settle_credit_request(lane, &result).await;
    assert_eq!(h.balance(), before, "zero-cost row must not debit credits");
    let open = openproxy_db::reservations::open(&h.pool.writer(), h.key_id).unwrap();
    assert!(
        open.is_empty(),
        "zero-cost 2xx reservation must close cleanly"
    );
}
