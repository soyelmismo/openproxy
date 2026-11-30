use super::{
    AppState, Deserialize, HeaderMap, IntoResponse, Message, StatusCode, StreamExt, WebSocket,
    WebSocketUpgrade, authenticate_admin_ws, json,
};
use crate::handlers::admin::debug::json_text;
use axum::extract::{Query, State};
use openproxy_core::usage as core_usage;

pub const WS_OUTBOX_CAPACITY: usize = 2048;
pub const USAGE_RECENT_MAX_SINCE_ID: i64 = i64::MAX / 2;

#[derive(Debug, Deserialize)]
pub struct ClientWsMessage {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(alias = "cursor")]
    pub since_id: Option<i64>,
}

pub enum NotifRxEvent {
    Event(Box<openproxy_core::notifications::NotificationEvent>),
    Lagged(u64),
    Closed,
}

/// Query parameters accepted by the `/admin/ws` upgrade.
///
/// `ticket` is a single-use, 30-second credential minted by
/// `POST /admin/api/ws-ticket` (see `state::WsTicketStore`). Raw API keys
/// are NOT accepted in the query string: reverse proxies log the request
/// line, so a `?token=<key>` would leak the long-lived secret to every
/// reader of the access log.
#[derive(Debug, Default, Deserialize)]
pub struct UsageStreamQuery {
    pub ticket: Option<String>,
}

