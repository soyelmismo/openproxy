use super::{ApiError, ApiKeyId, AppState, CoreError, UsageFilter, core_api_keys, core_usage};
use axum::{
    Json,
    extract::{Path, State},
};
use openproxy_types::UpdateField;
#[cfg(feature = "payments")]
use rusqlite::OptionalExtension;
use std::sync::Arc;

pub fn router() -> axum::Router<AppState> {
    let router = axum::Router::new()
        .route("/", axum::routing::get(list_api_keys).post(create_api_key))
        .route("/kinds", axum::routing::get(list_key_kinds))
        .route(
            "/{id}",
            axum::routing::get(get_api_key)
                .patch(update_api_key)
                .delete(delete_api_key),
        )
        .route("/{id}/kind", axum::routing::post(set_key_kind))
        .route("/{id}/revoke", axum::routing::post(revoke_api_key))
        .route("/{id}/regenerate", axum::routing::post(regenerate_api_key))
        .route("/{id}/usage", axum::routing::get(api_key_usage));
    // Plan quota windows only exist with payments (api_key_quotas tables).
    #[cfg(feature = "payments")]
    let router = router
        .route("/{id}/quota", axum::routing::get(get_key_quota))
        .route("/quotas", axum::routing::get(list_key_quotas));
    router
}

/// Privileges (dollar caps `quota` and model/combo access allowlists +
/// `only_whitelisted`) are plan territory ONLY while a plan is linked: a
/// planless key (including a brand-new key or one detaching its plan with
/// `tier_id: null`) may carry custom caps and custom access.
///
/// Payments-disabled build: there are no plans, so nothing is plan-owned and
/// the editor simply has no tier flow.
#[derive(Debug, Clone, PartialEq)]
struct AccessPatch {
    allowed_models: UpdateField<Vec<String>>,
    allowed_combos: UpdateField<Vec<i64>>,
    allowed_providers: UpdateField<Vec<String>>,
    only_whitelisted: Option<bool>,
}

impl AccessPatch {
    #[cfg(feature = "payments")]
    fn is_present(&self) -> bool {
        !matches!(self.allowed_models, UpdateField::Ignore)
            || !matches!(self.allowed_combos, UpdateField::Ignore)
            || !matches!(self.allowed_providers, UpdateField::Ignore)
            || self.only_whitelisted.is_some()
    }
}

fn parse_optional_bool(body: &serde_json::Value, key: &str) -> Result<Option<bool>, ApiError> {
    match body.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| ApiError(CoreError::Validation(format!("'{key}' must be a boolean")))),
    }
}

fn parse_access_fields(body: &serde_json::Value) -> Result<AccessPatch, ApiError> {
    let allowed_models = extract_tristate_array(body, "allowed_models", "strings", |x| {
        x.as_str().map(String::from)
    })?;
    let allowed_combos =
        extract_tristate_array(body, "allowed_combos", "positive integers", |x| {
            x.as_i64().filter(|&id| id > 0)
        })?;
    let allowed_providers = extract_tristate_array(body, "allowed_providers", "strings", |x| {
        x.as_str().map(String::from)
    })?;
    let only_whitelisted = parse_optional_bool(body, "only_whitelisted")?;
    Ok(AccessPatch {
        allowed_models,
        allowed_combos,
        allowed_providers,
        only_whitelisted,
    })
}

#[cfg(feature = "payments")]
fn validate_access_against_tier_request(
    has_access_fields: bool,
    tier_request: UpdateField<i64>,
) -> Result<(), ApiError> {
    if has_access_fields && matches!(tier_request, UpdateField::Set(_)) {
        return Err(ApiError(CoreError::Validation(
            "model/combo access cannot be set while linking a plan: the tier owns access. \
             Detach the plan first (tier_id: null) to set custom access."
                .into(),
        )));
    }
    Ok(())
}

