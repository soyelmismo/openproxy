use super::super::{
    AccountId, AppState, ModelRowId, adapters, core_accounts, core_models, core_oauth,
    core_providers,
};
use super::TestResult;

pub fn test_error_result(row_id: i64, status: u16, err_msg: &str) -> TestResult {
    let redacted = openproxy_core::cost::redact_error_msg(err_msg);
    TestResult {
        row_id,
        status,
        elapsed_ms: 0,
        error_msg: Some(redacted.clone()),
        skipped: true,
        skip_reason: Some(redacted),
    }
}

pub async fn load_model_for_test(
    s: &AppState,
    model_row_id: i64,
) -> Result<core_models::Model, TestResult> {
    match s
        .db_pool()
        .spawn_read(move |r| core_models::get_by_row_id(r, ModelRowId(model_row_id)))
        .await
    {
        Ok(Some(mut m)) => {
            let inferred_type =
                openproxy_types::capabilities::infer_model_type(m.model_id.as_str());
            let effective_type = openproxy_types::capabilities::resolve_effective_model_type(
                &m.model_type,
                m.custom,
                inferred_type,
            );
            if m.model_type.as_ref() != effective_type {
                m.model_type = effective_type.to_string().into_boxed_str();
            }
            Ok(m)
        }
        Ok(None) => Err(test_error_result(
            model_row_id,
            404,
            &format!("model lookup failed: row_id={model_row_id}"),
        )),
        Err(e) => Err(test_error_result(
            model_row_id,
            e.http_status(),
            &format!("model lookup failed: {e}"),
        )),
    }
}

pub fn resolve_effective_target_format(
    format: adapters::AdapterFormat,
    fallback: openproxy_core::models::TargetFormat,
) -> openproxy_core::models::TargetFormat {
    match format {
        adapters::AdapterFormat::Openai => openproxy_core::models::TargetFormat::Openai,
        adapters::AdapterFormat::Anthropic => openproxy_core::models::TargetFormat::Anthropic,
        adapters::AdapterFormat::Mixed => fallback,
        adapters::AdapterFormat::Gemini => openproxy_core::models::TargetFormat::Gemini,
        adapters::AdapterFormat::Responses => openproxy_core::models::TargetFormat::Responses,
        adapters::AdapterFormat::Atomesus => openproxy_core::models::TargetFormat::Atomesus,
        adapters::AdapterFormat::CommandCodeGo => {
            openproxy_core::models::TargetFormat::CommandCodeGo
        }
        adapters::AdapterFormat::SystemOne => openproxy_core::models::TargetFormat::SystemOne,
        adapters::AdapterFormat::Devin => openproxy_core::models::TargetFormat::Devin,
    }
}

/// Pick the account an ad-hoc test should run against.
///
/// Filtering is the same for every provider because the exhausted-skip
/// decision is centralised in
/// [`openproxy_pipeline::quotas::account_is_exhausted_for_model`]: a paused or
/// depleted account is skipped before the adapter is ever called, so the test
/// reproduces what production routing would have done instead of spending a
/// request on an account that cannot answer it.
pub fn select_account_candidate(
    accounts_list: &[core_accounts::Account],
    model: &str,
) -> Option<AccountId> {
    let usable = accounts_list
        .iter()
        .filter(|a| a.active)
        .filter(|a| !openproxy_pipeline::quotas::account_is_exhausted_for_model(a, model));
    usable
        .clone()
        .find(|a| a.health_status == core_accounts::HealthStatus::Healthy)
        .or_else(|| {
            usable
                .clone()
                .find(|a| a.health_status == core_accounts::HealthStatus::Degraded)
        })
        .or_else(|| usable.clone().next())
        .map(|a| a.id)
}

