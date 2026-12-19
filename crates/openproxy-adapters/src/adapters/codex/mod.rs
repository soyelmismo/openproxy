use super::{
    AdapterAuthType, AdapterFormat, Arc, CancellationToken, CoreError, DiscoveredModel, ModelId,
    ProviderAdapter, ProviderAdapterConfig, ProviderId, Result, TargetFormat, TimeoutProfile,
    UpstreamClient, UpstreamRequest,
};
use openproxy_types::ResultExt;

use crate::client_contract::Snapshot;
use crate::client_contract::providers::codex_runtime::CodexProfile;
use crate::client_contract::providers::codex_state;

pub mod models;
pub mod quota;

#[cfg(test)]
#[path = "../../../tests/unit/adapters__codex__tests/mod.rs"]
mod tests;

pub use models::{
    CODEX_MODELS_URL, CODEX_UPSTREAM_MODELS_RAW_URL, codex_static_models, merge_codex_models,
    parse_codex_models_json,
};
pub use quota::parse_codex_usage_quota;

pub use crate::spoofer::CODEX_SPOOFING_HEADERS;
use crate::spoofer::{
    ClientSpoofer, CodexSpoofer, current_codex_ua, current_codex_version, refresh_codex_version,
};

pub fn codex_client_version() -> String {
    current_codex_version()
}

pub fn codex_user_agent() -> String {
    current_codex_ua()
}

pub fn codex_client_version_str() -> &'static str {
    crate::spoofer::DEFAULT_CODEX_VERSION
}

pub fn codex_user_agent_str() -> &'static str {
    "codex-cli/0.159.0 (Windows 10.0.26200; x64)"
}

pub fn apply_codex_spoofing_headers(req: &mut UpstreamRequest) {
    CodexSpoofer.apply_to_request(req);
}

pub async fn refresh_codex_cli_version(upstream_client: &Arc<UpstreamClient>) -> Option<String> {
    refresh_codex_version(upstream_client).await
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CodexAdapter {
    config: ProviderAdapterConfig,
    /// Snapshot del contrato congelado por petición (ver
    /// [`ProviderAdapter::pin_request_contract`]): headers, body y modelos de
    /// la petición leen la MISMA generación aunque el runtime refresque en
    /// paralelo. No se persiste: es estado de ejecución, no configuración.
    #[serde(skip, default)]
    pinned: Option<Arc<Snapshot<CodexProfile>>>,
}

impl CodexAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("codex"),
                name: "Codex".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "https://chatgpt.com/backend-api/codex".into(),
                auth_type: AdapterAuthType::OAuth,
                format: AdapterFormat::Responses,
                extra_headers: vec![],
            },
            pinned: None,
        }
    }

    /// El snapshot del contrato congelado para esta petición, si hay uno.
    #[must_use]
    pub fn pinned_contract(&self) -> Option<&Arc<Snapshot<CodexProfile>>> {
        self.pinned.as_ref()
    }

    /// Congela un snapshot explícito: headers, body y modelos de la petición
    /// leen esa generación concreta. Lo usa el pipeline cuando ya tiene el
    /// snapshot memoizado, y los tests.
    #[must_use]
    pub fn with_pinned_contract(mut self, pinned: Arc<Snapshot<CodexProfile>>) -> Self {
        self.pinned = Some(pinned);
        self
    }

    pub fn build_hardcoded_codex_model(t: (&str, &str, i64, i64, bool)) -> DiscoveredModel {
        models::build_hardcoded_codex_model(t)
    }

    pub fn hardcoded_models() -> Vec<DiscoveredModel> {
        models::hardcoded_models()
    }
}

impl Default for CodexAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderAdapter for CodexAdapter {
    crate::adapters::impl_adapter_config!();

    fn metadata(&self) -> openproxy_types::ProviderMetadata {
        openproxy_types::ProviderMetadata {
            built_in: true,
            deletable: false,
            supports_quota: true,
            quota_refresh_supported: true,
            requires_oauth: true,
            oauth_refresh_lead_seconds: Some(300),
        }
    }

    fn pin_request_contract(&mut self) {
        // Congela el snapshot activo (LKG en disco o semilla embebida): los
        // headers, el body y los modelos de la petición leen la MISMA
        // generación aunque el runtime global refresque en paralelo. Sin
        // runtime disponible el adapter sigue funcionando con su identidad
        // configurada: el contrato es opt-in por petición.
        self.pinned = codex_state::ensure_loaded().ok();
    }

