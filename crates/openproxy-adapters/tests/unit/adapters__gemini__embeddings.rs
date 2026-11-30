use super::*;
use openproxy_types::embeddings::{EmbeddingBatchItem, EmbeddingInput};

fn request(input: EmbeddingInput, dimensions: Option<u32>) -> EmbeddingRequest {
    EmbeddingRequest {
        model: "gemini-embedding-2".into(),
        input,
        encoding_format: None,
        dimensions,
        user: None,
    }
}

fn text_part(text: &str) -> EmbeddingPart {
    EmbeddingPart::Text {
        text: text.to_string(),
    }
}

fn image_part(url: &str) -> EmbeddingPart {
    EmbeddingPart::Image {
        url: url.to_string(),
    }
}

#[test]
fn task_side_follows_the_model_alias() {
    assert_eq!(
        GeminiEmbedTask::from_model_alias("gemini-embedding-2"),
        GeminiEmbedTask::Query
    );
    assert_eq!(
        GeminiEmbedTask::from_model_alias("gemini-embedding-2-doc"),
        GeminiEmbedTask::Document
    );
    // Same fragile-by-design convention the native engine uses.
    assert_eq!(
        GeminiEmbedTask::from_model_alias("my-doc-model"),
        GeminiEmbedTask::Document
    );
}

#[test]
fn text_becomes_a_batch_request_with_the_query_task() {
    let req = request(EmbeddingInput::Single("hola mundo".into()), Some(768));
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let requests = val["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["model"], "models/gemini-embedding-2");
    assert_eq!(requests[0]["taskType"], "RETRIEVAL_QUERY");
    assert_eq!(requests[0]["outputDimensionality"], 768);
    assert_eq!(requests[0]["content"]["role"], "user");
    assert_eq!(requests[0]["content"]["parts"][0]["text"], "hola mundo");
}

#[test]
fn doc_alias_switches_the_task_type() {
    let req = request(EmbeddingInput::Single("corpus".into()), None);
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2-doc").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(val["requests"][0]["taskType"], "RETRIEVAL_DOCUMENT");
    // Omitted rather than sent as null, which Gemini rejects.
    assert!(val["requests"][0].get("outputDimensionality").is_none());
}

#[test]
fn mixed_parts_keep_their_order_in_one_item() {
    let req = request(
        EmbeddingInput::Parts(Box::new([
            text_part("describe this"),
            image_part("data:image/png;base64,QUJD"),
        ])),
        None,
    );
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let parts = val["requests"][0]["content"]["parts"].as_array().unwrap();

    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["text"], "describe this");
    assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
    assert_eq!(parts[1]["inlineData"]["data"], "QUJD");
}

#[test]
fn plain_text_input_is_not_rejected() {
    // Regression: the first cut only accepted `Parts`, so every existing
    // text-only caller failed. Text is the common case and must survive.
    let req = request(EmbeddingInput::Single("hola mundo".into()), None);
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        val["requests"][0]["content"]["parts"][0]["text"],
        "hola mundo"
    );
}

#[test]
fn an_array_of_strings_becomes_one_request_each() {
    let req = request(
        EmbeddingInput::Array(Box::new(["one".to_string(), "two".to_string()])),
        None,
    );
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let requests = val["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["content"]["parts"][0]["text"], "one");
    assert_eq!(requests[1]["content"]["parts"][0]["text"], "two");
}

#[test]
fn a_document_part_travels_as_inline_data() {
    // Gemini reads a PDF through the same inline_data slot as an image, so
    // the only difference is the MIME type the canonical part carries.
    let req = request(
        EmbeddingInput::Parts(Box::new([EmbeddingPart::Document {
            url: "data:application/pdf;base64,JVBERi0xLjQK".to_string(),
        }])),
        None,
    );
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let part = &val["requests"][0]["content"]["parts"][0];
    assert_eq!(part["inlineData"]["mimeType"], "application/pdf");
    assert_eq!(part["inlineData"]["data"], "JVBERi0xLjQK");
}

#[test]
fn each_batch_item_becomes_its_own_request() {
    // A bare string and an array of parts in the same batch: the shape a
    // corpus with both plain paragraphs and scanned pages produces.
    let items: Box<[EmbeddingBatchItem]> = Box::new([
        EmbeddingBatchItem::from_str_item("one"),
        EmbeddingBatchItem::from_parts(vec![
            text_part("two"),
            image_part("data:image/png;base64,QUJD"),
        ]),
    ]);
    let req = request(EmbeddingInput::PartArrays(items), None);
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let requests = val["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["content"]["parts"][0]["text"], "one");
    assert_eq!(requests[1]["content"]["parts"][0]["text"], "two");
    assert_eq!(
        requests[1]["content"]["parts"][1]["inlineData"]["mimeType"],
        "image/png"
    );
}

#[test]
fn a_remote_url_is_rejected_not_silently_mangled() {
    let req = request(
        EmbeddingInput::Parts(Box::new([image_part("https://example.com/a.png")])),
        None,
    );
    let err = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("remote reference"), "{msg}");
    assert!(msg.contains("data: URL"), "{msg}");
}

#[test]
fn empty_text_parts_are_dropped_but_the_item_survives() {
    let req = request(
        EmbeddingInput::Parts(Box::new([
            text_part(""),
            image_part("data:image/png;base64,QUJD"),
        ])),
        None,
    );
    let body = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let parts = val["requests"][0]["content"]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 1);
    assert!(parts[0].get("inlineData").is_some());
}

#[test]
fn an_item_with_only_empty_parts_is_an_error() {
    let req = request(EmbeddingInput::Parts(Box::new([text_part("")])), None);
    let err = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap_err();
    assert!(err.to_string().contains("no usable parts"), "{err}");
}

#[test]
fn pretokenized_ids_are_rejected() {
    let req = request(EmbeddingInput::Tokens(Box::new([1, 2, 3])), None);
    let err = serialize_gemini_embedding_request(&req, "gemini-embedding-2").unwrap_err();
    assert!(err.to_string().contains("pre-tokenized"), "{err}");
}

#[test]
fn batch_response_becomes_the_canonical_list() {
    let body = serde_json::json!({
        "embeddings": [
            {"values": [0.1, 0.2]},
            {"values": [0.3, 0.4]},
        ]
    });
    let resp = deserialize_gemini_embedding_response(body).unwrap();
    assert_eq!(resp.object, "list");
    assert_eq!(resp.data.len(), 2);
    assert_eq!(resp.data[0].index, 0);
    assert_eq!(resp.data[1].index, 1);
    let openproxy_types::embeddings::EmbeddingVector::Floats(v) = &resp.data[0].embedding else {
        panic!("expected floats");
    };
    assert_eq!(&**v, &[0.1, 0.2]);
}

#[test]
fn singular_response_is_also_understood() {
    let body = serde_json::json!({"embedding": {"values": [1.0, 2.0, 3.0]}});
    let resp = deserialize_gemini_embedding_response(body).unwrap();
    assert_eq!(resp.data.len(), 1);
    let openproxy_types::embeddings::EmbeddingVector::Floats(v) = &resp.data[0].embedding else {
        panic!("expected floats");
    };
    assert_eq!(&**v, &[1.0, 2.0, 3.0]);
}

#[test]
fn a_response_with_no_vector_is_an_error() {
    let body = serde_json::json!({"error": {"code": 400}});
    let err = deserialize_gemini_embedding_response(body).unwrap_err();
    assert!(
        err.to_string()
            .contains("neither `embeddings` nor `embedding`"),
        "{err}"
    );
}
