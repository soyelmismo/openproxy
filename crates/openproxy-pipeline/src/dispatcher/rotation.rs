//! Proxy rotation: detección de triggers y aplicación del cambio de proxy
//! (marcar muerto, cooldown, buscar candidatos). Todo acceso a BD va dentro
//! de `spawn_blocking` con el `conn.lock()` confinado al closure: el guard
//! nunca cruza un `.await` (AGENTS.md §4.3).

use super::UpstreamDispatcher;

/// Triggers de rotación. `RateLimited` se evalúa siempre; `Status(code)` y
/// `ConnectError` se contrastan contra la lista CSV `proxy_rotation_errors` del
/// provider.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ProxyRotationTrigger {
    Status(u16),
    ConnectError,
    RateLimited,
}

/// Construido por `check_and_trigger_proxy_rotation`.
pub(super) struct ProxyRotationArgs<'a> {
    pub(super) conn: &'a rusqlite::Connection,
    pub(super) provider_id: &'a openproxy_types::ids::ProviderId,
    pub(super) bad_proxy: &'a str,
    pub(super) trigger: ProxyRotationTrigger,
    pub(super) is_per_account: bool,
    pub(super) account_id: Option<openproxy_types::ids::AccountId>,
    pub(super) cooldown_ms: Option<u64>,
}

/// Proxy ID considerado "malo" para esta rotación: override explícito del
/// request, proxy per-cuenta, o proxy actual del provider, en ese orden.
pub(super) fn find_bad_proxy_id(
    provider: &openproxy_types::providers::Provider,
    conn: &rusqlite::Connection,
    override_proxy_id: Option<&str>,
    is_per_account: bool,
    account_id: Option<openproxy_types::ids::AccountId>,
) -> Option<String> {
    if let Some(pid) = override_proxy_id {
        Some(pid.to_string())
    } else if is_per_account {
        account_id.and_then(|acc_id| {
            openproxy_db::accounts::get_current_proxy_id(conn, acc_id).unwrap_or(None)
        })
    } else {
        provider
            .current_proxy_id
            .as_deref()
            .map(ToString::to_string)
    }
}

fn csv_matches_rotation_part(rotation_errors_csv: &str, pred: impl FnMut(&str) -> bool) -> bool {
    rotation_errors_csv.split(',').map(str::trim).any(pred)
}

pub(crate) fn matches_proxy_rotation_errors(
    err: &openproxy_types::error::CoreError,
    rotation_errors_csv: &str,
) -> bool {
    use openproxy_types::error::CoreError;
    err.is_proxy_rotated()
        || csv_matches_rotation_part(rotation_errors_csv, |part| match err {
            CoreError::RateLimited { .. } => matches!(part, "429" | "rate_limited"),
            CoreError::UpstreamError { status, .. } => {
                part.parse::<u16>().is_ok_and(|s| s == *status)
            }
            CoreError::UpstreamConnection(_) | CoreError::UpstreamTimeout { .. } => {
                matches!(part, "connect_error" | "timeout")
            }
            _ => false,
        })
}

pub(super) fn should_rotate_proxy(
    provider: &openproxy_types::providers::Provider,
    trigger: ProxyRotationTrigger,
) -> bool {
    match trigger {
        ProxyRotationTrigger::RateLimited => true,
        ProxyRotationTrigger::Status(sc) => {
            let sc_str = sc.to_string();
            csv_matches_rotation_part(&provider.proxy_rotation_errors, |e| e == sc_str)
        }
        ProxyRotationTrigger::ConnectError => {
            csv_matches_rotation_part(&provider.proxy_rotation_errors, |e| {
                matches!(e, "connect_error" | "timeout")
            })
        }
    }
}

fn clear_assigned_proxy(
    conn: &rusqlite::Connection,
    provider_id: &openproxy_types::ids::ProviderId,
    account_id: Option<openproxy_types::ids::AccountId>,
    is_per_account: bool,
) {
    if is_per_account {
        if let Some(acc_id) = account_id {
            let _ = openproxy_db::accounts::clear_current_proxy_id(conn, acc_id);
        }
    } else {
        let _ = openproxy_db::providers::update_current_proxy(conn, provider_id, None);
    }
}

