use super::*;

crate::adapters::native_engine_common::define_supervisor_tests!(
    EmbedRequest,
    EmbedResponse,
    Settings,
    "requires local embeddinggemma weights, server binary and Linux Landlock ABI 3"
);

#[test]
fn task_prefixes_match_sentence_transformers_config() {
    assert_eq!(
        EmbedTask::Query.as_prefix(),
        "task: search result | query: "
    );
    assert_eq!(EmbedTask::Document.as_prefix(), "title: none | text: ");
}