    fn build_headers(
        &self,
        api_key: &str,
        _target_format: TargetFormat,
        model: &ModelId,
    ) -> Vec<(String, String)> {
        let mut headers =
            super::build_spoofer_headers(self.build_auth_header(api_key), &CodexSpoofer, &[]);
        // El contrato congelado manda sobre la identidad anunciada: la versión
        // y el user-agent salen del snapshot activo, de la MISMA generación
        // que el body y los modelos.
        if let Some(snapshot) = &self.pinned {
            let version = snapshot.payload.version.as_str();
            crate::spoofer::upsert_header(&mut headers, "version", version.to_string());
            crate::spoofer::upsert_header(
                &mut headers,
                "user-agent",
                format!("codex-cli/{version} (Windows 10.0.26200; x64)"),
            );
        }
        // El override de configuración gana sobre el contrato y sobre el
        // spoofer: es la decisión explícita del despliegue.
        crate::spoofer::merge_header_refs(&mut headers, &self.config.extra_headers);
        let slug = model.as_str();
        if !slug.is_empty()
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("x-codex-routing-hint"))
        {
            headers.push(("x-codex-routing-hint".to_string(), format!("model={slug}")));
        }
        headers
    }

    fn wrap_request_body(
        &self,
        body: bytes::Bytes,
        _target_format: TargetFormat,
        _model: &ModelId,
        _resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        let defaults = self
            .pinned
            .as_ref()
            .map(|snapshot| snapshot.payload.defaults.clone());
        crate::adapters::traits::patch_json_request_body(body, move |obj| {
            patch_codex_request_object(obj);
            if let Some(defaults) = &defaults {
                // Defaults del contrato congelado, de la misma generación que
                // los headers: el pin verifica que el cliente real los envía.
                insert_codex_default(obj, "stream", serde_json::Value::Bool(defaults.stream));
                insert_codex_default(obj, "store", serde_json::Value::Bool(defaults.store));
                insert_codex_default(
                    obj,
                    "tool_choice",
                    serde_json::Value::String(defaults.tool_choice.clone()),
                );
            }
        })
    }

    fn models_url(&self) -> Option<String> {
        Some(CODEX_MODELS_URL.to_string())
    }

    async fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        models::fetch_codex_models_pipeline(upstream_client, api_key).await
    }

    async fn fetch_quota_with_proxy(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        _: &str,
        access_token: Option<&str>,
        provider_specific: Option<&str>,
        _: Option<&str>,
    ) -> Option<Result<openproxy_types::AccountQuota>> {
        if let Some(token) = access_token {
            Some(
                self.fetch_codex_quota_local(upstream_client, token, provider_specific)
                    .await,
            )
        } else {
            Some(Ok(openproxy_types::AccountQuota::with_error(
                "codex requires OAuth access token",
            )))
        }
    }
}

impl CodexAdapter {
    async fn fetch_codex_quota_local(
        &self,
        upstream: &Arc<UpstreamClient>,
        access_token: &str,
        workspace_id: Option<&str>,
    ) -> Result<openproxy_types::AccountQuota> {
        let req = quota::build_codex_quota_request(access_token, workspace_id);
        let cancel = CancellationToken::new();
        let response = upstream
            .call(req, TimeoutProfile::Quota, cancel)
            .await
            .map_err(|e| CoreError::UpstreamConnection(e.to_string()))?;

        let status = response.status.as_u16();
        if !response.status.is_success() {
            let body = response.collect().await.unwrap_or_default();
            let snippet = String::from_utf8_lossy(&body)
                .chars()
                .take(200)
                .collect::<String>();
            return Ok(quota::build_codex_error_quota(status, &snippet));
        }

        let body = response.collect().await.ctx_upstream("codex quota read")?;
        let json: serde_json::Value =
            serde_json::from_slice(&body).ctx_parse("codex quota parse")?;
        quota::parse_codex_usage_quota(&json)
    }
}

