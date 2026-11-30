use super::*;

#[tokio::test]
async fn unary_cancel_token_propagates_race_cancel() {
    let (mut req, _tx) = crate::test_utils::make_request(openproxy_types::ids::ComboId(1));
    let race_token = openproxy_adapters::upstream::CancellationToken::new();
    req.race_cancel = Some(race_token.clone());

    let token = crate::dispatcher::build_request_cancel_token(&req);
    assert!(!token.is_cancelled());
    race_token.cancel();
    tokio::time::timeout(std::time::Duration::from_millis(200), token.cancelled())
        .await
        .expect("race_cancel must cancel unary upstream token");
    assert!(token.is_cancelled());
}

#[test]
fn map_unary_sink_error_classifies_lost_closed_and_delivery_failures() {
    let (err, status) = map_unary_sink_error(crate::StreamSinkError::Lost, None);
    assert!(matches!(err, CoreError::RaceLost));
    assert_eq!(status, CoreError::RaceLost.http_status());

    let (err, status) = map_unary_sink_error(crate::StreamSinkError::Closed, None);
    assert!(matches!(
        err,
        CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected)
    ));
    assert_eq!(status, 499);

    let (err, status) = map_unary_sink_error(crate::StreamSinkError::DeliveryNotRecorded, None);
    assert!(matches!(err, CoreError::Internal(_)));
    assert_eq!(status, 500);
}
