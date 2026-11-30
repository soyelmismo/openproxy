//! Shared infrastructure for sandboxed native ONNX engines (`embed_engine` and `laya_engine`):
//! - Pinned SHA-256 artifact verification, atomic `.part` download, and HTTPS redirect streaming
//! - Candidate model/tokenizer/config path resolution across user, local, and container roots
//! - Length-prefixed bounded JSON IPC framing and child worker process client
//! - On-demand gateway supervisor with idle timeout and native memory release

use crate::adapters::CoreError;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) struct Artifact {
    pub name: &'static str,
    pub size: u64,
    pub hash: &'static str,
}

#[cfg(any(feature = "upstream-hyper", test))]
pub(crate) struct TemporaryFile(pub PathBuf);

#[cfg(any(feature = "upstream-hyper", test))]
impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn artifact_error(prefix: &str, e: impl std::fmt::Display) -> CoreError {
    CoreError::Internal(format!("{prefix}: {e}"))
}

pub(crate) async fn verify_artifact(
    path: &Path,
    artifact: &Artifact,
    err_prefix: &str,
) -> Result<(), CoreError> {
    let err = |e: &dyn std::fmt::Display| artifact_error(err_prefix, e);
    let mut file = tokio::fs::File::open(path).await.map_err(|e| err(&e))?;
    if file.metadata().await.map_err(|e| err(&e))?.len() != artifact.size {
        return Err(artifact_error(
            err_prefix,
            format!("{} has an unexpected size", path.display()),
        ));
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let len = file.read(&mut buffer).await.map_err(|e| err(&e))?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
    }
    verify_digest(hash, artifact, err_prefix)
}

pub(crate) fn verify_digest(
    hash: Sha256,
    artifact: &Artifact,
    err_prefix: &str,
) -> Result<(), CoreError> {
    let actual: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if actual != artifact.hash {
        return Err(artifact_error(
            err_prefix,
            format!("SHA-256 mismatch for {}; refusing to load", artifact.name),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct ArtifactDownloadConfig<'a> {
    pub auto_download_env: &'a str,
    pub disabled_msg: &'a str,
    pub engine_label: &'a str,
    pub revision: &'a str,
    pub err_prefix: &'a str,
}

#[cfg(feature = "upstream-hyper")]
pub(crate) async fn download_artifact(
    path: &Path,
    artifact: &Artifact,
    remote_url: String,
    cfg: &ArtifactDownloadConfig<'_>,
) -> Result<(), CoreError> {
    let err_prefix = cfg.err_prefix;
    if std::env::var(cfg.auto_download_env).is_ok_and(|v| v == "0" || v == "false") {
        return Err(artifact_error(err_prefix, cfg.disabled_msg));
    }
    let parent = path
        .parent()
        .ok_or_else(|| artifact_error(err_prefix, "missing cache directory"))?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| artifact_error(err_prefix, e))?;
    let temporary =
        TemporaryFile(parent.join(format!(".{}.{}.part", artifact.name, uuid::Uuid::new_v4())));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&temporary.0)
        .await
        .map_err(|e| artifact_error(err_prefix, e))?;
    tracing::info!(
        artifact = artifact.name,
        revision = cfg.revision,
        "Downloading {} on demand",
        cfg.engine_label
    );
    tokio::time::timeout(Duration::from_secs(600), async {
        let mut response = fetch_artifact_stream(remote_url, err_prefix).await?;
        let mut hash = Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = response
            .body
            .next_chunk()
            .await
            .map_err(|e| artifact_error(err_prefix, e))?
        {
            size = size
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| artifact_error(err_prefix, "size overflow"))?;
            if size > artifact.size {
                return Err(artifact_error(err_prefix, "download exceeds pinned size"));
            }
            hash.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|e| artifact_error(err_prefix, e))?;
        }
        if size != artifact.size {
            return Err(artifact_error(err_prefix, "incomplete artifact download"));
        }
        verify_digest(hash, artifact, err_prefix)?;
        file.sync_all()
            .await
            .map_err(|e| artifact_error(err_prefix, e))?;
        drop(file);
        tokio::fs::hard_link(&temporary.0, path)
            .await
            .map_err(|e| artifact_error(err_prefix, e))?;
        Ok(())
    })
    .await
    .map_err(|_| artifact_error(err_prefix, "download timed out"))?
}

