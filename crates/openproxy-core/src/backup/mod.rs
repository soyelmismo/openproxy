//! Backup, export, validation, and restore services for OpenProxy state and configuration.

pub mod crypto;
pub mod export;
pub mod introspection;
pub mod restore;
pub mod validate;

#[cfg(test)]
#[path = "../../tests/unit/backup__error_contract_tests.rs"]
mod error_contract_tests;

pub use crypto::{decrypt_bundle_payload, encrypt_bundle_payload};
pub use export::export_backup;
pub use restore::{preflight_bundle, restore_backup, restore_payload};
pub use validate::validate_backup;

#[cfg(test)]
#[path = "../../tests/unit/backup.rs"]
mod tests;
