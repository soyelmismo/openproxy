use openproxy_types::error::{CoreError, Result};

/// Trait for input payloads that can validate their fields before processing.
pub trait Validatable {
    fn validate(&self) -> Result<()>;
}

pub fn validate_base_url(url: &str) -> Result<()> {
    let Some((scheme, remainder)) = url.split_once("://") else {
        return Err(CoreError::Validation(format!(
            "base_url must start with http:// or https://, got: {url}"
        )));
    };
    if scheme != "http" && scheme != "https" {
        return Err(CoreError::Validation(format!(
            "base_url must start with http:// or https://, got: {url}"
        )));
    }
    let host_part = remainder.split_once('/').map_or(remainder, |(h, _)| h);
    let host = host_part.split_once(':').map_or(host_part, |(h, _)| h);
    if host.is_empty() {
        return Err(CoreError::Validation(format!(
            "base_url must have a non-empty host, got: {url}"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/validation.rs"]
mod tests;