#[cfg(feature = "payments")]
fn ensure_access_update_allowed(
    conn: &rusqlite::Connection,
    id: i64,
    has_access_fields: bool,
    tier_request: UpdateField<i64>,
) -> Result<(), ApiError> {
    validate_access_against_tier_request(has_access_fields, tier_request)?;
    if !has_access_fields || matches!(tier_request, UpdateField::Reset) {
        return Ok(());
    }
    let row_tier: Option<Option<i64>> = conn
        .query_row("SELECT tier_id FROM api_keys WHERE id = ?1", [id], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .optional()
        .map_err(openproxy_db::error::map_db_error)?;
    let current_tier = row_tier.ok_or_else(|| CoreError::not_found("api_key", id.to_string()))?;
    if current_tier.is_some() {
        return Err(ApiError(CoreError::Validation(
            "this key has a plan: its model/combo access comes from the tier. \
             Detach the plan (tier_id: null) to set custom access."
                .into(),
        )));
    }
    Ok(())
}

/// Non-payments build: the `api_key_quotas` table is not embedded, so a
/// `quota` field in a key body can only be a caller mistake — reject it
/// instead of silently ignoring it.
#[cfg(not(feature = "payments"))]
fn reject_quota_unsupported(body: &serde_json::Value) -> Result<(), ApiError> {
    if body.get("quota").is_some() {
        return Err(ApiError(CoreError::Validation(
            "'quota' requires the payments build".into(),
        )));
    }
    Ok(())
}

/// Parse the optional `quota` field of a create/update body into a tri-state:
/// absent → `None` (no-op), null → `Some(None)` (clear the caps), object →
/// `Some(Some(caps))`. Each cap must be a positive number or null; unknown
/// keys are rejected so a typo cannot silently disable a cap.
#[cfg(feature = "payments")]
#[derive(Debug, Clone, PartialEq)]
enum QuotaPatch {
    Unchanged,
    Clear,
    Set(openproxy_core::api_key_quotas::QuotaCaps),
}

#[cfg(feature = "payments")]
fn parse_quota_field(body: &serde_json::Value) -> Result<QuotaPatch, ApiError> {
    use openproxy_core::api_key_quotas::QuotaCaps;
    let Some(v) = body.get("quota") else {
        return Ok(QuotaPatch::Unchanged);
    };
    if v.is_null() {
        return Ok(QuotaPatch::Clear);
    }
    let obj = v.as_object().ok_or_else(|| {
        ApiError(CoreError::Validation(
            "quota must be null or an object {weekly_usd_cap?, five_hour_usd_cap?}".into(),
        ))
    })?;
    let cap = |key: &str| -> Result<Option<f64>, ApiError> {
        match obj.get(key) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(n) => {
                let f = n.as_f64().ok_or_else(|| {
                    ApiError(CoreError::Validation(format!(
                        "quota.{key} must be a positive number or null"
                    )))
                })?;
                if !f.is_finite() || f <= 0.0 {
                    return Err(ApiError(CoreError::Validation(format!(
                        "quota.{key} must be a positive number or null"
                    ))));
                }
                Ok(Some(f))
            }
        }
    };
    for key in obj.keys() {
        if key != "weekly_usd_cap" && key != "five_hour_usd_cap" {
            return Err(ApiError(CoreError::Validation(format!(
                "unknown quota field '{key}' (allowed: weekly_usd_cap, five_hour_usd_cap)"
            ))));
        }
    }
    Ok(QuotaPatch::Set(QuotaCaps {
        weekly_usd_cap: cap("weekly_usd_cap")?,
        five_hour_usd_cap: cap("five_hour_usd_cap")?,
    }))
}

pub async fn list_api_keys(
    State(s): State<AppState>,
) -> Result<Json<Vec<core_api_keys::ApiKey>>, ApiError> {
    let list = s.db_pool().spawn_read(core_api_keys::list).await?;
    Ok(Json(list))
}

/// Customer/personal classification for every key. A separate, tiny map keeps
/// the key-list payload unchanged and lets both dashboard views switch on the
/// same source.
pub async fn list_key_kinds(
    State(s): State<AppState>,
) -> Result<Json<Vec<core_api_keys::kind::ApiKeyKindRow>>, ApiError> {
    let rows = s.db_pool().spawn_read(core_api_keys::kind::list).await?;
    Ok(Json(rows))
}

