//! Background and on-demand proxy probe and testing execution.

use super::crud::get_proxy;
use super::models::FreeProxy;
use super::validate_public_http_url;
use futures::StreamExt;
use openproxy_adapters::upstream::{
    ResolvedTimeouts, TimeoutProfile, UpstreamClient, UpstreamError, UpstreamRequest,
};
use openproxy_db::DbPool;
use openproxy_types::proxy_endpoint::{canonical_host, canonical_scheme, valid_auth};
use rusqlite::Connection;
use std::sync::Arc;

/// Validate a loaded probe target, mapping rejection to `None`.
async fn validated_probe_target(raw: &str) -> Option<String> {
    match validate_public_http_url(raw).await {
        Ok(()) => Some(raw.to_string()),
        Err(reason) => {
            tracing::warn!(
                url = %raw,
                reason = %reason,
                "proxy probe target rejected (not a public http(s) host); skipping this round"
            );
            None
        }
    }
}

const FALLBACK_PROBE_URL: &str = "https://www.gstatic.com/generate_204";

type ProbeResult = Result<i64, ProbeFailure>;

#[derive(Debug, PartialEq, Eq)]
enum ProbeFailure {
    Invalid,
    Authentication,
    Timeout,
    Transport,
    Status(u16),
}

impl ProbeFailure {
    fn label(&self) -> &'static str {
        match self {
            Self::Invalid => "invalid_configuration",
            Self::Authentication => "authentication",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::Status(_) => "target_status",
        }
    }
}

fn probe_timeout_profile(is_unknown_candidate: bool) -> TimeoutProfile {
    if is_unknown_candidate {
        TimeoutProfile::Custom(ResolvedTimeouts {
            dns_ms: 1500,
            dial_ms: 2000,
            tls_ms: 2000,
            write_ms: 1500,
            headers_ms: 2500,
            body_chunk_ms: 1500,
            total_ms: 2500,
        })
    } else {
        TimeoutProfile::Custom(ResolvedTimeouts {
            dns_ms: 1500,
            dial_ms: 2500,
            tls_ms: 2500,
            write_ms: 1500,
            headers_ms: 3500,
            body_chunk_ms: 1500,
            total_ms: 3500,
        })
    }
}

async fn run_probe(
    client: &Arc<UpstreamClient>,
    test_url: &str,
    proxy_url: Option<String>,
    profile: TimeoutProfile,
) -> ProbeResult {
    let req = match proxy_url {
        Some(url) => build_probe_request(test_url, url),
        None => UpstreamRequest::get(test_url),
    };
    let cancel = openproxy_adapters::upstream::CancellationToken::new();

    let start = std::time::Instant::now();
    let res = client.call(req, profile, cancel).await;

    match res {
        Ok(r) => match r.status.as_u16() {
            200 | 204 => Ok(start.elapsed().as_millis() as i64),
            407 => Err(ProbeFailure::Authentication),
            code => Err(ProbeFailure::Status(code)),
        },
        Err(UpstreamError::Timeout(_)) => Err(ProbeFailure::Timeout),
        Err(UpstreamError::Invalid(_)) => Err(ProbeFailure::Invalid),
        Err(UpstreamError::Connection(msg)) if msg.contains("Proxy authentication:") => {
            Err(ProbeFailure::Authentication)
        }
        Err(_) => Err(ProbeFailure::Transport),
    }
}

async fn healthy_probe_targets(client: &Arc<UpstreamClient>, primary: &str) -> Vec<String> {
    let checks = [primary, FALLBACK_PROBE_URL];
    let results =
        futures::future::join_all(checks.into_iter().enumerate().map(|(i, url)| async move {
            if i == 1 && url == primary {
                return None;
            }
            // Direct controls prevent a public target outage from poisoning the pool.
            let url = validated_probe_target(url).await?;
            match run_probe(client, &url, None, probe_timeout_profile(false)).await {
                Ok(_) => Some(url),
                Err(reason) => {
                    tracing::warn!(category = reason.label(), "Proxy probe control failed");
                    None
                }
            }
        }))
        .await;
    results.into_iter().flatten().collect()
}

