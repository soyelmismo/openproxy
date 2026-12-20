use crate::context::{CustomProviderMeta, ResolvedTarget};
use crate::repository::{KiroMeta, RawAccount};
use openproxy_db::secrets::MasterKey;
use openproxy_types::combos::ComboTarget;
use openproxy_types::error::CoreError;
use openproxy_types::ids::{ComboId, ComboTargetId};
use openproxy_types::models::Model;
use std::collections::HashMap;

/// In-memory reader for the Antigravity `project_id` from an already-loaded
/// `oauth_provider_specific` JSON value (hot paths where a DB query would be
/// wasteful). Reads the canonical snake_case `project_id` key; migration
/// `000065_antigravity_project_id_wire_format.sql` normalizes legacy
/// camelCase rows. Returns `None` unless the value is an object with a
/// non-empty `project_id` string.
pub fn antigravity_project_from_value(value: &serde_json::Value) -> Option<String> {
    let pid = value.get("project_id")?.as_str()?;
    let trimmed = pid.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RejectedTarget {
    pub(crate) target: ComboTarget,
    pub(crate) model: Model,
    pub(crate) combo_name: String,
    pub(crate) reason: String,
}

pub(crate) fn format_missing_account_context(
    target_id: i64,
    combo_id: i64,
    combo_name: &str,
    provider: &str,
    model_id: &str,
    model_row_id: i64,
) -> String {
    format!(
        "combo_target {target_id} has no account_id after expansion (combo '{combo_name}' [{combo_id}], provider '{provider}', model '{model_id}' [row_id {model_row_id}])"
    )
}

pub struct CredentialManager;

pub struct ResolutionMaps<'a> {
    pub models_map: &'a HashMap<i64, Model>,
    pub accounts_map: &'a HashMap<i64, RawAccount>,
    pub kiro_map: &'a HashMap<i64, KiroMeta>,
    pub antigravity_map: &'a HashMap<i64, Box<str>>,
    pub providers_map: &'a HashMap<String, String>,
}

impl CredentialManager {
    pub fn resolve_credentials(
        eligible: Vec<ComboTarget>,
        maps: &ResolutionMaps<'_>,
        master_key: &MasterKey,
        oauth_registry: Option<&dyn crate::oauth::PipelineOAuthRegistry>,
    ) -> Vec<ResolvedTarget> {
        Self::resolve_credentials_with_rejects(
            eligible,
            maps,
            master_key,
            oauth_registry,
            None,
            None,
        )
        .0
    }

    pub(crate) fn resolve_credentials_with_rejects(
        eligible: Vec<ComboTarget>,
        maps: &ResolutionMaps<'_>,
        master_key: &MasterKey,
        oauth_registry: Option<&dyn crate::oauth::PipelineOAuthRegistry>,
        combo_names: Option<&HashMap<ComboId, String>>,
        active_cooldowns: Option<&HashMap<ComboId, std::collections::HashSet<ComboTargetId>>>,
    ) -> (Vec<ResolvedTarget>, Vec<RejectedTarget>) {
        let mut resolved = Vec::with_capacity(eligible.len());
        let mut rejected = Vec::new();

        for t in eligible {
            let Some(model) = resolve_target_model(&t, maps.models_map) else {
                continue;
            };

            if let Some(account_id) = t.account_id {
                let creds =
                    resolve_account_credentials(&t, account_id.0, maps, master_key, oauth_registry);
                if let Some((api_key, api_key_label, custom_meta)) = creds {
                    resolved.push(ResolvedTarget {
                        target: t,
                        model,
                        api_key,
                        api_key_label,
                        custom_meta,
                    });
                }
            } else if is_anonymous_target(&t, maps.providers_map) {
                resolved.push(ResolvedTarget {
                    target: t,
                    model,
                    api_key: String::new(),
                    api_key_label: None,
                    custom_meta: None,
                });
            } else {
                let is_already_cooled_down = active_cooldowns
                    .and_then(|m| m.get(&t.combo_id))
                    .is_some_and(|set| set.contains(&t.id));

                let combo_name = combo_names
                    .and_then(|m| m.get(&t.combo_id))
                    .cloned()
                    .unwrap_or_else(|| format!("combo_{}", t.combo_id.0));

                let context_msg = format_missing_account_context(
                    t.id.0,
                    t.combo_id.0,
                    &combo_name,
                    t.provider_id.as_str(),
                    model.model_id.as_str(),
                    model.row_id.0,
                );

                if is_already_cooled_down {
                    tracing::debug!(
                        combo_id = t.combo_id.0,
                        combo_name = %combo_name,
                        provider = %t.provider_id.as_str(),
                        model = %model.model_id.as_str(),
                        target_id = t.id.0,
                        "combo target has no account_id but is already in active cooldown; skipping reject reporting"
                    );
                } else {
                    tracing::error!(
                        combo_id = t.combo_id.0,
                        combo_name = %combo_name,
                        provider = %t.provider_id.as_str(),
                        model = %model.model_id.as_str(),
                        target_id = t.id.0,
                        "{context_msg}"
                    );
                    rejected.push(RejectedTarget {
                        target: t,
                        model,
                        combo_name,
                        reason: context_msg,
                    });
                }
            }
        }

        (resolved, rejected)
    }
}

