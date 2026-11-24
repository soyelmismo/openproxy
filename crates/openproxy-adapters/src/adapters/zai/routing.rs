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
            if let Some(source) = pools
                .iter()
                .find(|p| {
                    p.source == QuotaSource::AutoclawStarter
                        && p.matches_model(model)
                        && p.within_validity_window(now_secs)
                        && p.remaining.is_some_and(|r| r > 0)
                        && !p.has_known_exhaustion()
                })
                .map(|p| p.source)
            {
                tracing::warn!(
                    model,
                    "AutoClaw balance endpoint was ambiguous, but using positive last-known-good balance"
                );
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
    if let Some(source) = pools
        .iter()
        .find(|p| {
            p.source == QuotaSource::AutoclawStarter
                && p.matches_model(model)
                && p.within_validity_window(now_secs)
                && p.remaining.is_some_and(|r| r > 0)
                && !p.has_known_exhaustion()
        })
        .map(|p| p.source)
    {
        tracing::warn!(
            model,
            "AutoClaw balance endpoint was ambiguous, but using positive last-known-good balance"
        );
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
mod tests {
    use super::*;

    fn pool(source: QuotaSource, status: QuotaPoolStatus, models: &[&str]) -> QuotaPool {
        QuotaPool {
            id: "fixture".into(),
            source,
            plan_name: None,
            status,
            unit: "token".into(),
            used: Some(10),
            limit: Some(100),
            remaining: Some(90),
            reset_at: None,
            expires_at: Some("2000".into()),
            starts_at: Some("500".into()),
            model_ids: models.iter().map(|s| s.to_string()).collect(),
            model_details: None,
            fetch_error: None,
            last_fetched_at: "1000".into(),
        }
    }

    #[test]
    fn starter_precedes_paid_and_requires_exact_model() {
        let pools = [
            pool(QuotaSource::CodingPlan, QuotaPoolStatus::Active, &[]),
            pool(
                QuotaSource::ZcodeStarter,
                QuotaPoolStatus::Active,
                &["glm-5.3-flash"],
            ),
        ];
        assert_eq!(
            select_zai_inference_source(&pools, "GLM-5.3-Flash", 1000).unwrap(),
            QuotaSource::ZcodeStarter
        );
        assert_eq!(
            select_zai_inference_source(&pools, "glm-5.3", 1000).unwrap(),
            QuotaSource::CodingPlan
        );
        assert_eq!(
            select_zai_inference_source(&pools, "prefix-glm-5.3-flash", 1000).unwrap(),
            QuotaSource::CodingPlan
        );
    }

    #[test]
    fn exhausted_expired_and_future_starter_allow_known_paid_pool() {
        let paid = pool(QuotaSource::CodingPlan, QuotaPoolStatus::Active, &[]);
        for status in [
            QuotaPoolStatus::Absent,
            QuotaPoolStatus::Expired,
            QuotaPoolStatus::Exhausted,
        ] {
            let pools = [
                pool(QuotaSource::ZcodeStarter, status, &["glm-5.3-flash"]),
                paid.clone(),
            ];
            assert_eq!(
                select_zai_inference_source(&pools, "glm-5.3-flash", 1000).unwrap(),
                QuotaSource::CodingPlan
            );
        }
        let mut starter = pool(
            QuotaSource::ZcodeStarter,
            QuotaPoolStatus::Active,
            &["glm-5.3-flash"],
        );
        starter.starts_at = Some("1500".into());
        assert_eq!(
            select_zai_inference_source(&[starter.clone(), paid.clone()], "glm-5.3-flash", 1000)
                .unwrap(),
            QuotaSource::CodingPlan
        );
        starter.starts_at = None;
        starter.expires_at = Some("1000".into());
        assert_eq!(
            select_zai_inference_source(&[starter, paid], "glm-5.3-flash", 1000).unwrap(),
            QuotaSource::CodingPlan
        );
    }

    #[test]
    fn unavailable_starter_never_silently_spends_paid_quota() {
        let pools = [
            pool(QuotaSource::ZcodeStarter, QuotaPoolStatus::Unavailable, &[]),
            pool(QuotaSource::CodingPlan, QuotaPoolStatus::Active, &[]),
        ];
        assert!(matches!(
            select_zai_inference_source(&pools, "glm-5.3-flash", 1000),
            Err(CoreError::ServiceUnavailable(_))
        ));
    }

    #[test]
    fn key_only_account_with_confirmed_absent_starter_may_use_paid() {
        // A key-only account has no ZCode OAuth credential at all. That is
        // absence confirmed by configuration, not an unreadable snapshot, so
        // it must not trap an account that is paying for a live paid plan.
        let pools = [
            pool(QuotaSource::ZcodeStarter, QuotaPoolStatus::Absent, &[]),
            pool(
                QuotaSource::CodingPlan,
                QuotaPoolStatus::Active,
                &["glm-5.3-flash"],
            ),
        ];
        assert!(matches!(
            select_zai_inference_source(&pools, "glm-5.3-flash", 1000),
            Ok(QuotaSource::CodingPlan)
        ));
    }

    #[test]
    fn key_only_account_missing_oauth_credential_is_not_an_ambiguous_read() {
        // dual.rs emits exactly this pool for an account with no ZCode JWT.
        // Treating it as ambiguous would disable paid inference forever.
        let pools = [
            QuotaPool {
                fetch_error: Some(
                    "ZCode OAuth credential is not configured for this account".into(),
                ),
                ..pool(QuotaSource::ZcodeStarter, QuotaPoolStatus::Absent, &[])
            },
            pool(
                QuotaSource::CodingPlan,
                QuotaPoolStatus::Active,
                &["glm-5.3-flash"],
            ),
        ];
        assert!(matches!(
            select_zai_inference_source(&pools, "glm-5.3-flash", 1000),
            Ok(QuotaSource::CodingPlan)
        ));
    }

    #[test]
    fn good_starter_survives_paid_failure_or_exhaustion() {
        for status in [QuotaPoolStatus::Unavailable, QuotaPoolStatus::Exhausted] {
            let pools = [
                pool(QuotaSource::CodingPlan, status, &[]),
                pool(
                    QuotaSource::ZcodeStarter,
                    QuotaPoolStatus::Active,
                    &["glm-5.3-flash"],
                ),
            ];
            assert_eq!(
                select_zai_inference_source(&pools, "glm-5.3-flash", 1000).unwrap(),
                QuotaSource::ZcodeStarter
            );
        }
    }

    #[test]
    fn no_quota_never_falls_back_to_general_api_billing() {
        assert!(select_zai_inference_source(&[], "glm-5.3-flash", 1000).is_err());
        let pools = [
            pool(
                QuotaSource::ZcodeStarter,
                QuotaPoolStatus::Active,
                &["glm-5.3-flash"],
            ),
            pool(QuotaSource::CodingPlan, QuotaPoolStatus::Absent, &[]),
        ];
        assert!(select_zai_inference_source(&pools, "glm-5.3", 1000).is_err());
    }

    #[test]
    fn partial_snapshot_and_unknown_capabilities_cannot_spend_paid() {
        let paid = pool(QuotaSource::CodingPlan, QuotaPoolStatus::Active, &[]);
        assert!(
            select_zai_inference_source(std::slice::from_ref(&paid), "glm-5.3-flash", 1000)
                .is_err()
        );
        let starter = pool(QuotaSource::ZcodeStarter, QuotaPoolStatus::Active, &[]);
        assert!(select_zai_inference_source(&[starter, paid], "glm-5.3-flash", 1000).is_err());
    }

    #[test]
    fn ambiguous_active_budget_and_dates_never_enable_paid_fallback() {
        let paid = pool(QuotaSource::CodingPlan, QuotaPoolStatus::Active, &[]);
        let starter = pool(
            QuotaSource::ZcodeStarter,
            QuotaPoolStatus::Active,
            &["glm-5.3-flash"],
        );
        let mut unknown = starter.clone();
        unknown.used = None;
        unknown.limit = None;
        unknown.remaining = None;
        assert!(
            select_zai_inference_source(&[unknown, paid.clone()], "glm-5.3-flash", 1000).is_err()
        );
        let mut invalid_date = starter;
        invalid_date.expires_at = Some("invalid".into());
        assert!(select_zai_inference_source(&[invalid_date, paid], "glm-5.3-flash", 1000).is_err());
    }

    #[test]
    fn autoclaw_specific_model_exhaustion_returns_validation_error_not_service_unavailable() {
        // Account 1576 scenario: AutoClaw promotional credits pool is Active with 12k points,
        // but GLM-5.3 has been exhausted (removed from model_ids). Zcode and Coding Plan are Absent/Unavailable.
        let mut autoclaw = pool(
            QuotaSource::AutoclawStarter,
            QuotaPoolStatus::Active,
            &["GLM-5.3-Flash", "GLM-5.2", "GLM-5-Turbo"],
        );
        autoclaw.remaining = Some(12365);
        let mut zcode = pool(QuotaSource::ZcodeStarter, QuotaPoolStatus::Absent, &[]);
        zcode.fetch_error =
            Some("ZCode OAuth credential is not configured for this account".into());
        let mut coding = pool(QuotaSource::CodingPlan, QuotaPoolStatus::Unavailable, &[]);
        coding.fetch_error =
            Some("Coding Plan credential is missing; subscription could not be verified".into());

        let pools = [autoclaw, zcode, coding];

        // GLM-5.3-Flash should still be authorized and route to AutoClaw
        assert_eq!(
            select_zai_inference_source(&pools, "GLM-5.3-Flash", 1000).unwrap(),
            QuotaSource::AutoclawStarter
        );

        // GLM-5.3 is exhausted on AutoClaw and neither ZCode nor Coding Plan can authorize it.
        // It MUST return Validation error so combo routing cleanly rotates to the next target,
        // NEVER ServiceUnavailable (503).
        let err = select_zai_inference_source(&pools, "GLM-5.3", 1000).unwrap_err();
        assert!(
            matches!(err, CoreError::Validation(ref msg) if msg.contains("no active AutoClaw, ZCode Starter, or Coding Plan quota authorizes model GLM-5.3")),
            "Expected Validation error for exhausted model, got: {err:?}"
        );
    }

    #[test]
    fn waf_and_generic_rate_limits_are_not_quota_exhaustion() {
        for (status, body) in [
            (
                405,
                r#"{"code":3012,"msg":"request has been blocked due to unusual activity."}"#,
            ),
            (429, r#"{"error":{"code":"rate_limit_exceeded"}}"#),
            (401, r#"{"error":{"code":"insufficient_quota"}}"#),
        ] {
            assert!(!is_zcode_entitlement_exhaustion(
                &CoreError::upstream_error(status, "zai", "glm", body, false)
            ));
        }
        assert!(is_zcode_entitlement_exhaustion(&CoreError::upstream_error(
            429,
            "zai",
            "glm",
            r#"{"error":{"code":"insufficient_quota"}}"#,
            false
        )));
    }
}
