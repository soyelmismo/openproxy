use super::*;

#[test]
fn test_as_u64_valid_and_negative() {
    assert_eq!(as_u64(0, "test_field").expect("valid 0"), 0);
    assert_eq!(as_u64(12345, "test_field").expect("valid positive"), 12345);

    let err = as_u64(-1, "test_field").unwrap_err();
    if let rusqlite::Error::FromSqlConversionFailure(_, _, err_box) = err {
        assert!(
            err_box
                .to_string()
                .contains("test_field unexpectedly negative: -1")
        );
    } else {
        panic!("expected FromSqlConversionFailure, got {err:?}");
    }
}

#[test]
fn test_key_kind_becomes_a_subquery_clause() {
    // "All" is expressed as None, never as a string that matches nothing.
    let all = UsageFilter::default();
    assert!(all.is_empty());

    let customers = UsageFilter {
        key_kind: Some(KeyKind::Customer),
        ..Default::default()
    };
    assert!(!customers.is_empty());
    let built = BuiltWhere::from_filter(&customers);
    assert!(
        built
            .sql
            .contains("api_key_id IN (SELECT id FROM api_keys WHERE kind = ?)"),
        "got: {}",
        built.sql
    );
    assert_eq!(built.params.len(), 1);

    // A key picked under one scope is an independent, additive filter.
    let both = UsageFilter {
        key_kind: Some(KeyKind::Personal),
        api_key_id: Some(ApiKeyId(7)),
        ..Default::default()
    };
    let built = BuiltWhere::from_filter(&both);
    assert!(built.sql.contains("api_key_id = ?"));
    assert!(built.sql.contains("api_key_id IN (SELECT id FROM api_keys"));
    assert_eq!(built.params.len(), 2);
}

#[test]
fn test_key_kind_parses_only_the_two_scopes() {
    assert_eq!("personal".parse::<KeyKind>().unwrap(), KeyKind::Personal);
    assert_eq!(" customer ".parse::<KeyKind>().unwrap(), KeyKind::Customer);
    assert!("all".parse::<KeyKind>().is_err());
    assert!("".parse::<KeyKind>().is_err());
}

#[test]
fn test_usage_filter_is_empty_and_built_where() {
    let empty_filter = UsageFilter::default();
    assert!(empty_filter.is_empty());

    let built_empty = BuiltWhere::from_filter(&empty_filter);
    assert_eq!(built_empty.sql, "");
    assert!(built_empty.params.is_empty());

    let filter = UsageFilter {
        from: Some("2025-01-01T00:00:00Z".to_string()),
        provider_id: Some(ProviderId::new("openai")),
        ..Default::default()
    };
    assert!(!filter.is_empty());

    let built = BuiltWhere::from_filter(&filter);
    assert!(built.sql.starts_with("WHERE "));
    assert!(built.sql.contains("created_at >= datetime(?)"));
    assert!(built.sql.contains("provider_id = ?"));
    assert_eq!(built.params.len(), 2);
}

fn range_filter() -> UsageFilter {
    UsageFilter {
        from: Some("2026-06-15T00:00:00Z".to_string()),
        to: Some("2026-06-16T00:00:00Z".to_string()),
        ..Default::default()
    }
}

#[test]
fn date_bounds_keep_column_bare_for_index_use() {
    // Rows store created_at as SQLite's 'YYYY-MM-DD HH:MM:SS' while the
    // handlers send RFC-3339 bounds, so the parameter side must stay
    // wrapped in datetime(). Wrapping the column instead defeats
    // idx_usage_created(_provider) and full-scans 700k+ rows per query.
    let range = range_filter();
    let w = BuiltWhere::from_filter(&range);
    assert!(w.sql.contains("created_at >= datetime(?)"));
    assert!(w.sql.contains("created_at < datetime(?)"));
    assert!(
        !w.sql.contains("datetime(created_at)"),
        "column must stay bare so SQLite can use the created_at index"
    );
    assert_eq!(w.params.len(), 2);
}

#[test]
fn from_only_and_to_only_bounds_each_emit_one_clause() {
    let from_filter = UsageFilter {
        from: Some("2026-06-15T00:00:00Z".to_string()),
        ..Default::default()
    };
    let from_only = BuiltWhere::from_filter(&from_filter);
    assert_eq!(from_only.sql, "WHERE usage.created_at >= datetime(?)");
    assert_eq!(from_only.params.len(), 1);

    let to_filter = UsageFilter {
        to: Some("2026-06-16T00:00:00Z".to_string()),
        ..Default::default()
    };
    let to_only = BuiltWhere::from_filter(&to_filter);
    assert_eq!(to_only.sql, "WHERE usage.created_at < datetime(?)");
    assert_eq!(to_only.params.len(), 1);
}
