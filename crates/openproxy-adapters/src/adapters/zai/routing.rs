//! Account-aware routing for ZCode Starter and the independent Coding Plan.
//! Credentials stay in memory and must never be included in diagnostic output.

use openproxy_types::accounts::Account;
use openproxy_types::quota::{QuotaPool, QuotaPoolStatus, QuotaSource};
use openproxy_types::{CoreError, Result};

use super::{ZAI_DEFAULT_BASE_URL, ZaiTokens};

pub const ZCODE_STARTER_BASE_URL: &str = "https://zcode.z.ai/api/v1/zcode-plan/anthropic";
pub const AUTOCLAW_MANAGED_BASE_URL: &str =
    "https://autoglm-api.autoglm.ai/autoclaw-proxy/proxy/autoclaw";

#[derive(Clone)]
pub struct ZaiInferenceRoute {
    pub source: QuotaSource,
    pub url: String,
    pub credential: String,
    pub format: openproxy_types::TargetFormat,
    autoclaw_model: Option<String>,
}

impl ZaiInferenceRoute {
    pub fn finalize(
        &self,
        body: bytes::Bytes,
        headers: &mut Vec<(String, String)>,
    ) -> Result<bytes::Bytes> {
        match self.autoclaw_model.as_deref() {
            Some(model) => {
                super::autoclaw_wire::finalize(body, headers, self.format, model, &self.credential)
            }
            None => Ok(body),
        }
    }
}

pub(super) fn messages_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/messages") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

/// An unavailable Starter snapshot cannot establish that spending paid quota
/// is necessary. Do not silently turn authentication/transport errors into
/// a billable fallback, even when the independent paid pool is available.
fn find_autoclaw_lkg_source(
    pools: &[QuotaPool],
    model: &str,
    now_secs: u64,
) -> Option<QuotaSource> {
    let source = pools
        .iter()
        .find(|p| {
            p.source == QuotaSource::AutoclawStarter
                && p.matches_model(model)
                && p.within_validity_window(now_secs)
                && p.remaining.is_some_and(|r| r > 0)
                && !p.has_known_exhaustion()
        })
        .map(|p| p.source)?;
    tracing::warn!(
        model,
        "AutoClaw balance endpoint was ambiguous, but using positive last-known-good balance"
    );
    Some(source)
}

pub fn select_zai_inference_source(
    pools: &[QuotaPool],
    model: &str,
    now_secs: u64,
) -> Result<QuotaSource> {
    if pools
        .iter()
        .any(|p| p.source == QuotaSource::AutoclawStarter && p.is_usable_for_model(now_secs, model))
    {
        return Ok(QuotaSource::AutoclawStarter);
    }
    if pools
        .iter()
        .any(|p| p.source == QuotaSource::ZcodeStarter && p.is_usable_for_model(now_secs, model))
    {
        return Ok(QuotaSource::ZcodeStarter);
    }
    let has_usable_paid = pools
        .iter()
        .any(|p| p.source == QuotaSource::CodingPlan && p.is_usable_for_model(now_secs, model));

    if has_usable_paid {
        let free_sources = [QuotaSource::AutoclawStarter, QuotaSource::ZcodeStarter];
        let has_any_free = pools.iter().any(|p| free_sources.contains(&p.source));
        if !has_any_free
            || pools.iter().any(|p| {
                free_sources.contains(&p.source)
                    && !p.is_known_ineligible_for_model(now_secs, model)
            })
        {
            // Last-known-good fallback: AutoClaw promotional balance is prepaid, so a
            // flaky balance endpoint must not block inference when the last verified
            // balance was positive. Attempt the AutoClaw route; a genuine depletion
            // surfaces as a structured upstream error and is recorded by
            // record_zai_route_failure. ZCode Starter keeps strict fail-closed
            // behavior to prevent unverified fallback into paid billing.
            if let Some(source) = find_autoclaw_lkg_source(pools, model, now_secs) {
                return Ok(source);
            }
            return Err(CoreError::ServiceUnavailable(
                "Free promotional quota (AutoClaw / ZCode Starter) could not be verified; paid fallback was not attempted".into(),
            ));
        }
        return Ok(QuotaSource::CodingPlan);
    }

    // Paid fallback is not available/usable. If AutoClaw promotional balance was verified
    // positive for this model, last-known-good allows inference even if the balance refresh was flaky.
    if let Some(source) = find_autoclaw_lkg_source(pools, model, now_secs) {
        return Ok(source);
    }

    if pools.iter().any(|p| {
        p.status == QuotaPoolStatus::Unavailable
            && p.matches_model(model)
            && !p
                .fetch_error
                .as_deref()
                .unwrap_or("")
                .contains("credential is missing")
            && !p
                .fetch_error
                .as_deref()
                .unwrap_or("")
                .contains("not configured")
    }) {
        return Err(CoreError::ServiceUnavailable(
            "Z.ai quota could not be verified for the requested model".into(),
        ));
    }
    Err(CoreError::Validation(format!(
        "no active AutoClaw, ZCode Starter, or Coding Plan quota authorizes model {model}"
    )))
}

