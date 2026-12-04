use super::models::{FreeProxy, ProxySummary, ScrapedProxy};
use openproxy_db::error::map_db_error;
pub use openproxy_db::free_proxies::*;
use rusqlite::Connection;
use std::fmt::Write;

const PROXY_SUMMARY_SQL: &str = "SELECT \
    COUNT(*), \
    SUM(CASE WHEN status = 'alive' THEN 1 ELSE 0 END), \
    SUM(CASE WHEN status = 'dead' THEN 1 ELSE 0 END), \
    SUM(CASE WHEN status = 'unknown' THEN 1 ELSE 0 END), \
    AVG(CASE WHEN status = 'alive' AND latency_ms IS NOT NULL THEN latency_ms ELSE NULL END), \
    (SELECT json_group_array(source) FROM (SELECT DISTINCT source FROM free_proxies WHERE source IS NOT NULL AND source != '' ORDER BY source ASC)), \
    (SELECT json_group_array(type) FROM (SELECT DISTINCT type FROM free_proxies WHERE type IS NOT NULL AND type != '' ORDER BY type ASC)) \
 FROM free_proxies";

pub fn get_proxy_summary(conn: &Connection) -> crate::error::Result<ProxySummary> {
    let mut stmt = conn
        .prepare_cached(PROXY_SUMMARY_SQL)
        .map_err(map_db_error)?;

    stmt.query_row([], |r| {
        let total: i64 = r.get(0)?;
        let alive: Option<i64> = r.get(1)?;
        let dead: Option<i64> = r.get(2)?;
        let unknown: Option<i64> = r.get(3)?;
        let avg_latency: Option<f64> = r.get(4)?;
        let sources_json: Option<String> = r.get(5)?;
        let protocols_json: Option<String> = r.get(6)?;
        let sources = sources_json
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default();
        let protocols = protocols_json
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default();
        Ok(ProxySummary {
            total: total as usize,
            alive: alive.unwrap_or(0) as usize,
            dead: dead.unwrap_or(0) as usize,
            unknown: unknown.unwrap_or(0) as usize,
            avg_latency_ms: avg_latency.map(|l| l.round() as u32),
            sources,
            protocols,
        })
    })
    .map_err(map_db_error)
}