fn resolve_target_model(t: &ComboTarget, models_map: &HashMap<i64, Model>) -> Option<Model> {
    let Some(model_row_id) = t.model_row_id else {
        let err = CoreError::Internal(format!(
            "execute_single called on a sub-combo target (id={})",
            t.id.0
        ));
        tracing::error!(error=%err);
        return None;
    };

    match models_map.get(&model_row_id.0) {
        Some(m) if m.active => Some(m.clone()),
        Some(_) => {
            tracing::debug!(
                model_row_id = model_row_id.0,
                target_id = t.id.0,
                "skipping combo target whose model is paused/inactive (active = false)"
            );
            None
        }
        None => {
            let err = CoreError::ModelNotFound {
                provider: "<unknown>".into(),
                model: format!("row_id={}", model_row_id.0),
            };
            tracing::error!(error=%err);
            None
        }
    }
}

pub(crate) fn is_anonymous_target(
    t: &ComboTarget,
    providers_map: &HashMap<String, String>,
) -> bool {
    let auth_type = providers_map
        .get(&t.provider_id.0)
        .map(std::string::String::as_str);
    auth_type == Some("none")
        || openproxy_adapters::adapters::is_anonymous_fallback(&t.provider_id.0)
}

#[derive(Default)]
struct ProviderCustomFields {
    kiro_region: Option<String>,
    kiro_profile_arn: Option<String>,
    antigravity_project: Option<String>,
    antigravity_metadata: Option<String>,
    codex_workspace_id: Option<String>,
    claude_account_uuid: Option<String>,
    claude_metadata: Option<String>,
    devin_device_seed: Option<String>,
}

fn extract_provider_custom_meta(
    raw_account: &RawAccount,
    provider_id: &str,
    account_id: i64,
    maps: &ResolutionMaps<'_>,
    master_key: &MasterKey,
) -> ProviderCustomFields {
    match provider_id {
        "kiro" => {
            let meta = maps.kiro_map.get(&account_id);
            ProviderCustomFields {
                kiro_region: meta.and_then(|m| m.region.as_deref().map(ToString::to_string)),
                kiro_profile_arn: meta
                    .and_then(|m| m.profile_arn.as_deref().map(ToString::to_string)),
                ..Default::default()
            }
        }
        "antigravity" => {
            let decrypted = openproxy_db::accounts::decrypt_oauth_provider_specific(
                raw_account.oauth_provider_specific.as_deref(),
                master_key,
            );
            let proj = maps
                .antigravity_map
                .get(&account_id)
                .map(|s| s.to_string())
                .or_else(|| {
                    decrypted
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                        .and_then(|v| antigravity_project_from_value(&v))
                });
            ProviderCustomFields {
                antigravity_project: proj,
                antigravity_metadata: decrypted,
                ..Default::default()
            }
        }
        "codex" => {
            let decrypted = openproxy_db::accounts::decrypt_oauth_provider_specific(
                raw_account.oauth_provider_specific.as_deref(),
                master_key,
            );
            let workspace_id = decrypted
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .and_then(|meta| {
                    meta.get("workspaceId")
                        .or_else(|| meta.get("workspace_id"))
                        .and_then(|v| v.as_str())
                        .filter(|v| !v.is_empty())
                        .map(ToString::to_string)
                });
            ProviderCustomFields {
                codex_workspace_id: workspace_id,
                ..Default::default()
            }
        }
        "claude-code" | "claude" => {
            let decrypted = openproxy_db::accounts::decrypt_oauth_provider_specific(
                raw_account.oauth_provider_specific.as_deref(),
                master_key,
            );
            let account_uuid = decrypted
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .and_then(|meta| {
                    meta.get("account_uuid")
                        .or_else(|| meta.get("accountUuid"))
                        .and_then(|v| v.as_str())
                        .filter(|v| !v.is_empty())
                        .map(ToString::to_string)
                });
            ProviderCustomFields {
                claude_account_uuid: account_uuid,
                claude_metadata: decrypted,
                ..Default::default()
            }
        }
        "devin" => {
            let decrypted = openproxy_db::accounts::decrypt_oauth_provider_specific(
                raw_account.oauth_provider_specific.as_deref(),
                master_key,
            );
            let device_seed = decrypted
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .and_then(|meta| {
                    meta.get("device_seed")
                        .or_else(|| meta.get("deviceSeed"))
                        .and_then(|v| v.as_str())
                        .filter(|v| !v.is_empty())
                        .map(ToString::to_string)
                });
            ProviderCustomFields {
                devin_device_seed: device_seed,
                ..Default::default()
            }
        }
        _ => ProviderCustomFields::default(),
    }
}