pub async fn decrypt_test_account_key(
    s: &AppState,
    model_row_id: i64,
    aid: AccountId,
    account_opt: Option<&core_accounts::Account>,
    provider_id: &str,
    start: std::time::Instant,
) -> Result<String, TestResult> {
    if let Some(acc) = account_opt
        && acc.auth_type.as_ref() == "oauth"
    {
        return core_oauth::resolve_oauth_token(
            s.db_pool().as_ref(),
            acc,
            provider_id,
            s.oauth_provider_registry().as_ref(),
            s.upstream_client(),
            s.master_key().as_ref(),
        )
        .await
        .map_err(|e| {
            let elapsed_ms = start.elapsed().as_millis() as u64;
            TestResult {
                row_id: model_row_id,
                status: e.http_status(),
                elapsed_ms,
                error_msg: Some(format!("resolve oauth token: {e}")),
                skipped: false,
                skip_reason: None,
            }
        });
    }

    let master_key = std::sync::Arc::clone(s.master_key());
    s.db_pool()
        .spawn_read(move |r| {
            core_accounts::decrypt_api_key(r, aid, master_key.as_ref())
                .or_else(|_| core_accounts::decrypt_access_token(r, aid, master_key.as_ref()))
        })
        .await
        .map_err(|e| test_error_result(model_row_id, e.http_status(), &e.to_string()))
}

pub async fn resolve_test_credentials(
    s: &AppState,
    model: &core_models::Model,
    model_row_id: i64,
    account_id: Option<AccountId>,
    allowed_accounts: Option<&[AccountId]>,
    start: std::time::Instant,
) -> Result<
    (
        Option<AccountId>,
        String,
        String,
        Option<core_accounts::Account>,
    ),
    TestResult,
> {
    let provider_id = model.provider_id.clone();
    let master_key = std::sync::Arc::clone(s.master_key());
    let (accounts_list, _provider_row) = s
        .db_pool()
        .spawn_read(move |r| {
            let p = core_providers::get(r, &provider_id).unwrap_or_default();
            let accs =
                core_accounts::list(r, Some(&provider_id), master_key.as_ref()).unwrap_or_default();
            Ok((accs, p))
        })
        .await
        .map_err(|e| test_error_result(model_row_id, e.http_status(), &e.to_string()))?;

    // Only accounts the target explicitly allows are considered. `None` means
    // the caller did not restrict the set, which is the case for an ad-hoc test
    // of a model row and for a combo target that carries no restriction.
    let candidates = allowed_accounts.map_or_else(
        || accounts_list.to_vec(),
        |allowed| {
            accounts_list
                .iter()
                .filter(|a| allowed.contains(&a.id))
                .cloned()
                .collect::<Vec<_>>()
        },
    );
    let resolved_aid =
        account_id.or_else(|| select_account_candidate(&candidates, model.model_id.as_str()));
    if resolved_aid.is_none() && !candidates.is_empty() {
        return Err(test_error_result(
            model_row_id,
            503,
            "no eligible account: every account allowed by this target is paused or exhausted for this model",
        ));
    }
    if let Some(aid) = resolved_aid {
        let pool = std::sync::Arc::clone(s.db_pool());
        let master_key = std::sync::Arc::clone(s.master_key());
        let raw_account = tokio::task::spawn_blocking(move || -> Option<_> {
            let r = pool.try_reader_for(std::time::Duration::from_secs(5))?;
            core_accounts::get(&r, aid, &master_key).ok().flatten()
        })
        .await
        .ok()
        .flatten();

        let api_key = decrypt_test_account_key(
            s,
            model_row_id,
            aid,
            raw_account.as_ref(),
            model.provider_id.as_str(),
            start,
        )
        .await?;

        let account_label = raw_account
            .as_ref()
            .and_then(|a| a.label.as_deref())
            .unwrap_or_default()
            .to_string();

        Ok((Some(aid), account_label, api_key, raw_account))
    } else {
        // No manual account selected, and no accounts exist in DB.
        // Fall back to keyless/anonymous request.
        Ok((None, String::new(), String::new(), None))
    }
}

