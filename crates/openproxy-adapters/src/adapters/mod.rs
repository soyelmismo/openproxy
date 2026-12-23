//! Provider adapter trait + built-in adapters (OpenRouter, MiniMax Coding, OpenCode Zen, etc.).
//!
//! See mvp-spec §3 (per-provider config) and §5 (the trait surface).

#[macro_use]
pub mod macros;
pub mod discovery;
mod systemone;
pub mod thought_signature_cache;
pub mod traits;

#[cfg(test)]
#[path = "../../tests/unit/adapters__tests/mod.rs"]
mod tests;

pub use crate::upstream::{CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest};
pub use bytes::Bytes;
pub use http::HeaderValue;
pub use openproxy_types::{
    CoreError, DiscoveredModel, ModelId, ProviderId, ProviderMetadata, Result, TargetFormat,
};
pub use serde::{Deserialize, Serialize};
pub use std::sync::Arc;

pub use discovery::*;
pub use macros::*;
pub use systemone::{PreparedSystemOneRequest, SystemOneResponseContext};
pub use traits::*;

pub mod antigravity;
pub mod atomesus;
pub mod claude_code;
pub mod cline;
pub mod cloudflare_workers_ai;
pub mod codebuddy;
pub mod codex;
pub mod commandcode;
pub mod custom_adapter;
pub mod devin;
pub mod eac;
#[cfg(feature = "laya-engine")]
pub mod embed_engine;
#[cfg(feature = "embed-engine")]
pub mod embed_engine_adapter;
pub mod factory;
pub mod gemini;
pub mod horde;
pub mod kilocode;
pub mod kiro;
pub mod kiro_ai;
pub mod laya;
#[cfg(feature = "laya-engine")]
pub mod laya_engine;
pub mod minimax;
#[cfg(any(test, feature = "test-utils"))]
pub mod mock;
#[cfg(feature = "laya-engine")]
pub(crate) mod native_engine_common;
pub mod nous_research;
pub mod nvidia_nim;
pub mod ollama_cloud;
pub mod opencode_common;
pub mod openrouter;
pub mod river;
pub mod typesafe;
pub mod vercel_gateway;
pub mod zai;

#[cfg(any(test, feature = "test-utils"))]
pub use mock::MockAdapter;

pub use custom_adapter::CustomAdapter;
pub use factory::AdapterFactory;

pub fn is_anonymous_fallback(provider_id: &str) -> bool {
    ProviderAdapterEnum::from_provider_id(provider_id)
        .is_some_and(|adapter| adapter.is_anonymous_fallback())
}

/// Canonical list of built-in provider IDs derived from [`builtin_adapters`].
pub fn builtin_provider_ids() -> Vec<&'static str> {
    static IDS: std::sync::LazyLock<Vec<&'static str>> = std::sync::LazyLock::new(|| {
        builtin_adapters()
            .into_iter()
            .map(|a| Box::leak(a.id().0.clone().into_boxed_str()) as &'static str)
            .collect()
    });
    IDS.clone()
}

/// Returns `true` when `id` matches a built-in provider adapter.
pub fn is_builtin_provider(id: &str) -> bool {
    ProviderAdapterEnum::from_provider_id(id).is_some()
}

define_provider_adapter! {
    pub enum ProviderAdapterEnum {
        builtins {
            "antigravity" => Antigravity(antigravity, AntigravityAdapter),
            "atomesus" => Atomesus(atomesus, AtomesusAdapter),
            "claude-code" => ClaudeCode(claude_code, ClaudeCodeAdapter),
            "cline" => Cline(cline, ClineAdapter),
            "cloudflare-workers-ai" => CloudflareWorkersAI(cloudflare_workers_ai, CloudflareWorkersAIAdapter),
            "codebuddy" => CodeBuddy(codebuddy, CodeBuddyAdapter),
            "codex" => Codex(codex, CodexAdapter),
            "commandcodego" => CommandCodeGo(commandcode, CommandCodeGoAdapter),
            "devin" => Devin(devin, DevinAdapter),
            "eac" => Eac(eac, EacAdapter),
            #[cfg(feature = "embed-engine")]
            "embeddinggemma" => EmbedEngine(embed_engine_adapter, EmbedEngineAdapter),
            "gemini" => Gemini(gemini, GeminiAdapter),
            "horde" => Horde(horde, HordeAdapter),
            "kilocode" => Kilocode(kilocode, KilocodeAdapter),
            "kiro" => Kiro(kiro_ai, KiroAdapter),
            "laya" => Laya(laya, LayaAdapter),
            "minimax" => MiniMax(minimax, MiniMaxAdapter),
            "nous-research" => NousResearch(nous_research, NousResearchAdapter),
            "nvidia-nim" => NvidiaNim(nvidia_nim, NvidiaNimAdapter),
            "ollama-cloud" => OllamaCloud(ollama_cloud, OllamaCloudAdapter),
            "opencode-go" => OpenCodeGo(opencode_common, OpenCodeGoAdapter),
            "opencode-zen" => OpenCodeZen(opencode_common, OpenCodeZenAdapter),
            "openrouter" => OpenRouter(openrouter, OpenRouterAdapter),
            "river-pilot" => River(river, RiverAdapter),
            "typesafe" => TypeSafe(typesafe, TypeSafeAdapter),
            "vercel-gateway" => VercelGateway(vercel_gateway, VercelGatewayAdapter),
            "zai" => Zai(zai, ZaiAdapter),
        }
        custom {
            Custom(custom_adapter, CustomAdapter),
            #[cfg(any(test, feature = "test-utils"))]
            Mock(mock, MockAdapter),
        }
    }
}

/// Return the bundled static/builtin model catalog for a canonical provider ID,
/// or an empty `Vec` if the provider relies purely on upstream discovery.
pub fn static_models_for_provider(provider_id: &str) -> Vec<openproxy_types::DiscoveredModel> {
    match provider_id {
        "claude-code" => claude_code::models::claude_code_builtin_models(),
        "codebuddy" => codebuddy::models::codebuddy_static_models(),
        "codex" => codex::models::codex_static_models(),
        "devin" => devin::models::devin_builtin_models(),
        "eac" => eac::models::eac_builtin_models(),
        "minimax" => minimax::models::minimax_builtin_models(),
        "zai" => zai::models::zai_builtin_models(),
        "river-pilot" => river::river_static_models(),
        _ => Vec::new(),
    }
}
