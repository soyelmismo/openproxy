use serde::{Deserialize, Serialize};

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
    #[serde(rename_all = "lowercase")]
    pub enum EndpointKind {
        #[default]
        Chat => "chat",
        Audio => "audio",
        Image => "image",
        Embedding => "embedding",
        Video => "video",
        SystemOne => "systemone",
    }
    error: "endpoint kind"
}

#[cfg(test)]
#[path = "../tests/unit/endpoint.rs"]
mod tests;
