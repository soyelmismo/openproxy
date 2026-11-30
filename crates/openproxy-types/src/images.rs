use serde::{Deserialize, Serialize};

/// Request payload for image generation (`POST /v1/images/generations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageGenerationRequest {
    pub prompt: String,
    #[serde(default = "default_image_model")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_compression: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_images: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative_prompt: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_string_or_vec_opt"
    )]
    pub post_processing: Option<Box<[String]>>,
}

fn deserialize_string_or_vec_opt<'de, D>(deserializer: D) -> Result<Option<Box<[String]>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringOrVecVisitor;

    impl<'de> serde::de::Visitor<'de> for StringOrVecVisitor {
        type Value = Option<Box<[String]>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a string, a list of strings, or null")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let list: Vec<String> = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            Ok((!list.is_empty()).then(|| list.into_boxed_slice()))
        }

        fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let list = collect_non_empty_seq(seq)?;
            Ok((!list.is_empty()).then_some(list))
        }
    }

    deserializer.deserialize_option(StringOrVecVisitor)
}

fn collect_non_empty_seq<'de, A>(mut seq: A) -> Result<Box<[String]>, A::Error>
where
    A: serde::de::SeqAccess<'de>,
{
    let mut list = Vec::new();
    while let Some(elem) = seq.next_element::<String>()? {
        let trimmed = elem.trim();
        if !trimmed.is_empty() {
            list.push(trimmed.to_string());
        }
    }
    Ok(list.into_boxed_slice())
}

fn default_image_model() -> String {
    "dall-e-2".to_string()
}

/// Request payload for image edits / variations (`POST /v1/images/edits`, `POST /v1/images/variations`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImageEditRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default = "default_image_model")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_compression: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_fidelity: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_string_or_vec_opt"
    )]
    pub post_processing: Option<Box<[String]>>,
}

/// An individual generated image in the response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImageData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b64_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
}

/// Token usage breakdown returned by GPT Image models (`gpt-image-1`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImageUsageInputTokensDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_tokens: Option<u32>,
}

/// Token usage reported in [`ImageGenerationResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImageUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens_details: Option<ImageUsageInputTokensDetails>,
}

/// Response payload for image generation (`POST /v1/images/generations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageGenerationResponse {
    pub created: i64,
    pub data: Box<[ImageData]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ImageUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
}

/// Async submit response from AI Horde `/generate/async` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HordeAsyncSubmitResponse {
    pub id: Option<String>,
    pub message: Option<String>,
    pub error: Option<String>,
}

/// Status check response from AI Horde `/generate/check/{id}` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HordeCheckResponse {
    pub done: Option<bool>,
    pub finished: Option<u32>,
    pub faulted: Option<bool>,
    pub wait_time: Option<u32>,
    pub queue_position: Option<u32>,
    pub error: Option<String>,
}

/// Generated image artifact descriptor within [`HordeStatusResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HordeGenerationItem {
    pub worker_id: Option<String>,
    pub worker_name: Option<String>,
    pub model: Option<String>,
    pub state: Option<String>,
    pub img: Option<String>,
    pub censored: Option<bool>,
}

