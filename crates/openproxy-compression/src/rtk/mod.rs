//! RTK (Reduced Token Kit) — Command-aware compression engine.
//!
//! Detecta el tipo de comando CLI en el contenido del mensaje y aplica
//! filtros declarativos para eliminar ruido, deduplicar y truncar.

pub mod command_detector;
pub mod line_filter;
pub mod smart_truncate;

pub use line_filter::{RTK_RULES, RtkCommandRule};

use std::borrow::Cow;

use crate::visitor::mutate_message_text;
use line_filter::{apply_line_filter, get_builtin_filter, get_generic_filter};
use openproxy_types::OpenAIMessage;

/// Aplica compresión RTK a los mensajes. Retorna las técnicas aplicadas.
///
/// Each builtin filter and the generic filter are looked up from
/// `std::sync::LazyLock` statics (built once at first use, then shared
/// via `&'static CompiledFilter`). `apply_line_filter` returns
/// `Vec<&'static str>` rule names — converted to `Vec<String>` at this
/// boundary to preserve the `Vec<String>` API expected by
/// `compression::apply_compression`.
fn compress_with_filter(
    content_str: &str,
    filter: &line_filter::CompiledFilter,
    techniques: &mut Vec<String>,
) -> Option<String> {
    let (filtered, rules) = apply_line_filter(content_str, filter);
    match filtered {
        Cow::Owned(s) => {
            techniques.extend(rules.into_iter().map(String::from));
            Some(s)
        }
        Cow::Borrowed(_) => None,
    }
}

fn is_protected_rtk_content(content_str: &str) -> bool {
    let trimmed = content_str.trim_start();
    if trimmed.starts_with("#schema:")
        || trimmed.starts_with("[#crushed:")
        || trimmed.starts_with("[#diff_compressed:")
        || trimmed.starts_with("[#log_compressed:")
    {
        return true;
    }
    if content_str.contains("```") {
        return true;
    }
    if crate::text_search::is_valid_json_document(content_str) {
        return true;
    }
    false
}

fn compress_rtk_content(
    content_str: &str,
    is_tool: bool,
    techniques: &mut Vec<String>,
) -> Option<String> {
    if content_str.len() < 20
        || content_str.trim().is_empty()
        || is_protected_rtk_content(content_str)
    {
        return None;
    }

    let detected_id = command_detector::detect_id(content_str);
    if detected_id != "unknown"
        && let Some(filter) = get_builtin_filter(detected_id)
        && let Some(filtered) = compress_with_filter(content_str, filter, techniques)
    {
        return Some(filtered);
    }

    if is_tool {
        return compress_with_filter(content_str, get_generic_filter(), techniques);
    }

    // For free-form user prompts that did not match a known CLI output, never run
    // the generic truncating filter; only strip raw ANSI escape sequences if present.
    if let Cow::Owned(cleaned) = crate::text_search::strip_ansi_csi(content_str) {
        techniques.push(String::from("rtk:generic:strip_ansi"));
        return Some(cleaned);
    }

    None
}

fn process_rtk_message(msg: &mut OpenAIMessage, all_techniques: &mut Vec<String>) {
    let is_tool = match msg.role.as_str() {
        "tool" => true,
        "user" => false,
        _ => return,
    };

    mutate_message_text(msg, |text| {
        compress_rtk_content(text, is_tool, all_techniques)
    });
}

pub(crate) fn apply_rtk_skipping(msgs: &mut [OpenAIMessage], skip: &[bool]) -> Vec<String> {
    let mut all_techniques: Vec<String> = Vec::new();
    for (idx, msg) in msgs.iter_mut().enumerate() {
        if skip.get(idx).copied().unwrap_or(false) {
            continue;
        }
        process_rtk_message(msg, &mut all_techniques);
    }
    all_techniques
}

/// Aplica compresión RTK a los mensajes. Retorna las técnicas aplicadas.
///
/// Each builtin filter and the generic filter are looked up from
/// `std::sync::LazyLock` statics (built once at first use, then shared
/// via `&'static CompiledFilter`). `apply_line_filter` returns
/// `Vec<&'static str>` rule names — converted to `Vec<String>` at this
/// boundary to preserve the `Vec<String>` API expected by
/// `compression::apply_compression`.
pub fn apply_rtk(msgs: &mut [OpenAIMessage]) -> Vec<String> {
    let mut all_techniques: Vec<String> = Vec::new();
    for msg in msgs {
        process_rtk_message(msg, &mut all_techniques);
    }
    all_techniques
}

#[cfg(test)]
#[path = "../../tests/unit/rtk.rs"]
mod tests;
