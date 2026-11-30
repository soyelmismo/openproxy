use super::*;

#[test]
fn empty_allowed_models_or_providers_fails_closed_with_false_predicate() {
    let f_models = UsageFilter {
        scope_public: Some(PublicScope {
            excluded_public: vec![],
            allowed_providers: None,
            allowed_models: Some(vec![]),
        }),
        ..UsageFilter::default()
    };
    let where_models = BuiltWhere::from_filter(&f_models);
    assert!(
        where_models.sql.contains("1 = 0") || where_models.sql.contains("1=0"),
        "empty allowed_models must fail closed, got SQL: {}",
        where_models.sql
    );

    let f_providers = UsageFilter {
        scope_public: Some(PublicScope {
            excluded_public: vec![],
            allowed_providers: Some(vec![]),
            allowed_models: None,
        }),
        ..UsageFilter::default()
    };
    let where_providers = BuiltWhere::from_filter(&f_providers);
    assert!(
        where_providers.sql.contains("1 = 0") || where_providers.sql.contains("1=0"),
        "empty allowed_providers must fail closed, got SQL: {}",
        where_providers.sql
    );
}

#[test]
fn scope_public_ignores_internal_account_id_and_provider_id_filters() {
    let f = UsageFilter {
        provider_id: Some(ProviderId::new("openai")),
        account_id: Some(AccountId(42)),
        scope_public: Some(PublicScope {
            excluded_public: vec![],
            allowed_providers: None,
            allowed_models: None,
        }),
        ..UsageFilter::default()
    };
    let built = BuiltWhere::from_filter(&f);
    assert!(
        !built.sql.contains("account_id"),
        "scope_public must not allow filtering by internal account_id, got SQL: {}",
        built.sql
    );
    assert!(
        !built.sql.contains("provider_id = ?"),
        "scope_public must not allow filtering by internal provider_id, got SQL: {}",
        built.sql
    );
    assert!(
        built.params.is_empty(),
        "internal filters must not bind params under scope_public"
    );
}
