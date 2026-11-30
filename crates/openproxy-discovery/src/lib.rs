//! openproxy-discovery: Models discovery, models.dev sync, model normalization,
//! and discovery background scheduler.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub(crate) use openproxy_types::error;
pub(crate) use openproxy_types::ids;

pub mod accounts {
    pub use openproxy_db::accounts::*;
    pub use openproxy_types::accounts::*;
}

pub mod providers;

pub mod seed {
    pub use openproxy_adapters::adapters::{
        builtin_provider_ids, is_builtin_provider as is_builtin,
    };
    pub use openproxy_types::providers::VIRTUAL_COMBO_PROVIDER_ID;
}

pub mod admin {
    pub use crate::models::refresh_models;
}

pub use openproxy_notifications as notifications;
pub use openproxy_pricing as pricing;

pub mod discovery_scheduler;
pub mod model_normalize;
pub mod models;
pub mod models_dev_sync;

pub use discovery_scheduler::*;
pub use model_normalize::*;
pub use models::*;
pub use models_dev_sync::*;
