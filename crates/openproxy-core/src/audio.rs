//! Audio transcription service: resolution, dispatch, and usage recording.

use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{UpstreamClient, UpstreamResponse};
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_types::{CoreError, EndpointKind, Result, ids::ApiKeyId};

use crate::routing::{self, RoutingPlan};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AudioEndpointKind {
    #[default]
    Transcription,
    Translation,
}

#[derive(Clone, Debug)]
pub struct ParsedAudioBody {
    pub endpoint: AudioEndpointKind,
    pub model_name: String,
    pub file_bytes: Bytes,
    pub file_name: String,
    pub file_content_type: String,
    pub form_fields: Vec<(String, String)>,
}

pub struct AudioTranscriptionResponse {
    pub status_code: u16,
    pub content_type: String,
    pub body_bytes: Bytes,
}

/// Request payload for Text-to-Speech (`POST /v1/audio/speech`).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SpeechRequest {
    pub model: String,
    pub input: String,
    pub voice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_format: Option<String>,
}

pub type AudioSpeechResponse = AudioTranscriptionResponse;

pub use crate::unary::{
    UnaryCharge, UnaryCreditLease, UnaryTarget as AudioTargets, UnaryTarget, UnaryUsageArgs,
    apply_adapter_headers, is_target_available, map_upstream_status_error,
    record_unary_target_success_async, record_unary_usage, record_unary_usage_async,
    resolve_api_key, resolve_unary_targets,
};

pub type AudioUsageArgs<'a> = UnaryUsageArgs<'a>;

pub fn resolve_audio_targets(
    db_pool: &DbPool,
    routing_plan: RoutingPlan,
    api_key_id: Option<ApiKeyId>,
    started: Instant,
) -> Result<Vec<AudioTargets>> {
    resolve_unary_targets(
        db_pool,
        routing_plan,
        "audio",
        openproxy_types::EndpointKind::Audio,
        api_key_id,
        started,
    )
}

pub use crate::unary::sanitize_header_token;
use crate::unary::{MultipartFilePart, MultipartUpstreamPayload, call_unary_multipart_upstream};

pub async fn dispatch_audio_request(
    upstream_client: &Arc<UpstreamClient>,
    adapter: ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    body: ParsedAudioBody,
) -> Result<UpstreamResponse> {
    if adapter.build_auth_header(api_key).is_none() {
        return Err(CoreError::Validation("Invalid API Key".into()));
    }
    let file_part = MultipartFilePart {
        field_name: "file",
        file_name: &body.file_name,
        content_type: &body.file_content_type,
        bytes: &body.file_bytes,
    };
    call_unary_multipart_upstream(
        upstream_client,
        &adapter,
        upstream_url,
        api_key,
        upstream_model_id,
        MultipartUpstreamPayload {
            form_fields: &body.form_fields,
            files: &[file_part],
            inject_model_field: true,
        },
    )
    .await
}

async fn dispatch_single_transcribe(
    db_pool: &DbPool,
    upstream_client: &Arc<UpstreamClient>,
    circuit_breaker: &CircuitBreakerRegistry,
    master_key: &MasterKey,
    adapter: ProviderAdapterEnum,
    target: &crate::unary::AudioTarget,
    parsed_body: &ParsedAudioBody,
) -> Result<AudioTranscriptionResponse> {
    let upstream_url = match parsed_body.endpoint {
        AudioEndpointKind::Transcription => adapter.build_transcription_url(),
        AudioEndpointKind::Translation => adapter.build_translation_url(),
    };
    let api_key = crate::unary::resolve_api_key_async(
        db_pool,
        master_key,
        target.account_id,
        &target.provider,
    )
    .await?;
    let body_clone = parsed_body.clone();

    let response = dispatch_audio_request(
        upstream_client,
        adapter,
        &upstream_url,
        &api_key,
        &target.upstream_model,
        body_clone,
    )
    .await
    .map_err(|e| {
        crate::guarded_unary_target!(record_failure: circuit_breaker, target);
        tracing::warn!(
            "Audio target failed (connection error): provider={}, error={:?}",
            target.provider,
            e
        );
        e
    })?;

    let content_type = response
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();

    let (body_bytes, status_code) =
        crate::unary::collect_unary_response(response, circuit_breaker, target, "Audio").await?;

    Ok(AudioTranscriptionResponse {
        status_code,
        content_type,
        body_bytes,
    })
}

