//! Free proxy database operations and DAOs.

use openproxy_types::{AccountId, ProviderId, Result};
use rusqlite::{Connection, OptionalExtension, params};

/// Consecutive runtime connection failures required before transitioning a proxy to `'dead'`.
pub const CONSECUTIVE_FAILURES_TO_KILL: i64 = 3;

/// Negative-cache retention window (in hours) before pruning `'dead'` non-custom proxies.
pub const DEAD_PROXY_PRUNE_TTL_HOURS: i64 = 72;

/// Update status, failure tracking, latency, and timestamps of a proxy.
pub fn update_proxy_status(
    conn: &Connection,
    proxy_id: &str,
    status: &str,
    error_msg: Option<&str>,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    if status == "alive" {
        conn.execute(
            "UPDATE free_proxies \
             SET status = ?1, latency_ms = ?2, consecutive_failures = 0, last_error = NULL, \
                 last_validated = ?3, updated_at = ?4 \
             WHERE id = ?5",
            params![status, None::<i64>, now, now, proxy_id],
        )
        .map(|_| ())
        .map_err(crate::error::map_db_error)
    } else {
        conn.execute(
            "UPDATE free_proxies \
             SET status = ?1, latency_ms = ?2, last_error = COALESCE(?3, last_error), \
                 last_validated = ?4, updated_at = ?5 \
             WHERE id = ?6",
            params![status, None::<i64>, error_msg, now, now, proxy_id],
        )
        .map(|_| ())
        .map_err(crate::error::map_db_error)
    }
}