fn resolve_oauth_refresh(
    raw_account: &RawAccount,
    access_token: Option<&str>,
    provider_id: &str,
    master_key: &MasterKey,
    oauth_registry: Option<&dyn crate::oauth::PipelineOAuthRegistry>,
    adapters: &[openproxy_adapters::adapters::ProviderAdapterEnum],
) -> Option<String> {
    oauth_registry?;
    if !crate::oauth::pipeline_token_needs_refresh(
        raw_account.expires_at.as_deref(),
        access_token,
        provider_id,
        adapters,
    ) {
        return None;
    }
    raw_account
        .refresh_token_encrypted
        .as_ref()
        .and_then(|rt_enc| master_key.decrypt(rt_enc).ok())
}

fn resolve_account_oauth_meta(
    raw_account: &RawAccount,
    t: &ComboTarget,
    account_id: i64,
    maps: &ResolutionMaps<'_>,
    master_key: &MasterKey,
    oauth_registry: Option<&dyn crate::oauth::PipelineOAuthRegistry>,
    adapters: &[openproxy_adapters::adapters::ProviderAdapterEnum],
) -> Option<CustomProviderMeta> {
    let access_token = match &raw_account.access_token_encrypted {
        Some(b) => match master_key.decrypt(b) {
            Ok(k) => k,
            Err(e) => {
                tracing::error!(error=%e, "failed to decrypt access token");
                return None;
            }
        },
        None => {
            tracing::error!("no access token found for account {}", account_id);
            return None;
        }
    };

    let maybe_refresh = resolve_oauth_refresh(
        raw_account,
        Some(access_token.as_str()),
        t.provider_id.as_str(),
        master_key,
        oauth_registry,
        adapters,
    );
    let fields = extract_provider_custom_meta(
        raw_account,
        t.provider_id.as_str(),
        account_id,
        maps,
        master_key,
    );

    Some(CustomProviderMeta {
        access_token,
        maybe_refresh,
        kiro_region: fields.kiro_region,
        kiro_profile_arn: fields.kiro_profile_arn,
        antigravity_project: fields.antigravity_project,
        antigravity_metadata: fields.antigravity_metadata,
        codex_workspace_id: fields.codex_workspace_id,
        claude_account_uuid: fields.claude_account_uuid,
        claude_metadata: fields.claude_metadata,
        devin_device_seed: fields.devin_device_seed,
    })
}

fn resolve_account_credentials(
    t: &ComboTarget,
    account_id: i64,
    maps: &ResolutionMaps<'_>,
    master_key: &MasterKey,
    oauth_registry: Option<&dyn crate::oauth::PipelineOAuthRegistry>,
) -> Option<(String, Option<String>, Option<Box<CustomProviderMeta>>)> {
    let raw_account = maps.accounts_map.get(&account_id).or_else(|| {
        tracing::error!("account {} not found during decryption phase", account_id);
        None
    })?;

    if raw_account.provider_id.as_ref() != t.provider_id.as_str() {
        tracing::warn!(
            target: "openproxy::security",
            account_id = account_id,
            account_provider = raw_account.provider_id.as_ref(),
            target_provider = t.provider_id.as_str(),
            "refusing to decrypt credentials for cross-provider account"
        );
        return None;
    }

    let (key, has_api_key) = match &raw_account.api_key_encrypted {
        Some(b) => match master_key.decrypt(b) {
            Ok(k) => (k, true),
            Err(e) => {
                tracing::error!(error=%e, "failed to decrypt api key");
                return None;
            }
        },
        None => (String::new(), false),
    };

    let adapters = openproxy_adapters::adapters::builtin_adapters();
    let requires_oauth = adapters
        .iter()
        .find(|a| a.id().as_str() == t.provider_id.as_str())
        .is_some_and(|a| a.metadata().requires_oauth);

    let is_oauth = raw_account.access_token_encrypted.is_some() || requires_oauth;

    if !has_api_key && !is_oauth {
        tracing::error!("account {} has neither API key nor OAuth token", account_id);
        return None;
    }

    let custom_meta = if is_oauth {
        Some(Box::new(resolve_account_oauth_meta(
            raw_account,
            t,
            account_id,
            maps,
            master_key,
            oauth_registry,
            &adapters,
        )?))
    } else {
        None
    };

    Some((
        key,
        raw_account.label.as_deref().map(ToString::to_string),
        custom_meta,
    ))
}

#[cfg(test)]
#[path = "../tests/unit/credentials.rs"]
mod tests;