pub(crate) struct ProxyTestCandidate {
    pub(crate) id: Box<str>,
    scheme: Box<str>,
    host: Box<str>,
    username: Option<Box<str>>,
    password: Option<Box<str>>,
    status: Box<str>,
    last_validated: Option<Box<str>>,
    port: u16,
}

async fn test_proxy_candidate(
    client: &Arc<UpstreamClient>,
    targets: &[String],
    candidate: &ProxyTestCandidate,
) -> ProbeResult {
    let scheme = canonical_scheme(&candidate.scheme).ok_or(ProbeFailure::Invalid)?;
    let host = canonical_host(&candidate.host)
        .filter(|_| candidate.port != 0)
        .ok_or(ProbeFailure::Invalid)?;
    if !valid_auth(
        scheme,
        candidate.username.as_deref(),
        candidate.password.as_deref(),
    ) {
        return Err(ProbeFailure::Invalid);
    }
    let proxy_url = openproxy_db::free_proxies::format_proxy_url(
        scheme,
        &host,
        i64::from(candidate.port),
        candidate.username.as_deref(),
        candidate.password.as_deref(),
    );
    let profile = probe_timeout_profile(&*candidate.status == "unknown");
    let first = run_probe(client, &targets[0], Some(proxy_url), profile).await;
    let retry = matches!(first, Err(ProbeFailure::Status(_)))
        || (&*candidate.status == "alive"
            && matches!(first, Err(ProbeFailure::Timeout | ProbeFailure::Transport)));
    if retry {
        let fallback = targets.get(1).unwrap_or(&targets[0]);
        let retry_url = openproxy_db::free_proxies::format_proxy_url(
            scheme,
            &host,
            i64::from(candidate.port),
            candidate.username.as_deref(),
            candidate.password.as_deref(),
        );
        return run_probe(client, fallback, Some(retry_url), profile).await;
    }
    first
}

