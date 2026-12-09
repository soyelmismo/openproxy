use super::*;
use crate::adapters::embed_engine::EmbedTask;

crate::adapters::native_engine_common::define_ipc_frame_tests!();

#[test]
fn request_rejects_empty_and_oversized_batches() {
    assert!(
        validate_request(&EmbedRequest {
            inputs: vec![],
            task: EmbedTask::Query,
            dimensions: 0,
            zdr: false,
        })
        .is_err()
    );
    let many: Vec<super::super::EmbedInput> = (0..65)
        .map(|n| super::super::EmbedInput::Text {
            text: format!("t{n}"),
        })
        .collect();
    assert!(
        validate_request(&EmbedRequest {
            inputs: many,
            task: EmbedTask::Query,
            dimensions: 0,
            zdr: false,
        })
        .is_err()
    );
}

#[test]
fn request_rejects_oversized_text() {
    assert!(
        validate_request(&EmbedRequest {
            inputs: vec![super::super::EmbedInput::Text {
                text: "a".repeat(300 * 1024),
            }],
            task: EmbedTask::Document,
            dimensions: 0,
            zdr: false,
        })
        .is_err()
    );
}

#[test]
fn request_rejects_image_buffer_size_mismatch() {
    assert!(
        validate_request(&EmbedRequest {
            inputs: vec![super::super::EmbedInput::Image {
                width: 10,
                height: 10,
                rgb: vec![0u8; 5],
            }],
            task: EmbedTask::Document,
            dimensions: 0,
            zdr: false,
        })
        .is_err()
    );
}

#[test]
fn request_rejects_extreme_image_side_dimensions() {
    assert!(
        validate_request(&EmbedRequest {
            inputs: vec![super::super::EmbedInput::Image {
                width: 1,
                height: super::super::preprocess::MAX_IMAGE_SIDE + 1,
                rgb: vec![],
            }],
            task: EmbedTask::Document,
            dimensions: 0,
            zdr: false,
        })
        .is_err()
    );
}

#[test]
fn request_rejects_oversize_audio() {
    assert!(
        validate_request(&EmbedRequest {
            inputs: vec![super::super::EmbedInput::Audio {
                samples: vec![0.0; super::super::preprocess::AUDIO_MAX_SAMPLES + 1],
            }],
            task: EmbedTask::Document,
            dimensions: 0,
            zdr: false,
        })
        .is_err()
    );
}
