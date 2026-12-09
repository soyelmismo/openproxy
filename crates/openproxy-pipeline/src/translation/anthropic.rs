mod diagnostics;
mod identity;
mod request;
#[cfg(test)]
#[path = "../../tests/unit/translation__anthropic__request_media_tests.rs"]
mod request_media_tests;
mod response;
mod reverse;
#[cfg(test)]
#[path = "../../tests/unit/translation__anthropic__reverse_tests.rs"]
mod reverse_tests;
#[cfg(test)]
#[path = "../../tests/unit/translation__anthropic__tests.rs"]
mod tests;

pub use identity::{
    CLAUDE_AGENT_SDK_IDENTITY, CLAUDE_CODE_CLI_IDENTITY, normalize_claude_client_identity,
};
pub use request::openai_to_anthropic;
pub use response::{anthropic_to_openai, map_finish_reason};
pub use reverse::{
    anthropic_request_to_openai, openai_response_to_anthropic, openai_response_to_anthropic_ref,
};