fn row_to_free_proxy(row: &rusqlite::Row<'_>) -> rusqlite::Result<FreeProxy> {
    Ok(FreeProxy {
        id: row.get(0)?,
        source: row.get(1)?,
        host: row.get(2)?,
        port: row.get(3)?,
        r#type: row.get(4)?,
        country_code: row.get(5)?,
        status: row.get(6)?,
        latency_ms: row.get(7)?,
        last_validated: row.get(8)?,
        username: row.get(9)?,
        password: row.get(10)?,
        priority: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

pub fn list_proxies(
    conn: &Connection,
    source: Option<&str>,
    status: Option<&str>,
    protocol: Option<&str>,
    search: Option<&str>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> crate::error::Result<Vec<FreeProxy>> {
    let mut sql = String::from(
        "SELECT id, source, host, port, type, country_code, status, latency_ms, last_validated, username, password, priority, created_at, updated_at FROM free_proxies WHERE 1=1",
    );

    let src_filter = source.filter(|s| !s.trim().is_empty());
    let status_filter = status.filter(|s| !s.trim().is_empty());
    let proto_filter = protocol.filter(|s| !s.trim().is_empty());
    let search_pattern = search
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|trimmed| format!("%{trimmed}%"));
    let lim = limit.unwrap_or(100).min(500) as i64;
    let off = offset.map(|o| o as i64);

    let dummy = 0i64;
    let mut params: [&dyn rusqlite::ToSql; 6] = [&dummy; 6];
    let mut n = 0usize;

    if let Some(src) = src_filter.as_ref() {
        n += 1;
        let _ = write!(sql, " AND source = ?{n}");
        params[n - 1] = src;
    }

    if let Some(st) = status_filter.as_ref() {
        n += 1;
        let _ = write!(sql, " AND status = ?{n}");
        params[n - 1] = st;
    }

    if let Some(proto) = proto_filter.as_ref() {
        n += 1;
        let _ = write!(sql, " AND type = ?{n}");
        params[n - 1] = proto;
    }

    if let Some(ref pattern) = search_pattern {
        n += 1;
        let _ = write!(
            sql,
            " AND (host LIKE ?{n} OR source LIKE ?{n} OR type LIKE ?{n} OR country_code LIKE ?{n})"
        );
        params[n - 1] = pattern;
    }

    n += 1;
    let _ = write!(
        sql,
        " ORDER BY priority DESC, status = 'alive' DESC, latency_ms ASC, updated_at DESC LIMIT ?{n}"
    );
    params[n - 1] = &lim;

    if let Some(ref off_val) = off {
        n += 1;
        let _ = write!(sql, " OFFSET ?{n}");
        params[n - 1] = off_val;
    }

    let mut stmt = conn.prepare_cached(&sql).map_err(map_db_error)?;
    let rows = stmt
        .query_map(&params[..n], row_to_free_proxy)
        .map_err(map_db_error)?;

    rows.map(|r| r.map_err(map_db_error))
        .collect::<std::result::Result<Vec<_>, crate::error::CoreError>>()
}

pub fn get_proxy(conn: &Connection, id: &str) -> crate::error::Result<Option<FreeProxy>> {
    use rusqlite::OptionalExtension;
    let mut stmt = conn
        .prepare_cached("SELECT id, source, host, port, type, country_code, status, latency_ms, last_validated, username, password, priority, created_at, updated_at FROM free_proxies WHERE id = ?1")
        .map_err(map_db_error)?;

    stmt.query_row(rusqlite::params![id], row_to_free_proxy)
        .optional()
        .map_err(map_db_error)
}

pub fn add_custom_proxy(
    conn: &Connection,
    host: &str,
    port: u16,
    r#type: &str,
    country_code: Option<&str>,
    username: Option<&str>,
    password: Option<&str>,
) -> crate::error::Result<FreeProxy> {
    use openproxy_types::proxy_endpoint::{canonical_host, canonical_scheme, valid_auth};
    let r#type = canonical_scheme(r#type.trim())
        .ok_or_else(|| crate::error::CoreError::Validation("Unsupported proxy protocol".into()))?;
    let host = canonical_host(host)
        .filter(|_| port != 0)
        .ok_or_else(|| crate::error::CoreError::Validation("Invalid proxy host or port".into()))?;
    if !valid_auth(r#type, username, password) {
        return Err(crate::error::CoreError::Validation(
            "Invalid credentials for proxy protocol".into(),
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();

    conn.execute(
        "INSERT INTO free_proxies (id, source, host, port, type, country_code, status, latency_ms, last_validated, username, password, priority, created_at, updated_at) \
         VALUES (?1, 'custom', ?2, ?3, ?4, ?5, 'unknown', NULL, NULL, ?6, ?7, 0, ?8, ?9) \
         ON CONFLICT(host, port) DO UPDATE SET \
           source = 'custom', \
           type = excluded.type, \
           country_code = COALESCE(excluded.country_code, free_proxies.country_code), \
           username = excluded.username, \
           password = excluded.password, \
           status = CASE WHEN type IS NOT excluded.type OR username IS NOT excluded.username OR password IS NOT excluded.password THEN 'unknown' ELSE status END, \
           latency_ms = CASE WHEN type IS NOT excluded.type OR username IS NOT excluded.username OR password IS NOT excluded.password THEN NULL ELSE latency_ms END, \
           last_validated = CASE WHEN type IS NOT excluded.type OR username IS NOT excluded.username OR password IS NOT excluded.password THEN NULL ELSE last_validated END, \
           updated_at = excluded.updated_at",
        rusqlite::params![id, host, port, r#type, country_code, username, password, now, now],
    )
    .map_err(map_db_error)?;

    let mut stmt = conn
        .prepare_cached("SELECT id, source, host, port, type, country_code, status, latency_ms, last_validated, username, password, priority, created_at, updated_at FROM free_proxies WHERE host = ?1 AND port = ?2")
        .map_err(map_db_error)?;

    stmt.query_row(rusqlite::params![host, port], row_to_free_proxy)
        .map_err(map_db_error)
}

pub fn delete_proxy(conn: &Connection, id: &str) -> crate::error::Result<()> {
    conn.execute(
        "DELETE FROM free_proxies WHERE id = ?1",
        rusqlite::params![id],
    )
    .map_err(map_db_error)?;
    Ok(())
}

/// Update status, latency and timestamps of a proxy in one row.
///
/// Distinct from `openproxy_db::free_proxies::update_proxy_status`, which
/// never records latency (clears it). This variant persists the measured
/// latency from the probe so stats can average it.
pub fn update_proxy_status(
    conn: &Connection,
    id: &str,
    status: &str,
    latency_ms: Option<i64>,
) -> crate::error::Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "UPDATE free_proxies SET status = ?1, latency_ms = ?2, last_validated = ?3, updated_at = ?4 WHERE id = ?5",
        rusqlite::params![status, latency_ms, now, now, id],
    )
    .map_err(map_db_error)?;
    Ok(())
}

enum ProxyReadResolution {
    Resolved(Option<String>),
    NeedsAssign,
}

fn try_resolve_active_proxy_read(
    conn: &Connection,
    provider_id: &crate::ids::ProviderId,
    account_id: Option<&crate::ids::AccountId>,
) -> crate::error::Result<ProxyReadResolution> {
    use rusqlite::OptionalExtension;

    let Some(provider) = openproxy_db::providers::get(conn, provider_id)? else {
        return Ok(ProxyReadResolution::Resolved(None));
    };
    if !provider.use_proxies {
        return Ok(ProxyReadResolution::Resolved(None));
    }

    let is_per_account = provider.proxy_rotation_mode.as_ref() == "account";
    let current_proxy_id = if is_per_account {
        if let Some(&aid) = account_id {
            openproxy_db::accounts::get_current_proxy_id(conn, aid)?
        } else {
            None
        }
    } else {
        provider
            .current_proxy_id
            .as_deref()
            .map(ToString::to_string)
    };

    if let Some(proxy_id) = current_proxy_id {
        if !openproxy_db::cooldowns::is_provider_proxy_in_cooldown(
            conn,
            provider_id.as_str(),
            &proxy_id,
        ) {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT host, port, type, username, password FROM free_proxies WHERE id = ?1 AND status = 'alive'",
                )
                .map_err(map_db_error)?;
            let alive = stmt
                .query_row(rusqlite::params![proxy_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })
                .optional()
                .map_err(map_db_error)?;
            if let Some((host, port, proto, username, password)) = alive {
                let url = openproxy_db::free_proxies::format_proxy_url(
                    &proto,
                    &host,
                    port,
                    username.as_deref(),
                    password.as_deref(),
                );
                return Ok(ProxyReadResolution::Resolved(Some(url)));
            }
        }
    } else if provider.direct_first {
        return Ok(ProxyReadResolution::Resolved(None));
    }

    Ok(ProxyReadResolution::NeedsAssign)
}

/// Unified async resolution of the active proxy for a provider / account.
///
/// Uses a read-only fast path via `db_pool.spawn_read` when proxies are
/// disabled, `direct_first` applies, or an alive proxy is already assigned;
/// escalates to `db_pool.spawn_write` only when a new proxy must be assigned.
pub async fn resolve_active_proxy(
    db_pool: &std::sync::Arc<openproxy_db::DbPool>,
    provider_id: &crate::ids::ProviderId,
    account_id: Option<crate::ids::AccountId>,
) -> crate::error::Result<Option<String>> {
    let pid_read = provider_id.clone();
    match db_pool
        .spawn_read(move |conn| try_resolve_active_proxy_read(conn, &pid_read, account_id.as_ref()))
        .await?
    {
        ProxyReadResolution::Resolved(url) => Ok(url),
        ProxyReadResolution::NeedsAssign => {
            let pid = provider_id.clone();
            db_pool
                .spawn_write(move |conn| {
                    openproxy_db::free_proxies::get_or_assign_provider_proxy(
                        conn,
                        &pid,
                        account_id.as_ref(),
                    )
                })
                .await
        }
    }
}

/// Reports a proxy failure for a provider/account, triggering cooldown, clearing binding,
/// and optionally marking the proxy dead (on connection errors).
/// Emits a system notification with `CODE_PROXY_FAILED`.
pub async fn report_proxy_failure(
    db_pool: &std::sync::Arc<openproxy_db::DbPool>,
    provider_id: &crate::ids::ProviderId,
    account_id: Option<crate::ids::AccountId>,
    is_connect_error: bool,
) -> crate::error::Result<bool> {
    let pid = provider_id.clone();
    db_pool
        .spawn_write_with_timeout(
            openproxy_db::conn::ADMIN_LOCK_TIMEOUT,
            "report_proxy_failure",
            move |conn| {
                let Some(provider) = openproxy_db::providers::get(conn, &pid)? else {
                    return Ok(false);
                };
                if !provider.use_proxies {
                    return Ok(false);
                }

                let is_per_account = provider.proxy_rotation_mode.as_ref() == "account";
                let bad_proxy_id = if is_per_account {
                    account_id.and_then(|aid| {
                        openproxy_db::accounts::get_current_proxy_id(conn, aid).unwrap_or(None)
                    })
                } else {
                    provider
                        .current_proxy_id
                        .as_deref()
                        .map(ToString::to_string)
                };

                let Some(bad_proxy) = bad_proxy_id else {
                    if provider.direct_first {
                        let assigned = openproxy_db::free_proxies::assign_new_proxy(
                            conn,
                            &pid,
                            account_id.as_ref(),
                            is_per_account,
                        );
                        return Ok(assigned.is_ok_and(|opt| opt.is_some()));
                    }
                    return Ok(false);
                };

                if is_connect_error {
                    let _ = openproxy_db::free_proxies::record_proxy_connect_failure(
                        conn,
                        &bad_proxy,
                        Some("connect_error"),
                    );
                }

                let _ = openproxy_db::cooldowns::add_provider_proxy_cooldown(
                    conn,
                    pid.as_str(),
                    &bad_proxy,
                    std::time::Duration::from_secs(900),
                );

                if is_per_account {
                    if let Some(aid) = account_id {
                        let _ = openproxy_db::accounts::clear_current_proxy_id(conn, aid);
                    }
                } else {
                    let _ = openproxy_db::providers::update_current_proxy(conn, &pid, None);
                }

                if provider.direct_first {
                    let _ = openproxy_db::free_proxies::assign_new_proxy(
                        conn,
                        &pid,
                        account_id.as_ref(),
                        is_per_account,
                    );
                }

                let payload = serde_json::json!({
                    "code": crate::notifications::CODE_PROXY_FAILED,
                    "message": format!(
                        "Proxy {} failed for provider {} (connect_error={}), rotating...",
                        bad_proxy, pid, is_connect_error
                    ),
                    "provider_id": pid.as_str(),
                    "details": {
                        "proxy_id": bad_proxy,
                        "provider_id": pid.as_str(),
                        "account_id": account_id.map(|a| a.0),
                        "is_connect_error": is_connect_error,
                    },
                });
                let _ = crate::notifications::insert_and_broadcast(
                    conn,
                    crate::notifications::KIND_SYSTEM,
                    &payload,
                    None,
                    Some(pid.as_str()),
                );

                Ok(true)
            },
        )
        .await
}

const UPSERT_BATCH_SIZE: usize = 1_000;

const UPSERT_SCRAPED_PROXY_SQL: &str = "INSERT INTO free_proxies ( \
    id, source, host, port, type, country_code, status, latency_ms, \
    last_validated, username, password, priority, created_at, updated_at \
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'unknown', NULL, NULL, ?7, ?8, ?9, ?10, ?10) \
ON CONFLICT(host, port) DO UPDATE SET \
    source = excluded.source, \
    type = excluded.type, \
    country_code = COALESCE(excluded.country_code, free_proxies.country_code), \
    username = excluded.username, \
    password = excluded.password, \
    priority = excluded.priority, \
    status = CASE WHEN type IS NOT excluded.type OR username IS NOT excluded.username OR password IS NOT excluded.password THEN 'unknown' ELSE status END, \
    latency_ms = CASE WHEN type IS NOT excluded.type OR username IS NOT excluded.username OR password IS NOT excluded.password THEN NULL ELSE latency_ms END, \
    last_validated = CASE WHEN type IS NOT excluded.type OR username IS NOT excluded.username OR password IS NOT excluded.password THEN NULL ELSE last_validated END, \
    updated_at = excluded.updated_at \
WHERE free_proxies.source != 'custom' \
  AND (free_proxies.source = excluded.source \
       OR (free_proxies.username IS NULL AND excluded.username IS NOT NULL) \
       OR (free_proxies.username IS NULL AND excluded.username IS NULL \
           AND (excluded.priority > free_proxies.priority \
                OR (excluded.priority = free_proxies.priority \
                    AND excluded.source < free_proxies.source)))) \
  AND (free_proxies.source IS NOT excluded.source \
       OR free_proxies.type IS NOT excluded.type \
       OR COALESCE(excluded.country_code, free_proxies.country_code) IS NOT free_proxies.country_code \
       OR free_proxies.username IS NOT excluded.username \
       OR free_proxies.password IS NOT excluded.password \
       OR free_proxies.priority IS NOT excluded.priority)";

pub fn upsert_scraped_proxies(
    conn: &mut Connection,
    proxies: &[ScrapedProxy],
) -> crate::error::Result<()> {
    use openproxy_types::proxy_endpoint::{canonical_host, canonical_scheme, valid_auth};

    if proxies.is_empty() {
        return Ok(());
    }

    let now = chrono::Utc::now().to_rfc3339();
    for chunk in proxies.chunks(UPSERT_BATCH_SIZE) {
        openproxy_db::error::with_busy_retry("upsert_scraped_proxies", || {
            let tx = conn
                .transaction()
                .map_err(openproxy_db::error::map_db_error)?;
            {
                let mut stmt = tx
                    .prepare_cached(UPSERT_SCRAPED_PROXY_SQL)
                    .map_err(openproxy_db::error::map_db_error)?;
                let mut id_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];

                for p in chunk {
                    let Some(host) = canonical_host(&p.host) else {
                        continue;
                    };
                    let trimmed_ip = host.trim_start_matches('[').trim_end_matches(']');
                    if let Ok(ip) = trimmed_ip.parse::<std::net::IpAddr>() {
                        let canonical = ip.to_canonical();
                        if openproxy_adapters::upstream::is_private_or_reserved(&canonical)
                            || canonical.is_multicast()
                        {
                            continue;
                        }
                    }
                    let Some(scheme) = canonical_scheme(p.r#type.trim()) else {
                        continue;
                    };
                    if p.port == 0
                        || !valid_auth(scheme, p.username.as_deref(), p.password.as_deref())
                    {
                        continue;
                    }

                    let id_str: &str = uuid::Uuid::new_v4().hyphenated().encode_lower(&mut id_buf);
                    stmt.execute(rusqlite::params![
                        id_str,
                        p.source.as_str(),
                        host.as_str(),
                        p.port,
                        scheme,
                        p.country_code.as_deref(),
                        p.username.as_deref(),
                        p.password.as_deref(),
                        p.priority,
                        now.as_str(),
                    ])
                    .map_err(openproxy_db::error::map_db_error)?;
                }
            }
            tx.commit().map_err(openproxy_db::error::map_db_error)?;
            Ok(())
        })?;
    }
    Ok(())
}
