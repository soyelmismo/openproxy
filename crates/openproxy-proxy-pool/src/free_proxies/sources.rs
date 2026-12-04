//! Database operations for proxy sources.

use super::builtin::BuiltinProxySourceDef;
use super::models::{CreateProxySourceInput, PatchField, ProxySource, UpdateProxySourceInput};
use openproxy_db::error::map_db_error;
use rusqlite::Connection;
use std::collections::HashMap;
use std::fmt::Write;

fn normalize_default_protocol(value: Option<&str>) -> crate::error::Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    openproxy_types::proxy_endpoint::canonical_scheme(value)
        .map(|scheme| Some(scheme.to_string()))
        .ok_or_else(|| {
            crate::error::CoreError::Validation(format!(
                "unsupported default_protocol '{value}' (expected http, https, socks4 or socks5)"
            ))
        })
}

#[derive(Debug, Clone, Copy, Default)]
struct SourceCounts {
    total: i64,
    alive: i64,
    dead: i64,
    unknown: i64,
}

pub fn resolve_scraped_sources<'a>(is_builtin: bool, id: &str, name: &'a str) -> Vec<&'a str> {
    if is_builtin && let Some(def) = BuiltinProxySourceDef::find_by_id(id) {
        return def.scraped_sources.to_vec();
    }
    vec![name]
}

fn row_to_proxy_source(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProxySource> {
    Ok(ProxySource {
        id: row.get(0)?,
        name: row.get(1)?,
        url: row.get(2)?,
        priority: row.get(3)?,
        active: row.get::<_, i32>(4)? != 0,
        is_builtin: row.get::<_, i32>(5)? != 0,
        default_protocol: row.get(6)?,
        proxies_total: 0,
        proxies_alive: 0,
        proxies_dead: 0,
        proxies_unknown: 0,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn fetch_proxy_source_stats(
    conn: &Connection,
) -> crate::error::Result<HashMap<String, SourceCounts>> {
    let mut stats_stmt = conn
        .prepare_cached(
            "SELECT source,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status = 'alive' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'dead' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'unknown' THEN 1 ELSE 0 END), 0)
             FROM free_proxies
             GROUP BY source",
        )
        .map_err(map_db_error)?;
    let mut stats = HashMap::new();
    let stats_rows = stats_stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                SourceCounts {
                    total: row.get(1)?,
                    alive: row.get(2)?,
                    dead: row.get(3)?,
                    unknown: row.get(4)?,
                },
            ))
        })
        .map_err(map_db_error)?;
    for row in stats_rows.flatten() {
        stats.insert(row.0, row.1);
    }
    Ok(stats)
}

fn fetch_counts_for_sources(
    conn: &Connection,
    sources: &[&str],
) -> crate::error::Result<SourceCounts> {
    if sources.is_empty() {
        return Ok(SourceCounts::default());
    }
    if sources.len() == 1 {
        let mut stmt = conn
            .prepare_cached(
                "SELECT COUNT(*),
                        COALESCE(SUM(CASE WHEN status = 'alive' THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN status = 'dead' THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN status = 'unknown' THEN 1 ELSE 0 END), 0)
                 FROM free_proxies
                 WHERE source = ?1",
            )
            .map_err(map_db_error)?;
        return stmt
            .query_row(rusqlite::params![sources[0]], |row| {
                Ok(SourceCounts {
                    total: row.get(0)?,
                    alive: row.get(1)?,
                    dead: row.get(2)?,
                    unknown: row.get(3)?,
                })
            })
            .map_err(map_db_error);
    }

    let mut sql = String::from(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN status = 'alive' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'dead' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'unknown' THEN 1 ELSE 0 END), 0)
         FROM free_proxies
         WHERE source IN (",
    );
    for idx in 1..=sources.len() {
        if idx > 1 {
            sql.push_str(", ");
        }
        let _ = write!(sql, "?{idx}");
    }
    sql.push(')');

    let mut stmt = conn.prepare_cached(&sql).map_err(map_db_error)?;
    stmt.query_row(rusqlite::params_from_iter(sources.iter().copied()), |row| {
        Ok(SourceCounts {
            total: row.get(0)?,
            alive: row.get(1)?,
            dead: row.get(2)?,
            unknown: row.get(3)?,
        })
    })
    .map_err(map_db_error)
}

fn apply_source_stats(r: &mut ProxySource, stats: &HashMap<String, SourceCounts>) {
    let sources = resolve_scraped_sources(r.is_builtin, &r.id, &r.name);
    for s in sources {
        if let Some(&counts) = stats.get(s) {
            r.proxies_total += counts.total;
            r.proxies_alive += counts.alive;
            r.proxies_dead += counts.dead;
            r.proxies_unknown += counts.unknown;
        }
    }
}

fn get_proxy_source_row(conn: &Connection, id: &str) -> crate::error::Result<Option<ProxySource>> {
    use rusqlite::OptionalExtension;
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, name, url, priority, active, is_builtin, default_protocol, created_at, updated_at
             FROM proxy_sources
             WHERE id = ?1",
        )
        .map_err(map_db_error)?;

    stmt.query_row(rusqlite::params![id], row_to_proxy_source)
        .optional()
        .map_err(map_db_error)
}