/// Records a runtime proxy connection failure strike.
///
/// Increments `consecutive_failures` and updates `last_error` and `updated_at`.
/// Transitions `status` to `'dead'` (and clears `latency_ms`) only once
/// `consecutive_failures + 1 >= CONSECUTIVE_FAILURES_TO_KILL`.
///
/// Returns `Ok(true)` if the proxy is now `'dead'`, or `Ok(false)` if it remains
/// alive after the strike (or if `proxy_id` does not exist).
pub fn record_proxy_connect_failure(
    conn: &Connection,
    proxy_id: &str,
    error_msg: Option<&str>,
) -> Result<bool> {
    let now = chrono::Utc::now().to_rfc3339();
    let updated_status: Option<String> = conn
        .query_row(
            "UPDATE free_proxies \
             SET consecutive_failures = consecutive_failures + 1, \
                 last_error = COALESCE(?1, last_error), \
                 status = CASE WHEN consecutive_failures + 1 >= ?2 THEN 'dead' ELSE status END, \
                 latency_ms = CASE WHEN consecutive_failures + 1 >= ?2 THEN NULL ELSE latency_ms END, \
                 last_validated = CASE WHEN consecutive_failures + 1 >= ?2 THEN ?3 ELSE last_validated END, \
                 updated_at = ?3 \
             WHERE id = ?4 \
             RETURNING status",
            params![error_msg, CONSECUTIVE_FAILURES_TO_KILL, now, proxy_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(crate::error::map_db_error)?;
    Ok(updated_status.as_deref() == Some("dead"))
}

/// Format a full proxy URL with optional authentication.
pub fn format_proxy_url(
    proto: &str,
    host: &str,
    port: i64,
    username: Option<&str>,
    password: Option<&str>,
) -> String {
    use openproxy_types::proxy_endpoint::{authority, canonical_scheme, encode_userinfo};
    let proto = canonical_scheme(proto).unwrap_or(proto);
    let endpoint = authority(host, port);
    match (username, password) {
        (Some(user), Some(pass)) => format!(
            "{proto}://{}:{}@{endpoint}",
            encode_userinfo(user),
            encode_userinfo(pass)
        ),
        (Some(user), None) => format!("{proto}://{}@{endpoint}", encode_userinfo(user)),
        _ => format!("{proto}://{endpoint}"),
    }
}

crate::def_table_select!(
    free_proxy_select,
    "free_proxies",
    "id, host, port, type, username, password"
);

crate::def_table_select!(
    alive_proxy_select,
    "free_proxies",
    "host, port, type, username, password"
);

crate::def_table_select!(proxy_status_select, "free_proxies", "status");

type ProxyRow = (String, String, i64, String, Option<String>, Option<String>);

#[inline]
fn map_proxy_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProxyRow> {
    crate::map_row_tuple!(row => (0, 1, 2, 3, 4, 5))
}

fn check_proxy_enabled(
    conn: &Connection,
    provider_id: &ProviderId,
) -> Result<Option<openproxy_types::Provider>> {
    let Some(provider) = crate::providers::get(conn, provider_id)? else {
        return Ok(None);
    };
    if !provider.use_proxies {
        return Ok(None);
    }
    Ok(Some(provider))
}

fn resolve_current_proxy_id(
    conn: &Connection,
    provider: &openproxy_types::Provider,
    account_id: Option<&AccountId>,
    is_per_account: bool,
) -> Result<Option<String>> {
    if is_per_account {
        if let Some(acc_id) = account_id {
            conn.query_row(
                "SELECT current_proxy_id FROM accounts WHERE id = ?1",
                params![acc_id.0],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(crate::error::map_db_error)?
            .flatten()
        } else {
            None
        }
    } else {
        provider
            .current_proxy_id
            .as_deref()
            .map(ToString::to_string)
    }
    .pipe(Ok)
}

// Extension helper trait to pipe values into Ok
trait PipeExt: Sized {
    fn pipe<F, R>(self, f: F) -> R
    where
        F: FnOnce(Self) -> R,
    {
        f(self)
    }
}
impl<T> PipeExt for T {}

fn fetch_alive_proxy_url(
    conn: &Connection,
    provider_id: &ProviderId,
    proxy_id: &str,
) -> Result<Option<String>> {
    use crate::cooldowns::is_provider_proxy_in_cooldown;

    if is_provider_proxy_in_cooldown(conn, provider_id.as_str(), proxy_id) {
        return Ok(None);
    }

    let exists_and_alive = conn
        .query_row(
            alive_proxy_select!("WHERE id = ?1 AND status = 'alive'"),
            params![proxy_id],
            |row| {
                crate::map_row_tuple!(row => (
                    (0, String),
                    (1, i64),
                    (2, String),
                    (3, Option<String>),
                    (4, Option<String>),
                ))
            },
        )
        .optional()
        .map_err(crate::error::map_db_error)?;

    Ok(
        exists_and_alive.map(|(host, port, proto, username, password)| {
            format_proxy_url(
                &proto,
                &host,
                port,
                username.as_deref(),
                password.as_deref(),
            )
        }),
    )
}

fn fetch_accounts_in_use_proxies(
    conn: &Connection,
    provider_id: &ProviderId,
    account_id: Option<&AccountId>,
) -> Result<std::collections::HashSet<String>> {
    let mut stmt = conn
        .prepare("SELECT current_proxy_id FROM accounts WHERE provider_id = ?1 AND current_proxy_id IS NOT NULL AND id != ?2")
        .map_err(crate::error::map_db_error)?;
    let rows = stmt
        .query_map(
            params![provider_id.as_str(), account_id.map_or(0, |id| id.0)],
            |row| row.get::<_, String>(0),
        )
        .map_err(crate::error::map_db_error)?;
    let mut set = std::collections::HashSet::new();
    for r in rows.flatten() {
        set.insert(r);
    }
    Ok(set)
}

type ProxyTuple = (String, String, i64, String, Option<String>, Option<String>);

fn select_available_proxy(
    conn: &Connection,
    provider_id: &ProviderId,
    in_use_by_others: &std::collections::HashSet<String>,
) -> Result<Option<ProxyTuple>> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut stmt = conn
        .prepare_cached(free_proxy_select!(
            "WHERE status = 'alive' \
               AND NOT EXISTS ( \
                   SELECT 1 FROM provider_proxy_cooldowns c \
                   WHERE c.provider_id = ?1 \
                     AND c.proxy_id = free_proxies.id \
                     AND c.cooldown_until > ?2 \
               ) \
             ORDER BY priority DESC, latency_ms ASC, random() LIMIT 2000"
        ))
        .map_err(crate::error::map_db_error)?;

    let candidate_rows = stmt
        .query_map(params![provider_id.as_str(), now], map_proxy_row)
        .map_err(crate::error::map_db_error)?;

    for item in candidate_rows.flatten() {
        if !in_use_by_others.contains(&item.0) {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

fn save_assigned_proxy(
    conn: &Connection,
    provider_id: &ProviderId,
    account_id: Option<&AccountId>,
    is_per_account: bool,
    new_id: &str,
) -> Result<()> {
    if is_per_account {
        if let Some(acc_id) = account_id {
            crate::accounts::bump_epoch();
            conn.execute(
                "UPDATE accounts SET current_proxy_id = ?1 WHERE id = ?2",
                params![new_id, acc_id.0],
            )
            .map_err(crate::error::map_db_error)?;
        }
    } else {
        crate::providers::update_current_proxy(conn, provider_id, Some(new_id))?;
    }
    Ok(())
}

pub fn assign_new_proxy(
    conn: &Connection,
    provider_id: &ProviderId,
    account_id: Option<&AccountId>,
    is_per_account: bool,
) -> Result<Option<String>> {
    let in_use = if is_per_account {
        fetch_accounts_in_use_proxies(conn, provider_id, account_id)?
    } else {
        std::collections::HashSet::new()
    };

    let Some((new_id, host, port, proto, username, password)) =
        select_available_proxy(conn, provider_id, &in_use)?
    else {
        return Err(openproxy_types::error::CoreError::Validation(format!(
            "use_proxies is enabled for provider '{provider_id}', but no alive proxies are available in pool"
        )));
    };

    save_assigned_proxy(conn, provider_id, account_id, is_per_account, &new_id)?;

    Ok(Some(format_proxy_url(
        &proto,
        &host,
        port,
        username.as_deref(),
        password.as_deref(),
    )))
}

/// Retrieve or assign an alive proxy for a provider or account.
pub fn get_or_assign_provider_proxy(
    conn: &Connection,
    provider_id: &ProviderId,
    account_id: Option<&AccountId>,
) -> Result<Option<String>> {
    let Some(provider) = check_proxy_enabled(conn, provider_id)? else {
        return Ok(None);
    };

    let is_per_account = provider.proxy_rotation_mode.as_ref() == "account";
    let current_proxy_id = resolve_current_proxy_id(conn, &provider, account_id, is_per_account)?;

    if let Some(proxy_id) = current_proxy_id {
        if let Some(url) = fetch_alive_proxy_url(conn, provider_id, &proxy_id)? {
            return Ok(Some(url));
        }
    } else if provider.direct_first {
        return Ok(None);
    }

    assign_new_proxy(conn, provider_id, account_id, is_per_account)
}

/// Retrieve up to `limit` alive candidate proxies not in cooldown for provider.
pub fn get_candidate_proxies_for_provider(
    conn: &Connection,
    provider_id: &ProviderId,
    limit: usize,
) -> Result<Vec<(String, String)>> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut stmt = conn
        .prepare_cached(free_proxy_select!(
            "WHERE status = 'alive' \
               AND NOT EXISTS ( \
                   SELECT 1 FROM provider_proxy_cooldowns c \
                   WHERE c.provider_id = ?1 \
                     AND c.proxy_id = free_proxies.id \
                     AND c.cooldown_until > ?2 \
               ) \
             ORDER BY priority DESC, latency_ms ASC, random() LIMIT 2000"
        ))
        .map_err(crate::error::map_db_error)?;

    let rows = stmt
        .query_map(params![provider_id.as_str(), now], map_proxy_row)
        .map_err(crate::error::map_db_error)?;

    let candidates = rows
        .flatten()
        .take(limit)
        .map(|item| {
            let url = format_proxy_url(
                &item.3,
                &item.1,
                item.2,
                item.4.as_deref(),
                item.5.as_deref(),
            );
            (item.0, url)
        })
        .collect();

    Ok(candidates)
}

/// Lookup proxy status by url string.
pub fn get_proxy_status_by_url(conn: &Connection, url: &str) -> Option<String> {
    let (_, host_port) = url.split_once("://")?;
    let (host, port_str) = host_port.split_once(':')?;
    let port: i64 = port_str.parse().ok()?;
    conn.query_row(
        proxy_status_select!("WHERE host = ?1 AND port = ?2"),
        params![host, port],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

fn apply_source_priorities(tx: &rusqlite::Transaction, ids: &[String]) -> Result<()> {
    let mut stmt = tx
        .prepare_cached("UPDATE proxy_sources SET priority = ?1 WHERE id = ?2")
        .map_err(crate::error::map_db_error)?;

    let n = ids.len();
    for (i, id) in ids.iter().enumerate() {
        let p = ((n - i) * 10) as i32;
        stmt.execute(params![p, id])
            .map_err(crate::error::map_db_error)?;
    }
    Ok(())
}

/// Reorder proxy source priorities in batch.
pub fn reorder_proxy_sources(conn: &Connection, ids: &[String]) -> Result<()> {
    crate::error::with_busy_retry("reorder_proxy_sources", || {
        let tx = conn
            .unchecked_transaction()
            .map_err(crate::error::map_db_error)?;

        apply_source_priorities(&tx, ids)?;
        tx.commit().map_err(crate::error::map_db_error)?;

        Ok(())
    })
}

/// Prune dead non-custom proxies older than `dead_ttl_hours`, preserving recent
/// `dead` entries as a negative cache so re-scraping does not reset them to `unknown`.
pub fn prune_stale_dead_proxies(conn: &Connection, dead_ttl_hours: i64) -> Result<usize> {
    let cutoff = (chrono::Utc::now() - chrono::Duration::hours(dead_ttl_hours.max(0))).to_rfc3339();
    let mut stmt = conn
        .prepare_cached(
            "DELETE FROM free_proxies \
             WHERE status = 'dead' AND source != 'custom' \
               AND (last_validated IS NULL OR last_validated < ?1)",
        )
        .map_err(crate::error::map_db_error)?;
    stmt.execute(params![cutoff])
        .map_err(crate::error::map_db_error)
}

/// Prune dead non-custom proxies older than [`DEAD_PROXY_PRUNE_TTL_HOURS`] (negative cache retention).
pub fn prune_dead_proxies(conn: &Connection) -> Result<usize> {
    prune_stale_dead_proxies(conn, DEAD_PROXY_PRUNE_TTL_HOURS)
}

/// Prune stale `dead` ([`DEAD_PROXY_PRUNE_TTL_HOURS`]) and `unknown` (`unknown_ttl_hours`) proxies
/// and cap total rows at `max_rows`. Custom proxies and alive proxies are preferred over
/// scraped rows, but they are not exempt from the hard cap.
pub fn prune_stale_and_excess_proxies(
    conn: &Connection,
    max_rows: usize,
    unknown_ttl_hours: i64,
) -> Result<usize> {
    let mut deleted = prune_stale_dead_proxies(conn, DEAD_PROXY_PRUNE_TTL_HOURS)?;

    let cutoff =
        (chrono::Utc::now() - chrono::Duration::hours(unknown_ttl_hours.max(0))).to_rfc3339();
    deleted += {
        let mut stmt = conn
            .prepare_cached(
                "DELETE FROM free_proxies                  WHERE status = 'unknown' AND source != 'custom' AND updated_at < ?1",
            )
            .map_err(crate::error::map_db_error)?;
        stmt.execute(params![cutoff])
            .map_err(crate::error::map_db_error)?
    };

    let total: i64 = {
        let mut stmt = conn
            .prepare_cached("SELECT COUNT(*) FROM free_proxies")
            .map_err(crate::error::map_db_error)?;
        stmt.query_row([], |r| r.get(0))
            .map_err(crate::error::map_db_error)?
    };

    let max_i64 = i64::try_from(max_rows).unwrap_or(i64::MAX);
    let excess = total.saturating_sub(max_i64);
    if excess > 0 {
        let mut stmt = conn
            .prepare_cached(
                "DELETE FROM free_proxies                  WHERE id IN (                      SELECT id FROM free_proxies                      ORDER BY CASE WHEN source = 'custom' THEN 1 ELSE 0 END ASC,                               CASE status WHEN 'dead' THEN 0 WHEN 'unknown' THEN 1 WHEN 'alive' THEN 2 ELSE 3 END ASC,                               priority ASC,                               updated_at ASC                      LIMIT ?1                  )",
            )
            .map_err(crate::error::map_db_error)?;
        deleted += stmt
            .execute(params![excess])
            .map_err(crate::error::map_db_error)?;
    }

    Ok(deleted)
}

/// Delete a proxy source by ID.
pub fn delete_proxy_source(conn: &Connection, id: &str) -> Result<bool> {
    let _ = conn.execute(
        "DELETE FROM free_proxies WHERE source = (SELECT name FROM proxy_sources WHERE id = ?1)",
        params![id],
    );
    let count = conn
        .execute("DELETE FROM proxy_sources WHERE id = ?1", params![id])
        .map_err(crate::error::map_db_error)?;
    Ok(count > 0)
}

#[cfg(test)]
#[path = "../tests/unit/free_proxies.rs"]
mod tests;
