//! Discovery tick execution and credential resolution.

use super::config::DISCOVERY_TTL_SECONDS;
use crate::accounts;
use crate::admin;
use crate::ids::ProviderId;
use crate::models;
use crate::providers::{self, AuthType};
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use std::sync::Arc;
use std::time::Instant;

pub(crate) async fn run_one_tick(
    provider: ProviderId,
    adapter: Arc<ProviderAdapterEnum>,
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
    upstream_client: &Arc<UpstreamClient>,
) {
    let started = Instant::now();

    let Some((provider_row, accounts_list)) =
        load_provider_snapshot(db_pool, &provider, master_key).await
    else {
        return;
    };

    let Some(ref p_row) = provider_row else {
        tracing::debug!(
            provider = %provider,
            "discovery tick: provider row missing; skipping cycle",
        );
        return;
    };

    if !p_row.active {
        tracing::debug!(
            provider = %provider,
            "discovery tick: provider inactive; skipping cycle",
        );
        return;
    }

    // Avoid cloning the shared adapter unless it is a Custom adapter that must
    // be rebuilt from the live DB row or needs per-provider `allow_loopback`.
    let owned_adapter = if matches!(&*adapter, ProviderAdapterEnum::Custom(_)) {
        let mut custom = ProviderAdapterEnum::Custom(Box::new(
            openproxy_adapters::adapters::CustomAdapter::from_provider_row(p_row),
        ));
        if let Some(cfg) = custom.config_mut() {
            cfg.allow_loopback = p_row.allow_loopback;
        }
        Some(custom)
    } else if p_row.allow_loopback {
        let mut cloned = ProviderAdapterEnum::clone(&adapter);
        if let Some(cfg) = cloned.config_mut() {
            cfg.allow_loopback = true;
        }
        Some(cloned)
    } else {
        None
    };
    let adapter_ref: &ProviderAdapterEnum = owned_adapter.as_ref().unwrap_or(&adapter);

    let is_anonymous = matches!(p_row.auth_type, AuthType::None);
    let result = if provider.as_str() == "zai" && !accounts_list.is_empty() {
        refresh_zai_models(
            db_pool,
            &provider,
            adapter_ref,
            upstream_client,
            &accounts_list,
        )
        .await
    } else {
        let Some((api_key, account_label)) = resolve_account_credentials(
            db_pool,
            &provider,
            &accounts_list,
            is_anonymous,
            master_key,
        )
        .await
        else {
            return;
        };
        admin::refresh_models(
            db_pool,
            &provider,
            &api_key,
            adapter_ref,
            upstream_client,
            DISCOVERY_TTL_SECONDS,
            &account_label,
        )
        .await
    };

    let duration_ms = started.elapsed().as_millis();
    handle_discovery_outcome(
        db_pool,
        &provider,
        provider_row.as_ref(),
        result,
        duration_ms,
    )
    .await;

    if let Some(ref p) = provider_row
        && !p.has_favicon
    {
        let _ =
            providers::fetch_and_cache_favicon(db_pool, &provider, &p.base_url, upstream_client)
                .await;
    }

    trim_allocator();
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn dlsym(
        handle: *mut std::ffi::c_void,
        symbol: *const std::ffi::c_char,
    ) -> *mut std::ffi::c_void;
    fn malloc_trim(pad: usize) -> i32;
}

