//! Dispatch no-streaming: ciclo de vida de una respuesta unary completa.

use crate::translation::OpenAIResponse;
use openproxy_adapters::upstream::UpstreamRequest;

/// Inserta los pares (k, v) que parseen como `HeaderName`/`HeaderValue`.
/// Los malformados se descartan.
///
/// Security (audit H-6): los nombres de cabecera configurables por el
/// operador (los `extra_headers` de un proveedor custom llegan aquí vía
/// `params.headers`) se filtran contra una denylist de cabeceras de framing
/// y hop-by-hop. Un `content-length` o `transfer-encoding` ajeno desincroniza
/// el pool HTTP/1.1 keep-alive hacia el upstream (request smuggling de primer
/// orden contra el propio gateway); un `host` ajeno al SNI habilita confusión
/// de virtual-host en CDNs. `hyper 1.x` revalida parte del framing, pero la
/// denegación en la frontera es la corrección de raíz.
const FORBIDDEN_UPSTREAM_HEADERS: &[&str] = &[
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
    "host",
];

pub(crate) fn populate_upstream_headers(
    upstream_request: &mut UpstreamRequest,
    headers: &[(String, String)],
) {
    upstream_request.headers.reserve(headers.len());
    for (k, v) in headers {
        if k.to_ascii_lowercase().starts_with("x-openproxy-") {
            continue;
        }
        let lower = k.to_ascii_lowercase();
        if FORBIDDEN_UPSTREAM_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(mut value)) = (
            http::HeaderName::from_bytes(k.as_bytes()),
            http::HeaderValue::from_str(v),
        ) {
            // `HeaderValue::from_str` crea un valor no sensible; marcar el
            // bearer de nuevo para que Debug/redaction no filtren el token.
            if name == http::header::AUTHORIZATION {
                value.set_sensitive(true);
            }
            upstream_request.headers.insert(name, value);
        }
    }
}

/// Anuncia `Accept: text/event-stream` en requests de inferencia streaming
/// cuando el adapter no declaró su propio Accept. Algunos upstreams (p.ej. el
/// endpoint mavis de MiniMax) condicionan el flush incremental de chunks a
/// este header: sin él bufferizan el cuerpo completo aunque el JSON diga
/// `stream:true`. Los adapters que ya fijan Accept (p.ej. atomesus) se
/// respetan. En no-streaming no se toca.
pub(crate) fn ensure_streaming_accept(upstream_request: &mut UpstreamRequest) {
    if upstream_request.is_streaming && !upstream_request.headers.contains_key(http::header::ACCEPT)
    {
        upstream_request.headers.insert(
            http::header::ACCEPT,
            http::HeaderValue::from_static("text/event-stream"),
        );
    }
}

pub(crate) use super::translation::ensure_usage_populated;
#[cfg(test)]
pub(crate) use super::translation::translate_non_streaming_body;
#[cfg(test)]
pub(crate) use super::translation::translate_non_streaming_body_with_presence;

/// `true` cuando la respuesta 200 no trae contenido útil. Se trata como
/// error para forzar el retry.
pub(crate) fn is_empty_response(resp: &OpenAIResponse) -> bool {
    resp.choices.first().is_some_and(|c| {
        let msg = &c.message;
        let content_empty = msg
            .content
            .as_ref()
            .is_none_or(|v| v.as_str().is_none_or(str::is_empty));
        let no_tool_calls = msg.tool_calls.as_ref().is_none_or(std::vec::Vec::is_empty);
        let no_reasoning = !msg.extra.contains_key("reasoning_content");
        let no_finish = c
            .finish_reason
            .as_ref()
            .is_none_or(|f| f == "null" || f.is_empty());
        content_empty && no_tool_calls && no_reasoning && no_finish
    })
}

pub(super) mod lifecycle;
pub(super) mod send;
pub(super) mod sink;

#[cfg(test)]
#[path = "../../tests/unit/dispatcher__unary__ensure_usage_tests.rs"]
mod ensure_usage_tests;

#[cfg(test)]
#[path = "../../tests/unit/dispatcher__unary__header_denylist_tests.rs"]
mod header_denylist_tests;
