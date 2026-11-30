use super::*;
use tokio::sync::mpsc;

#[tokio::test]
async fn rotation_budget_linearizes_with_the_first_delivered_frame() {
    let (tx, mut rx) = mpsc::channel(4);
    let direct = DirectSink::from(tx);
    let (race, _) = RaceSink::new(direct.clone(), 1);
    assert!(direct.expire_before_output());
    assert_eq!(
        race.handle(0)
            .send(bytes::Bytes::from_static(b"late"))
            .await,
        Err(StreamSinkError::RotationDeadline)
    );
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(!direct.has_output());
    StreamSink::Direct(direct.clone())
        .send_terminal_error(bytes::Bytes::from_static(b"timeout"))
        .await
        .unwrap();
    assert_eq!(rx.recv().await.unwrap(), "timeout");
    assert!(!direct.has_output());

    let (tx, mut rx) = mpsc::channel(4);
    let direct = DirectSink::from(tx);
    let (race, _) = RaceSink::new(direct.clone(), 1);
    let lane = race.handle(0);
    lane.send(bytes::Bytes::from_static(b"first"))
        .await
        .unwrap();
    assert!(!direct.expire_before_output());
    lane.send(bytes::Bytes::from_static(b"next")).await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), "first");
    assert_eq!(rx.recv().await.unwrap(), "next");
}

#[tokio::test]
async fn first_sender_wins() {
    let (tx, mut rx) = mpsc::channel(16);
    let (sink, tokens) = RaceSink::new(tx, 2);
    let h0 = sink.handle(0);
    let h1 = sink.handle(1);

    h0.send(bytes::Bytes::from("chunk0")).await.unwrap();

    assert!(h1.send(bytes::Bytes::from("chunk1")).await.is_err());

    assert!(!tokens[0].is_cancelled());
    assert!(tokens[1].is_cancelled());

    let chunk = rx.recv().await.unwrap();
    assert_eq!(chunk.as_ref(), b"chunk0");
}

#[tokio::test]
async fn winner_can_send_multiple_chunks() {
    let (tx, mut rx) = mpsc::channel(16);
    let (sink, tokens) = RaceSink::new(tx, 2);
    let h0 = sink.handle(0);
    let h1 = sink.handle(1);

    h0.send(bytes::Bytes::from("a")).await.unwrap();
    h0.send(bytes::Bytes::from("b")).await.unwrap();
    h0.send(bytes::Bytes::from("c")).await.unwrap();

    assert!(h1.send(bytes::Bytes::from("x")).await.is_err());

    assert_eq!(rx.recv().await.unwrap().as_ref(), b"a");
    assert_eq!(rx.recv().await.unwrap().as_ref(), b"b");
    assert_eq!(rx.recv().await.unwrap().as_ref(), b"c");
    assert!(!tokens[0].is_cancelled());
    assert!(tokens[1].is_cancelled());
}

#[tokio::test]
async fn concurrent_first_send_only_one_wins() {
    let (tx, mut rx) = mpsc::channel(16);
    let (sink, tokens) = RaceSink::new(tx, 3);
    let h0 = sink.handle(0);
    let h1 = sink.handle(1);
    let h2 = sink.handle(2);

    let (r0, r1, r2) = tokio::join!(
        h0.send(bytes::Bytes::from("0")),
        h1.send(bytes::Bytes::from("1")),
        h2.send(bytes::Bytes::from("2")),
    );

    let wins = [r0.is_ok(), r1.is_ok(), r2.is_ok()];
    assert_eq!(wins.iter().filter(|&&b| b).count(), 1, "exactly one winner");

    let cancelled = [
        tokens[0].is_cancelled(),
        tokens[1].is_cancelled(),
        tokens[2].is_cancelled(),
    ];
    assert_eq!(cancelled.iter().filter(|&&b| b).count(), 2);

    let chunk = rx.recv().await.unwrap();
    assert!(!chunk.is_empty());
}

#[tokio::test]
async fn result_winner_cannot_replace_the_lane_that_sent_bytes() {
    let (tx, mut rx) = mpsc::channel(1);
    let direct = StreamSink::direct(tx);
    let StreamSink::Direct(inner) = &direct else {
        unreachable!()
    };
    let (sink, _) = RaceSink::new(inner.clone(), 2);
    let output_lane = StreamSink::Race(sink.handle(0));
    let result_lane = StreamSink::Race(sink.handle(1));
    output_lane
        .send(bytes::Bytes::from_static(b"partial"))
        .await
        .unwrap();
    assert!(direct.has_output());
    assert!(output_lane.has_output());
    assert!(!result_lane.has_output());
    assert!(
        !result_lane.claim_result(),
        "a success from another lane cannot mask the partial error"
    );
    assert!(output_lane.claim_result());
    assert_eq!(rx.recv().await.unwrap(), "partial");
}