/// Reclassify one key. Customer keys are the ones sold through the checkout,
/// personal keys are the operator's own, and nothing else distinguishes them.
pub async fn set_key_kind(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let kind = body
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            ApiError(CoreError::Validation(
                "kind must be a string: 'personal' or 'customer'".into(),
            ))
        })?
        .to_owned();
    let stored = s
        .db_pool()
        .spawn_write(move |w| core_api_keys::kind::set(w, id, &kind))
        .await?;
    Ok(Json(serde_json::json!({ "id": id, "kind": stored })))
}

pub async fn create_api_key(
    State(s): State<AppState>,
    identity: super::auth::Identity,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let input: core_api_keys::CreateApiKeyInput = serde_json::from_value(body.clone())
        .map_err(|e| ApiError(CoreError::Validation(format!("invalid api key body: {e}"))))?;
    if input
        .allowed_combos
        .as_ref()
        .is_some_and(|ids| ids.iter().any(|&id| id <= 0))
    {
        return Err(ApiError(CoreError::Validation(
            "'allowed_combos' must contain only positive integers".into(),
        )));
    }
    #[cfg(not(feature = "payments"))]
    reject_quota_unsupported(&body)?;
    // A brand-new key has no plan, so custom caps always apply. Parse before
    // creating: a malformed quota must not leave a half-provisioned key.
    #[cfg(feature = "payments")]
    let quota_request = parse_quota_field(&body)?;
    let cache_epoch = s.api_key_cache_epoch();
    let (key, plaintext) = s
        .db_pool()
        .spawn_write(move |w| core_api_keys::create(w, input, "admin"))
        .await?;
    #[cfg(feature = "payments")]
    if let QuotaPatch::Set(caps) = quota_request {
        let key_id = key.id;
        s.db_pool()
            .spawn_write(move |w| openproxy_core::api_key_quotas::upsert(w, key_id, &caps))
            .await?;
    }
    s.cache_api_key_if_epoch(Arc::new(key.clone()), cache_epoch);
    super::auth::audit_secret_read(
        &identity,
        "api_key_created",
        &format!("key:{} scopes:{:?} zdr:{}", key.id.0, key.scopes, key.zdr),
    );
    Ok(Json(serde_json::json!({
        "key": key,
        "plaintext": plaintext,
    })))
}