fn is_allowed_origin(origin: &str, host: &str) -> bool {
    let is_same_host = !host.is_empty()
        && (origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            == Some(host));
    if is_same_host {
        return true;
    }

    // Security (audit H-17): loopback origins are accepted only when the
    // request Host is itself loopback — i.e. a local development deployment.
    // Previously ANY localhost origin (any port) passed even when the
    // dashboard was served from a public domain, so a malicious local
    // process (dev-server, compromised npm tool) cleared the origin gate;
    // only the Bearer/ticket authentication stopped it. Defense in depth:
    // the gate must not depend on the layer behind it.
    let Some(origin_authority) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    if host.is_empty() {
        return false;
    }
    let origin_host = extract_host_without_port(origin_authority);
    let request_host = extract_host_without_port(host);
    let origin_is_loopback = matches!(origin_host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    let request_is_local = matches!(request_host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    origin_is_loopback && request_is_local
}

fn extract_host_without_port(authority: &str) -> &str {
    if let Some(end_bracket) = authority.find(']')
        && authority.starts_with('[')
    {
        return &authority[..=end_bracket];
    }
    authority.split(':').next().unwrap_or(authority)
}

fn check_cswsh_origin(headers: &HeaderMap) -> Result<(), (StatusCode, &'static str)> {
    let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) else {
        return Ok(());
    };

    // A `Host` header can be rewritten to the public name by a trusted reverse
    // proxy, and any client can set `X-Forwarded-Host`, so that header is a fallback.
    let host = headers
        .get("host")
        .or_else(|| headers.get("x-forwarded-host"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if !is_allowed_origin(origin, host) {
        tracing::warn!(
            origin = %origin,
            host = %host,
            "WebSocket connection rejected: non-matching origin"
        );
        return Err((StatusCode::FORBIDDEN, "Forbidden: origin mismatch"));
    }
    Ok(())
}

pub async fn usage_stream(
    State(s): State<AppState>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Query(q): Query<UsageStreamQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl axum::response::IntoResponse {
    if let Err(resp) = check_cswsh_origin(&headers) {
        return resp.into_response();
    }

    // Security (audit H-16): the handshake authenticates OUTSIDE
    // admin_auth_middleware, so the OP-27 failure throttle never saw it — an
    // IP already blocked on /admin/api could keep brute-forcing Bearer keys
    // and single-use tickets through the upgrade path. Route handshake
    // failures through the same limiter, and apply the cached-valid-key
    // escape hatch so a blocked shared IP does not lock out the dashboard's
    // own streams.
    let client_ip = crate::client_ip::resolve_client_ip(
        &headers,
        Some(&addr),
        &s.config().server.trusted_proxies,
    )
    .unwrap_or_else(|| addr.ip());
    if s.admin_limiter().is_blocked(client_ip) {
        // Delegates to validate_key_record via shared is_cached_key_valid_for_scope helper.
        let known_good_key = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .is_some_and(|token| {
                crate::middleware::auth::is_cached_key_valid_for_scope(&s, token, "manage")
            });
        if !known_good_key {
            return crate::error::ApiError(openproxy_types::CoreError::RateLimited {
                provider: "admin_auth_throttle".into(),
                retry_after_ms: 60_000,
                is_proxy_rotated: false,
            })
            .into_response();
        }
    }

    match authenticate_admin_ws(&s, &headers, q.ticket.as_deref(), Some(&addr)).await {
        Ok(identity) => {
            s.admin_limiter().record_success(client_ip);
            // Security (OP-27): cap concurrent dashboard streams per key so a
            // single manage key cannot pin unlimited WS tasks. Dev-bypass
            // sessions carry no key and are not capped (feature-gated builds
            // only).
            let ws_guard = match identity.key.as_ref().map(|k| k.id) {
                Some(key_id) => match s.admin_limiter_arc().try_acquire_ws(key_id) {
                    Some(guard) => Some(guard),
                    None => {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            "too many concurrent dashboard streams for this key",
                        )
                            .into_response();
                    }
                },
                None => None,
            };
            // Security (audit H-18): bound the inbound frames. The dashboard
            // WS only ever receives tiny control pings; tungstenite's
            // defaults (16 MiB frames / 64 MiB messages) let an authenticated
            // key materialise large buffers per connection for nothing.
            ws.max_frame_size(64 * 1024)
                .max_message_size(64 * 1024)
                .on_upgrade(move |socket| {
                    let s = s;
                    let _guard = ws_guard;
                    async move { stream_usage_rows(socket, s).await }
                })
                .into_response()
        }
        Err(e) => {
            s.admin_limiter().record_failure(client_ip);
            e.into_response()
        }
    }
}

/// `POST /admin/api/ws-ticket` — mint a single-use ticket for the `/admin/ws`
/// handshake. Runs behind `admin_auth_middleware`, so the caller already proved
/// possession of a `manage` key; the ticket is bound to that key and
/// re-validated when redeemed.
pub async fn issue_ws_ticket(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
) -> Result<axum::Json<serde_json::Value>, super::ApiError> {
    let key_id = identity
        .as_ref()
        .and_then(|axum::Extension(id)| id.key.as_ref())
        .map(|k| k.id)
        .ok_or_else(|| {
            // Dev bypass has no identity to bind a ticket to; the bypassed WS
            // handshake needs none either.
            super::ApiError(super::CoreError::Auth(
                "ws tickets require an authenticated api key".into(),
            ))
        })?;
    let ticket = s.ws_tickets().issue(key_id).ok_or_else(|| {
        super::ApiError(super::CoreError::Internal(
            "too many outstanding ws tickets; retry shortly".into(),
        ))
    })?;
    Ok(axum::Json(json!({
        "ticket": ticket,
        "expires_in_secs": crate::state::WsTicketStore::TTL.as_secs(),
    })))
}

async fn outbox_send(tx: &tokio::sync::mpsc::Sender<Box<str>>, val: serde_json::Value) {
    if let Ok(text) = json_text(&val) {
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(250),
            tx.send(text.into_boxed_str()),
        )
        .await;
    }
}

fn outbox_try_send(tx: &tokio::sync::mpsc::Sender<Box<str>>, val: &serde_json::Value) {
    if let Ok(text) = json_text(val) {
        let _ = tx.try_send(text.into_boxed_str());
    }
}

async fn send_inflight_sync(outbox_tx: &tokio::sync::mpsc::Sender<Box<str>>) {
    let active = openproxy_core::usage::get_active_inflight_attempts();
    let snap_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    outbox_send(
        outbox_tx,
        json!({
            "type": "inflight_sync",
            "server_now": snap_now,
            "attempts": active,
        }),
    )
    .await;
}

async fn handle_stage_event(
    stage: Result<openproxy_types::usage::StageEvent, tokio::sync::broadcast::error::RecvError>,
    outbox_tx: &tokio::sync::mpsc::Sender<Box<str>>,
) -> bool {
    match stage {
        Ok(event) => {
            outbox_send(outbox_tx, json!({ "type": "stage", "data": event })).await;
            true
        }
        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
            tracing::warn!(
                "stage broadcast lagged; {} event(s) skipped — sending inflight snapshot",
                skipped
            );
            send_inflight_sync(outbox_tx).await;
            true
        }
        Err(tokio::sync::broadcast::error::RecvError::Closed) => false,
    }
}

async fn handle_usage_event(
    usage: Result<openproxy_types::usage::RecentUsageRow, tokio::sync::broadcast::error::RecvError>,
    last_known_id: &mut i64,
    outbox_tx: &tokio::sync::mpsc::Sender<Box<str>>,
) -> bool {
    match usage {
        Ok(row) => {
            if row.id.0 > *last_known_id {
                *last_known_id = row.id.0;
            }
            outbox_send(outbox_tx, json!({ "type": "row", "data": row })).await;
            true
        }
        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
            tracing::warn!(
                "usage broadcast lagged; {} row(s) skipped — sending inflight snapshot",
                skipped
            );
            send_inflight_sync(outbox_tx).await;
            true
        }
        Err(tokio::sync::broadcast::error::RecvError::Closed) => false,
    }
}