fn map_candidate(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProxyTestCandidate> {
    Ok(ProxyTestCandidate {
        id: row.get::<_, String>(0)?.into_boxed_str(),
        scheme: row.get::<_, String>(1)?.into_boxed_str(),
        host: row.get::<_, String>(2)?.into_boxed_str(),
        port: row.get(3)?,
        username: row.get::<_, Option<String>>(4)?.map(String::into_boxed_str),
        password: row.get::<_, Option<String>>(5)?.map(String::into_boxed_str),
        status: row.get::<_, String>(6)?.into_boxed_str(),
        last_validated: row.get::<_, Option<String>>(7)?.map(String::into_boxed_str),
    })
}

fn fetch_proxy_test_target(
    conn: &Connection,
    id: &str,
) -> crate::error::Result<ProxyTestCandidate> {
    conn.query_row(
        "SELECT id, type, host, port, username, password, status, last_validated FROM free_proxies WHERE id = ?1",
        [id], map_candidate,
    ).map_err(openproxy_db::error::map_db_error)
}

// A concurrent import or validation may have changed the candidate while the
// network request was in flight. Never apply a result to that newer snapshot.
const UPDATE_PROBE: &str = "UPDATE free_proxies
    SET status = ?1, latency_ms = ?2, last_validated = ?3, updated_at = ?3
    WHERE id = ?4 AND type = ?5 AND host = ?6 AND port = ?7
    AND username IS ?8 AND password IS ?9 AND status = ?10 AND last_validated IS ?11";

fn apply_proxy_test_result(
    stmt: &mut rusqlite::Statement<'_>,
    candidate: &ProxyTestCandidate,
    result: &ProbeResult,
    now: &str,
) -> crate::error::Result<()> {
    let (status, latency) = match result {
        Ok(ms) => ("alive", Some(*ms)),
        Err(_) => ("dead", None),
    };
    stmt.execute(rusqlite::params![
        status,
        latency,
        now,
        &*candidate.id,
        &*candidate.scheme,
        &*candidate.host,
        candidate.port,
        candidate.username.as_deref(),
        candidate.password.as_deref(),
        &*candidate.status,
        candidate.last_validated.as_deref(),
    ])
    .map_err(openproxy_db::error::map_db_error)?;
    Ok(())
}

pub async fn test_single_proxy(db_pool: Arc<DbPool>, id: &str) -> crate::error::Result<FreeProxy> {
    let id_owned = id.to_string();

    let id_for_read = id_owned.clone();
    let (raw_test_url, candidate) = db_pool
        .spawn_read(move |r| {
            let test_url = openproxy_db::app_config::load_proxy_test_url(r)
                .unwrap_or_else(|_| openproxy_db::app_config::PROXY_TEST_URL_DEFAULT.to_string());
            let candidate = fetch_proxy_test_target(r, &id_for_read)?;
            Ok((test_url, candidate))
        })
        .await?;

    // Ephemeral client scoped strictly to this probe (zero idle RSS).
    let client = UpstreamClient::new();

    // Security (audit H-2): revalidate the stored probe target at every use
    // — a value planted via a restored backup or written straight to the DB
    // must never turn the probe into an internal scanner.
    let targets = healthy_probe_targets(&client, &raw_test_url).await;
    if targets.is_empty() {
        return Err(crate::error::CoreError::ServiceUnavailable(
            "No healthy proxy probe target".into(),
        ));
    }
    let test_res = test_proxy_candidate(&client, &targets, &candidate).await;
    drop(client);
    if let Err(reason) = &test_res {
        tracing::info!(proxy_id = %id, category = reason.label(), "Manual proxy probe failed");
    }

    let id = id_owned;
    let p = db_pool
        .spawn_write(move |w| {
            let mut stmt = w
                .prepare_cached(UPDATE_PROBE)
                .map_err(openproxy_db::error::map_db_error)?;
            apply_proxy_test_result(
                &mut stmt,
                &candidate,
                &test_res,
                &chrono::Utc::now().to_rfc3339(),
            )?;
            get_proxy(w, &id)?.ok_or_else(|| crate::error::CoreError::NotFound {
                what: "proxy".to_string(),
                id,
            })
        })
        .await?;

    Ok(p)
}

pub const CANDIDATE_BATCH_LIMIT: usize = 100;

pub(crate) fn fetch_background_test_proxies_with_limit(
    conn: &Connection,
    limit: usize,
) -> Vec<ProxyTestCandidate> {
    let now = chrono::Utc::now();
    let alive_cutoff = (now - chrono::Duration::minutes(30)).to_rfc3339();
    let dead_cutoff = (now - chrono::Duration::hours(24)).to_rfc3339();
    let mut stmt = match conn.prepare_cached(
        "
        SELECT id, type, host, port, username, password, status, last_validated FROM free_proxies
        WHERE
            status = 'unknown'
            OR (status = 'alive' AND (last_validated IS NULL OR last_validated < ?1))
            OR (status = 'dead' AND (last_validated IS NULL OR last_validated < ?2))
        ORDER BY
            CASE
                WHEN status = 'alive' AND last_validated IS NOT NULL AND last_validated < ?1 THEN 1
                WHEN status = 'unknown' THEN 2
                WHEN status = 'alive' AND last_validated IS NULL THEN 3
                WHEN status = 'dead' AND last_validated IS NOT NULL AND last_validated < ?2 THEN 4
                WHEN status = 'alive' THEN 5
                ELSE 6
            END ASC,
            priority DESC,
            CASE WHEN last_validated IS NULL THEN 0 ELSE 1 END ASC,
            last_validated ASC
        LIMIT ?3
    ",
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("Failed to prepare list query in background test: {}", e);
            return Vec::new();
        }
    };
    let rows = match stmt.query_map(
        rusqlite::params![alive_cutoff, dead_cutoff, limit as i64],
        map_candidate,
    ) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("Failed to query list in background test: {}", e);
            return Vec::new();
        }
    };
    rows.flatten().collect()
}

