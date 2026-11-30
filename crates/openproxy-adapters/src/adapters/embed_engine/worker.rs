//! Length-prefixed, bounded JSON IPC over private anonymous pipes.
//!
//! The worker process runs the same binary with `--embed-worker`: it receives
//! a settings frame, loads the engine inside the sandbox, and answers one
//! embedding request per frame.

use super::{CoreError, EmbedRequest, Settings, load_engine};
use crate::adapters::native_engine_common::{IpcWorkerClient, run_ipc_worker_loop};
#[cfg(test)]
use crate::adapters::native_engine_common::{read_ipc_frame, write_ipc_frame};
#[cfg(test)]
use std::io::{Read, Write};
use std::time::Duration;

const FRAME_LIMIT: usize = 64 * 1024 * 1024;
const IPC_LABEL: &str = "embed";
const INVALID_FRAME_MSG: &str = "Invalid embed IPC frame size";
pub const WORKER_ARGUMENT: &str = "--embed-worker";

pub(super) fn validate_request(req: &EmbedRequest) -> Result<(), CoreError> {
    if req.inputs.is_empty() || req.inputs.len() > 64 {
        return Err(CoreError::Validation(
            "embed accepts 1..=64 inputs per request".into(),
        ));
    }
    let mut estimated_bytes: usize = 128;
    for input in &req.inputs {
        match input {
            super::EmbedInput::Text { text } => {
                if text.len() > 256 * 1024 {
                    return Err(CoreError::Validation("embed text exceeds 256 KiB".into()));
                }
                estimated_bytes = estimated_bytes.saturating_add(text.len().saturating_add(64));
            }
            super::EmbedInput::Image { width, height, rgb } => {
                super::preprocess::validate_image_buffer(*width, *height, rgb.len())?;
                estimated_bytes =
                    estimated_bytes.saturating_add(rgb.len().saturating_mul(4).saturating_add(128));
            }
            super::EmbedInput::Audio { samples } => {
                if samples.len() > super::preprocess::AUDIO_MAX_SAMPLES {
                    return Err(CoreError::Validation(format!(
                        "audio exceeds the {} sample limit",
                        super::preprocess::AUDIO_MAX_SAMPLES
                    )));
                }
                estimated_bytes = estimated_bytes
                    .saturating_add(samples.len().saturating_mul(16).saturating_add(128));
            }
        }
        if estimated_bytes > FRAME_LIMIT {
            return Err(CoreError::Validation(INVALID_FRAME_MSG.into()));
        }
    }
    Ok(())
}

#[cfg(test)]
fn read_frame(reader: &mut impl Read) -> Result<Vec<u8>, CoreError> {
    read_ipc_frame(reader, FRAME_LIMIT, IPC_LABEL, INVALID_FRAME_MSG)
}

#[cfg(test)]
fn write_frame(writer: &mut impl Write, value: &impl serde::Serialize) -> Result<(), CoreError> {
    write_ipc_frame(writer, value, FRAME_LIMIT, IPC_LABEL, INVALID_FRAME_MSG)
}

/// Must run before config, database, credentials, telemetry or Tokio are initialized.
pub fn run_worker() -> Result<(), CoreError> {
    run_ipc_worker_loop(
        FRAME_LIMIT,
        IPC_LABEL,
        INVALID_FRAME_MSG,
        |settings: &Settings| {
            load_engine(
                settings.model.as_deref(),
                settings.tokenizer.as_deref(),
                settings.config.as_deref(),
                settings.threads,
            )
        },
        |engine, request: &EmbedRequest| {
            validate_request(request).and_then(|()| engine.embed(request))
        },
    )
}

pub(super) struct Client(pub(super) IpcWorkerClient);

impl Client {
    pub async fn start(settings: &Settings) -> Result<Self, CoreError> {
        let inner = IpcWorkerClient::start(
            settings,
            WORKER_ARGUMENT,
            &[
                "HOME",
                "OPENPROXY_ONNX_LIB",
                "OPENPROXY_EMBED_MODEL",
                "OPENPROXY_EMBED_VISION_MODEL",
                "OPENPROXY_EMBED_AUDIO_MODEL",
                "OPENPROXY_EMBED_TOKENIZER",
                "OPENPROXY_EMBED_CONFIG",
                "OPENPROXY_EMBED_THREADS",
            ],
            Duration::from_secs(900),
            FRAME_LIMIT,
            IPC_LABEL,
            INVALID_FRAME_MSG,
        )
        .await?;
        Ok(Self(inner))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/adapters__embed_engine__worker.rs"]
mod tests;