async fn recv_next_notification(
    notification_rx: &mut Option<
        tokio::sync::broadcast::Receiver<openproxy_core::notifications::NotificationEvent>,
    >,
) -> NotifRxEvent {
    match notification_rx.as_mut() {
        Some(rx) => match rx.recv().await {
            Ok(n) => NotifRxEvent::Event(Box::new(n)),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => NotifRxEvent::Lagged(n),
            Err(tokio::sync::broadcast::error::RecvError::Closed) => NotifRxEvent::Closed,
        },
        None => std::future::pending().await,
    }
}

async fn handle_notification_event(
    evt: NotifRxEvent,
    notification_rx: &mut Option<
        tokio::sync::broadcast::Receiver<openproxy_core::notifications::NotificationEvent>,
    >,
    outbox_tx: &tokio::sync::mpsc::Sender<Box<str>>,
) {
    match evt {
        NotifRxEvent::Event(n) => {
            outbox_send(outbox_tx, json!({ "type": "notification", "data": n })).await;
        }
        NotifRxEvent::Lagged(skipped) => {
            outbox_try_send(
                outbox_tx,
                &json!({
                    "type": "lag_warning",
                    "skipped": skipped,
                    "channel": "notifications",
                    "message": format!(
                        "notifications broadcast channel lagged; {} event(s) skipped — refetch via GET /admin/api/notifications",
                        skipped
                    ),
                }),
            );
        }
        NotifRxEvent::Closed => {
            *notification_rx = None;
        }
    }
}

async fn handle_client_subscribe(
    since_id: Option<i64>,
    state: &AppState,
    last_known_id: &mut i64,
    outbox_tx: &tokio::sync::mpsc::Sender<Box<str>>,
) {
    let since_id = since_id.unwrap_or(0).clamp(0, USAGE_RECENT_MAX_SINCE_ID);
    let pool = std::sync::Arc::clone(state.db_pool());
    let rows: Vec<openproxy_types::usage::RecentUsageRow> =
        tokio::task::spawn_blocking(move || {
            let r = pool.try_reader_for(std::time::Duration::from_secs(5));
            let Some(r) = r else {
                tracing::error!("stream_usage_rows: subscribe reader lock timeout");
                return Vec::new();
            };
            let rows = match core_usage::recent(&r, since_id, 100) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!(error = %e, "stream_usage_rows: subscribe recent query failed");
                    Vec::new()
                }
            };
            drop(r);
            rows.into_iter()
                .map(openproxy_types::usage::redact_for_broadcast)
                .collect()
        })
        .await
        .unwrap_or_else(|e| {
            tracing::error!(error = %e, "stream_usage_rows: subscribe spawn_blocking failed");
            Vec::new()
        });
    if let Some(mx) = rows.iter().map(|r| r.id.0).max() {
        *last_known_id = (*last_known_id).max(mx);
    }
    outbox_send(outbox_tx, json!({ "type": "history", "rows": rows })).await;
}