/// Full job status and result response from AI Horde `/generate/status/{id}` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HordeStatusResponse {
    pub done: Option<bool>,
    pub faulted: Option<bool>,
    pub generations: Option<Vec<HordeGenerationItem>>,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_image_generation_request_serde() {
        let json_str =
            r#"{"prompt":"a cute cat","model":"dall-e-3","n":1,"size":"1024x1024","quality":"hd"}"#;
        let req: ImageGenerationRequest = serde_json::from_str(json_str).expect("deserialize");
        assert_eq!(req.prompt, "a cute cat");
        assert_eq!(req.model, "dall-e-3");
        assert_eq!(req.n, Some(1));
        assert_eq!(req.size.as_deref(), Some("1024x1024"));
        assert_eq!(req.quality.as_deref(), Some("hd"));
        assert_eq!(req.response_format, None);

        let serialized = serde_json::to_string(&req).expect("serialize");
        assert!(serialized.contains(r#""prompt":"a cute cat""#));
        assert!(serialized.contains(r#""model":"dall-e-3""#));
    }

    #[test]
    fn test_image_generation_extended_fields_serde() {
        let json_str = r#"{
            "prompt": "a futuristic city",
            "model": "flux-1",
            "aspect_ratio": "16:9",
            "seed": 42,
            "negative_prompt": "blurry, low quality"
        }"#;
        let req: ImageGenerationRequest = serde_json::from_str(json_str).expect("deserialize");
        assert_eq!(req.prompt, "a futuristic city");
        assert_eq!(req.model, "flux-1");
        assert_eq!(req.aspect_ratio.as_deref(), Some("16:9"));
        assert_eq!(req.seed, Some(42));
        assert_eq!(req.negative_prompt.as_deref(), Some("blurry, low quality"));

        let serialized = serde_json::to_string(&req).expect("serialize");
        assert!(serialized.contains(r#""aspect_ratio":"16:9""#));
        assert!(serialized.contains(r#""seed":42"#));
        assert!(serialized.contains(r#""negative_prompt":"blurry, low quality""#));
    }

    #[test]
    fn test_image_edit_request_serde() {
        let json_str = r#"{
            "prompt": "add a hat",
            "model": "dall-e-2",
            "n": 2,
            "size": "512x512",
            "response_format": "b64_json"
        }"#;
        let req: ImageEditRequest = serde_json::from_str(json_str).expect("deserialize");
        assert_eq!(req.prompt.as_deref(), Some("add a hat"));
        assert_eq!(req.model, "dall-e-2");
        assert_eq!(req.n, Some(2));
        assert_eq!(req.size.as_deref(), Some("512x512"));
        assert_eq!(req.response_format.as_deref(), Some("b64_json"));
    }

    #[test]
    fn test_image_generation_request_defaults() {
        let json_str = r#"{"prompt":"a dog"}"#;
        let req: ImageGenerationRequest = serde_json::from_str(json_str).expect("deserialize");
        assert_eq!(req.prompt, "a dog");
        assert_eq!(req.model, "dall-e-2");
        assert_eq!(req.n, None);
    }

    #[test]
    fn test_image_generation_response_serde() {
        let json_str = r#"{
            "created": 1589478378,
            "data": [
                {
                    "url": "https://example.com/image.png",
                    "revised_prompt": "a detailed cute cat"
                }
            ]
        }"#;
        let res: ImageGenerationResponse = serde_json::from_str(json_str).expect("deserialize");
        assert_eq!(res.created, 1589478378);
        assert_eq!(res.data.len(), 1);
        assert_eq!(
            res.data[0].url.as_deref(),
            Some("https://example.com/image.png")
        );
        assert_eq!(
            res.data[0].revised_prompt.as_deref(),
            Some("a detailed cute cat")
        );
        assert_eq!(res.data[0].b64_json, None);
    }

    #[test]
    fn test_image_post_processing_serde() {
        // Array format
        let json_arr = r#"{"prompt":"dragon","post_processing":["RealESRGAN_x4plus","GFPGAN"]}"#;
        let req_arr: ImageGenerationRequest =
            serde_json::from_str(json_arr).expect("deserialize array");
        assert_eq!(
            req_arr.post_processing,
            Some(vec!["RealESRGAN_x4plus".to_string(), "GFPGAN".to_string()].into_boxed_slice())
        );

        // Comma-separated string format
        let json_str =
            r#"{"prompt":"dragon","post_processing":"RealESRGAN_x4plus, GFPGAN, CodeFormers"}"#;
        let req_str: ImageGenerationRequest =
            serde_json::from_str(json_str).expect("deserialize string");
        assert_eq!(
            req_str.post_processing,
            Some(
                vec![
                    "RealESRGAN_x4plus".to_string(),
                    "GFPGAN".to_string(),
                    "CodeFormers".to_string()
                ]
                .into_boxed_slice()
            )
        );

        // Null / omitted
        let json_none = r#"{"prompt":"dragon"}"#;
        let req_none: ImageGenerationRequest =
            serde_json::from_str(json_none).expect("deserialize none");
        assert_eq!(req_none.post_processing, None);
    }

    #[test]
    fn test_horde_responses_serde() {
        let async_json = r#"{"id":"job_123","message":"Job queued","error":null}"#;
        let async_res: HordeAsyncSubmitResponse =
            serde_json::from_str(async_json).expect("deserialize async submit");
        assert_eq!(async_res.id.as_deref(), Some("job_123"));
        assert_eq!(async_res.message.as_deref(), Some("Job queued"));
        assert_eq!(async_res.error, None);

        let check_json = r#"{"done":false,"finished":1,"faulted":false,"wait_time":10,"queue_position":2,"error":null}"#;
        let check_res: HordeCheckResponse =
            serde_json::from_str(check_json).expect("deserialize check");
        assert_eq!(check_res.done, Some(false));
        assert_eq!(check_res.finished, Some(1));
        assert_eq!(check_res.wait_time, Some(10));
        assert_eq!(check_res.queue_position, Some(2));

        let status_json = r#"{
            "done": true,
            "faulted": false,
            "generations": [
                {
                    "worker_id": "worker_1",
                    "worker_name": "gpu_node",
                    "model": "SDXL",
                    "state": "ok",
                    "img": "https://horde.example.com/img.png",
                    "censored": false
                }
            ],
            "error": null
        }"#;
        let status_res: HordeStatusResponse =
            serde_json::from_str(status_json).expect("deserialize status");
        assert_eq!(status_res.done, Some(true));
        assert_eq!(status_res.faulted, Some(false));
        let gens = status_res.generations.as_ref().expect("generations list");
        assert_eq!(gens.len(), 1);
        assert_eq!(gens[0].worker_id.as_deref(), Some("worker_1"));
        assert_eq!(gens[0].model.as_deref(), Some("SDXL"));
        assert_eq!(gens[0].censored, Some(false));

        let reserialized = serde_json::to_string(&status_res).expect("serialize status");
        assert!(reserialized.contains(r#""done":true"#));
        assert!(reserialized.contains(r#""worker_id":"worker_1""#));
    }

    #[test]
    fn test_gpt_image_1_fields_serde() {
        let gen_json = r#"{
            "prompt": "a logo",
            "model": "gpt-image-1",
            "quality": "high",
            "output_format": "webp",
            "output_compression": 85,
            "background": "transparent",
            "moderation": "low"
        }"#;
        let gen_req: ImageGenerationRequest =
            serde_json::from_str(gen_json).expect("deserialize gen");
        assert_eq!(gen_req.output_format.as_deref(), Some("webp"));
        assert_eq!(gen_req.output_compression, Some(85));
        assert_eq!(gen_req.background.as_deref(), Some("transparent"));
        assert_eq!(gen_req.moderation.as_deref(), Some("low"));
        let gen_ser = serde_json::to_string(&gen_req).expect("serialize gen");
        assert!(gen_ser.contains(r#""output_format":"webp""#));
        assert!(gen_ser.contains(r#""output_compression":85"#));
        assert!(gen_ser.contains(r#""background":"transparent""#));
        assert!(gen_ser.contains(r#""moderation":"low""#));

        let edit_json = r#"{
            "prompt": "remove background",
            "model": "gpt-image-1",
            "quality": "medium",
            "output_format": "png",
            "output_compression": 90,
            "background": "transparent",
            "moderation": "auto"
        }"#;
        let edit_req: ImageEditRequest = serde_json::from_str(edit_json).expect("deserialize edit");
        assert_eq!(edit_req.quality.as_deref(), Some("medium"));
        assert_eq!(edit_req.output_format.as_deref(), Some("png"));
        assert_eq!(edit_req.output_compression, Some(90));
        assert_eq!(edit_req.background.as_deref(), Some("transparent"));
        assert_eq!(edit_req.moderation.as_deref(), Some("auto"));
    }

    #[test]
    fn test_image_generation_response_with_usage_and_metadata_serde() {
        let json_str = r#"{
            "created": 1713833628,
            "data": [{"b64_json": "AAAA"}],
            "background": "transparent",
            "output_format": "png",
            "quality": "high",
            "size": "1024x1024",
            "usage": {
                "total_tokens": 100,
                "input_tokens": 50,
                "output_tokens": 50,
                "input_tokens_details": {
                    "text_tokens": 10,
                    "image_tokens": 40
                }
            }
        }"#;
        let res: ImageGenerationResponse = serde_json::from_str(json_str).expect("deserialize");
        assert_eq!(res.background.as_deref(), Some("transparent"));
        assert_eq!(res.output_format.as_deref(), Some("png"));
        assert_eq!(res.quality.as_deref(), Some("high"));
        assert_eq!(res.size.as_deref(), Some("1024x1024"));
        let usage = res.usage.as_ref().expect("usage present");
        assert_eq!(usage.total_tokens, Some(100));
        assert_eq!(usage.input_tokens, Some(50));
        assert_eq!(usage.output_tokens, Some(50));
        let details = usage
            .input_tokens_details
            .as_ref()
            .expect("details present");
        assert_eq!(details.text_tokens, Some(10));
        assert_eq!(details.image_tokens, Some(40));

        let serialized = serde_json::to_string(&res).expect("serialize");
        assert!(serialized.contains(r#""input_tokens":50"#));
        assert!(serialized.contains(r#""output_tokens":50"#));
        assert!(serialized.contains(r#""background":"transparent""#));
    }

    #[test]
    fn test_image_requests_safety_stream_and_input_fidelity_serde() {
        let gen_json = r#"{
            "prompt": "a sunset",
            "model": "gpt-image-1",
            "safety_identifier": "user_hash_123",
            "stream": true,
            "partial_images": 2
        }"#;
        let gen_req: ImageGenerationRequest =
            serde_json::from_str(gen_json).expect("deserialize gen");
        assert_eq!(gen_req.safety_identifier.as_deref(), Some("user_hash_123"));
        assert_eq!(gen_req.stream, Some(true));
        assert_eq!(gen_req.partial_images, Some(2));

        let edit_json = r#"{
            "prompt": "keep face",
            "model": "gpt-image-1",
            "input_fidelity": "high"
        }"#;
        let edit_req: ImageEditRequest = serde_json::from_str(edit_json).expect("deserialize edit");
        assert_eq!(edit_req.input_fidelity.as_deref(), Some("high"));
    }
}
