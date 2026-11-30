use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct DemoPayload {
    user_agent: String,
    headers: Vec<String>,
}

fn source(url: &str, revision: &str, hash: &str) -> SourceRef {
    SourceRef::pinned(url, revision, hash, EvidenceKind::PackageManifest)
}

fn candidate(version: &str, user_agent: &str) -> Candidate<DemoPayload> {
    Candidate::without_catalog(
        ContractId::Codex,
        ClientIdentity::versioned(version, IDENTITY_ORIGIN_OFFICIAL),
        "codex-rules",
        7,
        vec![
            source("https://b.example/x.json", "rev-b", &"b".repeat(64)),
            source("https://a.example/y.json", "rev-a", &"a".repeat(64)),
        ],
        DemoPayload {
            user_agent: user_agent.to_string(),
            headers: vec!["origin".to_string()],
        },
    )
}

#[test]
fn contract_id_tags_are_stable() {
    assert_eq!(ContractId::Codex.as_str(), "codex");
    assert_eq!(ContractId::OpenCodeGo.as_str(), "opencode-go");
    assert_eq!(ContractId::ClaudeCode.as_str(), "claude-code");
    assert!(ContractId::ALL.contains(&ContractId::ClaudeCode));
    assert_eq!(ContractId::ALL.len(), 5);
}

#[test]
fn hex_digest_is_lowercase_sha256() {
    let digest = hex_digest(b"");
    assert_eq!(digest.len(), 64);
    assert_eq!(
        digest,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert!(is_sha256_hex(&digest));
}

#[test]
fn generation_is_independent_of_source_order() {
    let mut reordered = candidate("1.2.3", "codex-cli/1.2.3");
    reordered.sources.reverse();
    let first = Snapshot::from_candidate(candidate("1.2.3", "codex-cli/1.2.3")).unwrap();
    let second = Snapshot::from_candidate(reordered).unwrap();
    assert_eq!(first.generation, second.generation);
    assert_eq!(first.sources[0].url, "https://a.example/y.json");
}

#[test]
fn generation_changes_with_payload_and_with_metadata() {
    let base = Snapshot::from_candidate(candidate("1.2.3", "codex-cli/1.2.3")).unwrap();
    let other_payload = Snapshot::from_candidate(candidate("1.2.3", "codex-cli/9.9.9")).unwrap();
    let other_version = Snapshot::from_candidate(candidate("1.2.4", "codex-cli/1.2.3")).unwrap();
    assert_ne!(base.generation, other_payload.generation);
    assert_ne!(base.generation, other_version.generation);
}

#[test]
fn snapshot_roundtrip_keeps_envelope() {
    let snapshot = Snapshot::from_candidate(candidate("2.0.1", "codex-cli/2.0.1")).unwrap();
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let loaded: Snapshot<DemoPayload> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(loaded.schema_version, SCHEMA_VERSION);
    assert_eq!(loaded.generation, snapshot.generation);
    assert_eq!(loaded.payload, snapshot.payload);
    assert_eq!(loaded.as_candidate().sources.len(), 2);
    assert_eq!(
        loaded.payload_digest().unwrap(),
        snapshot.payload_digest().unwrap()
    );
}

#[test]
fn optional_catalog_ref_survives_roundtrip() {
    let mut typed = candidate("2.0.1", "codex-cli/2.0.1");
    typed.catalog_ref = Some(CatalogRef {
        digest: "c".repeat(64),
        format: "json".to_string(),
    });
    let snapshot = Snapshot::from_candidate(typed).unwrap();
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let loaded: Snapshot<DemoPayload> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(loaded.catalog_ref, snapshot.catalog_ref);

    let plain = Snapshot::from_candidate(candidate("2.0.1", "codex-cli/2.0.1")).unwrap();
    let encoded = serde_json::to_string(&plain).unwrap();
    assert!(!encoded.contains("catalog_ref"));
}

#[test]
fn catalog_bytes_stay_out_of_the_serialized_envelope() {
    let bytes = br#"{"models":["gpt-5"]}"#.to_vec();
    let typed = candidate("2.0.1", "codex-cli/2.0.1").with_catalog(bytes.clone(), "JSON");
    assert_eq!(
        typed.catalog_ref.as_ref().expect("reference").format,
        "json"
    );
    assert_eq!(typed.catalog_body(), Some(bytes.as_slice()));
    assert!(typed.catalog_backed());

    let snapshot = Snapshot::from_candidate(typed).unwrap();
    assert_eq!(snapshot.catalog_body(), Some(bytes.as_slice()));
    let encoded = serde_json::to_string(&snapshot).unwrap();
    assert!(
        !encoded.contains("models"),
        "catalog bytes must not serialize"
    );
    assert!(!encoded.contains("catalog_bytes"));

    let loaded: Snapshot<DemoPayload> = serde_json::from_str(&encoded).unwrap();
    assert_eq!(loaded.catalog_ref, snapshot.catalog_ref);
    assert_eq!(loaded.generation, snapshot.generation);
    assert!(
        loaded.catalog.is_none(),
        "catalog bytes are runtime-only and must not round-trip through the envelope"
    );

    let plain = Snapshot::from_candidate(candidate("2.0.1", "codex-cli/2.0.1")).unwrap();
    assert_ne!(
        plain.generation, snapshot.generation,
        "a declared catalog reference must change the generation"
    );
}
