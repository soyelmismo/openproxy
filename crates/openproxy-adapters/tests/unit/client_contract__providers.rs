use super::*;

#[test]
fn correspondence_fail_closed_on_unverified() {
    let unverified = PackageCommitCorrespondence::Unverified {
        reason: "sin gitHead".to_string(),
    };
    assert!(!unverified.is_verified());
}

#[test]
fn correspondence_verified_requires_both_fields() {
    let verified = PackageCommitCorrespondence::Verified {
        tag: "v2.0.28".to_string(),
        commit: "026b106bc5d4".to_string(),
    };
    assert!(verified.is_verified());
}