/// Translates a Chat Completions `response_format` value into the Responses API
/// `text.format` shape.
///
/// Chat Completions nests the schema under `json_schema`:
/// `{"type":"json_schema","json_schema":{"name":"x","schema":{...}}}`
/// Responses wants it flat: `{"type":"json_schema","name":"x","schema":{...}}`.
/// Only `json_schema` carries a `name`; `json_object` and `text` pass through
/// untouched because the backend rejects unknown parameters on those variants.
fn normalize_codex_text_format(fmt: serde_json::Value) -> Option<serde_json::Value> {
    let obj = fmt.as_object()?;
    if obj.get("type").and_then(serde_json::Value::as_str) != Some("json_schema") {
        return Some(fmt);
    }

    // The nested form wins when present: that is the shape clients actually send.
    let source = obj
        .get("json_schema")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(obj);

    let mut out = serde_json::Map::new();
    out.insert(
        "type".to_string(),
        serde_json::Value::String("json_schema".to_string()),
    );
    for key in ["name", "description", "schema", "strict"] {
        if let Some(value) = source.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    // `name` is mandatory on every json_schema format: repair a client that
    // omitted it instead of forwarding a request the backend will reject.
    out.entry("name".to_string())
        .or_insert_with(|| serde_json::Value::String("response".to_string()));
    out.entry("schema".to_string())
        .or_insert_with(|| serde_json::json!({ "type": "object" }));
    Some(serde_json::Value::Object(out))
}

/// Codex 0.177.1 negotiates sequential cutoff only with a requested summary.
/// Never forward Chat Completions' include_usage or unknown client options.
pub fn apply_summary_delivery(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    options: Option<&serde_json::Value>,
) {
    use serde_json::{Value, json};
    if options
        .and_then(|o| o.get("reasoning_summary_delivery"))
        .and_then(Value::as_str)
        == Some("sequential_cutoff")
        && let Some(reasoning) = obj.get("reasoning")
        && matches!(
            reasoning.get("summary").and_then(Value::as_str),
            Some("auto" | "concise" | "detailed")
        )
        && reasoning.get("effort").and_then(Value::as_str) != Some("none")
    {
        obj.insert(
            "stream_options".into(),
            json!({"reasoning_summary_delivery":"sequential_cutoff"}),
        );
    }
}

pub fn patch_codex_request_object(obj: &mut serde_json::Map<String, serde_json::Value>) {
    // Codex backend ALWAYS requires stream: true, else it returns HTTP 400 {"detail":"Stream must be set to true"}
    obj.insert("stream".to_string(), serde_json::Value::Bool(true));

    // ChatGPT/Codex /backend-api/codex/responses strictly rejects standard Chat Completions
    // sampling and generation parameters with HTTP 400 {"detail":"Unsupported parameter: <name>"}
    const UNSUPPORTED_CODEX_PARAMS: &[&str] = &[
        "temperature",
        "top_p",
        "presence_penalty",
        "frequency_penalty",
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "stop",
        "n",
        "seed",
        "modalities",
        "user",
        "logit_bias",
        "logprobs",
        "top_logprobs",
    ];

    for key in UNSUPPORTED_CODEX_PARAMS {
        obj.remove(*key);
    }

    let summary = obj
        .remove("reasoning_summary")
        .filter(serde_json::Value::is_string);
    if let Some(effort) = obj.remove("reasoning_effort") {
        obj.entry("reasoning").or_insert_with(|| {
            serde_json::json!({
                "effort": effort,
                "summary": summary.unwrap_or_else(|| serde_json::json!("auto"))
            })
        });
    } else if let Some(summary) = summary {
        obj.entry("reasoning")
            .or_insert_with(|| serde_json::json!({"summary":summary}));
    }
    let options = obj.remove("stream_options");
    apply_summary_delivery(obj, options.as_ref());
    // Replay capability, not a heartbeat. An explicit include list (even
    // empty) belongs to the caller; never replace it or duplicate entries.
    obj.entry("include")
        .or_insert_with(|| serde_json::json!(["reasoning.encrypted_content"]));

    // Rewrite Chat Completions `response_format` into the Responses `text.format`
    // shape. Copying it verbatim nests the schema one level too deep and the
    // backend answers 400 `missing_required_parameter: text.format.name`.
    if let Some(fmt) = obj.remove("response_format")
        && let Some(format) = normalize_codex_text_format(fmt)
    {
        if obj.contains_key("text") {
            if let Some(text) = obj
                .get_mut("text")
                .and_then(serde_json::Value::as_object_mut)
            {
                text.entry("format".to_string()).or_insert(format);
            }
        } else {
            obj.insert("text".to_string(), serde_json::json!({ "format": format }));
        }
    }

    // Sanitize any input items or content parts with image data
    // OpenAI Responses API strictly rejects unknown parameter 'image' or 'mime_type'
    if let Some(input_arr) = obj
        .get_mut("input")
        .and_then(serde_json::Value::as_array_mut)
    {
        for item in input_arr {
            sanitize_codex_input_item(item);
        }
    }
}

/// Inserta un default del contrato solo si el body no lo trae ya: el pin fija
/// el piso que el cliente real envía, nunca pisa una decisión explícita.
fn insert_codex_default(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: serde_json::Value,
) {
    obj.entry(key.to_string()).or_insert(value);
}

fn sanitize_codex_image_part(part_obj: &mut serde_json::Map<String, serde_json::Value>) {
    let part_type = part_obj
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    match part_type {
        "input_image" | "image" => {
            part_obj.insert(
                "type".to_string(),
                serde_json::Value::String("input_image".to_string()),
            );
            let legacy_image = part_obj.remove("image").and_then(|v| match v {
                serde_json::Value::String(s) => Some(s),
                _ => None,
            });
            let legacy_mime = part_obj.remove("mime_type").and_then(|v| match v {
                serde_json::Value::String(s) => Some(s),
                _ => None,
            });
            if !part_obj.contains_key("image_url")
                && let Some(data) = legacy_image
            {
                let mime = legacy_mime.as_deref().unwrap_or("image/jpeg");
                let url = if data.starts_with("data:") {
                    data
                } else {
                    format!("data:{mime};base64,{data}")
                };
                part_obj.insert("image_url".to_string(), serde_json::Value::String(url));
            }
        }
        // The Responses API takes files as `input_file` with `filename` +
        // `file_data` (or `file_id`). A `file` part arriving from a Chat
        // Completions client nests those under `file`, and an Anthropic-shaped
        // `document` nests the payload under `source`; neither is accepted
        // upstream as-is, so flatten them into the flat input_file shape.
        "file" | "input_file" | "document" => {
            let mut out = serde_json::Map::new();
            out.insert(
                "type".to_string(),
                serde_json::Value::String("input_file".to_string()),
            );
            if let Some(file) = part_obj.get("file").and_then(|f| f.as_object()) {
                for key in ["file_data", "file_id", "filename"] {
                    if let Some(v) = file.get(key) {
                        out.insert(key.to_string(), v.clone());
                    }
                }
            }
            if let Some(source) = part_obj.get("source").and_then(|s| s.as_object()) {
                if let Some(data) = source.get("data").and_then(|v| v.as_str()) {
                    let mime = source
                        .get("media_type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("application/pdf");
                    let uri = if data.starts_with("data:") {
                        data.to_string()
                    } else {
                        format!("data:{mime};base64,{data}")
                    };
                    out.insert("file_data".to_string(), serde_json::Value::String(uri));
                }
                if let Some(fid) = source.get("file_id").and_then(|v| v.as_str()) {
                    out.insert(
                        "file_id".to_string(),
                        serde_json::Value::String(fid.to_string()),
                    );
                }
            }
            for key in ["file_data", "file_id", "filename", "detail"] {
                if let Some(v) = part_obj.get(key) {
                    out.insert(key.to_string(), v.clone());
                }
            }
            if !out.contains_key("filename") {
                let mime = out
                    .get("file_data")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.strip_prefix("data:"))
                    .and_then(|s| s.split_once(';').map(|(m, _)| m))
                    .unwrap_or("application/pdf");
                let name = if mime.contains("pdf") {
                    "document.pdf"
                } else {
                    "document"
                };
                out.insert(
                    "filename".to_string(),
                    serde_json::Value::String(name.to_string()),
                );
            }
            *part_obj = out;
        }
        _ => {}
    }
}

fn sanitize_codex_input_item(item: &mut serde_json::Value) {
    if let Some(item_obj) = item.as_object_mut() {
        if let Some(content_arr) = item_obj
            .get_mut("content")
            .and_then(serde_json::Value::as_array_mut)
        {
            for part in content_arr {
                if let Some(part_obj) = part.as_object_mut() {
                    sanitize_codex_image_part(part_obj);
                }
            }
        } else if let Some(content_obj) = item_obj
            .get_mut("content")
            .and_then(serde_json::Value::as_object_mut)
        {
            sanitize_codex_image_part(content_obj);
        } else {
            sanitize_codex_image_part(item_obj);
        }
    }
}
