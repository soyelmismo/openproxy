use super::*;

#[test]
fn test_headers_for_every_client_profile() {
    for profile in ClientProfile::ALL {
        let headers = headers_for_client_profile(*profile, Some("test-model"));
        assert!(
            !headers.is_empty(),
            "profile {profile:?} produced empty headers",
        );
    }
}
