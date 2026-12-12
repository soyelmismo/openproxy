use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn spawn_mock_server(responses: Vec<(&'static str, String)>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local mock");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        for (status_line, body) in responses {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        }
    });
    format!("http://{addr}")
}

#[test]
fn test_streak_calculation() {
    let days = vec![
        SigninDayItem {
            day_no: 1,
            points: 10,
            bonus_points: None,
            status: SigninDayStatus::Claimed as u8,
            is_today: false,
        },
        SigninDayItem {
            day_no: 2,
            points: 20,
            bonus_points: None,
            status: SigninDayStatus::Claimed as u8,
            is_today: false,
        },
        SigninDayItem {
            day_no: 3,
            points: 30,
            bonus_points: None,
            status: SigninDayStatus::Claimed as u8,
            is_today: true,
        },
        SigninDayItem {
            day_no: 4,
            points: 40,
            bonus_points: None,
            status: SigninDayStatus::Upcoming as u8,
            is_today: false,
        },
    ];
    assert_eq!(calculate_streak(&days), 3);
}

#[tokio::test]
async fn test_http_500_preserves_base_resp_error_body() {
    let client = UpstreamClient::new();
    let origin = spawn_mock_server(vec![(
        "500 Internal Server Error",
        r#"{"base_resp":{"status_code":1004,"status_msg":"login fail"}}"#.to_string(),
    )])
    .await;

    let err = execute_daily_checkin_at_origin(
        &client,
        &origin,
        "tok-test",
        "user-1",
        MiniMaxRegion::Global,
        None,
    )
    .await
    .expect_err("HTTP 500 must fail");

    let rendered = err.to_string();
    assert!(
        rendered.contains("500"),
        "error message must include HTTP status 500: {rendered}"
    );
    assert!(
        rendered.contains("[1004] login fail"),
        "error message must include base_resp code and msg: {rendered}"
    );
    assert!(
        matches!(err, CoreError::UpstreamError { status: 500, .. }),
        "expected CoreError::UpstreamError with status 500, got: {err:?}"
    );

    let long_body = format!("err\n{}", "x".repeat(800));
    let origin_plain = spawn_mock_server(vec![("502 Bad Gateway", long_body)]).await;
    let err_plain = fetch_signin_panel_at_origin(
        &client,
        &origin_plain,
        "tok-test",
        "user-1",
        MiniMaxRegion::Global,
        None,
    )
    .await
    .expect_err("HTTP 502 must fail");
    match err_plain {
        CoreError::UpstreamError { status, body, .. } => {
            assert_eq!(status, 502);
            assert!(body.len() <= MAX_ERROR_BODY_BYTES);
            assert!(!body.contains('\n'));
            assert!(body.starts_with("err "));
        }
        other => panic!("expected CoreError::UpstreamError, got: {other:?}"),
    }
}

#[tokio::test]
async fn test_claim_result_already_claimed_does_not_inflate_streak_or_points() {
    let client = UpstreamClient::new();
    let status_body = r#"{
        "base_resp": {"status_code": 0, "status_msg": "success"},
        "data": {
            "days": [
                {"day_no": 1, "points": 10, "status": 3, "is_today": false},
                {"day_no": 2, "points": 20, "status": 3, "is_today": false},
                {"day_no": 3, "points": 30, "status": 2, "is_today": true}
            ]
        }
    }"#;

    // Case 1: claim_result == 2 without panel -> keeps panel streak (2), no +1 inflation, 0 points.
    let claim_no_panel = r#"{
        "base_resp": {"status_code": 0, "status_msg": "success"},
        "data": {
            "claim_id": "c-dup",
            "claim_result": 2,
            "day_no": 3,
            "points": 30
        }
    }"#;
    let origin = spawn_mock_server(vec![
        ("200 OK", status_body.to_string()),
        ("200 OK", claim_no_panel.to_string()),
    ])
    .await;

    let summary = execute_daily_checkin_at_origin(
        &client,
        &origin,
        "tok-test",
        "user-1",
        MiniMaxRegion::Global,
        None,
    )
    .await
    .expect("already claimed should return Ok summary");

    assert!(summary.already_claimed);
    assert!(summary.claimed_today);
    assert_eq!(summary.points_claimed, 0);
    assert_eq!(summary.streak_days, 2);

    // Case 2: claim_result == 2 with panel -> calculates streak from claim.panel (3), 0 points.
    let claim_with_panel = r#"{
        "base_resp": {"status_code": 0, "status_msg": "success"},
        "data": {
            "claim_id": "c-dup-2",
            "claim_result": 2,
            "day_no": 3,
            "points": 30,
            "panel": {
                "days": [
                    {"day_no": 1, "points": 10, "status": 3, "is_today": false},
                    {"day_no": 2, "points": 20, "status": 3, "is_today": false},
                    {"day_no": 3, "points": 30, "status": 3, "is_today": true}
                ]
            }
        }
    }"#;
    let origin_with_panel = spawn_mock_server(vec![
        ("200 OK", status_body.to_string()),
        ("200 OK", claim_with_panel.to_string()),
    ])
    .await;

    let summary_with_panel = execute_daily_checkin_at_origin(
        &client,
        &origin_with_panel,
        "tok-test",
        "user-1",
        MiniMaxRegion::Global,
        None,
    )
    .await
    .expect("already claimed with panel should return Ok summary");

    assert!(summary_with_panel.already_claimed);
    assert!(summary_with_panel.claimed_today);
    assert_eq!(summary_with_panel.points_claimed, 0);
    assert_eq!(summary_with_panel.streak_days, 3);
}