async fn handle_client_text_message(
    text: &str,
    state: &AppState,
    last_known_id: &mut i64,
    outbox_tx: &tokio::sync::mpsc::Sender<Box<str>>,
) {
    let msg: ClientWsMessage = match serde_json::from_str(text) {
        Ok(msg) => msg,
        Err(e) => {
            outbox_try_send(
                outbox_tx,
                &json!({
                    "type": "error",
                    "message": format!("invalid client message: {e}"),
                }),
            );
            return;
        }
    };

    match msg.msg_type.as_str() {
        "subscribe" => {
            handle_client_subscribe(msg.since_id, state, last_known_id, outbox_tx).await;
        }
        "ping" => {
            let now_str = chrono::Utc::now().to_rfc3339();
            outbox_try_send(
                outbox_tx,
                &json!({ "type": "pong", "server_time": now_str }),
            );
        }
        _ => {
            outbox_try_send(
                outbox_tx,
                &json!({
                    "type": "error",
                    "message": format!("unknown message type: {}", msg.msg_type),
                }),
            );
        }
    }
}

async fn handle_incoming_ws_message(
    incoming: Option<Result<Message, axum::Error>>,
    state: &AppState,
    last_known_id: &mut i64,
    outbox_tx: &tokio::sync::mpsc::Sender<Box<str>>,
) -> bool {
    match incoming {
        Some(Ok(Message::Text(text))) => {
            handle_client_text_message(&text, state, last_known_id, outbox_tx).await;
            true
        }
        Some(Ok(Message::Close(_))) | None => false,
        Some(Ok(_)) => true,
        Some(Err(e)) => {
            tracing::debug!(error = %e, "stream_usage_rows: ws_receiver error");
            false
        }
    }
}

async fn fetch_initial_history_snapshot(state: &AppState) -> (i64, serde_json::Value) {
    let pool = std::sync::Arc::clone(state.db_pool());
    let rows = tokio::task::spawn_blocking(move || {
        let r = pool.try_reader_for(std::time::Duration::from_secs(5));
        let Some(r) = r else {
            tracing::error!("stream_usage_rows: initial history reader lock timeout");
            return Vec::new();
        };
        match core_usage::recent_desc(&r, 100) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "stream_usage_rows: initial history query failed, \
                     sending empty history and continuing with live events"
                );
                Vec::new()
            }
        }
    })
    .await
    .unwrap_or_else(|e| {
        tracing::error!(error = %e, "stream_usage_rows: initial history spawn_blocking failed");
        Vec::new()
    });
    let last_known_id = rows.iter().map(|r| r.id.0).max().unwrap_or(0);
    let active_attempts = openproxy_core::usage::get_active_inflight_attempts();
    let server_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let snapshot = json!({
        "type": "snapshot",
        "cursor": 0,
        "server_now": server_now,
        "rows": rows.into_iter().map(openproxy_types::usage::redact_for_broadcast).collect::<Vec<_>>(),
        "attempts": active_attempts,
    });
    (last_known_id, snapshot)
}

fn spawn_ws_sender_task(
    mut ws_sender: futures::stream::SplitSink<WebSocket, Message>,
    mut outbox_rx: tokio::sync::mpsc::Receiver<Box<str>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use futures::SinkExt;
        while let Some(text) = outbox_rx.recv().await {
            if let Err(e) = ws_sender
                .send(Message::Text(text.into_string().into()))
                .await
            {
                tracing::debug!(error = %e, "stream_usage_rows: ws_sender.send failed, exiting sender task");
                return;
            }
        }
        let _ = ws_sender.send(Message::Close(None)).await;
        let _ = ws_sender.close().await;
    })
}

