//! Combo storage and target resolution.

pub mod crud;
pub mod mapping;
pub mod prefixes;
pub mod resolve;
pub mod settings;
pub mod targets;

#[cfg(test)]
#[path = "../../tests/unit/combos__tests/mod.rs"]
mod tests;
#[cfg(test)]
#[path = "../../tests/unit/combos__timeout_overrides_tests.rs"]
mod timeout_overrides_tests;

pub use crud::*;
pub use openproxy_types::combos::AddTargetInput;
pub use resolve::*;
pub use settings::*;
pub use targets::*;