pub fn build_stt_test_payload(
    adapter: &adapters::ProviderAdapterEnum,
    model: &core_models::Model,
) -> (String, serde_json::Value, Option<(String, bytes::Bytes)>) {
    let audio_wav = openproxy_core::audio::generate_test_speech_wav();
    let boundary = format!("----WebKitFormBoundary{}", uuid::Uuid::new_v4().simple());
    let mut payload = Vec::new();

    payload.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    payload.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
    payload.extend_from_slice(model.model_id.as_str().as_bytes());
    payload.extend_from_slice(b"\r\n");

    payload.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    payload.extend_from_slice(
        b"Content-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n",
    );

    payload.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    payload.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"hello.wav\"\r\n",
    );
    payload.extend_from_slice(b"Content-Type: audio/wav\r\n\r\n");
    payload.extend_from_slice(&audio_wav);
    payload.extend_from_slice(b"\r\n");
    payload.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let content_type = format!("multipart/form-data; boundary={boundary}");
    let url = adapter.build_transcription_url();
    let debug_val = serde_json::json!({
        "model": model.model_id.as_str(),
        "file": "hello.wav (16kHz 16-bit mono PCM speech)",
        "response_format": "json"
    });
    (
        url,
        debug_val,
        Some((content_type, bytes::Bytes::from(payload))),
    )
}

pub fn build_audio_or_specialized_payload(
    adapter: &adapters::ProviderAdapterEnum,
    model: &core_models::Model,
    is_embedding: bool,
    is_image: bool,
    _is_tts: bool,
    target_format: openproxy_core::models::TargetFormat,
) -> (String, serde_json::Value) {
    if is_embedding {
        let url = adapter.build_embeddings_url(&model.model_id);
        // Route through the same translation the real dispatch uses. The URL is
        // provider-specific, so posting an OpenAI-shaped body at it only works
        // for providers whose embeddings dialect happens to be OpenAI. Gemini
        // wants `{"requests":[{"content":{"parts":[...]}}]}` and rejects `input`.
        let req = openproxy_types::embeddings::EmbeddingRequest {
            model: model.model_id.to_string(),
            input: openproxy_types::embeddings::EmbeddingInput::Single("hello".to_string()),
            encoding_format: None,
            dimensions: None,
            user: None,
        };
        let val = adapter
            .format_embedding_request(target_format, &req, model.model_id.as_str())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| {
                // Translation is not supposed to fail. If it ever does, fall
                // back to the plain body rather than sending nothing.
                serde_json::json!({
                    "model": model.model_id.as_str(),
                    "input": "hello"
                })
            });
        (url, val)
    } else if is_image {
        let url = adapter.build_image_url();
        let val = serde_json::json!({
            "model": model.model_id.as_str(),
            "prompt": "hello",
            "n": 1,
            "size": "256x256"
        });
        (url, val)
    } else {
        let base_url = adapter.config().base_url.as_str();
        let url = format!("{base_url}/audio/speech");
        let val = serde_json::json!({
            "model": model.model_id.as_str(),
            "input": "hello",
            "voice": "alloy"
        });
        (url, val)
    }
}

