use serde::Serialize;

#[derive(Serialize)]
pub(super) struct EmptyMap {}

#[derive(Serialize)]
pub(super) struct RoleDelta {
    pub(super) role: &'static str,
}

#[derive(Serialize)]
pub(super) struct ThinkingDelta<'a> {
    pub(super) content: &'static str,
    pub(super) reasoning_content: &'a str,
    pub(super) reasoning: &'a str,
}

#[derive(Serialize)]
pub(super) struct ContentDelta<'a> {
    pub(super) content: &'a str,
}

#[derive(Serialize)]
pub(super) struct PromptTokensDetails {
    pub(super) cached_tokens: u32,
}

#[derive(Serialize)]
pub(super) struct OpenAiChunkUsage {
    pub(super) prompt_tokens: u32,
    pub(super) completion_tokens: u32,
    pub(super) total_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Serialize)]
pub(super) struct OpenAiChunkChoice<'a, D: Serialize> {
    pub(super) index: u32,
    pub(super) delta: D,
    pub(super) finish_reason: Option<&'a str>,
}

#[derive(Serialize)]
pub(super) struct OpenAiChunk<'a, D: Serialize> {
    pub(super) id: &'a str,
    pub(super) object: &'static str,
    pub(super) created: u64,
    pub(super) model: &'a str,
    pub(super) choices: [OpenAiChunkChoice<'a, D>; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) usage: Option<OpenAiChunkUsage>,
}

#[derive(Serialize)]
pub(super) struct BlockStop {
    pub(super) r#type: &'static str,
    pub(super) index: u32,
}

#[derive(Serialize)]
pub(super) struct EmptyTextBlock {
    pub(super) r#type: &'static str,
    pub(super) text: &'static str,
}

#[derive(Serialize)]
pub(super) struct TextBlockStart<B: Serialize = EmptyTextBlock> {
    pub(super) r#type: &'static str,
    pub(super) index: u32,
    pub(super) content_block: B,
}

#[derive(Serialize)]
pub(super) struct ContentBlockDeltaEvent<D: Serialize> {
    pub(super) r#type: &'static str,
    pub(super) index: u32,
    pub(super) delta: D,
}

#[derive(Serialize)]
pub(super) struct MessageStartUsage {
    pub(super) input_tokens: u32,
    pub(super) output_tokens: u32,
}

#[derive(Serialize)]
pub(super) struct MessageStartPayload<'a> {
    pub(super) id: &'a str,
    pub(super) r#type: &'static str,
    pub(super) role: &'static str,
    pub(super) model: &'a str,
    pub(super) content: [(); 0],
    pub(super) stop_reason: Option<()>,
    pub(super) stop_sequence: Option<()>,
    pub(super) usage: MessageStartUsage,
}

#[derive(Serialize)]
pub(super) struct MessageStartEvent<'a> {
    pub(super) r#type: &'static str,
    pub(super) message: MessageStartPayload<'a>,
}

#[derive(Serialize)]
pub(super) struct MessageDeltaBody {
    pub(super) stop_reason: &'static str,
}

#[derive(Serialize)]
pub(super) struct MessageDeltaUsage {
    pub(super) output_tokens: u32,
}

#[derive(Serialize)]
pub(super) struct MessageDeltaEvent {
    pub(super) r#type: &'static str,
    pub(super) delta: MessageDeltaBody,
    pub(super) usage: MessageDeltaUsage,
}
