pub mod builtin;
pub mod crud;
pub mod models;
pub mod scrapers;
pub mod sources;
pub mod sync;
pub mod tester;

#[cfg(test)]
mod tests;

pub use builtin::*;
pub use crud::*;
pub use models::*;
pub use scrapers::*;
pub use sources::*;
pub use sync::*;
pub use tester::*;

/// Validate that `url` is a public `http://` or `https://` endpoint (SSRF protection).
///
/// Enforces non-empty trimmed input, `http`/`https` scheme, explicit host,
/// canonicalized IP check (rejecting private, reserved, and multicast ranges),
/// and a bounded DNS lookup where every resolved address must be public.
pub async fn validate_public_http_url(url: &str) -> std::result::Result<(), String> {
    use openproxy_adapters::upstream::is_private_or_reserved;

    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("url cannot be empty".into());
    }
    let parsed: http::Uri = trimmed
        .parse()
        .map_err(|_| "invalid URL format".to_string())?;
    match parsed.scheme_str() {
        Some("http" | "https") => {}
        _ => return Err("URL scheme must be http or https".into()),
    }
    let host = parsed
        .host()
        .ok_or_else(|| "URL must contain a host".to_string())?;
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);

    let port = parsed.port_u16().unwrap_or(match parsed.scheme_str() {
        Some("https") => 443,
        _ => 80,
    });

    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let canonical = ip.to_canonical();
        if is_private_or_reserved(&canonical) || canonical.is_multicast() {
            return Err(format!(
                "url host '{host}' is a private/reserved IP and is not allowed"
            ));
        }
        return Ok(());
    }

    let mut addrs = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| format!("DNS timeout for url host '{host}'"))?
    .map_err(|e| format!("failed to resolve url host '{host}': {e}"))?
    .peekable();
    if addrs.peek().is_none() {
        return Err(format!("no addresses for url host '{host}'"));
    }
    for addr in addrs {
        let canonical = addr.ip().to_canonical();
        if is_private_or_reserved(&canonical) || canonical.is_multicast() {
            return Err(format!(
                "url host '{host}' resolves to a private/reserved IP and is not allowed"
            ));
        }
    }
    Ok(())
}

pub(crate) async fn with_reader_timeout<T, F>(
    db_pool: &std::sync::Arc<openproxy_db::DbPool>,
    timeout: std::time::Duration,
    context: &'static str,
    f: F,
) -> crate::error::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&rusqlite::Connection) -> crate::error::Result<T> + Send + 'static,
{
    let pool = std::sync::Arc::clone(db_pool);
    tokio::task::spawn_blocking(move || {
        let r = pool.try_reader_for(timeout).ok_or_else(|| {
            crate::error::CoreError::Internal(format!(
                "{context}: reader lock not acquired within {timeout:?}"
            ))
        })?;
        f(&r)
    })
    .await
    .map_err(|e| {
        crate::error::CoreError::Internal(format!("{context}: spawn_blocking join: {e}"))
    })?
}

pub(crate) async fn with_writer_timeout<T, F>(
    db_pool: &std::sync::Arc<openproxy_db::DbPool>,
    timeout: std::time::Duration,
    context: &'static str,
    f: F,
) -> crate::error::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut rusqlite::Connection) -> crate::error::Result<T> + Send + 'static,
{
    let pool = std::sync::Arc::clone(db_pool);
    tokio::task::spawn_blocking(move || {
        let mut w = pool.try_writer_for(timeout).ok_or_else(|| {
            crate::error::CoreError::Internal(format!(
                "{context}: writer lock not acquired within {timeout:?}"
            ))
        })?;
        f(&mut w)
    })
    .await
    .map_err(|e| {
        crate::error::CoreError::Internal(format!("{context}: spawn_blocking join: {e}"))
    })?
}
