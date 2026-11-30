//! Factory for creating provider adapters dynamically.

use crate::adapters::{ProviderAdapterConfig, ProviderAdapterEnum, builtin_adapters};
use openproxy_types::ProviderId;

/// Factory for instantiating provider adapters via dependency injection.
#[derive(Debug, Clone, Default)]
pub struct AdapterFactory;

impl AdapterFactory {
    /// Create a new `AdapterFactory`.
    pub fn new() -> Self {
        Self
    }

    /// Retrieve all default built-in adapters.
    pub fn create_all(&self) -> Vec<ProviderAdapterEnum> {
        builtin_adapters()
    }

    /// Instantiate a built-in adapter by provider ID.
    pub fn create_builtin(&self, id: &ProviderId) -> Option<ProviderAdapterEnum> {
        ProviderAdapterEnum::from_provider_id(id.as_str())
    }

    /// Instantiate an adapter dynamically based on static configuration.
    pub fn create_from_config(&self, config: ProviderAdapterConfig) -> ProviderAdapterEnum {
        self.create_builtin(&config.id).unwrap_or_else(|| {
            ProviderAdapterEnum::Custom(Box::new(
                crate::adapters::custom_adapter::CustomAdapter::from_config(config),
            ))
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__factory.rs"]
mod tests;
