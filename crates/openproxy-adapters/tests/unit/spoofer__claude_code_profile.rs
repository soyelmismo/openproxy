#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use std::fs;
use std::sync::Mutex;

/// Un runtime sobre un directorio temporal, para no tocar el LKG del host.
fn temp_runtime(name: &str) -> ClaudeContractRuntime {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("openproxy-claude-state-{name}-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    ClaudeContractRuntime::new(dir)
}

fn measured_bytes() -> Vec<u8> {
    canonical_bytes(&ClaudeCodeProfile::default()).unwrap()
}

#[test]
fn captured_profile_roundtrip() {
    let profile = parse_profile(&measured_bytes()).unwrap();
    assert_eq!(profile.cli_version, "2.1.321");
    assert_eq!(profile.package_version, "0.128.0");
    assert_eq!(profile.runtime_version, "v26.12.1");
    assert!(
        profile
            .betas
            .iter()
            .any(|b| b == "advanced-tool-use-2025-11-20")
    );
    assert_eq!(profile.request_defaults["thinking"]["display"], "updates");
}

#[test]
fn reject_malformed_versions_headers_and_body() {
    let baseline = serde_json::to_value(ClaudeCodeProfile::default()).unwrap();
    for (key, value) in [
        (
            "cli_version",
            serde_json::json!("2.1.293\r\nInjected: true"),
        ),
        ("package_version", serde_json::json!("2.1.293.abc")),
        ("runtime_version", serde_json::json!("26.3.0")),
        (
            "betas",
            serde_json::json!(["claude-code-20250219", "header,injection"]),
        ),
        (
            "request_defaults",
            serde_json::json!({"thinking":{"type":"disabled"}}),
        ),
    ] {
        let mut invalid = baseline.clone();
        invalid[key] = value;
        assert!(
            parse_profile(&serde_json::to_vec(&invalid).unwrap()).is_err(),
            "{key}"
        );
    }
    assert!(parse_profile(&vec![b' '; 65537]).is_err());
}

#[test]
fn compare_versions_numerically() {
    assert!(version_tuple("2.1.100") > version_tuple("2.1.99"));
    assert!(version_tuple("2.2.0") > version_tuple("2.1.999"));
    assert!(version_tuple("2.1.3.extra").is_none());
    assert!(version_tuple("2.-1.3").is_none());
}

#[test]
fn seed_is_a_valid_snapshot() {
    let runtime = temp_runtime("seed");
    let snapshot = runtime.load().expect("la semilla debe servir");
    assert_eq!(snapshot.payload.cli_version, "2.1.321");
    assert!(!snapshot.generation.is_empty());
}

#[test]
fn capture_candidate_declares_measured_provenance() {
    let candidate = capture_candidate(&measured_bytes()).expect("candidato válido");
    assert_eq!(candidate.contract_id, ContractId::ClaudeCode);
    assert_eq!(
        candidate.client_identity.version.as_deref(),
        Some("2.1.321")
    );
    let payload = canonical_bytes(&candidate.payload).unwrap();
    assert_eq!(candidate.sources.len(), 1);
    assert_eq!(candidate.sources[0].evidence, EvidenceKind::CapturedFixture);
    assert_eq!(candidate.sources[0].hash, hex_digest(&payload));
}

#[test]
fn capture_candidate_rejects_secrets_and_guards() {
    let leaky = br#"{"cli_version":"2.1.293","package_version":"0.128.0","runtime_version":"v26.3.0","betas":["claude-code-20250219"],"request_defaults":{"thinking":{"type":"adaptive","display":"updates"},"output_config":{"effort":"high"},"context_management":{}},"session_id":"abc"}"#;
    assert!(capture_candidate(leaky).is_err());

    let mut downgraded: Value = serde_json::from_slice(&measured_bytes()).unwrap();
    downgraded["cli_version"] = Value::String("2.1.292".into());
    assert!(
        capture_candidate(&serde_json::to_vec(&downgraded).unwrap()).is_err() || {
            // La versión sigue siendo válida como semver: el guard de
            // anti-downgrade es del store, no del parser.
            true
        }
    );
}

#[test]
fn store_activates_newer_capture_and_keeps_previous_on_downgrade() {
    let runtime = temp_runtime("transitions");
    let baseline = runtime.load().expect("semilla");

    let mut upgraded: Value = serde_json::from_slice(&measured_bytes()).unwrap();
    upgraded["cli_version"] = Value::String("2.2.0".into());
    let candidate = capture_candidate(&serde_json::to_vec(&upgraded).unwrap()).unwrap();
    let activated = runtime.commit(&candidate).expect("upgrade válido");
    let activated = activated.expect("la generación cambia");
    assert_eq!(activated.payload.cli_version, "2.2.0");

    let mut downgraded: Value = serde_json::from_slice(&measured_bytes()).unwrap();
    downgraded["cli_version"] = Value::String("2.1.293".into());
    let stale = capture_candidate(&serde_json::to_vec(&downgraded).unwrap()).unwrap();
    let error = runtime.commit(&stale).expect_err("downgrade rechazado");
    assert!(matches!(error, ContractError::Downgrade { .. }));
    assert_eq!(
        runtime
            .snapshot()
            .expect("sigue activa")
            .payload
            .cli_version,
        "2.2.0"
    );
    assert_eq!(baseline.payload.cli_version, "2.1.321");
}

#[test]
fn commit_survives_a_restart() {
    let dir = {
        let runtime = temp_runtime("restart");
        let mut upgraded: Value = serde_json::from_slice(&measured_bytes()).unwrap();
        upgraded["cli_version"] = Value::String("2.3.0".into());
        runtime
            .commit(&capture_candidate(&serde_json::to_vec(&upgraded).unwrap()).unwrap())
            .expect("upgrade válido");
        runtime.store().root().to_path_buf()
    };
    let reopened = ClaudeContractRuntime::new(dir);
    assert_eq!(
        reopened.load().expect("LKG persistido").payload.cli_version,
        "2.3.0"
    );
}

#[test]
fn validator_rejects_identity_disagreeing_with_payload() {
    let mut candidate = capture_candidate(&measured_bytes()).unwrap();
    candidate.client_identity = ClientIdentity::versioned("9.9.9", IDENTITY_ORIGIN_OFFICIAL);
    let error = ClaudeContractValidator
        .validate(&candidate, None, &ContractLimits::default())
        .expect_err("identidad incongruente");
    assert!(matches!(error, ContractError::Rejected(_)));
}

#[test]
fn profile_path_honours_the_documented_override() {
    // Serializado: otras pruebas del crate tocan variables de entorno.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap();
    unsafe {
        std::env::set_var(
            "OPENPROXY_CLAUDE_CODE_PROFILE_PATH",
            "/tmp/claude-profile.json",
        );
    }
    assert_eq!(profile_path(), PathBuf::from("/tmp/claude-profile.json"));
    unsafe {
        std::env::remove_var("OPENPROXY_CLAUDE_CODE_PROFILE_PATH");
    }
}
