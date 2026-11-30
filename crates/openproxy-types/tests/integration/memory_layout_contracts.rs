//! Memory layout and zero-copy allocation regression contracts for `openproxy-types`.

use openproxy_types::{
    CoreError, EmbeddingPart, ResolvedTarget, ResponsesInputItem, redaction::sanitize_error_message,
};
use serde_json::json;

#[test]
fn hot_type_size_of_contracts() {
    let responses_item_size = std::mem::size_of::<ResponsesInputItem>();
    assert!(
        responses_item_size <= 80,
        "ResponsesInputItem grew to {responses_item_size} bytes (budget <= 80)"
    );

    let resolved_target_size = std::mem::size_of::<ResolvedTarget>();
    assert!(
        resolved_target_size <= 576,
        "ResolvedTarget grew to {resolved_target_size} bytes (budget <= 576)"
    );

    let core_error_size = std::mem::size_of::<CoreError>();
    assert!(
        core_error_size <= 128,
        "CoreError grew to {core_error_size} bytes (budget <= 128)"
    );
}

#[test]
fn sanitize_error_message_shrinks_oversized_owned_buffer_after_truncation() {
    let mut raw = String::with_capacity(64 * 1024 + 64);
    raw.push_str("upstream failed with key sk-1234567890abcdef1234567890 ");
    for _ in 0..(64 * 1024) {
        raw.push('x');
    }

    let sanitized = sanitize_error_message(&raw);
    assert!(sanitized.contains("sk-[REDACTED]"));
    assert!(sanitized.ends_with("...[truncated]"));
    assert!(
        sanitized.capacity() <= sanitized.len() * 2 + 64,
        "truncated owned buffer kept excessive capacity: cap={} len={}",
        sanitized.capacity(),
        sanitized.len()
    );
}

#[test]
fn embedding_part_from_value_owned_moves_media_and_text_without_data_loss() {
    let image_val = json!({
        "type": "image_url",
        "image_url": {
            "url": "data:image/png;base64,AAAA"
        }
    });
    let image_part =
        EmbeddingPart::from_value_owned(image_val).expect("image_url part should parse");
    assert_eq!(
        image_part,
        EmbeddingPart::Image {
            url: "data:image/png;base64,AAAA".to_string()
        }
    );

    let text_obj = json!({
        "type": "text",
        "text": "hello multimodal embedding"
    });
    let text_part = EmbeddingPart::from_value_owned(text_obj).expect("text object should parse");
    assert_eq!(
        text_part,
        EmbeddingPart::Text {
            text: "hello multimodal embedding".to_string()
        }
    );

    let bare_text =
        EmbeddingPart::from_value_owned(json!("plain text")).expect("bare string should parse");
    assert_eq!(
        bare_text,
        EmbeddingPart::Text {
            text: "plain text".to_string()
        }
    );
}