pub fn build_decision_test_payload(
    adapter: &adapters::ProviderAdapterEnum,
    model: &core_models::Model,
) -> (String, serde_json::Value) {
    // Delegate to the adapter: SystemOne providers (Jev/Laya/TypeSafe) keep
    // `{base}/systemone` and the SystemOne wire shape, while Gemini overrides
    // the URL to `{base}/decisions` (Google's Decisions API) and expects
    // `input: [{type,text}]` instead of `state`. Hardcoding both the URL and
    // the raw SystemOne body sent the admin test for `gemini-decision-1` to a
    // 404 upstream path and, after the URL fix, to "Unknown parameter 'state'".
    let url = adapter.build_system_one_url();
    let s1req = openproxy_types::systemone::SystemOneRequest {
        state: serde_json::json!("Health check"),
        model: Some(model.model_id.as_str().to_string()),
        questions: std::iter::once((
            "status".to_string(),
            openproxy_types::systemone::SystemOneQuestion {
                question_type: openproxy_types::systemone::SystemOneQuestionType::Choice,
                instructions: "Determine if system is operational".into(),
                criteria: Some(serde_json::json!({
                    "ok": "System is operational and functioning normally",
                    "error": "System has an error or is degraded"
                })),
                options: None,
            },
        ))
        .collect(),
    };
    let val = if adapter.format() == adapters::AdapterFormat::SystemOne {
        serde_json::to_value(&s1req)
            .unwrap_or_else(|_| serde_json::json!({"state": "Health check"}))
    } else {
        match adapter.format_system_one_request(&s1req, model.model_id.as_str()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| serde_json::json!({"state": "Health check"})),
            Err(_) => serde_json::json!({"state": "Health check"}),
        }
    };
    (url, val)
}

pub fn extract_kiro_meta(
    raw_account: Option<&core_accounts::Account>,
) -> (Option<String>, Option<String>) {
    raw_account
        .as_ref()
        .and_then(|a| a.oauth_provider_specific.as_ref())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .map_or((None, None), |v| {
            let r = v.get("region").and_then(|x| x.as_str()).map(String::from);
            let p = v
                .get("profileArn")
                .or_else(|| v.get("profile_arn"))
                .and_then(|x| x.as_str())
                .map(String::from);
            (r, p)
        })
}

pub fn build_custom_provider_meta(
    provider_id: &str,
    raw_account_opt: Option<&core_accounts::Account>,
    api_key: &str,
) -> Option<openproxy_types::context::CustomProviderMeta> {
    if provider_id == "antigravity" {
        let antigravity_project = raw_account_opt
            .and_then(|a| a.oauth_provider_specific.as_deref())
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|v| openproxy_pipeline::credentials::antigravity_project_from_value(&v));
        Some(openproxy_types::context::CustomProviderMeta {
            access_token: api_key.to_string(),
            maybe_refresh: None,
            kiro_region: None,
            kiro_profile_arn: None,
            antigravity_project,
            antigravity_metadata: None,
            codex_workspace_id: None,
            claude_account_uuid: None,
            claude_metadata: None,
            devin_device_seed: None,
        })
    } else if provider_id == "kiro" {
        let (region, profile_arn) = extract_kiro_meta(raw_account_opt);
        Some(openproxy_types::context::CustomProviderMeta {
            access_token: api_key.to_string(),
            maybe_refresh: None,
            kiro_region: region,
            kiro_profile_arn: profile_arn,
            antigravity_project: None,
            antigravity_metadata: None,
            codex_workspace_id: None,
            claude_account_uuid: None,
            claude_metadata: None,
            devin_device_seed: None,
        })
    } else if provider_id == "codex" {
        let codex_workspace_id = raw_account_opt
            .and_then(|a| a.oauth_provider_specific.as_deref())
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|meta| {
                meta.get("workspaceId")
                    .or_else(|| meta.get("workspace_id"))
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string)
            });
        Some(openproxy_types::context::CustomProviderMeta {
            access_token: api_key.to_string(),
            maybe_refresh: None,
            kiro_region: None,
            kiro_profile_arn: None,
            antigravity_project: None,
            antigravity_metadata: None,
            codex_workspace_id,
            claude_account_uuid: None,
            claude_metadata: None,
            devin_device_seed: None,
        })
    } else if provider_id == "claude-code" || provider_id == "claude" {
        let account_uuid = raw_account_opt
            .and_then(|a| a.oauth_provider_specific.as_deref())
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|meta| {
                meta.get("account_uuid")
                    .or_else(|| meta.get("accountUuid"))
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string)
            });
        let claude_metadata = raw_account_opt
            .and_then(|a| a.oauth_provider_specific.as_deref())
            .map(ToString::to_string);
        Some(openproxy_types::context::CustomProviderMeta {
            access_token: api_key.to_string(),
            maybe_refresh: None,
            kiro_region: None,
            kiro_profile_arn: None,
            antigravity_project: None,
            antigravity_metadata: None,
            codex_workspace_id: None,
            claude_account_uuid: account_uuid,
            claude_metadata,
            devin_device_seed: None,
        })
    } else {
        None
    }
}

