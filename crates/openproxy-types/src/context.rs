use crate::combos::ComboTarget;
use crate::models::Model;

#[derive(Clone, Default)]
pub struct CustomProviderMeta {
    pub access_token: String,
    pub maybe_refresh: Option<String>,
    pub kiro_region: Option<String>,
    pub kiro_profile_arn: Option<String>,
    pub antigravity_project: Option<String>,
    pub antigravity_metadata: Option<String>,
    pub codex_workspace_id: Option<String>,
    pub claude_account_uuid: Option<String>,
    pub claude_metadata: Option<String>,
    /// Per-account Devin device-fingerprint seed (upstream
    /// `auth.Attributes["device_seed"]`); empty means a fresh random
    /// fingerprint per request, matching upstream's default.
    pub devin_device_seed: Option<String>,
}

impl std::fmt::Debug for CustomProviderMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomProviderMeta")
            .field("access_token", &"[REDACTED]")
            .field(
                "maybe_refresh",
                &self.maybe_refresh.as_ref().map(|_| "[REDACTED]"),
            )
            .field("kiro_region", &self.kiro_region)
            .field("kiro_profile_arn", &self.kiro_profile_arn)
            .field("antigravity_project", &self.antigravity_project)
            .field(
                "antigravity_metadata",
                &self.antigravity_metadata.as_ref().map(|_| "[REDACTED]"),
            )
            .field("codex_workspace_id", &self.codex_workspace_id)
            .field("claude_account_uuid", &self.claude_account_uuid)
            .field(
                "claude_metadata",
                &self.claude_metadata.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "devin_device_seed",
                &self.devin_device_seed.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Clone, Default)]
pub struct ResolvedTarget {
    pub target: ComboTarget,
    pub model: Model,
    pub api_key: String,
    pub api_key_label: Option<String>,
    pub custom_meta: Option<Box<CustomProviderMeta>>,
}

impl std::fmt::Debug for ResolvedTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedTarget")
            .field("target", &self.target)
            .field("model", &self.model)
            .field("api_key", &"[REDACTED]")
            .field("api_key_label", &self.api_key_label)
            .field("custom_meta", &self.custom_meta)
            .finish()
    }
}

impl ResolvedTarget {
    /// Returns the effective client profile for this target/model pair.
    ///
    /// ComboTarget's explicit `client_profile` takes precedence over the Model's
    /// catalog `client_profile`.
    #[inline]
    pub fn client_profile(&self) -> Option<crate::ClientProfile> {
        self.target.client_profile.or(self.model.client_profile)
    }

    pub fn test(
        provider: impl Into<crate::ids::ProviderId>,
        model: impl Into<crate::ids::ModelId>,
    ) -> Self {
        let provider_id = provider.into();
        let model_id = model.into();
        Self {
            target: ComboTarget {
                provider_id: provider_id.clone(),
                ..Default::default()
            },
            model: Model {
                provider_id,
                model_id,
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/context.rs"]
mod tests;