#[cfg(target_os = "linux")]
static MI_COLLECT: std::sync::OnceLock<Option<unsafe extern "C" fn(bool)>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "linux")]
pub(crate) fn trim_allocator() {
    let mi_collect = *MI_COLLECT.get_or_init(|| {
        // SAFETY: `dlsym(RTLD_DEFAULT, "mi_collect")` resolves mimalloc's
        // `void mi_collect(bool force)` symbol if linked into the process.
        unsafe {
            let sym = dlsym(std::ptr::null_mut(), c"mi_collect".as_ptr());
            if sym.is_null() {
                None
            } else {
                Some(std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(bool),
                >(sym))
            }
        }
    });
    // SAFETY: Invokes either the resolved `mi_collect(true)` or glibc `malloc_trim(0)`.
    unsafe {
        if let Some(collect) = mi_collect {
            collect(true);
        } else {
            malloc_trim(0);
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn trim_allocator() {}

async fn load_provider_snapshot(
    db_pool: &Arc<DbPool>,
    provider: &ProviderId,
    master_key: &Arc<MasterKey>,
) -> Option<(Option<providers::Provider>, Vec<accounts::Account>)> {
    let provider_id = provider.clone();
    let master_key = Arc::clone(master_key);
    match db_pool
        .spawn_read(move |conn| {
            let row = providers::get(conn, &provider_id)?;
            let accounts = accounts::list(conn, Some(&provider_id), &master_key)?;
            Ok((row, accounts))
        })
        .await
    {
        Ok(snapshot) => Some(snapshot),
        Err(e) => {
            tracing::warn!(
                provider = %provider,
                error = %e,
                "discovery tick: failed to load provider snapshot; skipping cycle",
            );
            None
        }
    }
}

async fn refresh_zai_models(
    db_pool: &DbPool,
    provider: &ProviderId,
    adapter: &ProviderAdapterEnum,
    upstream: &Arc<UpstreamClient>,
    accounts: &[accounts::Account],
) -> openproxy_types::Result<models::UpsertResult> {
    use openproxy_adapters::adapters::zai::ZaiTokens;
    use openproxy_types::CoreError;
    let mut rejected = None;
    for account in accounts.iter().filter(|account| account.active) {
        let tokens = ZaiTokens::from_provider_specific_and_args(
            "",
            None,
            account.oauth_provider_specific.as_deref(),
        );
        let Some(token) = tokens.autoclaw_credential() else {
            continue;
        };
        let result = admin::refresh_models(
            db_pool,
            provider,
            token,
            adapter,
            upstream,
            DISCOVERY_TTL_SECONDS,
            account.label.as_deref().unwrap_or_default(),
        )
        .await;
        match result {
            Err(error @ CoreError::Auth(_)) => rejected = Some(error),
            result => return result,
        }
    }
    if let Some(error) = rejected {
        return Err(error);
    }
    // Key-only Z.ai accounts can still publish the independent builtins.
    admin::refresh_models(
        db_pool,
        provider,
        "",
        adapter,
        upstream,
        DISCOVERY_TTL_SECONDS,
        "",
    )
    .await
}

async fn resolve_account_credentials(
    db_pool: &Arc<DbPool>,
    provider: &ProviderId,
    accounts_list: &[accounts::Account],
    is_anonymous: bool,
    master_key: &Arc<MasterKey>,
) -> Option<(String, String)> {
    if accounts_list.is_empty() {
        if is_anonymous {
            tracing::debug!(
                provider = %provider,
                "discovery tick: anonymous provider, no accounts; using empty api key",
            );
            return Some((String::new(), String::new()));
        }
        tracing::info!(
            provider = %provider,
            "discovery tick: provider has no accounts; skipping silently",
        );
        return None;
    }

    let Some(acc) = accounts_list.first() else {
        return Some((String::new(), String::new()));
    };

    let label = acc.label.as_deref().unwrap_or_default().to_string();
    let account_id = acc.id;
    let is_oauth = acc.auth_type.as_ref() == "oauth";
    let master_key = Arc::clone(master_key);
    let decrypt_result = db_pool
        .spawn_read(move |conn| {
            if is_oauth {
                accounts::decrypt_access_token(conn, account_id, &master_key)
            } else {
                accounts::decrypt_api_key(conn, account_id, &master_key)
            }
        })
        .await;
    match decrypt_result {
        Ok(key) => Some((key, label)),
        Err(error) => {
            tracing::warn!(provider = %provider, account = account_id.0, %error,
                "discovery tick: failed to decrypt credentials; skipping cycle");
            record_decrypt_failed_notification(db_pool, provider, account_id.0, &error.to_string())
                .await;
            None
        }
    }
}

async fn record_decrypt_failed_notification(
    db_pool: &Arc<DbPool>,
    provider: &ProviderId,
    acc_id: i64,
    err_str: &str,
) {
    let db_pool = Arc::clone(db_pool);
    let provider_str = provider.as_str().to_string();
    let err_str = err_str.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        let notif_conn = db_pool.writer();
        let _ = crate::notifications::record_system(
            &notif_conn,
            crate::notifications::CODE_ACCOUNT_KEY_DECRYPT_FAILED,
            &format!("account_id={acc_id}: {err_str}"),
            Some(&provider_str),
            None,
        );
    })
    .await;
}

async fn handle_discovery_outcome(
    db_pool: &Arc<DbPool>,
    provider: &ProviderId,
    provider_row: Option<&providers::Provider>,
    result: openproxy_types::Result<models::UpsertResult>,
    duration_ms: u128,
) {
    match result {
        Ok(upsert) => {
            tracing::info!(
                provider = %provider,
                touched = upsert.touched,
                new = upsert.new_model_ids.len(),
                duration_ms,
                "discovery tick: refresh complete",
            );

            openproxy_types::models::publish_models_refreshed(
                openproxy_types::models::ModelsRefreshedEvent {
                    provider_id: provider.clone(),
                    models_refreshed: upsert.touched,
                    new_model_ids: upsert.new_model_ids.iter().map(|id| id.0.clone()).collect(),
                    models_activated: 0,
                },
            );

            let db_pool_clone = Arc::clone(db_pool);
            let provider_clone = provider.clone();
            let keyword = provider_row.and_then(|p| p.auto_activate_keyword.clone());
            let _ = tokio::task::spawn_blocking(move || {
                let aa_conn = db_pool_clone.writer();
                if let Err(e) = models::apply_auto_activation_with_retry(
                    &aa_conn,
                    &provider_clone,
                    keyword.as_deref(),
                ) {
                    tracing::warn!(
                        provider = %provider_clone,
                        error = %e,
                        "discovery tick: auto-activation failed",
                    );
                }
            })
            .await;
        }
        Err(e) => {
            tracing::warn!(
                provider = %provider,
                error = %e,
                duration_ms,
                "discovery tick: refresh failed",
            );
            let db_pool = Arc::clone(db_pool);
            let provider_str = provider.as_str().to_string();
            let err_str = e.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                let notif_conn = db_pool.writer();
                let _ = crate::notifications::record_system(
                    &notif_conn,
                    crate::notifications::CODE_DISCOVERY_FAILED,
                    &err_str,
                    Some(&provider_str),
                    None,
                );
            })
            .await;
        }
    }
}
