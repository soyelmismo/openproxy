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
    pub custom_meta: Option<CustomProviderMeta>,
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
mod tests {
    use super::*;
    use crate::ids::{AccountId, ComboId, ComboTargetId, ModelRowId, ProviderId};

    #[test]
    fn test_custom_provider_meta_clone_and_debug() {
        let meta = CustomProviderMeta {
            access_token: "token123".to_string(),
            maybe_refresh: Some("refresh123".to_string()),
            kiro_region: Some("us-east-1".to_string()),
            kiro_profile_arn: Some("arn:aws:123".to_string()),
            antigravity_project: Some("proj_1".to_string()),
            antigravity_metadata: Some("meta_data".to_string()),
            codex_workspace_id: Some("ws_123".to_string()),
            claude_account_uuid: Some("acc_123".to_string()),
            claude_metadata: Some("meta_json".to_string()),
            devin_device_seed: Some("seed_123".to_string()),
        };

        let cloned = meta.clone();
        assert_eq!(cloned.access_token, "token123");
        assert_eq!(cloned.maybe_refresh.as_deref(), Some("refresh123"));
        assert_eq!(cloned.kiro_region.as_deref(), Some("us-east-1"));
        assert_eq!(cloned.kiro_profile_arn.as_deref(), Some("arn:aws:123"));
        assert_eq!(cloned.antigravity_project.as_deref(), Some("proj_1"));
        assert_eq!(cloned.antigravity_metadata.as_deref(), Some("meta_data"));
        assert_eq!(cloned.codex_workspace_id.as_deref(), Some("ws_123"));
        assert_eq!(cloned.claude_account_uuid.as_deref(), Some("acc_123"));
        assert_eq!(cloned.claude_metadata.as_deref(), Some("meta_json"));

        let debug_str = format!("{meta:?}");
        assert!(debug_str.contains("CustomProviderMeta"));
        for secret in [
            "token123",
            "refresh123",
            "meta_data",
            "meta_json",
            "seed_123",
        ] {
            assert!(!debug_str.contains(secret), "leaked {secret}");
        }
        assert!(debug_str.contains("[REDACTED]"));
    }

    #[test]
    fn test_resolved_target_clone_and_debug() {
        let target = ComboTarget {
            id: ComboTargetId::new(1),
            combo_id: ComboId::new(10),
            provider_id: ProviderId::new("openai"),
            account_id: Some(AccountId::new(100)),
            weight: 1,
            ..Default::default()
        };

        let model = Model {
            row_id: ModelRowId::new(5),
            provider_id: ProviderId::new("openai"),
            model_id: crate::ids::ModelId::new("gpt-4o"),
            display_name: Some("GPT-4o".into()),
            active: true,
            ..Default::default()
        };

        let resolved = ResolvedTarget {
            target,
            model,
            api_key: "sk-testkey".to_string(),
            api_key_label: Some("test-key-label".to_string()),
            custom_meta: None,
        };

        let cloned = resolved.clone();
        assert_eq!(cloned.api_key, "sk-testkey");
        assert_eq!(cloned.api_key_label.as_deref(), Some("test-key-label"));
        assert!(cloned.custom_meta.is_none());

        let debug_str = format!("{resolved:?}");
        assert!(debug_str.contains("ResolvedTarget"));
        assert!(!debug_str.contains("sk-testkey"));
        assert!(debug_str.contains("[REDACTED]"));
    }
}