#[tokio::test]
async fn test_claim_result_claimed_increments_streak_and_sets_claimed_today() {
    let client = UpstreamClient::new();
    let status_body = r#"{
        "base_resp": {"status_code": 0, "status_msg": "success"},
        "data": {
            "days": [
                {"day_no": 1, "points": 10, "status": 3, "is_today": false},
                {"day_no": 2, "points": 20, "status": 3, "is_today": false},
                {"day_no": 3, "points": 30, "status": 2, "is_today": true}
            ]
        }
    }"#;
    let claim_ok = r#"{
        "base_resp": {"status_code": 0, "status_msg": "success"},
        "data": {
            "claim_id": "c-ok",
            "claim_result": 1,
            "day_no": 3,
            "points": 30
        }
    }"#;

    let origin = spawn_mock_server(vec![
        ("200 OK", status_body.to_string()),
        ("200 OK", claim_ok.to_string()),
    ])
    .await;

    let summary = execute_daily_checkin_at_origin(
        &client,
        &origin,
        "tok-test",
        "user-1",
        MiniMaxRegion::Global,
        None,
    )
    .await
    .expect("claim_result == 1 should succeed");

    assert!(!summary.already_claimed);
    assert!(summary.claimed_today);
    assert_eq!(summary.points_claimed, 30);
    assert_eq!(summary.streak_days, 3);
}

#[tokio::test]
async fn test_upcoming_and_disabled_return_claimed_today_false() {
    let client = UpstreamClient::new();

    for (label, status_code) in [
        ("upcoming", SigninDayStatus::Upcoming as u8),
        ("disabled", SigninDayStatus::Disabled as u8),
    ] {
        let status_body = format!(
            r#"{{
                "base_resp": {{"status_code": 0, "status_msg": "success"}},
                "data": {{
                    "days": [
                        {{"day_no": 1, "points": 10, "status": 3, "is_today": false}},
                        {{"day_no": 2, "points": 20, "status": {status_code}, "is_today": true}}
                    ]
                }}
            }}"#
        );
        let origin = spawn_mock_server(vec![("200 OK", status_body)]).await;
        let summary = execute_daily_checkin_at_origin(
            &client,
            &origin,
            "tok-test",
            "user-1",
            MiniMaxRegion::Global,
            None,
        )
        .await
        .expect("non-claimable status should return Ok summary");

        assert!(
            !summary.claimed_today,
            "{label}: claimed_today must be false"
        );
        assert!(
            !summary.already_claimed,
            "{label}: already_claimed must be false"
        );
        assert_eq!(summary.points_claimed, 0);
    }

    // Missing `is_today: true` day also returns claimed_today == false.
    let no_today_body = r#"{
        "base_resp": {"status_code": 0, "status_msg": "success"},
        "data": {
            "days": [
                {"day_no": 1, "points": 10, "status": 3, "is_today": false}
            ]
        }
    }"#;
    let origin = spawn_mock_server(vec![("200 OK", no_today_body.to_string())]).await;
    let summary = execute_daily_checkin_at_origin(
        &client,
        &origin,
        "tok-test",
        "user-1",
        MiniMaxRegion::Global,
        None,
    )
    .await
    .expect("missing today should return Ok summary");

    assert!(!summary.claimed_today);
    assert!(!summary.already_claimed);
    assert_eq!(summary.points_claimed, 0);
}

#[tokio::test]
async fn test_checkin_uses_public_gateway_query_params_and_china_origin() {
    assert_eq!(
        MiniMaxRegion::China.gateway_origin(),
        "https://agent.minimaxi.com"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local mock");
    let addr = listener.local_addr().expect("local_addr");
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(2);

    tokio::spawn(async move {
        let status_body = r#"{"base_resp":{"status_code":0,"status_msg":"ok"},"data":{"cycle_id":"c1","days":[{"day_no":1,"points":10,"status":2,"is_today":true}]}}"#;
        let claim_body = r#"{"base_resp":{"status_code":0,"status_msg":"ok"},"data":{"claim_result":1,"day_no":1,"points":10,"panel":{"cycle_id":"c1","days":[{"day_no":1,"points":10,"status":3,"is_today":true}]}}}"#;
        for body in [status_body, claim_body] {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let _ = tx.send(req_line).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        }
    });

    let client = UpstreamClient::new();
    let origin = format!("http://{addr}");
    let summary = execute_daily_checkin_at_origin(
        &client,
        &origin,
        "tok-cn",
        "424242",
        MiniMaxRegion::China,
        None,
    )
    .await
    .expect("checkin succeeds");
    assert!(summary.claimed_today);
    assert_eq!(summary.points_claimed, 10);

    let status_req = rx.recv().await.expect("status request line");
    let claim_req = rx.recv().await.expect("claim request line");
    for (label, line) in [("status", status_req), ("claim", claim_req)] {
        assert!(
            line.contains("device_platform=web"),
            "{label} missing device_platform=web: {line}"
        );
        assert!(
            line.contains("is_desktop=1"),
            "{label} missing is_desktop=1: {line}"
        );
        assert!(
            line.contains("desktop_version=0.8.5"),
            "{label} missing desktop_version=0.8.5: {line}"
        );
        assert!(
            line.contains("sys_language=zh&lang=zh"),
            "{label} missing zh language params: {line}"
        );
        assert!(
            line.contains("user_id=424242&client=mcode"),
            "{label} missing user_id/client params: {line}"
        );
    }
}
