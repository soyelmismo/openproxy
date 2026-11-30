//! Multimodal embeddings over Google's `embedContent` / `batchEmbedContents`.
//!
//! The canonical [`EmbeddingRequest`] is provider-agnostic: one item is either
//! text, pre-tokenized ids, or an ordered list of parts. Gemini speaks none of
//! that — it takes a `content` with `parts`, a `taskType`, and an
//! `outputDimensionality`. This module is the only place that knows the mapping.
//!
//! Two decisions worth stating, because they are not obvious from the wire:
//!
//! * Every request goes out as `batchEmbedContents`, even a single item. One
//!   request shape, one response shape, one code path. Gemini accepts a
//!   one-element batch, and the response translator still understands the
//!   singular `embedding` envelope so a hand-rolled upstream cannot surprise us.
//! * `taskType` is derived from the model alias, mirroring the native engine:
//!   an alias containing `doc` embeds corpus, everything else embeds a query.
//!   Gemini uses this to pick the prompt prefix, so getting it wrong silently
//!   degrades retrieval quality rather than failing.

use super::types::{GeminiContent, GeminiPart};
use openproxy_types::embeddings::{
    EmbeddingObject, EmbeddingPart, EmbeddingRequest, EmbeddingResponse, EmbeddingUsage,
    EmbeddingVector,
};
use openproxy_types::error::CoreError;

/// Gemini's task types, restricted to the two retrieval directions.
///
/// The other five (`SEMANTIC_SIMILARITY`, `CLASSIFICATION`, `CLUSTERING`, ...)
/// describe a use the caller cannot express through an OpenAI-shaped request,
/// and guessing one would be worse than defaulting to retrieval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeminiEmbedTask {
    Query,
    Document,
}

impl GeminiEmbedTask {
    /// Picks the side from the upstream model alias.
    ///
    /// Same convention as the native engine: `*-doc` (or any alias containing
    /// `doc`) embeds corpus text, everything else embeds a query.
    #[must_use]
    pub fn from_model_alias(upstream_model: &str) -> Self {
        if upstream_model.contains("doc") {
            Self::Document
        } else {
            Self::Query
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Query => "RETRIEVAL_QUERY",
            Self::Document => "RETRIEVAL_DOCUMENT",
        }
    }
}

/// One entry of the `requests` array Gemini expects.
#[derive(Debug, Clone, serde::Serialize)]
struct GeminiEmbedRequest {
    model: String,
    content: GeminiContent,
    #[serde(rename = "taskType")]
    task_type: &'static str,
    #[serde(
        rename = "outputDimensionality",
        skip_serializing_if = "Option::is_none"
    )]
    output_dimensionality: Option<u32>,
}

/// The `batchEmbedContents` envelope.
#[derive(Debug, Clone, serde::Serialize)]
struct GeminiEmbedBatch {
    requests: Vec<GeminiEmbedRequest>,
}

/// Splits a `data:` URL into the MIME type and the base64 payload.
///
/// Only `data:` URLs are accepted. An `https://` reference needs bytes fetched
/// and encoded, which is an async job the adapter cannot do — `format_request`
/// is synchronous. Returning an error here beats shipping a URL where Gemini
/// expects base64, because the failure is immediate and names the cause.
fn split_data_url(url: &str) -> std::result::Result<(&str, &str), CoreError> {
    let Some(stripped) = url.strip_prefix("data:") else {
        return Err(CoreError::Validation(format!(
            "gemini embeddings need inline base64 media, got a remote reference: {url}. \
             Fetch it and send a data: URL."
        )));
    };
    let Some((mime, rest)) = stripped.split_once(';') else {
        return Err(CoreError::Validation(format!(
            "gemini embeddings: malformed data URL, no MIME type: {url}"
        )));
    };
    let Some((_, data)) = rest.split_once(',') else {
        return Err(CoreError::Validation(format!(
            "gemini embeddings: malformed data URL, no payload: {url}"
        )));
    };
    Ok((mime, data))
}

/// Converts one canonical part into the Gemini part that carries it.
fn part_to_gemini(part: &EmbeddingPart) -> std::result::Result<GeminiPart, CoreError> {
    match part {
        EmbeddingPart::Text { text } => Ok(GeminiPart {
            text: Some(text.clone()),
            ..Default::default()
        }),
        EmbeddingPart::Image { url }
        | EmbeddingPart::Audio { url }
        | EmbeddingPart::Video { url }
        | EmbeddingPart::Document { url } => {
            let (mime, data) = split_data_url(url)?;
            Ok(GeminiPart {
                inline_data: Some(Box::new(super::types::GeminiInlineData {
                    mime_type: mime.to_string(),
                    data: data.to_string(),
                })),
                ..Default::default()
            })
        }
    }
}