async fn run_ws_usage_event_loop(
    state: &AppState,
    mut ws_receiver: futures::stream::SplitStream<WebSocket>,
    outbox_tx: tokio::sync::mpsc::Sender<Box<str>>,
    mut last_known_id: i64,
) {
    let mut usage_rx = state.usage_tx().subscribe();
    let mut stage_rx = state.stage_tx().subscribe();
    let mut models_rx = state.models_refreshed_tx().subscribe();
    let mut notification_rx =
        openproxy_core::notifications::try_get_tx().map(tokio::sync::broadcast::Sender::subscribe);

    loop {
        tokio::select! {
            biased;
            stage = stage_rx.recv() => {
                if !handle_stage_event(stage, &outbox_tx).await {
                    break;
                }
            }
            models = models_rx.recv() => {
                match models {
                    Ok(m) => {
                        outbox_send(&outbox_tx, json!({ "type": "models_refreshed", "data": m })).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            usage = usage_rx.recv() => {
                if !handle_usage_event(usage, &mut last_known_id, &outbox_tx).await {
                    break;
                }
            }
            evt = recv_next_notification(&mut notification_rx) => {
                handle_notification_event(evt, &mut notification_rx, &outbox_tx).await;
            }
            incoming = ws_receiver.next() => {
                if !handle_incoming_ws_message(incoming, state, &mut last_known_id, &outbox_tx).await {
                    break;
                }
            }
        }
    }
}

pub async fn stream_usage_rows(socket: WebSocket, state: AppState) {
    let (ws_sender, ws_receiver) = socket.split();
    let (outbox_tx, outbox_rx) = tokio::sync::mpsc::channel::<Box<str>>(WS_OUTBOX_CAPACITY);
    let sender_task = spawn_ws_sender_task(ws_sender, outbox_rx);

    let (last_known_id, snapshot) = fetch_initial_history_snapshot(&state).await;
    outbox_send(&outbox_tx, snapshot).await;

    run_ws_usage_event_loop(&state, ws_receiver, outbox_tx, last_known_id).await;
    let _ = sender_task.await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_allowed_origin() {
        assert!(is_allowed_origin("http://example.com", "example.com"));
        assert!(is_allowed_origin("https://example.com", "example.com"));
        assert!(is_allowed_origin(
            "http://example.com:8080",
            "example.com:8080"
        ));
        assert!(!is_allowed_origin("http://malicious.com", "example.com"));
        // Audit H-17: loopback origins are only for loopback deployments —
        // a public Host must not accept a localhost origin (any port), or a
        // malicious local process would clear the CSWSH gate.
        assert!(!is_allowed_origin("http://localhost:3000", "example.com"));
        assert!(!is_allowed_origin("http://127.0.0.1:8000", "example.com"));
        // Local development (dashboard on localhost) keeps working.
        assert!(is_allowed_origin("http://localhost:3000", "localhost:8787"));
        assert!(is_allowed_origin("http://127.0.0.1:8000", "127.0.0.1:8787"));
        assert!(is_allowed_origin("http://[::1]:3000", "[::1]:8787"));
        assert!(is_allowed_origin("http://[::1]:3000", "localhost:8787"));
        assert!(!is_allowed_origin("http://[::1]:3000", "example.com"));
        assert!(!is_allowed_origin("http://localhost:3000", ""));
        assert!(!is_allowed_origin("localhost:3000", "localhost:8787"));
        assert!(!is_allowed_origin("http://example.com", ""));
    }

    #[test]
    fn test_client_ws_message_deserializes_cursor_and_since_id() {
        let with_since_id: ClientWsMessage =
            serde_json::from_str(r#"{"type":"subscribe","since_id":42}"#).unwrap();
        assert_eq!(with_since_id.msg_type, "subscribe");
        assert_eq!(with_since_id.since_id, Some(42));

        let with_cursor: ClientWsMessage =
            serde_json::from_str(r#"{"type":"subscribe","cursor":99}"#).unwrap();
        assert_eq!(with_cursor.msg_type, "subscribe");
        assert_eq!(with_cursor.since_id, Some(99));

        let without_cursor: ClientWsMessage = serde_json::from_str(r#"{"type":"ping"}"#).unwrap();
        assert_eq!(without_cursor.msg_type, "ping");
        assert_eq!(without_cursor.since_id, None);
    }
}