pub async fn get_api_key(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<core_api_keys::ApiKey>, ApiError> {
    let key = s
        .db_pool()
        .spawn_read(move |r| core_api_keys::get_by_id(r, ApiKeyId(id)))
        .await?
        .ok_or_else(|| CoreError::not_found("api_key", id.to_string()))?;
    Ok(Json(key))
}

pub async fn update_api_key(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(not(feature = "payments"))]
    reject_quota_unsupported(&body)?;

    let zdr = parse_optional_bool(&body, "zdr")?;
    let payg_overflow_enabled = parse_optional_bool(&body, "payg_overflow_enabled")?;
    let access = parse_access_fields(&body)?;
    #[cfg(feature = "payments")]
    let has_access_fields = access.is_present();

    // Tri-state tier link: absent = no-op, null = detach, number = link + apply.
    #[cfg(feature = "payments")]
    let tier_request: UpdateField<i64> = match body.get("tier_id") {
        None => UpdateField::Ignore,
        Some(v) if v.is_null() => UpdateField::Reset,
        Some(v) => UpdateField::Set(v.as_i64().ok_or_else(|| {
            ApiError(CoreError::Validation(
                "tier_id must be a number or null".into(),
            ))
        })?),
    };

    // Tri-state custom caps: absent = no-op, null = clear (unlimited), object
    // = upsert. Only planless keys may carry them — see the apply block below.
    #[cfg(feature = "payments")]
    let quota_request = parse_quota_field(&body)?;

    // Validate BEFORE any write: a rejected quota/access+link request must not
    // leave the tier linked (and its credit granted) behind a 400.
    #[cfg(feature = "payments")]
    if !matches!(quota_request, QuotaPatch::Unchanged)
        && matches!(tier_request, UpdateField::Set(_))
    {
        return Err(ApiError(CoreError::Validation(
            "quota cannot be set while linking a plan: the tier owns the caps. \
             Detach the plan first (tier_id: null) to set custom caps."
                .into(),
        )));
    }
    #[cfg(feature = "payments")]
    validate_access_against_tier_request(has_access_fields, tier_request)?;

    #[cfg(feature = "payments")]
    let pool = Arc::clone(s.db_pool());
    #[cfg(feature = "payments")]
    let state_for_cache = s.clone();
    crate::error::run_blocking(move || {
        #[cfg(feature = "payments")]
        if has_access_fields && !matches!(tier_request, UpdateField::Reset) {
            let r = s.db_pool().reader();
            ensure_access_update_allowed(&r, id, has_access_fields, tier_request)?;
        }

        let label = body.get("label").and_then(|v| v.as_str());
        let scopes_owned: Option<Vec<String>> =
            body.get("scopes").and_then(|v| v.as_array()).map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            });
        let scopes_slice: Option<&[String]> = scopes_owned.as_deref();
        let is_active = body.get("is_active").and_then(serde_json::Value::as_bool);
        let allowed_models_slice = access.allowed_models.as_ref().map(Vec::as_slice);
        let allowed_combos_slice = access.allowed_combos.as_ref().map(Vec::as_slice);
        let allowed_providers_slice = access.allowed_providers.as_ref().map(Vec::as_slice);
        let blacklisted_providers_owned =
            extract_tristate_array(&body, "blacklisted_providers", "strings", |x| {
                x.as_str().map(String::from)
            })?;
        let blacklisted_providers_slice = blacklisted_providers_owned.as_ref().map(Vec::as_slice);
        let blacklisted_models_owned =
            extract_tristate_array(&body, "blacklisted_models", "strings", |x| {
                x.as_str().map(String::from)
            })?;
        let blacklisted_models_slice = blacklisted_models_owned.as_ref().map(Vec::as_slice);
        let expires_field = match body.get("expires_at") {
            None => UpdateField::Ignore,
            Some(v) => match v.as_str() {
                Some(s) => UpdateField::Set(s.to_string()),
                None => UpdateField::Reset,
            },
        };
        let expires_slice = expires_field.as_ref().map(|s| s.as_str());

        s.services().api_keys.update(
            ApiKeyId(id),
            core_api_keys::UpdateParams {
                label,
                scopes: scopes_slice,
                allowed_models: allowed_models_slice,
                allowed_combos: allowed_combos_slice,
                blacklisted_providers: blacklisted_providers_slice,
                allowed_providers: allowed_providers_slice,
                blacklisted_models: blacklisted_models_slice,
                only_whitelisted: access.only_whitelisted,
                is_active,
                expires_at: expires_slice,
                zdr,
            },
        )?;
        if let Some(overflow) = payg_overflow_enabled {
            let w = s.db_pool().writer();
            openproxy_db::credits_ledger::set_payg_overflow_enabled(&w, id, overflow)?;
        }
        s.invalidate_api_key_cache(None);
        Ok(())
    })
    .await?;

    // Plan assignment + custom caps: ONE transaction when both arrive (the
    // detach+caps handover must not split — a failed quota write must not
    // leave a detached key carrying the plan's stale caps).
    #[cfg(feature = "payments")]
    if !matches!(tier_request, UpdateField::Ignore)
        || !matches!(quota_request, QuotaPatch::Unchanged)
    {
        pool.spawn_write(move |w| {
            match tier_request {
                UpdateField::Ignore => {}
                UpdateField::Reset => {
                    openproxy_core::credits::tiers::set_key_tier(w, ApiKeyId(id), None)?;
                }
                UpdateField::Set(tier_id) => {
                    let tier = openproxy_core::credits::tiers::get(w, tier_id)?
                        .ok_or_else(|| CoreError::not_found("credit_tier", tier_id.to_string()))?;
                    openproxy_core::credits::tiers::apply_to_key(w, ApiKeyId(id), &tier.config)?;
                    openproxy_core::credits::tiers::set_key_tier(w, ApiKeyId(id), Some(tier.id))?;
                    openproxy_core::credits::tiers::grant_plan(w, ApiKeyId(id), &tier)?;
                }
            }
            if !matches!(quota_request, QuotaPatch::Unchanged) {
                // Read the tier link as Option<Option<i64>>: outer None = the
                // key does not exist (clean 404 instead of the FK violation an
                // upsert against a missing key would raise); inner None = the
                // key exists and is planless. `row.get(0)` typed as i64 breaks
                // on planless keys — the tier_id column is NULL there.
                let row_tier: Option<Option<i64>> = w
                    .query_row("SELECT tier_id FROM api_keys WHERE id = ?1", [id], |row| {
                        row.get::<_, Option<i64>>(0)
                    })
                    .optional()
                    .map_err(openproxy_db::error::map_db_error)?;
                let current_tier =
                    row_tier.ok_or_else(|| CoreError::not_found("api_key", id.to_string()))?;
                // A plan linked in THIS request owns the caps (attach+quota
                // was rejected before any write). Detach+quota is the
                // sanctioned handover: the plan goes away and the key keeps
                // (or loses) whatever caps the form carries. quota on an
                // already-tiered key is refused here, inside the transaction.
                if !matches!(tier_request, UpdateField::Reset) && current_tier.is_some() {
                    return Err(CoreError::Validation(
                        "this key has a plan: its dollar caps come from the tier. \
                         Detach the plan (tier_id: null) to set custom caps."
                            .into(),
                    ));
                }
                match &quota_request {
                    QuotaPatch::Set(caps) => {
                        openproxy_core::api_key_quotas::upsert(w, ApiKeyId(id), caps)?
                    }
                    QuotaPatch::Clear => openproxy_core::api_key_quotas::clear(w, ApiKeyId(id))?,
                    QuotaPatch::Unchanged => {}
                }
            }
            Ok(())
        })
        .await?;
        // The tier reshaped the key (allowlists, caps, balance) and quota may
        // have moved. The cache was invalidated before these writes, so drop
        // it again or the catalog keeps serving the pre-write shape until the
        // entry expires.
        state_for_cache.invalidate_api_key_cache(None);
    }

    Ok(Json(serde_json::json!({ "id": id })))
}