pub async fn execute_transcribe(
    db_pool: &DbPool,
    adapters: &[ProviderAdapterEnum],
    upstream_client: &Arc<UpstreamClient>,
    circuit_breaker: &CircuitBreakerRegistry,
    master_key: &MasterKey,
    parsed_body: ParsedAudioBody,
    api_key_id: Option<ApiKeyId>,
) -> Result<AudioTranscriptionResponse> {
    let started = Instant::now();

    // Hold the key's turn before resolving anything. A second request for the
    // same prepaid key must read its balance only after this request's debit is
    // persisted; without the lease both would dispatch against one balance
    // (see `UnaryCreditLease`). Free keys get a no-op lease.
    let mut credit = UnaryCreditLease::admit(db_pool, api_key_id).await?;

    // STT bills per hour of audio, so the duration is the request's price
    // driver — and it must be known *before* dispatch. Probing afterwards (as
    // this path used to) meant an unreadable container was still sent upstream
    // and its row cost zero. One probe now serves both the admission bound and
    // the usage row.
    let audio_ms = crate::audio_duration::probe_duration_ms(&parsed_body.file_bytes);

    let routing_plan = routing::resolve_routing(db_pool, &parsed_body.model_name).await?;

    let targets = crate::unary::resolve_unary_targets_async(
        db_pool,
        routing_plan,
        "audio",
        openproxy_types::EndpointKind::Audio,
        api_key_id,
        started,
    )
    .await?;

    let mut last_error = None;
    let mut attempt = 0;

    for target in targets {
        attempt += 1;

        crate::guarded_unary_target!(check_async: db_pool, circuit_breaker, target);

        let Some(adapter) = adapters
            .iter()
            .find(|a| a.id() == &target.provider)
            .cloned()
        else {
            last_error = Some(CoreError::Internal(format!(
                "no adapter registered for provider '{}'",
                target.provider
            )));
            continue;
        };

        // Price the request before the audio leaves the proxy. For a prepaid
        // key an unreadable container or an unpaid balance is refused here,
        // while nothing has been sent upstream.
        let bound = match credit
            .authorize_dispatch(
                db_pool,
                &target,
                UnaryCharge::Audio {
                    duration_ms: audio_ms,
                },
                None,
            )
            .await
        {
            Ok(bound) => bound,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };

        match dispatch_single_transcribe(
            db_pool,
            upstream_client,
            circuit_breaker,
            master_key,
            adapter,
            &target,
            &parsed_body,
        )
        .await
        {
            Ok(resp) => {
                let total_ms = started.elapsed().as_millis() as u64;
                // The duration probed before dispatch is this row's billable
                // quantity (and the bound admission priced). A `None` here is
                // a free-key request with an unreadable container: it still
                // dispatches, and its row records no duration.
                let mut args = UnaryUsageArgs::from_target(
                    &target,
                    EndpointKind::Audio,
                    resp.status_code,
                    total_ms,
                )
                .with_api_key_id(api_key_id);
                if let Some(ms) = audio_ms {
                    args = args.with_audio_ms(Some(ms));
                }
                // The debit rides on this row, so the lane is released only
                // once it is persisted; a failure is surfaced, not dropped.
                credit.settle_quoted(db_pool, &args, bound.as_ref()).await?;

                tracing::info!("Audio request succeeded after {} attempts", attempt);
                return Ok(resp);
            }
            Err(e) => {
                last_error = Some(e);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| CoreError::Internal("No valid targets found".into())))
}

async fn dispatch_single_speech(
    db_pool: &DbPool,
    upstream_client: &Arc<UpstreamClient>,
    circuit_breaker: &CircuitBreakerRegistry,
    master_key: &MasterKey,
    adapter: ProviderAdapterEnum,
    target: &crate::unary::AudioTarget,
    req: &SpeechRequest,
) -> Result<AudioSpeechResponse> {
    let upstream_url = adapter.build_speech_url();
    let api_key = crate::unary::resolve_api_key_async(
        db_pool,
        master_key,
        target.account_id,
        &target.provider,
    )
    .await?;

    let mut payload_req = req.clone();
    payload_req.model = target.upstream_model.clone();
    let payload = serde_json::to_vec(&payload_req)
        .map(Bytes::from)
        .map_err(|e| CoreError::Internal(format!("serialize speech request: {e}")))?;

    let response = crate::unary::call_unary_upstream(
        upstream_client,
        &adapter,
        &upstream_url,
        &api_key,
        &target.upstream_model,
        payload,
        false,
    )
    .await
    .map_err(|e| {
        crate::guarded_unary_target!(record_failure: circuit_breaker, target);
        tracing::warn!(
            "Speech target failed (connection error): provider={}, error={:?}",
            target.provider,
            e
        );
        e
    })?;

    let default_ct = match req.response_format.as_deref() {
        Some("opus") => "audio/opus",
        Some("aac") => "audio/aac",
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        Some("pcm") => "audio/pcm",
        _ => "audio/mpeg",
    };
    let content_type = response
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or(default_ct)
        .to_string();

    let (body_bytes, status_code) =
        crate::unary::collect_unary_response(response, circuit_breaker, target, "Speech").await?;

    Ok(AudioSpeechResponse {
        status_code,
        content_type,
        body_bytes,
    })
}

pub async fn execute_speech(
    db_pool: &DbPool,
    adapters: &[ProviderAdapterEnum],
    upstream_client: &Arc<UpstreamClient>,
    circuit_breaker: &CircuitBreakerRegistry,
    master_key: &MasterKey,
    req: SpeechRequest,
    api_key_id: Option<ApiKeyId>,
) -> Result<AudioSpeechResponse> {
    let started = Instant::now();
    let mut credit = UnaryCreditLease::admit(db_pool, api_key_id).await?;
    let routing_plan = routing::resolve_routing(db_pool, &req.model).await?;

    let targets = crate::unary::resolve_unary_targets_async(
        db_pool,
        routing_plan,
        &req.model,
        openproxy_types::EndpointKind::Audio,
        api_key_id,
        started,
    )
    .await?;

    let mut last_error = None;
    let mut attempt = 0;

    for target in targets {
        attempt += 1;

        crate::guarded_unary_target!(check_async: db_pool, circuit_breaker, target);

        let Some(adapter) = adapters
            .iter()
            .find(|a| a.id() == &target.provider)
            .cloned()
        else {
            last_error = Some(CoreError::Internal(format!(
                "no adapter registered for provider '{}'",
                target.provider
            )));
            continue;
        };

        let estimated_ms =
            ((req.input.chars().count() as u64).saturating_mul(1_000) / 15).max(1_000);
        let bound = credit
            .authorize_dispatch(
                db_pool,
                &target,
                crate::unary::UnaryCharge::Audio {
                    duration_ms: Some(u32::try_from(estimated_ms).unwrap_or(u32::MAX)),
                },
                None,
            )
            .await?;

        match dispatch_single_speech(
            db_pool,
            upstream_client,
            circuit_breaker,
            master_key,
            adapter,
            &target,
            &req,
        )
        .await
        {
            Ok(resp) => {
                let total_ms = started.elapsed().as_millis() as u64;
                let audio_ms = crate::audio_duration::probe_duration_ms(&resp.body_bytes);
                let mut args = UnaryUsageArgs::from_target(
                    &target,
                    EndpointKind::Audio,
                    resp.status_code,
                    total_ms,
                )
                .with_api_key_id(api_key_id);
                if let Some(ms) = audio_ms {
                    args = args.with_audio_ms(Some(ms));
                }
                credit.settle_quoted(db_pool, &args, bound.as_ref()).await?;

                tracing::info!("Speech request succeeded after {} attempts", attempt);
                return Ok(resp);
            }
            Err(e) => {
                last_error = Some(e);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| CoreError::Internal("No valid targets found".into())))
}

/// Generate a clean synthetic 16kHz 16-bit mono PCM WAV buffer of a spoken "hello"
/// for testing Speech-to-Text (STT/Whisper) models without external file dependencies.
pub fn generate_test_speech_wav() -> Vec<u8> {
    const SAMPLE_RATE: u32 = 16000;
    const DURATION_SECS: f32 = 1.0;
    let num_samples = (SAMPLE_RATE as f32 * DURATION_SECS) as usize;
    let mut pcm_bytes = Vec::with_capacity(num_samples * 2);

    let mut phase0: f32 = 0.0;
    for i in 0..num_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let val = if t < 0.15 {
            // /h/ aspiration noise
            let pseudo_rand =
                (((i.wrapping_mul(1103515245)).wrapping_add(12345)) % 65536) as f32 / 65536.0 - 0.5;
            pseudo_rand * 0.25 * (t / 0.15 * std::f32::consts::PI).sin()
        } else if t < 0.50 {
            // /e/ formant
            let p = (t - 0.15) / 0.35;
            let f0 = 140.0 - 15.0 * p;
            phase0 += 2.0 * std::f32::consts::PI * f0 / SAMPLE_RATE as f32;
            let env = (p * std::f32::consts::PI).sin();
            let glot = phase0.sin() + 0.5 * (2.0 * phase0).sin();
            let f1 = 530.0;
            let f2 = 1840.0;
            env * (0.6 * (2.0 * std::f32::consts::PI * f1 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * f2 * t).sin()
                + 0.2 * glot)
        } else if t < 0.70 {
            // /l/
            let p = (t - 0.50) / 0.20;
            let f0 = 125.0;
            phase0 += 2.0 * std::f32::consts::PI * f0 / SAMPLE_RATE as f32;
            let env = 0.6 * (p * std::f32::consts::PI).sin();
            let f1 = 380.0;
            let f2 = 1200.0;
            env * (0.5 * (2.0 * std::f32::consts::PI * f1 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * f2 * t).sin())
        } else if t < 0.95 {
            // /o/ formant
            let p = (t - 0.70) / 0.25;
            let f0 = 120.0 - 20.0 * p;
            phase0 += 2.0 * std::f32::consts::PI * f0 / SAMPLE_RATE as f32;
            let env = (p * std::f32::consts::PI).sin();
            let glot = phase0.sin() + 0.4 * (2.0 * phase0).sin();
            let f1 = 480.0;
            let f2 = 950.0;
            env * (0.6 * (2.0 * std::f32::consts::PI * f1 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * f2 * t).sin()
                + 0.2 * glot)
        } else {
            0.0
        };

        let sample = (val.clamp(-1.0, 1.0) * 22000.0) as i16;
        pcm_bytes.extend_from_slice(&sample.to_le_bytes());
    }

    let pcm_len = pcm_bytes.len() as u32;
    let byte_rate = SAMPLE_RATE * 2;
    let mut wav = Vec::with_capacity(44 + pcm_bytes.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + pcm_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // subchunk1 size (16 for PCM)
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format = 1
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono (1 channel)
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block align (2 bytes)
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample (16)
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&pcm_len.to_le_bytes());
    wav.extend_from_slice(&pcm_bytes);
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_test_speech_wav_valid_riff_pcm() {
        let wav = generate_test_speech_wav();
        assert!(wav.len() > 44);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");

        let channels = u16::from_le_bytes([wav[22], wav[23]]);
        let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
        let bits_per_sample = u16::from_le_bytes([wav[34], wav[35]]);

        assert_eq!(channels, 1);
        assert_eq!(sample_rate, 16000);
        assert_eq!(bits_per_sample, 16);
        assert_eq!(&wav[36..40], b"data");
    }

    #[test]
    fn audio_endpoint_kind_default_and_variants() {
        assert_eq!(
            AudioEndpointKind::default(),
            AudioEndpointKind::Transcription
        );
        assert_ne!(
            AudioEndpointKind::Transcription,
            AudioEndpointKind::Translation
        );
    }

    #[test]
    fn parsed_audio_body_preserves_translation_endpoint() {
        let body = ParsedAudioBody {
            endpoint: AudioEndpointKind::Translation,
            model_name: "whisper-1".to_string(),
            file_bytes: Bytes::from_static(b"RIFFdata"),
            file_name: "clip.wav".to_string(),
            file_content_type: "audio/wav".to_string(),
            form_fields: vec![("response_format".to_string(), "json".to_string())],
        };
        assert_eq!(body.endpoint, AudioEndpointKind::Translation);
        assert_eq!(body.model_name, "whisper-1");
        assert_eq!(body.file_name, "clip.wav");
    }
}
