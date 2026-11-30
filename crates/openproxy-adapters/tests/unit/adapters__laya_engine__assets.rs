use super::*;
use crate::adapters::native_engine_common::TemporaryFile as Temporary;

#[tokio::test]
async fn verification_rejects_corrupt_artifact() {
    let temporary =
        Temporary(std::env::temp_dir().join(format!("laya-hash-{}", uuid::Uuid::new_v4())));
    tokio::fs::write(&temporary.0, b"bad").await.unwrap();
    let artifact = Artifact {
        name: "test",
        size: 3,
        hash: "incorrect",
    };
    assert!(verify(&temporary.0, &artifact).await.is_err());
}

#[cfg(feature = "upstream-hyper")]
#[tokio::test]
#[ignore = "requires access to the pinned Hugging Face artifact"]
async fn download_verifies_and_publishes_pinned_config() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temporary =
        Temporary(std::env::temp_dir().join(format!("laya-download-{}", uuid::Uuid::new_v4())));
    download(&temporary.0, &ARTIFACTS[2]).await.unwrap();
    verify(&temporary.0, &ARTIFACTS[2]).await.unwrap();
}

#[cfg(feature = "upstream-hyper")]
#[tokio::test]
#[ignore = "downloads the 325 MB pinned model from Hugging Face"]
async fn model_download_streams_redirected_artifact() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temporary = Temporary(
        std::env::temp_dir().join(format!("laya-model-download-{}", uuid::Uuid::new_v4())),
    );
    download(&temporary.0, &ARTIFACTS[0]).await.unwrap();
    verify(&temporary.0, &ARTIFACTS[0]).await.unwrap();
}
