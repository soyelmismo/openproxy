use super::*;
use openproxy_adapters::client_contract::{
    ClientIdentity, ContractId, ContractLimits, ContractValidator, Snapshot, StoreConfig,
};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq, Debug)]
struct DummyProfile {
    tag: String,
}

struct DummyValidator;
impl ContractValidator<DummyProfile> for DummyValidator {
    fn rule_set_id(&self) -> &'static str {
        "dummy"
    }
    fn extractor_version(&self) -> u32 {
        1
    }
    fn validate(
        &self,
        _candidate: &Candidate<DummyProfile>,
        _previous: Option<&Snapshot<DummyProfile>>,
        _limits: &ContractLimits,
    ) -> Result<(), ContractError> {
        Ok(())
    }
}

struct MockDriver {
    candidate: Option<Candidate<DummyProfile>>,
    hang: AtomicBool,
}

impl RefreshableDriver<DummyProfile> for MockDriver {
    async fn refresh(&self) -> Result<Option<Candidate<DummyProfile>>, ContractError> {
        if self.hang.load(Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
        Ok(self.candidate.clone())
    }
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("runner-{tag}-{}-{stamp}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn test_store(name: &str) -> (Arc<ContractStore<DummyProfile>>, std::path::PathBuf) {
    let dir = temp_dir(name);
    let store = Arc::new(ContractStore::new(
        ContractId::Codex,
        StoreConfig::new(&dir).with_limits(ContractLimits::tight()),
        None,
        Arc::new(DummyValidator),
    ));
    (store, dir)
}

fn sample_candidate() -> Candidate<DummyProfile> {
    Candidate::without_catalog(
        ContractId::Codex,
        ClientIdentity::unversioned("official"),
        "dummy",
        1,
        vec![openproxy_adapters::client_contract::SourceRef::pinned(
            "https://example.test/source",
            "1.0.0",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            openproxy_adapters::client_contract::EvidenceKind::ReleaseMetadata,
        )],
        DummyProfile {
            tag: "v1".to_string(),
        },
    )
}

#[tokio::test]
async fn runner_unchanged_when_driver_returns_none() {
    let (store, dir) = test_store("none");
    let driver = Arc::new(MockDriver {
        candidate: None,
        hang: AtomicBool::new(false),
    });
    let job = DriverContractJob::new("test_job", driver, store);
    let cancel = CancellationToken::new();
    let outcome = job.refresh_round(&cancel).await.expect("refresh_round");
    assert_eq!(outcome, RoundOutcome::Unchanged);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn runner_activated_when_driver_returns_candidate() {
    let (store, dir) = test_store("some");
    let driver = Arc::new(MockDriver {
        candidate: Some(sample_candidate()),
        hang: AtomicBool::new(false),
    });
    let job = DriverContractJob::new("test_job", driver, store);
    let cancel = CancellationToken::new();
    let outcome = job.refresh_round(&cancel).await.expect("refresh_round");
    assert!(matches!(outcome, RoundOutcome::Activated { .. }));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn runner_cancelled_discards_before_publish() {
    let (store, dir) = test_store("cancelled");
    let driver = Arc::new(MockDriver {
        candidate: Some(sample_candidate()),
        hang: AtomicBool::new(true),
    });
    let job = DriverContractJob::new("test_job", driver, store);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcome = job.refresh_round(&cancel).await.expect("refresh_round");
    assert_eq!(outcome, RoundOutcome::Cancelled);
    let _ = std::fs::remove_dir_all(dir);
}