pub fn build_test_openai_request(model_id: &str) -> openproxy_types::OpenAIRequest {
    openproxy_types::OpenAIRequest {
        model: model_id.to_string(),
        messages: vec![openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String("hi".to_string())),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        stream: false,
        temperature: None,
        max_tokens: Some(16),
        top_p: None,
        stop: None,
        tools: None,
        tool_choice: None,
        top_k: None,
        user: None,
        extra: serde_json::Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn embedding_model(provider_id: &str, model_id: &str) -> openproxy_types::Model {
        openproxy_types::Model {
            row_id: ModelRowId(0),
            provider_id: openproxy_types::ids::ProviderId::new(provider_id.to_string()),
            model_id: openproxy_types::ids::ModelId::new(model_id.to_string()),
            display_name: None,
            discovered_at: Box::<str>::default(),
            expires_at: None,
            timeout_overrides_json: None,
            last_test_at: None,
            context_length: None,
            max_output_tokens: None,
            capabilities_json: None,
            family: None,
            model_type: "embedding".to_string().into_boxed_str(),
            input_modalities_json: None,
            output_modalities_json: None,
            last_test_status: None,
            target_format: openproxy_core::models::TargetFormat::Openai,
            client_profile: None,
            active: true,
            custom: false,
            manually_disabled_at: None,
        }
    }

    /// The tester must send the body the provider actually speaks. It builds the
    /// URL with `build_embeddings_url`, which is provider-specific, so a body
    /// left in the OpenAI dialect would 400 at every non-OpenAI endpoint.
    #[test]
    fn an_embedding_test_payload_is_translated_to_the_provider_dialect() {
        let adapter = adapters::ProviderAdapterEnum::from_provider_id("gemini").expect("gemini");
        let model = embedding_model("gemini", "gemini-embedding-2");

        let (url, body) = build_audio_or_specialized_payload(
            &adapter,
            &model,
            true,
            false,
            false,
            openproxy_core::models::TargetFormat::Gemini,
        );

        assert!(url.ends_with(":batchEmbedContents"), "url was {url}");
        assert!(
            body.get("requests").is_some(),
            "body was not translated to the Gemini dialect: {body}"
        );
        assert!(body.get("input").is_none(), "OpenAI key leaked through");
    }

    /// A provider whose embeddings dialect is OpenAI must keep working.
    #[test]
    fn an_openai_dialect_embedding_payload_is_unchanged() {
        let adapter =
            adapters::ProviderAdapterEnum::from_provider_id("openrouter").expect("openrouter");
        let model = embedding_model("openrouter", "nvidia/nemotron-3.5-embed-8b:free");

        let (url, body) = build_audio_or_specialized_payload(
            &adapter,
            &model,
            true,
            false,
            false,
            openproxy_core::models::TargetFormat::Openai,
        );

        assert!(url.ends_with("/embeddings"), "url was {url}");
        assert_eq!(body["model"], "nvidia/nemotron-3.5-embed-8b:free");
        assert_eq!(body["input"], "hello");
    }

    #[test]
    fn test_has_usable_tokens_detects_empty_and_dummy_completions() {
        use super::super::has_usable_tokens;
        use openproxy_types::{OpenAIChoice, OpenAIMessage, OpenAIResponse, OpenAIUsage};

        // None response
        assert!(!has_usable_tokens(None));

        // Empty choices
        let empty_choices = OpenAIResponse {
            id: "id1".into(),
            object: "chat.completion".into(),
            created: 100,
            model: "m".into(),
            choices: vec![],
            usage: Some(OpenAIUsage {
                prompt_tokens: 5,
                completion_tokens: 1,
                total_tokens: 6,
                prompt_tokens_details: None,
            }),
        };
        assert!(!has_usable_tokens(Some(&empty_choices)));

        // Choice with content=null (as seen in dummy xkiro response)
        let dummy_null_content = OpenAIResponse {
            id: "chatcmpl_unary".into(),
            object: "chat.completion".into(),
            created: 1793873771,
            model: "qwen/qwen3.8-max:free".into(),
            choices: vec![OpenAIChoice {
                index: 0,
                message: OpenAIMessage {
                    role: "assistant".into(),
                    content: None,
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra: serde_json::Map::new(),
                },
                finish_reason: Some("stop".into()),
            }],
            usage: Some(OpenAIUsage {
                prompt_tokens: 5,
                completion_tokens: 1,
                total_tokens: 6,
                prompt_tokens_details: None,
            }),
        };
        assert!(!has_usable_tokens(Some(&dummy_null_content)));

        // Choice with whitespace-only content
        let whitespace_content = OpenAIResponse {
            id: "id2".into(),
            object: "chat.completion".into(),
            created: 100,
            model: "m".into(),
            choices: vec![OpenAIChoice {
                index: 0,
                message: OpenAIMessage {
                    role: "assistant".into(),
                    content: Some(serde_json::Value::String("   \n\t  ".into())),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra: serde_json::Map::new(),
                },
                finish_reason: Some("stop".into()),
            }],
            usage: None,
        };
        assert!(!has_usable_tokens(Some(&whitespace_content)));

        // Real text content
        let real_text = OpenAIResponse {
            id: "id3".into(),
            object: "chat.completion".into(),
            created: 100,
            model: "m".into(),
            choices: vec![OpenAIChoice {
                index: 0,
                message: OpenAIMessage {
                    role: "assistant".into(),
                    content: Some(serde_json::Value::String("Hello! How can I help?".into())),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra: serde_json::Map::new(),
                },
                finish_reason: Some("stop".into()),
            }],
            usage: Some(OpenAIUsage {
                prompt_tokens: 5,
                completion_tokens: 7,
                total_tokens: 12,
                prompt_tokens_details: None,
            }),
        };
        assert!(has_usable_tokens(Some(&real_text)));

        // Tool calls response
        let tool_call_resp = OpenAIResponse {
            id: "id4".into(),
            object: "chat.completion".into(),
            created: 100,
            model: "m".into(),
            choices: vec![OpenAIChoice {
                index: 0,
                message: OpenAIMessage {
                    role: "assistant".into(),
                    content: None,
                    name: None,
                    tool_call_id: None,
                    tool_calls: Some(vec![serde_json::json!({
                        "id": "call_123",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": "{}"}
                    })]),
                    extra: serde_json::Map::new(),
                },
                finish_reason: Some("tool_calls".into()),
            }],
            usage: None,
        };
        assert!(has_usable_tokens(Some(&tool_call_resp)));

        // Reasoning content in extra
        let mut extra = serde_json::Map::new();
        extra.insert("reasoning_content".into(), serde_json::json!("Thinking..."));
        let reasoning_resp = OpenAIResponse {
            id: "id5".into(),
            object: "chat.completion".into(),
            created: 100,
            model: "m".into(),
            choices: vec![OpenAIChoice {
                index: 0,
                message: OpenAIMessage {
                    role: "assistant".into(),
                    content: None,
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra,
                },
                finish_reason: Some("stop".into()),
            }],
            usage: None,
        };
        assert!(has_usable_tokens(Some(&reasoning_resp)));
    }
}