#[cfg(not(feature = "upstream-hyper"))]
pub(crate) async fn download_artifact(
    _path: &Path,
    _artifact: &Artifact,
    _remote_url: String,
    cfg: &ArtifactDownloadConfig<'_>,
) -> Result<(), CoreError> {
    let _ = (
        cfg.auto_download_env,
        cfg.disabled_msg,
        cfg.engine_label,
        cfg.revision,
    );
    Err(artifact_error(
        cfg.err_prefix,
        "automatic downloads require upstream-hyper",
    ))
}

#[cfg(feature = "upstream-hyper")]
async fn fetch_artifact_stream(
    mut url: String,
    err_prefix: &str,
) -> Result<crate::upstream::UpstreamResponse, CoreError> {
    use crate::upstream::{
        CancellationToken, ResolvedTimeouts, TimeoutProfile, UpstreamClient, UpstreamRequest,
    };
    let client = UpstreamClient::new();
    for _ in 0..6 {
        let uri: http::Uri = url.parse().map_err(|e| artifact_error(err_prefix, e))?;
        if uri.scheme_str() != Some("https") {
            return Err(artifact_error(err_prefix, "insecure artifact redirect"));
        }
        let mut req = UpstreamRequest::get(&url);
        req.is_streaming = true;
        let response = client
            .call(
                req,
                TimeoutProfile::Custom(ResolvedTimeouts {
                    headers_ms: 30000,
                    body_chunk_ms: 60000,
                    total_ms: 600000,
                    ..ResolvedTimeouts::SYSTEM_DEFAULTS
                }),
                CancellationToken::new(),
            )
            .await
            .map_err(|e| artifact_error(err_prefix, e))?;
        if response.status.is_success() {
            return Ok(response);
        }
        if !response.status.is_redirection() {
            return Err(artifact_error(
                err_prefix,
                format!("download HTTP {}", response.status),
            ));
        }
        let location = response
            .headers
            .get(http::header::LOCATION)
            .ok_or_else(|| artifact_error(err_prefix, "redirect without location"))?
            .to_str()
            .map_err(|e| artifact_error(err_prefix, e))?;
        url = if location.starts_with('/') {
            format!(
                "https://{}{location}",
                uri.authority()
                    .ok_or_else(|| artifact_error(err_prefix, "missing host"))?
            )
        } else {
            location.to_owned()
        };
    }
    Err(artifact_error(err_prefix, "too many artifact redirects"))
}

pub(crate) fn resolve_engine_candidate_path(
    model_subdir: &str,
    explicit: Option<&str>,
    env_var: &str,
    filename: &str,
    subpaths: &[&str],
    default_in_dot_openproxy: bool,
) -> String {
    if let Some(p) = explicit.filter(|s| !s.is_empty()) {
        return p.to_string();
    }
    if let Some(p) = std::env::var(env_var).ok().filter(|s| !s.is_empty()) {
        return p;
    }
    let mut candidates = Vec::new();
    for base in [
        std::env::var("HOME")
            .map(|h| format!("{h}/.openproxy/models/{model_subdir}"))
            .unwrap_or_default(),
        format!("./models/{model_subdir}"),
        format!("/var/lib/openproxy/models/{model_subdir}"),
    ] {
        if base.is_empty() {
            continue;
        }
        candidates.push(format!("{base}/{filename}"));
        for sub in subpaths {
            candidates.push(format!("{base}/{sub}"));
        }
    }
    for cand in &candidates {
        if Path::new(cand).exists() {
            return cand.clone();
        }
    }
    if default_in_dot_openproxy {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/.openproxy/models/{model_subdir}/{filename}");
        }
        return format!("./models/{model_subdir}/{filename}");
    }
    format!(
        "{}/models/{model_subdir}/{filename}",
        std::env::var("HOME").unwrap_or_else(|_| ".".into())
    )
}

mod ipc;
mod supervisor;

#[cfg(test)]
pub(crate) use ipc::define_ipc_frame_tests;
pub(crate) use ipc::{IpcWorkerClient, encode_ipc_frame, ipc_internal, run_ipc_worker_loop};
#[cfg(test)]
pub(crate) use ipc::{read_ipc_frame, write_ipc_frame};
#[cfg(test)]
pub(crate) use supervisor::SupervisorJob;
#[cfg(test)]
pub(crate) use supervisor::define_supervisor_tests;
pub(crate) use supervisor::{EngineSupervisor, ResidentWorker, define_engine_lifecycle};