/// GET /admin/api/keys/{id}/quota — plan window caps + live spend.
#[cfg(feature = "payments")]
pub async fn get_key_quota(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let out = crate::extractors::DbReader(Arc::clone(s.db_pool()))
        .run(move |r| fetch_key_quota(r, id))
        .await?;
    Ok(Json(out))
}

#[cfg(feature = "payments")]
fn fetch_key_quota_list(r: &rusqlite::Connection) -> Result<serde_json::Value, ApiError> {
    let mut stmt = r
        .prepare_cached(
            "SELECT q.api_key_id, k.label, q.weekly_usd_cap, q.five_hour_usd_cap \
             FROM api_key_quotas q JOIN api_keys k ON k.id = q.api_key_id \
             ORDER BY q.updated_at DESC, q.api_key_id DESC",
        )
        .map_err(|e| ApiError(openproxy_db::error::map_db_error(e)))?;
    let mapped = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<f64>>(2)?,
                row.get::<_, Option<f64>>(3)?,
            ))
        })
        .map_err(|e| ApiError(openproxy_db::error::map_db_error(e)))?;
    let mut out = Vec::new();
    for row in mapped {
        let (api_key_id, label, weekly, five_hour) =
            row.map_err(|e| ApiError(openproxy_db::error::map_db_error(e)))?;
        out.push(serde_json::json!({
            "api_key_id": api_key_id,
            "label": label,
            "weekly_usd_cap": weekly,
            "five_hour_usd_cap": five_hour,
        }));
    }
    Ok(serde_json::json!({ "quotas": out }))
}

