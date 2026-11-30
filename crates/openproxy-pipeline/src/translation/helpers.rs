pub use openproxy_types::message::{
    extract_content_part_text as openai_content_part_to_text,
    extract_content_text as message_content_to_text,
};

#[cfg(test)]
#[path = "../../tests/unit/translation__helpers.rs"]
mod tests;
