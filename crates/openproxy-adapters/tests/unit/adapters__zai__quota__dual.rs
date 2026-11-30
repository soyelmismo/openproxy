use super::*;
#[test]
fn untrusted_failure_never_leaks_upstream_or_becomes_zero() {
    let result = source_result(
        Err(CoreError::Parse(
            "upstream echoed private credential".into(),
        )),
        QuotaSource::ZcodeStarter,
        1000,
    );
    assert_eq!(result[0].status, QuotaPoolStatus::Unavailable);
    assert_eq!(result[0].remaining, None);
    assert!(
        !result[0]
            .fetch_error
            .as_deref()
            .unwrap()
            .contains("private credential")
    );
}
