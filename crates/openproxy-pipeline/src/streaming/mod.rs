pub mod pipeline;

use bytes::Bytes;
use openproxy_types::error::CoreError;

/// Action resulting from processing an SSE chunk in a `StreamingChunkStage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamAction {
    Passthrough,
    Mutate(String),
    Skip,
    /// Stream reached normal termination ([DONE]).
    Done,
}

/// Transforms or observes streaming SSE chunks.
pub trait StreamingChunkStage: Send + Sync {
    /// Processes the payload inside a `data: ...` frame.
    fn process_chunk(&mut self, payload: &str) -> StreamAction;

    /// Flushes state still buffered when the stream ends.
    fn finalize(&mut self) -> Option<String> {
        None
    }
}

#[derive(Default)]
pub struct StreamingStagePipeline {
    stages: Vec<Box<dyn StreamingChunkStage>>,
}

impl StreamingStagePipeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_stage<S: StreamingChunkStage + 'static>(&mut self, stage: S) {
        self.stages.push(Box::new(stage));
    }
}

impl StreamingChunkStage for StreamingStagePipeline {
    fn process_chunk(&mut self, payload: &str) -> StreamAction {
        let mut current_payload: Option<String> = None;
        for stage in &mut self.stages {
            let target = current_payload.as_deref().unwrap_or(payload);
            match stage.process_chunk(target) {
                StreamAction::Passthrough => {}
                StreamAction::Mutate(new_payload) => {
                    current_payload = Some(new_payload);
                }
                StreamAction::Skip => return StreamAction::Skip,
                StreamAction::Done => return StreamAction::Done,
            }
        }
        match current_payload {
            Some(s) => StreamAction::Mutate(s),
            None => StreamAction::Passthrough,
        }
    }

    fn finalize(&mut self) -> Option<String> {
        let mut combined_residuals = Vec::new();
        let len = self.stages.len();
        for i in 0..len {
            let (first, rest) = self.stages.split_at_mut(i + 1);
            let stage = &mut first[i];
            if let Some(residual) = stage.finalize() {
                let mut current = residual;
                let mut dropped = false;
                for next_stage in rest.iter_mut() {
                    match next_stage.process_chunk(&current) {
                        StreamAction::Passthrough => {}
                        StreamAction::Mutate(new_payload) => {
                            current = new_payload;
                        }
                        StreamAction::Skip => {
                            dropped = true;
                            break;
                        }
                        StreamAction::Done => break,
                    }
                }
                if !dropped && !current.is_empty() {
                    combined_residuals.push(current);
                }
            }
        }
        if combined_residuals.is_empty() {
            None
        } else {
            Some(combined_residuals.join("\n\n"))
        }
    }
}

pub(crate) enum ChunkEvent {
    Data(Bytes),
    Skip,
    /// The end of the stream ([DONE] received or EOF reached).
    Done,
    Return(Box<crate::PipelineResult>),
}

use crate::streaming_state::StreamContext;

pub(crate) trait ChunkInterceptor: Send + Sync {
    /// An `Err` aborts the pipeline.
    async fn process_chunk(
        &mut self,
        ctx: &StreamContext<'_>,
        stream: &mut openproxy_adapters::upstream::UpstreamBodyStream,
        event: ChunkEvent,
    ) -> Result<ChunkEvent, CoreError>;

    /// Optional ordered drain/flush hook called before the pipeline exits on
    /// EOF, truncation, or error so buffered frames or closing state are not
    /// lost to a premature drop.
    async fn flush(
        &mut self,
        _ctx: &StreamContext<'_>,
        _stream: &mut openproxy_adapters::upstream::UpstreamBodyStream,
    ) -> Result<Option<ChunkEvent>, CoreError> {
        Ok(None)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/streaming.rs"]
mod tests;
