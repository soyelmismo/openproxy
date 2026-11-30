use super::*;

struct PrefixStage(&'static str);
impl StreamingChunkStage for PrefixStage {
    fn process_chunk(&mut self, payload: &str) -> StreamAction {
        StreamAction::Mutate(format!("{}{}", self.0, payload))
    }
}

struct SuffixStage(&'static str);
impl StreamingChunkStage for SuffixStage {
    fn process_chunk(&mut self, payload: &str) -> StreamAction {
        StreamAction::Mutate(format!("{}{}", payload, self.0))
    }
}

#[test]
fn test_stage_pipeline_sequential_mutations() {
    let mut pipeline = StreamingStagePipeline::new();
    pipeline.add_stage(PrefixStage("[START]"));
    pipeline.add_stage(SuffixStage("[END]"));

    let action = pipeline.process_chunk("DATA");
    assert_eq!(action, StreamAction::Mutate("[START]DATA[END]".to_string()));
}

#[test]
fn test_stage_passthrough() {
    struct NoopStage;
    impl StreamingChunkStage for NoopStage {
        fn process_chunk(&mut self, _payload: &str) -> StreamAction {
            StreamAction::Passthrough
        }
    }

    let mut pipeline = StreamingStagePipeline::new();
    pipeline.add_stage(NoopStage);

    let action = pipeline.process_chunk("RAW");
    assert_eq!(action, StreamAction::Passthrough);
}

#[test]
fn test_stage_pipeline_finalize_aggregation() {
    struct ResidualStage(&'static str);
    impl StreamingChunkStage for ResidualStage {
        fn process_chunk(&mut self, _payload: &str) -> StreamAction {
            StreamAction::Passthrough
        }
        fn finalize(&mut self) -> Option<String> {
            Some(self.0.to_string())
        }
    }
    let mut pipeline = StreamingStagePipeline::new();
    pipeline.add_stage(ResidualStage("PART1"));
    pipeline.add_stage(ResidualStage("PART2"));
    assert_eq!(pipeline.finalize(), Some("PART1\n\nPART2".to_string()));
}
