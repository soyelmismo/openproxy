use super::*;
use openproxy_types::embeddings::EmbeddingInput;

fn sample_req() -> EmbeddingRequest {
    EmbeddingRequest {
        model: "text-embedding-3-small".into(),
        input: EmbeddingInput::Single("hello".into()),
        encoding_format: None,
        dimensions: None,
        user: None,
    }
}

#[test]
fn test_validate_embedding_request_accepts_valid_formats() {
    for fmt in [None, Some("float".to_string()), Some("base64".to_string())] {
        let mut req = sample_req();
        req.encoding_format = fmt;
        assert!(validate_embedding_request(&req).is_ok());
    }
}

#[test]
fn test_validate_embedding_request_rejects_invalid_encoding_format() {
    let mut req = sample_req();
    req.encoding_format = Some("int8".to_string());
    let err = validate_embedding_request(&req).unwrap_err();
    assert!(err.to_string().contains("encoding_format"));
}

#[test]
fn test_validate_embedding_request_rejects_zero_dimensions() {
    let mut req = sample_req();
    req.dimensions = Some(0);
    let err = validate_embedding_request(&req).unwrap_err();
    assert!(err.to_string().contains("dimensions"));
}
