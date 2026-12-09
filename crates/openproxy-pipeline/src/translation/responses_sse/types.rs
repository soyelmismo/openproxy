use openproxy_types::OpenAIUsage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub(crate) struct StreamToolCall {
    pub(crate) tool_index: usize,
    pub(crate) output_index: usize,
    pub(crate) call_id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) done_emitted: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesSseProbe<'a> {
    #[serde(borrow, default)]
    pub id: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow, default)]
    pub choices: Option<Vec<ResponsesChoiceProbe<'a>>>,
    #[serde(default)]
    pub usage: Option<ResponsesUsageProbe>,
    #[serde(default)]
    pub error: Option<serde_json::Value>,
    #[serde(borrow, default)]
    pub r#type: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow, default)]
    pub message: Option<std::borrow::Cow<'a, str>>,
    #[serde(default)]
    pub code: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesChoiceProbe<'a> {
    #[serde(borrow)]
    pub delta: Option<ResponsesDeltaProbe<'a>>,
    #[serde(borrow)]
    pub finish_reason: Option<std::borrow::Cow<'a, str>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesDeltaProbe<'a> {
    #[serde(borrow)]
    pub content: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    pub reasoning_content: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    pub tool_calls: Option<Vec<ResponsesToolCallProbe<'a>>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesToolCallProbe<'a> {
    pub index: Option<usize>,
    #[serde(borrow)]
    pub id: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    pub function: Option<ResponsesFunctionCallProbe<'a>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesFunctionCallProbe<'a> {
    #[serde(borrow)]
    pub name: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    pub arguments: Option<std::borrow::Cow<'a, str>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesTokensDetailsProbe {
    #[serde(default)]
    pub cached_tokens: Option<u32>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u32>,
    #[serde(default)]
    pub prompt_cache_hit_tokens: Option<u32>,
}

impl ResponsesTokensDetailsProbe {
    pub fn extract_cached(&self) -> Option<u32> {
        match (
            self.cached_tokens,
            self.cache_read_input_tokens,
            self.prompt_cache_hit_tokens,
        ) {
            (Some(v), _, _) if v > 0 => Some(v),
            (_, Some(v), _) if v > 0 => Some(v),
            (_, _, Some(v)) if v > 0 => Some(v),
            (Some(0), _, _) | (_, Some(0), _) | (_, _, Some(0)) => Some(0),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesUsageProbe {
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub total_tokens: Option<u32>,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub prompt_tokens_details: Option<ResponsesTokensDetailsProbe>,
    pub input_tokens_details: Option<ResponsesTokensDetailsProbe>,
    #[serde(default)]
    pub prompt_cache_hit_tokens: Option<u32>,
    #[serde(default)]
    pub cached_tokens: Option<u32>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u32>,
}

impl ResponsesUsageProbe {
    pub fn to_openai_usage(&self) -> OpenAIUsage {
        let pt = self.prompt_tokens.or(self.input_tokens).unwrap_or(0);
        let ct = self.completion_tokens.or(self.output_tokens).unwrap_or(0);
        let tt = self.total_tokens.unwrap_or_else(|| pt.saturating_add(ct));
        let details_cached = self
            .prompt_tokens_details
            .as_ref()
            .and_then(|d| d.extract_cached())
            .or_else(|| {
                self.input_tokens_details
                    .as_ref()
                    .and_then(|d| d.extract_cached())
            });

        let root_cached = match (
            self.cached_tokens,
            self.cache_read_input_tokens,
            self.prompt_cache_hit_tokens,
        ) {
            (Some(v), _, _) if v > 0 => Some(v),
            (_, Some(v), _) if v > 0 => Some(v),
            (_, _, Some(v)) if v > 0 => Some(v),
            (Some(0), _, _) | (_, Some(0), _) | (_, _, Some(0)) => Some(0),
            _ => None,
        };

        let cached = match (details_cached, root_cached) {
            (Some(d), _) if d > 0 => Some(d),
            (_, Some(r)) if r > 0 => Some(r),
            (Some(0), _) | (_, Some(0)) => Some(0),
            _ => None,
        };

        let details = cached.map(|c| openproxy_types::PromptTokensDetails {
            cached_tokens: Some(c),
        });

        OpenAIUsage {
            prompt_tokens: pt,
            completion_tokens: ct,
            total_tokens: tt,
            prompt_tokens_details: details,
        }
    }
}

#[derive(Serialize)]
pub(super) struct ReasoningDeltaEvent<'a> {
    pub(super) r#type: &'static str,
    pub(super) output_index: u32,
    pub(super) delta: &'a str,
}

#[derive(Serialize)]
pub(super) struct TextDeltaEvent<'a> {
    pub(super) r#type: &'static str,
    pub(super) output_index: u32,
    pub(super) content_index: u32,
    pub(super) delta: &'a str,
}

#[derive(Serialize)]
pub(super) struct ToolArgsDeltaEvent<'a> {
    pub(super) r#type: &'static str,
    pub(super) output_index: u32,
    pub(super) call_id: &'a str,
    pub(super) delta: &'a str,
}

#[derive(Serialize)]
pub(super) struct ToolArgsDoneEvent<'a> {
    pub(super) r#type: &'static str,
    pub(super) output_index: u32,
    pub(super) call_id: &'a str,
    pub(super) arguments: &'a str,
}

#[derive(Serialize)]
pub(super) struct TextContentPart<'a> {
    pub(super) r#type: &'static str,
    pub(super) text: &'a str,
}

