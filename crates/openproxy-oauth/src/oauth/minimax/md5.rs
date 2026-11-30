//! RFC 1321 MD5 in pure Rust, re-exported from `openproxy_adapters::adapters::zai::md5`.

pub use openproxy_adapters::adapters::zai::md5::{md5_bytes, md5_hex};

#[cfg(test)]
#[path = "../../../tests/unit/oauth__minimax__md5.rs"]
mod tests;
