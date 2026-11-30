//! Account registry and quota operations.

pub use openproxy_db::accounts::*;
pub use openproxy_types::accounts::*;

#[cfg(test)]
#[path = "../../tests/unit/accounts__tests/mod.rs"]
mod tests;
