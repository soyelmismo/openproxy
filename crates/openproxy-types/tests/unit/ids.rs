use super::*;

#[test]
fn request_id_is_unique() {
    let a = RequestId::new();
    let b = RequestId::new();
    assert_ne!(a, b);
}

#[test]
fn provider_id_display() {
    let p = ProviderId::new("openrouter");
    assert_eq!(format!("{p}"), "openrouter");
}

#[test]
fn model_id_serde_preserves_string() {
    let m = ModelId::new("anthropic/claude-sonnet-4");
    let s = serde_json::to_string(&m).unwrap();
    assert_eq!(s, "\"anthropic/claude-sonnet-4\"");
}

#[test]
fn string_id_conversions_and_deref() {
    let p_from_str: ProviderId = "openai".into();
    let p_from_string: ProviderId = String::from("openai").into();
    assert_eq!(p_from_str, p_from_string);
    assert_eq!(&*p_from_str, "openai");
    assert_eq!(p_from_str.len(), 6);
    let s: String = p_from_str.into();
    assert_eq!(s, "openai");
}

#[test]
fn numeric_id_conversions() {
    let acc: AccountId = 42.into();
    let val: i64 = acc.into();
    assert_eq!(val, 42);
}

#[test]
fn string_id_borrow_and_hashmap() {
    use std::borrow::Borrow;
    use std::collections::HashMap;

    let mut map = HashMap::new();
    let pid = ProviderId::new("openrouter");
    map.insert(pid.clone(), 123);

    assert_eq!(map.get("openrouter"), Some(&123));
    let borrowed: &str = pid.borrow();
    assert_eq!(borrowed, "openrouter");
}

#[test]
fn test_u64_to_v4_uuid_rfc4122_compliance() {
    let test_cases = [0u64, 1, 42, u64::MAX, 0x1234_5678_9abc_def0];
    for val in test_cases {
        let u = u64_to_v4_uuid(val);
        assert_eq!(u.get_version(), Some(uuid::Version::Random));
        assert_eq!(u.get_variant(), uuid::Variant::RFC4122);
        let s = u.to_string();
        assert_eq!(s.len(), 36);
        assert_eq!(&s[14..15], "4");
        let c8 = s.chars().nth(19).unwrap();
        assert!(c8 == '8' || c8 == '9' || c8 == 'a' || c8 == 'b');
    }
}

#[test]
fn test_format_as_v4_uuid_stability_and_validity() {
    // String that is already a valid UUID v4
    let valid_v4 = "9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d";
    assert_eq!(format_as_v4_uuid(valid_v4), valid_v4);

    // Arbitrary non-UUID string
    let s = "sess-openproxy-abc-123";
    let formatted = format_as_v4_uuid(s);
    let u = Uuid::parse_str(&formatted).expect("valid uuid");
    assert_eq!(u.get_version(), Some(uuid::Version::Random));
    assert_eq!(u.get_variant(), uuid::Variant::RFC4122);

    // Idempotence: formatting the formatted UUID returns the same
    assert_eq!(format_as_v4_uuid(&formatted), formatted);
}

#[test]
fn test_format_as_v4_uuid_quoted_and_determinism() {
    let quoted_v4 = "\"9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d\"";
    assert_eq!(
        format_as_v4_uuid(quoted_v4),
        "9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d"
    );

    let input = "same-input-string";
    let u1 = format_as_v4_uuid(input);
    let u2 = format_as_v4_uuid(input);
    assert_eq!(u1, u2);

    let u64_val = 123456789u64;
    assert_eq!(u64_to_v4_uuid(u64_val), u64_to_v4_uuid(u64_val));
}
