//! Tipos compartidos por todos los submódulos del dispatcher. Cero lógica de
//! negocio: structs de datos puros más el helper `DispatchContext::fail_ctx_code`
//! que construye un `FailureContext` (la única función permitida en este
//! archivo porque forma parte inseparable del tipo `DispatchContext`).

use crate::timeouts::Timeouts;
use openproxy_adapters::upstream::UpstreamRequest;
use openproxy_types::TargetFormat;
use openproxy_types::models::Model;
use std::time::Instant;

use crate::PipelineRequest;

/// Context de un único intento de dispatch, compartido entre las rutas
/// streaming y no-streaming. Vive solo en memoria durante el intento.
pub(crate) struct DispatchContext<'a> {
    pub(crate) attempt: u8,
    pub(crate) race_size: u8,
    pub(crate) started: Instant,
    pub(crate) model: &'a Model,
    pub(crate) proxy_url: Option<String>,
    pub(crate) proxy_status: Option<String>,
}

impl<'a> DispatchContext<'a> {
    #[inline]
    pub(crate) fn fail_ctx_code<'e>(
        &self,
        err: &'e openproxy_types::error::CoreError,
        connect_ms: Option<u64>,
        ttft_ms: Option<u64>,
        status_code: u16,
    ) -> crate::FailureContext<'e>
    where
        'a: 'e,
    {
        crate::FailureContext {
            proxy_url: self.proxy_url.clone(),
            proxy_status: self.proxy_status.clone(),
            attempt: self.attempt,
            race_size: self.race_size,
            err,
            started: self.started,
            model: Some(self.model),
            connect_ms,
            ttft_ms,
            status_code,
        }
    }
}

/// Fallos dentro del loop SSE streaming. El `acc` mutable marca la
/// respuesta como parcial antes de devolver el `PipelineResult`.
pub(crate) struct StreamFailureContext<'a> {
    pub(crate) req: PipelineRequest,
    pub(crate) combo: &'a openproxy_types::combos::Combo,
    pub(crate) target: &'a openproxy_types::combos::ComboTarget,
    pub(crate) attempt: u8,
    pub(crate) race_size: u8,
    pub(crate) started: std::time::Instant,
    pub(crate) model: &'a Model,
    pub(crate) connect_ms: u64,
    pub(crate) ttft_ms: Option<u64>,
    pub(crate) trace_id: String,
    pub(crate) acc: Option<&'a mut crate::sse_accumulator::ResponseAccumulator>,
    pub(crate) chunk_id: &'a str,
    pub(crate) created: u64,
    pub(crate) model_name: &'a str,
    pub(crate) proxy_url: Option<String>,
    pub(crate) proxy_status: Option<String>,
    pub(crate) delivered_response_bytes: usize,
}

/// 13 campos para evitar `too_many_arguments`.
pub(crate) struct DispatchParams<'a> {
    pub target: &'a openproxy_types::combos::ComboTarget,
    pub combo: &'a openproxy_types::combos::Combo,
    pub req: PipelineRequest,
    pub model: &'a Model,
    pub target_format: TargetFormat,
    pub url: &'a str,
    pub headers: &'a [(String, String)],
    pub body_bytes: bytes::Bytes,
    pub resolved_timeouts: &'a Timeouts,
    pub idle_ceiling_ms: Option<u64>,
    pub started: Instant,
    pub attempt: u8,
    pub race_size: u8,
    pub trace_id: String,
    pub is_streaming: bool,
    /// Per-provider loopback opt-in (audit H-3): copied from the target's
    /// adapter config onto the upstream request; the connector admits
    /// loopback dials only for requests that carry it.
    pub allow_loopback: bool,
}

pub(crate) struct NonStreamingSuccessArgs {
    pub status_code: u16,
    pub connect_and_send_ms: u64,
    pub ttft_ms: u64,
    pub response_headers: Option<std::collections::BTreeMap<String, String>>,
    pub response_body_raw: Option<serde_json::Value>,
    pub openai_response: crate::translation::OpenAIResponse,
    /// Usage as filled by `ensure_usage_populated`, captured *before* the
    /// client-only system-prefix discount. The tracker persists observed
    /// fields from `usage_fill.observed`; this snapshot is the fallback for
    /// synthesized fields so the record never reads the adjusted wire.
    pub recorded_usage: Option<crate::translation::OpenAIUsage>,
    /// Which usage fields were synthesized and the observed upstream
    /// snapshot that must be persisted without client-only adjustments.
    pub usage_fill: super::translation::UsageFill,
}

/// `UpstreamRequest` ya construido por `setup_upstream_request_and_context`.
pub(crate) struct StreamDispatchParams<'a> {
    pub target: &'a openproxy_types::combos::ComboTarget,
    pub combo: &'a openproxy_types::combos::Combo,
    pub req: PipelineRequest,
    pub model: &'a Model,
    pub target_format: TargetFormat,
    pub resolved_timeouts: &'a Timeouts,
    pub idle_ceiling_ms: Option<u64>,
    pub started: Instant,
    pub attempt: u8,
    pub race_size: u8,
    pub trace_id: String,
    pub upstream_request: UpstreamRequest,
}

/// Respuesta inicial non-2xx con el body ya disponible.
pub(crate) struct StreamingNon2xxArgs<'a> {
    pub response: openproxy_adapters::upstream::UpstreamResponse,
    pub status_code: u16,
    pub req: PipelineRequest,
    pub combo: &'a openproxy_types::combos::Combo,
    pub target: &'a openproxy_types::combos::ComboTarget,
    pub connect_and_send_ms: u64,
}

/// Parámetros para manejar una respuesta HTTP non-2xx ya leída (unary o streaming).
pub(crate) struct Non2xxResponseArgs<'a> {
    pub status_code: u16,
    pub retry_after_header: Option<&'a str>,
    pub body_str: String,
    pub req: PipelineRequest,
    pub combo: &'a openproxy_types::combos::Combo,
    pub target: &'a openproxy_types::combos::ComboTarget,
    pub connect_and_send_ms: u64,
    pub ttft_ms: Option<u64>,
}

/// Tras consumir el stream completo.
pub(crate) struct StreamingSuccessArgs<'a> {
    pub state: crate::streaming_state::StreamingState,
    pub chunk_id: &'a str,
    pub created: u64,
    pub model_name: &'a str,
    pub connect_and_send_ms: u64,
    pub status_code: u16,
}
