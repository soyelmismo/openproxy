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

fn zeroize_parsed_audio_body(body: &mut ParsedAudioBody) {
    crate::unary::zeroize_bytes(&mut body.file_bytes);
    openproxy_types::zdr::zeroize_string(&mut body.file_name);
    crate::unary::zeroize_string_pairs(&mut body.form_fields);
}

fn zeroize_speech_request(req: &mut SpeechRequest) {
    openproxy_types::zdr::zeroize_string(&mut req.input);
    if let Some(ref mut instructions) = req.instructions {
        openproxy_types::zdr::zeroize_string(instructions);
    }
}

fn zeroize_audio_response(resp: &mut AudioTranscriptionResponse) {
    crate::unary::zeroize_bytes(&mut resp.body_bytes);
}

async fn dispatch_audio_request_ref(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    body: &ParsedAudioBody,
    zdr: bool,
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
        adapter,
        upstream_url,
        api_key,
        upstream_model_id,
        MultipartUpstreamPayload {
            form_fields: &body.form_fields,
            files: &[file_part],
            inject_model_field: true,
        },
        zdr,
    )
    .await
}

pub async fn dispatch_audio_request(
    upstream_client: &Arc<UpstreamClient>,
    adapter: ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    body: ParsedAudioBody,
) -> Result<UpstreamResponse> {
    dispatch_audio_request_ref(
        upstream_client,
        &adapter,
        upstream_url,
        api_key,
        upstream_model_id,
        &body,
        false,
    )
    .await
}