/// List proxy sources ordered by `(priority DESC, name ASC)` without scanning `free_proxies`.
pub fn list_proxy_sources_raw(conn: &Connection) -> crate::error::Result<Vec<ProxySource>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, name, url, priority, active, is_builtin, default_protocol, created_at, updated_at
             FROM proxy_sources
             ORDER BY priority DESC, name ASC",
        )
        .map_err(map_db_error)?;

    let rows = stmt
        .query_map([], row_to_proxy_source)
        .map_err(map_db_error)?;

    let mut result = Vec::new();
    for row_res in rows {
        result.push(row_res.map_err(map_db_error)?);
    }
    Ok(result)
}

pub fn list_proxy_sources(conn: &Connection) -> crate::error::Result<Vec<ProxySource>> {
    let mut result = list_proxy_sources_raw(conn)?;
    let stats = fetch_proxy_source_stats(conn)?;
    for r in &mut result {
        apply_source_stats(r, &stats);
    }
    Ok(result)
}

pub fn get_proxy_source(conn: &Connection, id: &str) -> crate::error::Result<Option<ProxySource>> {
    let Some(mut r) = get_proxy_source_row(conn, id)? else {
        return Ok(None);
    };
    let sources = resolve_scraped_sources(r.is_builtin, &r.id, &r.name);
    let counts = fetch_counts_for_sources(conn, &sources)?;
    r.proxies_total = counts.total;
    r.proxies_alive = counts.alive;
    r.proxies_dead = counts.dead;
    r.proxies_unknown = counts.unknown;
    Ok(Some(r))
}

pub fn create_proxy_source(
    conn: &Connection,
    input: &CreateProxySourceInput,
) -> crate::error::Result<ProxySource> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let priority = input.priority.unwrap_or(0);
    let active = input.active.unwrap_or(true);
    let default_protocol = normalize_default_protocol(input.default_protocol.as_deref())?;

    conn.execute(
        "INSERT INTO proxy_sources (id, name, url, priority, active, default_protocol, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![id, input.name, input.url, priority, i32::from(active), default_protocol, now, now],
    )
    .map_err(map_db_error)?;

    get_proxy_source(conn, &id)?
        .ok_or_else(|| crate::error::CoreError::not_found("proxy_source", id))
}

pub fn purge_proxies_for_source(
    conn: &Connection,
    is_builtin: bool,
    id: &str,
    name: &str,
) -> crate::error::Result<usize> {
    let sources = resolve_scraped_sources(is_builtin, id, name);
    let mut stmt = conn
        .prepare_cached("DELETE FROM free_proxies WHERE source = ?1")
        .map_err(map_db_error)?;
    let mut total_deleted = 0;
    for s in sources {
        let count = stmt.execute(rusqlite::params![s]).map_err(map_db_error)?;
        total_deleted += count;
    }
    Ok(total_deleted)
}

pub fn purge_inactive_sources_proxies(conn: &Connection) -> crate::error::Result<usize> {
    let sources = list_proxy_sources_raw(conn)?;
    let mut deleted = 0;
    for src in sources {
        if !src.active {
            deleted += purge_proxies_for_source(conn, src.is_builtin, &src.id, &src.name)?;
        }
    }
    Ok(deleted)
}

pub fn update_proxy_source(
    conn: &Connection,
    id: &str,
    input: UpdateProxySourceInput,
) -> crate::error::Result<ProxySource> {
    let mut existing = get_proxy_source_row(conn, id)?
        .ok_or_else(|| crate::error::CoreError::not_found("proxy_source", id))?;

    let was_active = existing.active;
    let name = input.name.unwrap_or(existing.name);
    let url = input.url.unwrap_or(existing.url);
    let priority = input.priority.unwrap_or(existing.priority);
    let active = input.active.unwrap_or(existing.active);
    let default_protocol = if existing.is_builtin {
        if matches!(input.default_protocol, PatchField::Set(ref v) if !v.trim().is_empty()) {
            return Err(crate::error::CoreError::Validation(
                "default_protocol can only be configured for custom proxy sources".into(),
            ));
        }
        None
    } else {
        match input.default_protocol {
            PatchField::Set(value) => normalize_default_protocol(Some(&value))?,
            PatchField::Clear => None,
            PatchField::Missing => existing.default_protocol.clone(),
        }
    };
    let now = chrono::Utc::now().to_rfc3339();

    conn.execute(
        "UPDATE proxy_sources SET name = ?1, url = ?2, priority = ?3, active = ?4, default_protocol = ?5, updated_at = ?6 WHERE id = ?7",
        rusqlite::params![name, url, priority, i32::from(active), default_protocol, now, id],
    )
    .map_err(map_db_error)?;

    if was_active && !active {
        let _ = purge_proxies_for_source(conn, existing.is_builtin, id, &name);
    }

    existing.name = name;
    existing.url = url;
    existing.priority = priority;
    existing.active = active;
    existing.default_protocol = default_protocol;
    existing.updated_at = now;

    let sources = resolve_scraped_sources(existing.is_builtin, &existing.id, &existing.name);
    let counts = fetch_counts_for_sources(conn, &sources)?;
    existing.proxies_total = counts.total;
    existing.proxies_alive = counts.alive;
    existing.proxies_dead = counts.dead;
    existing.proxies_unknown = counts.unknown;

    Ok(existing)
}
