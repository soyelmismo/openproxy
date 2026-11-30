use super::*;
use crate::adapters::native_engine_common::TemporaryFile as Temporary;

#[tokio::test]
async fn verification_rejects_corrupt_artifact() {
    let temporary =
        Temporary(std::env::temp_dir().join(format!("embed-hash-{}", uuid::Uuid::new_v4())));
    tokio::fs::write(&temporary.0, b"bad").await.unwrap();
    let artifact = Artifact {
        name: "test",
        size: 3,
        hash: "incorrect",
    };
    assert!(verify(&temporary.0, &artifact).await.is_err());
}

#[test]
fn pinned_hashes_are_lowercase_hex_64() {
    for artifact in &ARTIFACTS {
        assert_eq!(artifact.hash.len(), 64, "{}", artifact.name);
        assert!(
            artifact
                .hash
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "{}",
            artifact.name
        );
        assert!(artifact.size > 0, "{}", artifact.name);
    }
}

#[test]
fn total_matches_the_q4f16_set() {
    let sum: u64 = ARTIFACTS.iter().map(|a| a.size).sum();
    assert_eq!(sum, 457_894_639);
}