#[cfg(feature = "payments")]
fn fetch_key_quota(r: &rusqlite::Connection, id: i64) -> Result<serde_json::Value, ApiError> {
    let key_id = ApiKeyId(id);
    if core_api_keys::get_by_id(r, key_id)?.is_none() {
        return Err(ApiError(CoreError::not_found("api_key", id.to_string())));
    }
    // The ApiKey DTO does not carry the tier link; the editor needs it to
    // know whether the caps below are the plan's or the key's own.
    let tier_id: Option<i64> = r
        .query_row("SELECT tier_id FROM api_keys WHERE id = ?1", [id], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .optional()
        .map_err(openproxy_db::error::map_db_error)?
        .flatten();
    let caps = openproxy_core::api_key_quotas::get_caps(r, key_id)?;
    let spend = openproxy_core::api_key_quotas::status(r, key_id)?;
    Ok(serde_json::json!({
        "api_key_id": id,
        "tier_id": tier_id,
        // Effective caps: a row with both windows NULL limits nothing.
        "enabled": caps.as_ref().is_some_and(|c| !c.is_empty()),
        "caps": caps,
        "spend": spend,
    }))
}

#[cfg(feature = "payments")]
pub async fn list_key_quotas(
    State(s): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let out = crate::extractors::DbReader(Arc::clone(s.db_pool()))
        .run(fetch_key_quota_list)
        .await?;
    Ok(Json(out))
}

crate::admin_entity_action_handler! {
    pub async fn revoke_api_key(
        State(s) with writer(w),
        Path(id): Path<i64>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        core_api_keys::revoke(&w, ApiKeyId(id))?;
        s.invalidate_api_key_cache(None);
        Ok(Json(serde_json::json!({ "id": id, "revoked": true })))
    }
}

crate::admin_entity_action_handler! {
    pub async fn delete_api_key(
        State(s) with writer(w),
        Path(id): Path<i64>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        core_api_keys::hard_delete(&w, ApiKeyId(id))?;
        s.invalidate_api_key_cache(None);
        Ok(Json(serde_json::json!({ "id": id, "deleted": true })))
    }
}

pub async fn regenerate_api_key(
    State(s): State<AppState>,
    identity: super::auth::Identity,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (key, plaintext) = s
        .db_pool()
        .spawn_write(move |w| core_api_keys::regenerate(w, ApiKeyId(id)))
        .await?;
    s.invalidate_api_key_cache(None);
    super::auth::audit_secret_read(&identity, "api_key_regenerated", &format!("key:{id}"));
    Ok(Json(serde_json::json!({
        "key": key,
        "plaintext": plaintext,
    })))
}

fn fetch_api_key_usage(r: &rusqlite::Connection, id: i64) -> Result<serde_json::Value, ApiError> {
    let key_id = ApiKeyId(id);
    if core_api_keys::get_by_id(r, key_id)?.is_none() {
        return Err(ApiError(CoreError::not_found("api_key", id.to_string())));
    }
    let head = core_api_keys::usage_summary(r, key_id)?;
    let detailed = core_usage::summary(
        r,
        &UsageFilter {
            api_key_id: Some(key_id),
            ..Default::default()
        },
    )?;
    Ok(serde_json::json!({
        "key": head,
        "summary": detailed,
    }))
}

pub async fn api_key_usage(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let usage = crate::extractors::DbReader(Arc::clone(s.db_pool()))
        .run(move |r| fetch_api_key_usage(r, id))
        .await?;
    Ok(Json(usage))
}

fn extract_tristate_array<T>(
    body: &serde_json::Value,
    key: &str,
    expected_element: &str,
    extractor: impl Fn(&serde_json::Value) -> Option<T>,
) -> Result<UpdateField<Vec<T>>, ApiError> {
    match body.get(key) {
        None => Ok(UpdateField::Ignore),
        Some(v) if v.is_null() => Ok(UpdateField::Reset),
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| {
                ApiError(CoreError::Validation(format!(
                    "'{key}' must be an array of {expected_element} or null"
                )))
            })?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let parsed = extractor(item).ok_or_else(|| {
                    ApiError(CoreError::Validation(format!(
                        "'{key}' must be an array of {expected_element} or null"
                    )))
                })?;
                out.push(parsed);
            }
            Ok(UpdateField::Set(out))
        }
    }
}

#[cfg(all(test, feature = "payments"))]
#[path = "../../../tests/unit/handlers__admin__api_keys__quota_field_tests.rs"]
mod quota_field_tests;