/// Builds the `content` for one item.
///
/// Empty text parts are dropped: Gemini rejects an empty string, and a part
/// that carries nothing is noise in the payload. An item whose every part is
/// empty is an error, because there is nothing left to embed.
fn item_to_content(parts: &[EmbeddingPart]) -> std::result::Result<GeminiContent, CoreError> {
    let mut converted = Vec::with_capacity(parts.len());
    for part in parts {
        if part.is_empty() {
            continue;
        }
        converted.push(part_to_gemini(part)?);
    }
    if converted.is_empty() {
        return Err(CoreError::Validation(
            "embedding item carries no usable parts".into(),
        ));
    }
    Ok(GeminiContent {
        role: "user".to_string(),
        parts: converted,
    })
}

/// Translates the canonical request into the `batchEmbedContents` body.
///
/// # Errors
/// A media part that is not a `data:` URL, or an item with no usable parts.
pub fn serialize_gemini_embedding_request(
    req: &EmbeddingRequest,
    upstream_model: &str,
) -> std::result::Result<bytes::Bytes, CoreError> {
    let task = GeminiEmbedTask::from_model_alias(upstream_model);
    let output_dimensionality = req.dimensions;

    let mut requests = Vec::with_capacity(req.input.items().len());
    for item in req.input.items() {
        // Text and pre-tokenized ids both normalize into parts, so the request
        // builder only ever sees one shape. Ids are the exception: Gemini has no
        // way to accept them, and inventing a detokenizer would be worse than
        // refusing.
        let parts: Vec<EmbeddingPart> = match item {
            openproxy_types::embeddings::EmbeddingItem::Text(text) => {
                vec![EmbeddingPart::Text {
                    text: text.to_string(),
                }]
            }
            openproxy_types::embeddings::EmbeddingItem::Parts(parts) => parts.to_vec(),
            openproxy_types::embeddings::EmbeddingItem::Tokens(_) => {
                return Err(CoreError::Validation(
                    "gemini embeddings accept text and media parts, not pre-tokenized ids".into(),
                ));
            }
        };
        let model_path = if upstream_model.starts_with("models/") {
            upstream_model.to_string()
        } else {
            format!("models/{upstream_model}")
        };
        requests.push(GeminiEmbedRequest {
            model: model_path,
            content: item_to_content(&parts)?,
            task_type: task.as_str(),
            output_dimensionality,
        });
    }

    serde_json::to_vec(&GeminiEmbedBatch { requests })
        .map(bytes::Bytes::from)
        .map_err(|e| CoreError::Validation(format!("gemini embeddings serialize failed: {e}")))
}

/// Reads one vector out of either Gemini envelope.
///
/// `batchEmbedContents` answers `{"embeddings":[{"values":[...]}, ...]}` and
/// `embedContent` answers `{"embedding":{"values":[...]}}`. Both are accepted so
/// the translator does not depend on which URL happened to be called.
fn read_vector(entry: &serde_json::Value) -> std::result::Result<Vec<f32>, CoreError> {
    let values = entry
        .get("values")
        .or_else(|| entry.get("embedding").and_then(|e| e.get("values")))
        .ok_or_else(|| {
            CoreError::Validation("gemini embeddings: response carries no values".into())
        })?;
    serde_json::from_value(values.clone())
        .map_err(|e| CoreError::Validation(format!("gemini embeddings: bad values: {e}")))
}

/// Translates a Gemini embeddings response into the canonical shape.
///
/// # Errors
/// The body carries neither envelope, or a vector is not an array of numbers.
pub fn deserialize_gemini_embedding_response(
    response_body: serde_json::Value,
) -> std::result::Result<EmbeddingResponse, CoreError> {
    let entries: Vec<&serde_json::Value> =
        if let Some(list) = response_body.get("embeddings").and_then(|v| v.as_array()) {
            list.iter().collect()
        } else if let Some(single) = response_body.get("embedding") {
            vec![single]
        } else {
            return Err(CoreError::Validation(
                "gemini embeddings: response has neither `embeddings` nor `embedding`".into(),
            ));
        };

    let data = entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            read_vector(entry).map(|values| EmbeddingObject {
                object: "embedding".to_string(),
                embedding: EmbeddingVector::Floats(values.into_boxed_slice()),
                index,
            })
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;

    Ok(EmbeddingResponse {
        object: "list".to_string(),
        data: data.into(),
        // Gemini does not echo the model, and the caller asked for the alias it
        // sent, not the upstream name it was routed to.
        model: String::new(),
        usage: EmbeddingUsage::default(),
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/adapters__gemini__embeddings.rs"]
mod tests;
