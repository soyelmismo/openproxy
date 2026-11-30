use super::super::{AccountId, ApiError, AppState, CoreError, Deserialize};

/// Attribution label of the synthetic key used for tester pipeline runs when
/// the caller has no admin identity (dev bypass, background callers, tests).
pub(crate) const INTERNAL_TESTER_KEY_LABEL: &str = "internal-tester";

/// Api key a tester run is attributed to: the caller's admin key when
/// present, else the lazily-created `internal-tester` key. The pipeline
/// refuses unattributed executions, so tester runs must never go keyless.
pub(crate) async fn resolve_tester_api_key_id(
    s: &AppState,
    caller_key_id: Option<i64>,
) -> Result<openproxy_types::ids::ApiKeyId, CoreError> {
    if let Some(id) = caller_key_id {
        return Ok(openproxy_types::ids::ApiKeyId(id));
    }
    let label = INTERNAL_TESTER_KEY_LABEL.to_string();
    let label_for_read = label.clone();
    let existing = s
        .db_pool()
        .spawn_read(move |r| {
            Ok(openproxy_core::api_keys::list(r)?
                .into_iter()
                .find(|k| k.label.as_deref() == Some(label_for_read.as_str()))
                .map(|k| k.id))
        })
        .await?;
    if let Some(id) = existing {
        return Ok(id);
    }
    s.db_pool()
        .spawn_write(move |w| {
            // Re-check inside the write lock: two concurrent callers may both
            // miss in the read phase.
            if let Some(k) = openproxy_core::api_keys::list(w)?
                .into_iter()
                .find(|k| k.label.as_deref() == Some(label.as_str()))
            {
                return Ok(k.id);
            }
            let (key, _plaintext) = openproxy_core::api_keys::create(
                w,
                openproxy_core::api_keys::CreateApiKeyInput {
                    label: Some(label),
                    scopes: vec!["chat".to_string()],
                    ..Default::default()
                },
                "system",
            )?;
            Ok(key.id)
        })
        .await
}
/// `POST /admin/models/:id/test` input
#[derive(Debug, Default, Deserialize)]
pub struct TestModelInput {
    pub account_id: Option<i64>,
    pub proxy_id: Option<String>,
}

/// Maximum number of characters from a failing response body that we
/// surface back to the dashboard.
pub const TEST_ERROR_BODY_MAX_CHARS: usize = 512;

/// Checks whether an `OpenAIResponse` from a model test produced real tokens.
/// Rejects dummy/empty completions (e.g. content=null/"", no tool_calls, no reasoning_content)
/// even if the upstream returned HTTP 200 or usage dummy tokens.
pub fn has_usable_tokens(resp: Option<&openproxy_types::OpenAIResponse>) -> bool {
    let Some(resp) = resp else {
        return false;
    };
    resp.choices.iter().any(|choice| {
        let msg = &choice.message;
        let has_content = match msg.content.as_ref() {
            Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
            Some(serde_json::Value::Array(arr)) => arr.iter().any(|item| {
                item.get("text")
                    .and_then(|t| t.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
            }),
            _ => false,
        };
        let has_tool_calls = msg.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty());
        let has_reasoning = msg
            .extra
            .get("reasoning_content")
            .or_else(|| msg.extra.get("reasoning"))
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());

        has_content || has_tool_calls || has_reasoning
    })
}

/// The outcome of a single test ping.
#[derive(Debug, Clone)]
pub struct TestResult {
    pub row_id: i64,
    pub status: u16,
    pub elapsed_ms: u64,
    pub error_msg: Option<String>,
    pub skipped: bool,
    pub skip_reason: Option<String>,
}

impl TestResult {
    pub fn skipped(row_id: i64, reason: &str) -> Self {
        Self {
            row_id,
            status: 0,
            elapsed_ms: 0,
            error_msg: Some(reason.to_string()),
            skipped: true,
            skip_reason: Some(reason.to_string()),
        }
    }
}

/// Knobs that distinguish the per-row test path from the
/// per-combo fan-out.
#[derive(Debug, Clone, Copy, Default)]
pub struct TestOptions<'a> {
    pub in_combo_fanout: bool,
    /// Accounts this call may use, when the caller is testing a target that
    /// restricts them through `selected_accounts`. `None` leaves the set
    /// unrestricted.
    pub allowed_accounts: Option<&'a [AccountId]>,
}

pub async fn resolve_proxy_url_by_id(s: &AppState, pid: &str) -> Option<String> {
    let pool = std::sync::Arc::clone(s.db_pool());
    let pid = pid.to_string();
    tokio::task::spawn_blocking(move || {
        let r = pool.try_reader_for(std::time::Duration::from_secs(5))?;
        let p = openproxy_core::free_proxies::get_proxy(&r, &pid)
            .ok()
            .flatten()?;
        Some(format!(
            "{}://{}:{}",
            p.r#type.to_lowercase(),
            p.host,
            p.port
        ))
    })
    .await
    .ok()
    .flatten()
}

pub async fn parse_test_model_params(
    s: &AppState,
    body_bytes: &[u8],
) -> Result<(Option<AccountId>, Option<(String, String)>), ApiError> {
    if body_bytes.is_empty() {
        return Ok((None, None));
    }
    let input = serde_json::from_slice::<TestModelInput>(body_bytes)
        .map_err(|e| ApiError(CoreError::Parse(format!("Invalid JSON: {e}"))))?;
    let aid = input.account_id.map(AccountId::new);
    let proxy_override = match input.proxy_id.as_deref() {
        Some(pid) => {
            let purl = resolve_proxy_url_by_id(s, pid).await;
            purl.map(|u| (pid.to_string(), u))
        }
        None => None,
    };
    Ok((aid, proxy_override))
}