async fn dispatch_single_transcribe(
    deps: crate::unary::UnaryDeps<'_>,
    adapter: &ProviderAdapterEnum,
    target: &crate::unary::AudioTarget,
    parsed_body: &ParsedAudioBody,
    zdr: bool,
) -> Result<AudioTranscriptionResponse> {
    let upstream_url = match parsed_body.endpoint {
        AudioEndpointKind::Transcription => adapter.build_transcription_url(),
        AudioEndpointKind::Translation => adapter.build_translation_url(),
    };
    let api_key = crate::unary::resolve_api_key_async(
        deps.db_pool,
        deps.master_key,
        target.account_id,
        &target.provider,
    )
    .await?;

    let response = dispatch_audio_request_ref(
        deps.upstream_client,
        adapter,
        &upstream_url,
        &api_key,
        &target.upstream_model,
        parsed_body,
        zdr,
    )
    .await
    .map_err(|e| {
        crate::guarded_unary_target!(record_failure: deps.circuit_breaker, target);
        let sanitized = if zdr {
            openproxy_types::zdr::zdr_sanitized_error_summary(&e)
        } else {
            openproxy_types::redaction::sanitize_error_message(&format!("{e:?}"))
        };
        tracing::warn!(
            "Audio target failed (connection error): provider={}, error={}",
            target.provider,
            sanitized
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
        crate::unary::collect_unary_response(response, deps.circuit_breaker, target, "Audio", zdr)
            .await?;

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
    execute_transcribe_with_zdr(
        crate::unary::UnaryDeps {
            db_pool,
            adapters,
            upstream_client,
            circuit_breaker,
            master_key,
        },
        parsed_body,
        api_key_id,
        false,
    )
    .await
}

pub async fn execute_transcribe_with_zdr(
    deps: crate::unary::UnaryDeps<'_>,
    parsed_body: ParsedAudioBody,
    api_key_id: Option<ApiKeyId>,
    zdr: bool,
) -> Result<AudioTranscriptionResponse> {
    let started = Instant::now();
    let parsed_body = crate::unary::ZeroizeGuard::new(parsed_body, zdr, zeroize_parsed_audio_body);

    // Hold the key's turn before resolving anything. A second request for the
    // same prepaid key must read its balance only after this request's debit is
    // persisted; without the lease both would dispatch against one balance
    // (see `UnaryCreditLease`). Free keys get a no-op lease.
    let credit = UnaryCreditLease::admit(deps.db_pool, api_key_id).await?;

    // STT bills per hour of audio, so the duration is the request's price
    // driver — and it must be known *before* dispatch. Probing afterwards (as
    // this path used to) meant an unreadable container was still sent upstream
    // and its row cost zero. One probe now serves both the admission bound and
    // the usage row.
    let audio_ms = crate::audio_duration::probe_duration_ms(&parsed_body.file_bytes);

    let routing_plan = match routing::snapshot::resolve_with_options_snap(
        deps.db_pool,
        &parsed_body.model_name,
        None,
        None,
    ) {
        Ok(plan) => plan,
        Err(_) => routing::resolve_routing(deps.db_pool, &parsed_body.model_name).await?,
    };
    let targets = crate::unary::resolve_unary_targets_async(
        deps.db_pool,
        routing_plan,
        "audio",
        openproxy_types::EndpointKind::Audio,
        api_key_id,
        started,
    )
    .await?;

    let mut runner = crate::unary::UnaryTargetRunner::from_targets(deps, targets, started, credit);
    while let Some(next) = runner
        .next_authorized(
            |_| UnaryCharge::Audio {
                duration_ms: audio_ms,
            },
            |_| None,
        )
        .await
    {
        match dispatch_single_transcribe(deps, next.adapter, &next.target, &parsed_body, zdr).await
        {
            Ok(resp) => {
                let total_ms = runner.started().elapsed().as_millis() as u64;
                let mut args = UnaryUsageArgs::from_target(
                    &next.target,
                    EndpointKind::Audio,
                    resp.status_code,
                    total_ms,
                )
                .with_api_key_id(api_key_id);
                if let Some(ms) = audio_ms {
                    args = args.with_audio_ms(Some(ms));
                }
                let resp_guard =
                    crate::unary::ZeroizeOnDrop::new(resp, zdr, zeroize_audio_response);
                runner
                    .credit
                    .settle_quoted_owned(deps.db_pool, args, next.bound.as_ref())
                    .await?;
                tracing::info!("Audio request succeeded after {} attempts", next.attempt);
                return resp_guard.take();
            }
            Err(e) => runner.record_error(e),
        }
    }
    Err(runner.into_error())
}

#[derive(serde::Serialize)]
struct SpeechWire<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_format: Option<&'a str>,
}

async fn dispatch_single_speech(
    deps: crate::unary::UnaryDeps<'_>,
    adapter: &ProviderAdapterEnum,
    target: &crate::unary::AudioTarget,
    req: &SpeechRequest,
    zdr: bool,
) -> Result<AudioSpeechResponse> {
    let upstream_url = adapter.build_speech_url();
    let api_key = crate::unary::resolve_api_key_async(
        deps.db_pool,
        deps.master_key,
        target.account_id,
        &target.provider,
    )
    .await?;

    let wire = SpeechWire {
        model: &target.upstream_model,
        input: &req.input,
        voice: &req.voice,
        response_format: req.response_format.as_deref(),
        speed: req.speed,
        instructions: req.instructions.as_deref(),
        stream_format: req.stream_format.as_deref(),
    };
    let payload = serde_json::to_vec(&wire)
        .map(Bytes::from)
        .map_err(|e| CoreError::Internal(format!("serialize speech request: {e}")))?;
    let _payload_guard =
        crate::unary::ZeroizeGuard::new(payload.clone(), zdr, crate::unary::zeroize_bytes);

    let response = crate::unary::call_unary_upstream(
        deps.upstream_client,
        adapter,
        &upstream_url,
        &api_key,
        &target.upstream_model,
        payload,
        false,
    )
    .await
    .map_err(|e| {
        crate::guarded_unary_target!(record_failure: deps.circuit_breaker, target);
        let sanitized = if zdr {
            openproxy_types::zdr::zdr_sanitized_error_summary(&e)
        } else {
            openproxy_types::redaction::sanitize_error_message(&format!("{e:?}"))
        };
        tracing::warn!(
            "Speech target failed (connection error): provider={}, error={}",
            target.provider,
            sanitized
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
        crate::unary::collect_unary_response(response, deps.circuit_breaker, target, "Speech", zdr)
            .await?;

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
    execute_speech_with_zdr(
        crate::unary::UnaryDeps {
            db_pool,
            adapters,
            upstream_client,
            circuit_breaker,
            master_key,
        },
        req,
        api_key_id,
        false,
    )
    .await
}

pub async fn execute_speech_with_zdr(
    deps: crate::unary::UnaryDeps<'_>,
    req: SpeechRequest,
    api_key_id: Option<ApiKeyId>,
    zdr: bool,
) -> Result<AudioSpeechResponse> {
    let req = crate::unary::ZeroizeGuard::new(req, zdr, zeroize_speech_request);
    let estimated_ms = ((req.input.chars().count() as u64).saturating_mul(1_000) / 15).max(1_000);
    let estimated_ms_u32 = u32::try_from(estimated_ms).unwrap_or(u32::MAX);
    let mut runner = crate::unary::UnaryTargetRunner::admit_and_resolve(
        deps,
        crate::unary::UnaryRunConfig {
            model_name: &req.model,
            fallback_model_label: &req.model,
            endpoint_kind: openproxy_types::EndpointKind::Audio,
            api_key_id,
        },
    )
    .await?;

    while let Some(next) = runner
        .next_authorized(
            |_| crate::unary::UnaryCharge::Audio {
                duration_ms: Some(estimated_ms_u32),
            },
            |_| None,
        )
        .await
    {
        match dispatch_single_speech(deps, next.adapter, &next.target, &req, zdr).await {
            Ok(resp) => {
                let total_ms = runner.started().elapsed().as_millis() as u64;
                let audio_ms = crate::audio_duration::probe_duration_ms(&resp.body_bytes);
                let mut args = UnaryUsageArgs::from_target(
                    &next.target,
                    EndpointKind::Audio,
                    resp.status_code,
                    total_ms,
                )
                .with_api_key_id(api_key_id);
                if let Some(ms) = audio_ms {
                    args = args.with_audio_ms(Some(ms));
                }
                let resp_guard =
                    crate::unary::ZeroizeOnDrop::new(resp, zdr, zeroize_audio_response);
                runner
                    .credit
                    .settle_quoted_owned(deps.db_pool, args, next.bound.as_ref())
                    .await?;
                tracing::info!("Speech request succeeded after {} attempts", next.attempt);
                return resp_guard.take();
            }
            Err(e) => runner.record_error(e),
        }
    }
    Err(runner.into_error())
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
#[path = "../tests/unit/audio.rs"]
mod tests;