pub fn resolve_zai_inference_route(
    account: &Account,
    fallback_credential: &str,
    model: &str,
    now_secs: u64,
    paid_base_url: &str,
) -> Result<ZaiInferenceRoute> {
    let tokens = ZaiTokens::from_provider_specific_and_args(
        "",
        Some(fallback_credential),
        account.oauth_provider_specific.as_deref(),
    );
    let pools = account.quota_pools.as_deref().ok_or_else(|| {
        CoreError::ServiceUnavailable("Z.ai quota has not been fetched yet".into())
    })?;
    let managed = super::autoclaw_catalog::find_managed_model(model);
    // Legacy quota snapshots can still list unrelated ZCode models. Only the
    // desktop catalog can authorize sending a model to its managed gateway.
    let eligible_pools;
    let pools = if managed.is_none()
        && pools
            .iter()
            .any(|p| p.source == QuotaSource::AutoclawStarter && p.matches_model(model))
    {
        eligible_pools = pools
            .iter()
            .cloned()
            .map(|mut pool| {
                if pool.source == QuotaSource::AutoclawStarter {
                    pool.model_ids.retain(|m| !m.eq_ignore_ascii_case(model));
                }
                pool
            })
            .collect::<Vec<_>>();
        eligible_pools.as_slice()
    } else {
        pools
    };
    let source = select_zai_inference_source(pools, model, now_secs)?;
    let (base, credential) = match source {
        QuotaSource::AutoclawStarter => (AUTOCLAW_MANAGED_BASE_URL, tokens.autoclaw_credential()),
        QuotaSource::ZcodeStarter => (
            ZCODE_STARTER_BASE_URL,
            tokens
                .zcode_jwt_token
                .as_deref()
                .filter(|v| !v.trim().is_empty()),
        ),
        QuotaSource::CodingPlan => (
            paid_base_url,
            // Deliberately api_key only, while the billing read above prefers
            // business_access_token. The two are different contracts: the
            // Anthropic-compatible inference endpoint authenticates with the
            // API key, whereas /api/biz/ and /api/monitor/ are backoffice
            // endpoints that take the business token. A key-only-business
            // account fails here with Auth rather than spending an unverified
            // credential against a billable endpoint. Do not "symmetrise" this
            // without proving the inference endpoint accepts that token.
            tokens.api_key.as_deref().filter(|v| !v.trim().is_empty()),
        ),
    };
    let credential = credential.ok_or_else(|| {
        CoreError::Auth(match source {
            QuotaSource::AutoclawStarter => {
                "AutoClaw Starter requires an AutoClaw OAuth token".into()
            }
            QuotaSource::ZcodeStarter => "ZCode Starter requires a ZCode OAuth token".into(),
            QuotaSource::CodingPlan => "Z.ai Coding Plan requires its API key".into(),
        })
    })?;
    let managed =
        if source == QuotaSource::AutoclawStarter {
            Some(managed.ok_or_else(|| {
                CoreError::Validation("Model absent from AutoClaw catalog".into())
            })?)
        } else {
            None
        };
    let format = managed
        .as_ref()
        .map_or(openproxy_types::TargetFormat::Anthropic, |m| {
            m.model.target_format
        });
    let url = if source == QuotaSource::AutoclawStarter {
        match format {
            openproxy_types::TargetFormat::Anthropic => messages_url(base),
            _ => format!("{base}/chat/completions"),
        }
    } else {
        messages_url(base)
    };
    Ok(ZaiInferenceRoute {
        source,
        url,
        credential: credential.to_owned(),
        format,
        autoclaw_model: managed.map(|m| m.upstream_id),
    })
}

pub fn resolve_default_zai_inference_route(
    account: &Account,
    fallback_credential: &str,
    model: &str,
    now_secs: u64,
) -> Result<ZaiInferenceRoute> {
    resolve_zai_inference_route(
        account,
        fallback_credential,
        model,
        now_secs,
        ZAI_DEFAULT_BASE_URL,
    )
}

/// Only explicit depletion/expiry is eligible for re-selection after a
/// rejected Starter request. WAF, auth, generic rate-limit and connection
/// failures must not consume an unrelated paid plan as a side effect.
pub fn is_zcode_entitlement_exhaustion(error: &CoreError) -> bool {
    let CoreError::UpstreamError { status, body, .. } = error else {
        return false;
    };
    if !matches!(status, 400 | 402 | 403 | 429) {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let code_str = value
        .get("error")
        .and_then(|v| v.get("code"))
        .or_else(|| value.get("code"))
        .and_then(serde_json::Value::as_str);
    let code_num = value.get("code").and_then(serde_json::Value::as_i64);
    // Note: AutoClaw code 810001 is a high-demand temporary rate limit ("We're experiencing high demand right now..."),
    // NOT permanent quota exhaustion. Marking it exhausted causes false 503 cascades.
    matches!(
        code_str,
        Some(
            "insufficient_quota"
                | "quota_exhausted"
                | "entitlement_exhausted"
                | "entitlement_expired"
                | "managed_model_quota_exhausted"
                | "managed_model_points_insufficient"
                | "810000"
                | "810002"
        )
    ) || matches!(code_num, Some(1005 | 810000 | 810002))
}

#[cfg(test)]
#[path = "../../../tests/unit/adapters__zai__routing.rs"]
mod tests;
