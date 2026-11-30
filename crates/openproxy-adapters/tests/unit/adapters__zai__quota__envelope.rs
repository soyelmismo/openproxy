use super::*;
use serde_json::json;
#[test]
fn rejects_every_failed_or_malformed_envelope_signal() {
    for value in [
        json!({"code":500}),
        json!({"code":"invalid"}),
        json!({"success":"true"}),
        json!({"code":0,"success":false}),
        json!({"status":"error"}),
        json!({"status":401}),
        json!({"error":{"message":"do not echo me"}}),
        json!([]),
    ] {
        assert!(!envelope_is_success(&value));
    }
    for value in [
        json!({"code":"0","data":[]}),
        json!({"code":200,"success":true}),
        json!({"status":"success"}),
        json!({"data":{}}),
    ] {
        assert!(envelope_is_success(&value));
    }
}
#[test]
fn validates_numeric_scalars_and_epoch_units() {
    assert_eq!(as_i64(Some(&json!("25718"))), Some(25718));
    assert_eq!(as_i64(Some(&json!(1.5))), None);
    assert_eq!(as_i64(Some(&json!(u64::MAX))), None);
    assert_eq!(normalize_epoch(1791766800000), Some(1791766800));
    assert_eq!(normalize_epoch(0), None);
}