#[tokio::test]
async fn result_before_first_chunk_owns_the_same_arbiter() {
    let (tx, _rx) = mpsc::channel(1);
    let (sink, tokens) = RaceSink::new(tx, 2);
    let result_lane = StreamSink::Race(sink.handle(0));
    let output_lane = StreamSink::Race(sink.handle(1));
    assert!(result_lane.claim_result());
    assert!(tokens[1].is_cancelled());
    assert_eq!(
        output_lane.send(bytes::Bytes::from_static(b"late")).await,
        Err(StreamSinkError::Lost)
    );
}

#[tokio::test]
async fn closed_sink_returns_closed_error() {
    let (tx, _rx) = mpsc::channel::<bytes::Bytes>(1);
    let (sink, _tokens) = RaceSink::new(tx, 1);
    drop(_rx);
    let h0 = sink.handle(0);

    let result = h0.send(bytes::Bytes::from("x")).await;
    assert!(matches!(result, Err(StreamSinkError::Closed)));
}

#[tokio::test]
async fn discard_race_sink_allows_winner_without_closed_channel() {
    let (sink, tokens) = RaceSink::new_discard(2);
    let h0 = StreamSink::Race(sink.handle(0));
    let h1 = StreamSink::Race(sink.handle(1));

    assert_eq!(h0.send(bytes::Bytes::from_static(b"chunk")).await, Ok(()));
    assert!(!tokens[0].is_cancelled());
    assert!(tokens[1].is_cancelled());
    assert_eq!(
        h1.send(bytes::Bytes::from_static(b"late")).await,
        Err(StreamSinkError::Lost)
    );
    assert!(!h0.has_output());
    assert!(h0.claim_result());
    assert!(!h1.claim_result());
}

#[cfg(feature = "payments")]
async fn make_failing_credit_guard() -> Arc<crate::credit_budget::CreditStreamGuard> {
    let (_pool, conn_arc, _path) = crate::test_utils::fresh_pool();
    let key_id = {
        let conn = conn_arc.lock();
        let kid = crate::test_utils::seed_test_api_key(&conn);
        conn.execute(
            "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units) \
             VALUES (?1, 'grant', 1000000, 1000000)",
            rusqlite::params![kid.0],
        )
        .expect("seed credit grant");
        kid
    };
    let (mut req, _rx) = crate::test_utils::make_request(openproxy_types::ids::ComboId(1));
    req.api_key_id = Some(key_id);
    let combo = openproxy_types::combos::Combo {
        id: openproxy_types::ids::ComboId(1),
        name: "prepaid-test".into(),
        ..Default::default()
    };
    let target = openproxy_types::combos::ComboTarget {
        id: openproxy_types::ids::ComboTargetId(1),
        combo_id: openproxy_types::ids::ComboId(1),
        provider_id: openproxy_types::ids::ProviderId::new("openai"),
        ..Default::default()
    };
    let model = openproxy_types::models::Model {
        row_id: openproxy_types::ids::ModelRowId(1),
        provider_id: openproxy_types::ids::ProviderId::new("openai"),
        model_id: openproxy_types::ids::ModelId::new("gpt-4o"),
        max_output_tokens: Some(4096),
        ..Default::default()
    };
    // No open reservation intent exists in SQLite for req.request_id, so
    // every checkpoint attempt fails with "intent is no longer open".
    crate::credit_budget::stream_guard(conn_arc, &req, &combo, &target, &model, 128)
        .await
        .expect("stream_guard query succeeds")
        .expect("credit-based key must produce CreditStreamGuard")
}

#[cfg(feature = "payments")]
#[tokio::test(flavor = "multi_thread")]
async fn checkpoint_delivered_frame_and_flush_fail_closed_when_checkpoint_errors() {
    let sse_delta = bytes::Bytes::from_static(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"billable text\"}}]}\n\n",
    );

    // 1. DirectSink: first frame fails closed with DeliveryNotRecorded (reserved_units == 0).
    let (tx, _rx) = mpsc::channel(4);
    let direct = StreamSink::direct(tx);
    let guard_direct = make_failing_credit_guard().await;
    direct.attach_delivery_guard(Arc::clone(&guard_direct));
    assert_eq!(
        direct.send(sse_delta.clone()).await,
        Err(StreamSinkError::DeliveryNotRecorded)
    );
    assert_eq!(
        direct.flush_delivery().await,
        Err(StreamSinkError::DeliveryNotRecorded)
    );

    // 2. RaceSinkHandle: winning lane also fails closed with DeliveryNotRecorded.
    let (tx_race, _rx_race) = mpsc::channel(4);
    let (race_sink, _tokens) = RaceSink::new(tx_race, 2);
    let lane0 = StreamSink::Race(race_sink.handle(0));
    let guard_race = make_failing_credit_guard().await;
    lane0.attach_delivery_guard(guard_race);
    assert_eq!(
        lane0.send(sse_delta).await,
        Err(StreamSinkError::DeliveryNotRecorded)
    );
    assert_eq!(
        lane0.flush_delivery().await,
        Err(StreamSinkError::DeliveryNotRecorded)
    );
}