fn execute_proxy_batch_update(
    conn: &mut Connection,
    batch: &[(ProxyTestCandidate, ProbeResult)],
) -> Result<(), crate::error::CoreError> {
    openproxy_db::error::with_busy_retry("execute_proxy_batch_update", || {
        let tx_db = conn
            .transaction()
            .map_err(openproxy_db::error::map_db_error)?;
        let now = chrono::Utc::now().to_rfc3339();
        {
            let mut stmt = tx_db
                .prepare_cached(UPDATE_PROBE)
                .map_err(openproxy_db::error::map_db_error)?;

            for (candidate, test_res) in batch {
                apply_proxy_test_result(&mut stmt, candidate, test_res, &now)?;
            }
        }
        tx_db.commit().map_err(openproxy_db::error::map_db_error)?;
        Ok(())
    })
}

static TESTING_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct ActiveGuard;
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        TESTING_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

pub async fn test_all_proxies(db_pool: Arc<DbPool>) {
    if TESTING_ACTIVE
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        tracing::debug!(
            "test_all_proxies: validation pass already running, skipping duplicate run"
        );
        return;
    }

    let _guard = ActiveGuard;

    const CONCURRENT_PROBES: usize = 36;
    const MAX_BATCHES: usize = 8;

    let raw_test_url = match db_pool
        .spawn_read(|r| {
            Ok(openproxy_db::app_config::load_proxy_test_url(r)
                .unwrap_or_else(|_| openproxy_db::app_config::PROXY_TEST_URL_DEFAULT.to_string()))
        })
        .await
    {
        Ok(url) => url,
        Err(e) => {
            tracing::error!("test_all_proxies: load test_url failed: {e}");
            return;
        }
    };

    // Ephemeral client scoped strictly to this validation pass (zero idle RSS).
    let client = UpstreamClient::new();
    let mut targets = None;
    let mut checked = 0;
    let mut failures = std::collections::BTreeMap::new();
    let started = std::time::Instant::now();
    for _ in 0..MAX_BATCHES {
        let proxies = match db_pool
            .spawn_read(|r| {
                Ok(fetch_background_test_proxies_with_limit(
                    r,
                    CANDIDATE_BATCH_LIMIT,
                ))
            })
            .await
        {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("test_all_proxies: candidate fetch failed: {e}");
                break;
            }
        };

        if proxies.is_empty() {
            break;
        }

        let targets = targets.get_or_insert_with(Vec::new);
        if targets.is_empty() {
            *targets = healthy_probe_targets(&client, &raw_test_url).await;
            if targets.is_empty() {
                return;
            }
        }
        let batch_count = proxies.len();
        let targets = targets.as_slice();
        let client_ref = &client;
        let batch = futures::stream::iter(proxies)
            .map(|candidate| async move {
                let result = test_proxy_candidate(client_ref, targets, &candidate).await;
                (candidate, result)
            })
            .buffer_unordered(CONCURRENT_PROBES)
            .collect::<Vec<_>>()
            .await;
        for (_, result) in &batch {
            if let Err(reason) = result {
                *failures.entry(reason.label()).or_insert(0u32) += 1;
            }
        }
        if let Err(e) = db_pool
            .spawn_write(move |w| execute_proxy_batch_update(w, &batch))
            .await
        {
            tracing::error!(error = %e, "Proxy validation batch write failed");
            break;
        }
        checked += batch_count;

        if batch_count < CANDIDATE_BATCH_LIMIT {
            break;
        }
    }
    if checked != 0 {
        tracing::info!(checked, failures = ?failures, elapsed_ms = started.elapsed().as_millis() as u64, "Proxy validation pass completed");
    }
}

pub fn test_all_proxies_background(db_pool: Arc<DbPool>) {
    tokio::spawn(test_all_proxies(db_pool));
}

pub(crate) fn build_probe_request(test_url: &str, proxy_url: String) -> UpstreamRequest {
    let mut req = UpstreamRequest::get(test_url);
    req.proxy = Some(proxy_url);
    req.headers.insert(
        http::header::CONNECTION,
        http::HeaderValue::from_static("close"),
    );
    req
}

#[cfg(test)]
#[path = "../../tests/unit/free_proxies__tester_tests.rs"]
mod tests;
