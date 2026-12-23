pub use openproxy_adapters::adapters::claude_code::cloaking::{
    CLAUDE_AGENT_SDK_IDENTITY, CLAUDE_CODE_CLI_IDENTITY,
};

/// Explicit CLI conversion only. Protocol translation must preserve caller identity.
pub fn normalize_claude_client_identity(text: &str) -> &str {
    if text == CLAUDE_AGENT_SDK_IDENTITY {
        CLAUDE_CODE_CLI_IDENTITY
    } else {
        text
    }
}