#[derive(Serialize)]
#[serde(tag = "type")]
pub(super) enum OutputItem<'a> {
    #[serde(rename = "reasoning")]
    Reasoning {
        id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<[(); 0]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<[TextContentPart<'a>; 1]>,
    },
    #[serde(rename = "message")]
    Message {
        id: &'a str,
        status: &'static str,
        role: &'static str,
        content: &'a [TextContentPart<'a>],
    },
    #[serde(rename = "function_call")]
    FunctionCall {
        id: &'a str,
        status: &'static str,
        call_id: &'a str,
        name: &'a str,
        arguments: &'a str,
    },
}

impl<'a> OutputItem<'a> {
    pub(super) fn reasoning_added(id: &'a str) -> Self {
        Self::Reasoning {
            id,
            summary: None,
            content: None,
        }
    }

    pub(super) fn reasoning_done(id: &'a str, text: &'a str) -> Self {
        Self::Reasoning {
            id,
            summary: Some([]),
            content: Some([TextContentPart {
                r#type: "reasoning_text",
                text,
            }]),
        }
    }

    pub(super) fn message(
        id: &'a str,
        status: &'static str,
        content: &'a [TextContentPart<'a>],
    ) -> Self {
        Self::Message {
            id,
            status,
            role: "assistant",
            content,
        }
    }

    pub(super) fn function_call(
        call_id: &'a str,
        name: &'a str,
        arguments: &'a str,
        status: &'static str,
    ) -> Self {
        Self::FunctionCall {
            id: call_id,
            status,
            call_id,
            name,
            arguments,
        }
    }
}

#[derive(Serialize)]
pub(super) struct OutputItemEvent<'a> {
    pub(super) r#type: &'static str,
    pub(super) output_index: u32,
    pub(super) item: OutputItem<'a>,
}

#[derive(Serialize)]
pub(super) struct ResponseEvent<R> {
    pub(super) r#type: &'static str,
    pub(super) response: R,
}

#[derive(Serialize)]
pub(super) struct InputTokensDetails {
    pub(super) cached_tokens: u32,
}

#[derive(Serialize)]
pub(super) struct OutputTokensDetails {
    pub(super) reasoning_tokens: u32,
}

#[derive(Serialize)]
pub(super) struct ResponsesUsageBody {
    pub(super) input_tokens: u32,
    pub(super) output_tokens: u32,
    pub(super) total_tokens: u32,
    pub(super) prompt_tokens: u32,
    pub(super) completion_tokens: u32,
    pub(super) input_tokens_details: InputTokensDetails,
    pub(super) output_tokens_details: OutputTokensDetails,
}

#[derive(Serialize)]
pub(super) struct ResponseBody<'a> {
    pub(super) id: &'a str,
    pub(super) object: &'static str,
    pub(super) status: &'static str,
    pub(super) model: &'a str,
    pub(super) output: &'a [OutputItem<'a>],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) usage: Option<ResponsesUsageBody>,
}

#[derive(Serialize)]
pub(super) struct ResponseErrorBody<'a> {
    pub(super) code: &'a str,
    pub(super) message: &'a str,
}

#[derive(Serialize)]
pub(super) struct ResponseFailedBody<'a> {
    pub(super) id: &'a str,
    pub(super) status: &'static str,
    pub(super) error: ResponseErrorBody<'a>,
}