/// Aplica la rotación en BD. `ConnectError` registra un fallo consecutivo vía
/// `record_proxy_connect_failure` (marcando `dead` solo al alcanzar el umbral
/// `CONSECUTIVE_FAILURES_TO_KILL`); en todos los casos inserta el cooldown de
/// `(provider_id, bad_proxy)` (15 minutos por defecto) y limpia
/// `current_proxy_id` del provider o de la cuenta según el modo.
///
/// Las escrituras son fire-and-forget. Solo el cómputo final de candidatos
/// propaga resultado, para que el caller sepa si queda alguno disponible
/// (alive y sin cooldown).
pub(super) fn apply_proxy_rotation(args: ProxyRotationArgs<'_>) -> bool {
    let cooldown_duration = args.cooldown_ms.map_or_else(
        || std::time::Duration::from_mins(15),
        std::time::Duration::from_millis,
    );

    if matches!(args.trigger, ProxyRotationTrigger::ConnectError) {
        let _ = openproxy_db::free_proxies::record_proxy_connect_failure(
            args.conn,
            args.bad_proxy,
            Some("upstream_connect_error"),
        );
    }

    let _ = openproxy_db::cooldowns::add_provider_proxy_cooldown(
        args.conn,
        args.provider_id.as_str(),
        args.bad_proxy,
        cooldown_duration,
    );
    let provider = openproxy_db::providers::get(args.conn, args.provider_id).unwrap_or(None);
    let direct_first = provider.as_ref().is_some_and(|p| p.direct_first);

    if direct_first {
        let assigned = openproxy_db::free_proxies::assign_new_proxy(
            args.conn,
            args.provider_id,
            args.account_id.as_ref(),
            args.is_per_account,
        );
        match assigned {
            Ok(Some(_)) => true,
            _ => {
                clear_assigned_proxy(
                    args.conn,
                    args.provider_id,
                    args.account_id,
                    args.is_per_account,
                );
                false
            }
        }
    } else {
        clear_assigned_proxy(
            args.conn,
            args.provider_id,
            args.account_id,
            args.is_per_account,
        );

        openproxy_db::free_proxies::get_candidate_proxies_for_provider(
            args.conn,
            args.provider_id,
            1,
        )
        .is_ok_and(|c| !c.is_empty())
    }
}

impl UpstreamDispatcher {
    /// Todo el acceso a BD ocurre dentro de un `spawn_blocking` para no bloquear
    /// el reactor Tokio.
    pub(super) async fn check_and_trigger_proxy_rotation(
        &self,
        provider_id: &openproxy_types::ids::ProviderId,
        account_id: Option<openproxy_types::ids::AccountId>,
        override_proxy_id: Option<&str>,
        trigger: ProxyRotationTrigger,
        cooldown_ms: Option<u64>,
    ) -> bool {
        let conn_clone = std::sync::Arc::clone(&self.conn);
        let provider_id = provider_id.to_owned();
        let override_proxy_id = override_proxy_id.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            let conn = conn_clone.lock();
            let Some(provider) = openproxy_db::providers::get(&conn, &provider_id).unwrap_or(None)
            else {
                return false;
            };
            if !provider.use_proxies {
                return false;
            }
            let is_per_account = provider.proxy_rotation_mode.as_ref() == "account";
            let bad_proxy_id = find_bad_proxy_id(
                &provider,
                &conn,
                override_proxy_id.as_deref(),
                is_per_account,
                account_id,
            );

            if should_rotate_proxy(&provider, trigger) {
                if let Some(ref bad_proxy) = bad_proxy_id {
                    tracing::warn!(
                        provider = %provider_id,
                        account_id = ?account_id,
                        proxy_id = %bad_proxy,
                        trigger = ?trigger,
                        "proxy rotation triggered: clearing binding and adding cooldown for provider"
                    );
                    return apply_proxy_rotation(ProxyRotationArgs {
                        conn: &conn,
                        provider_id: &provider_id,
                        bad_proxy,
                        trigger,
                        is_per_account,
                        account_id,
                        cooldown_ms,
                    });
                } else if provider.direct_first {
                    tracing::warn!(
                        provider = %provider_id,
                        account_id = ?account_id,
                        trigger = ?trigger,
                        "direct connection error with direct_first enabled: rotating to proxy pool"
                    );
                    let assigned = openproxy_db::free_proxies::assign_new_proxy(
                        &conn,
                        &provider_id,
                        account_id.as_ref(),
                        is_per_account,
                    );
                    return assigned.is_ok_and(|opt| opt.is_some());
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/dispatcher__rotation.rs"]
mod tests;
