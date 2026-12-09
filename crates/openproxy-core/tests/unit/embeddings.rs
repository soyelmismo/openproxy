use super::*;
use openproxy_db as core_db;
use openproxy_types::ids::ProviderId;
use std::path::PathBuf;

fn fresh_pool() -> (core_db::DbPool, PathBuf) {
    let pool =
        core_db::DbPool::test_pool_with_prefix("openproxy-embedding-test").expect("open pool");
    let path = pool.path().to_path_buf();
    (pool, path)
}

#[test]
fn test_resolve_embedding_targets_not_found() {
    let (pool, _dir) = fresh_pool();
    let plan = RoutingPlan::NotFound {
        model: "nonexistent-model".into(),
        hint: None,
    };
    let res = resolve_embedding_targets(&pool, plan, "nonexistent-model", None, Instant::now());
    assert!(matches!(
        res,
        Err(openproxy_types::CoreError::ModelNotFound { .. })
    ));
}

#[test]
fn test_record_embedding_usage_row() {
    let (pool, _dir) = fresh_pool();
    let provider = ProviderId::new("openai");
    record_unary_usage(
        &pool,
        &UnaryUsageArgs::builder(&provider, "text-embedding-3-small", EndpointKind::Embedding)
            .prompt_tokens(Some(8))
            .status_code(200)
            .total_ms(85)
            .build(),
    );

    let r = pool.reader();
    let count: i64 = r
        .query_row(
            "SELECT COUNT(*) FROM usage WHERE endpoint_kind = 'embedding' AND prompt_tokens = 8",
            [],
            |row| row.get(0),
        )
        .expect("query usage");
    assert_eq!(count, 1);
}

#[test]
fn test_finalize_embedding_response_fills_empty_model_and_encodes_base64() {
    use base64::Engine as _;
    use openproxy_types::embeddings::{
        EmbeddingInput, EmbeddingObject, EmbeddingUsage, EmbeddingVector,
    };

    let req = EmbeddingRequest {
        model: "gemini-embedding-2".into(),
        input: EmbeddingInput::Single("hello".into()),
        encoding_format: Some("base64".into()),
        dimensions: None,
        user: None,
    };
    let raw = EmbeddingResponse {
        object: "list".into(),
        data: vec![EmbeddingObject {
            object: "embedding".into(),
            embedding: EmbeddingVector::Floats(vec![1.0_f32, -2.5_f32].into_boxed_slice()),
            index: 0,
        }]
        .into_boxed_slice(),
        model: String::new(),
        usage: EmbeddingUsage::default(),
    };

    let finalized = finalize_embedding_response(raw, &req, false);
    assert_eq!(finalized.model, "gemini-embedding-2");
    let EmbeddingVector::Base64(b64) = &finalized.data[0].embedding else {
        panic!("expected base64 embedding vector");
    };
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .expect("valid base64");
    assert_eq!(decoded.len(), 8);
    assert_eq!(f32::from_le_bytes(decoded[0..4].try_into().unwrap()), 1.0);
    assert_eq!(f32::from_le_bytes(decoded[4..8].try_into().unwrap()), -2.5);
}

#[test]
fn test_finalize_embedding_response_decodes_base64_when_float_requested() {
    use openproxy_types::embeddings::{
        EmbeddingInput, EmbeddingObject, EmbeddingUsage, EmbeddingVector,
    };

    let encoded = encode_floats_base64(&[1.0_f32, -2.5_f32], false);
    let req = EmbeddingRequest {
        model: "text-embedding-3-small".into(),
        input: EmbeddingInput::Single("hello".into()),
        encoding_format: Some("float".into()),
        dimensions: None,
        user: None,
    };
    let raw = EmbeddingResponse {
        object: "list".into(),
        data: vec![EmbeddingObject {
            object: "embedding".into(),
            embedding: EmbeddingVector::Base64(encoded),
            index: 0,
        }]
        .into_boxed_slice(),
        model: "text-embedding-3-small".into(),
        usage: EmbeddingUsage::default(),
    };

    let finalized = finalize_embedding_response(raw, &req, true);
    let EmbeddingVector::Floats(floats) = &finalized.data[0].embedding else {
        panic!("expected float embedding vector");
    };
    assert_eq!(&**floats, &[1.0_f32, -2.5_f32]);
}

#[test]
fn test_zdr_guard_wipes_embedding_request_on_drop() {
    use openproxy_types::embeddings::EmbeddingInput;
    use std::sync::{Arc, Mutex};

    let observed = Arc::new(Mutex::new(String::new()));
    let observed_clone = Arc::clone(&observed);
    {
        let req = EmbeddingRequest {
            model: "text-embedding-3-small".into(),
            input: EmbeddingInput::Single("top-secret-user-prompt".into()),
            encoding_format: None,
            dimensions: None,
            user: Some("user-42".into()),
        };
        let _guard = crate::unary::ZeroizeGuard::new(req, true, move |r| {
            openproxy_types::zdr::zeroize_embedding_request(r);
            if let EmbeddingInput::Single(ref s) = r.input {
                *observed_clone.lock().unwrap() = s.clone();
            }
        });
    }
    assert!(
        observed.lock().unwrap().is_empty(),
        "ZeroizeGuard must wipe EmbeddingRequest on drop when zdr=true"
    );
}

#[test]
fn test_finalize_embedding_response_zdr_converts_and_replaces_vectors() {
    use openproxy_types::embeddings::{
        EmbeddingInput, EmbeddingObject, EmbeddingUsage, EmbeddingVector,
    };

    let req_b64 = EmbeddingRequest {
        model: "text-embedding-3-small".into(),
        input: EmbeddingInput::Single("sensitive".into()),
        encoding_format: Some("base64".into()),
        dimensions: None,
        user: None,
    };
    let resp_floats = EmbeddingResponse {
        object: "list".into(),
        data: vec![EmbeddingObject {
            object: "embedding".into(),
            embedding: EmbeddingVector::Floats(vec![0.25_f32, -0.5_f32].into_boxed_slice()),
            index: 0,
        }]
        .into_boxed_slice(),
        model: String::new(),
        usage: EmbeddingUsage::default(),
    };
    let converted_b64 = finalize_embedding_response(resp_floats, &req_b64, true);
    assert_eq!(converted_b64.model, "text-embedding-3-small");
    assert!(matches!(
        converted_b64.data[0].embedding,
        EmbeddingVector::Base64(_)
    ));

    let req_float = EmbeddingRequest {
        encoding_format: Some("float".into()),
        ..req_b64
    };
    let roundtripped = finalize_embedding_response(converted_b64, &req_float, true);
    match &roundtripped.data[0].embedding {
        EmbeddingVector::Floats(vals) => assert_eq!(&**vals, &[0.25_f32, -0.5_f32]),
        other => panic!("expected Floats after ZDR decode, got {other:?}"),
    }
}
