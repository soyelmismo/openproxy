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
            fetch_error: Some("ZCode OAuth credential is not configured for this account".into()),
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
        select_zai_inference_source(std::slice::from_ref(&paid), "glm-5.3-flash", 1000).is_err()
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
    assert!(select_zai_inference_source(&[unknown, paid.clone()], "glm-5.3-flash", 1000).is_err());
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
    zcode.fetch_error = Some("ZCode OAuth credential is not configured for this account".into());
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
