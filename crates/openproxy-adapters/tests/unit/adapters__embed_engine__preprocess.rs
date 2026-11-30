use super::*;

#[test]
fn placeholder_runs_match_the_reference_processor() {
    let image: Vec<u32> = image_placeholders(3).collect();
    assert_eq!(image, vec![BOI, IMAGE_TOKEN, IMAGE_TOKEN, IMAGE_TOKEN, EOI]);
    let audio: Vec<u32> = audio_placeholders(2).collect();
    assert_eq!(audio, vec![BOA, AUDIO_TOKEN, AUDIO_TOKEN, EOA]);
}

#[test]
fn audio_soft_tokens_replicate_the_subsampling_stack() {
    // 1099 real frames -> 275 soft tokens, matching the reference dump.
    let mask: Vec<bool> = vec![true; 1099];
    assert_eq!(audio_soft_tokens(&mask), 275);
    // Padding at the tail must not be counted.
    let mut padded = mask.to_vec();
    padded.extend(std::iter::repeat_n(false, 200));
    assert_eq!(audio_soft_tokens(&padded), 275);
}

#[test]
fn image_patch_budget_derives_from_the_soft_token_cap() {
    let settings = ImageSettings::default();
    assert_eq!(settings.max_soft_tokens, MAX_IMAGE_TOKENS);
    assert!(SUPPORTED_SOFT_TOKENS.contains(&settings.max_soft_tokens));
    // max_patches = soft tokens * 3x3 pooling, and the resize target is
    // that many patches of 16x16x3 pixels.
    assert_eq!(IMAGE_PATCHES, settings.max_soft_tokens * 9);
    assert_eq!(
        IMAGE_PATCHES * IMAGE_PATCH_PIXELS,
        settings.max_soft_tokens * 9 * 768
    );
}

#[test]
fn audio_frame_count_matches_the_reference_unfold() {
    // 176000 samples, pad_left 160, size 321, step 160 -> 1099 frames.
    assert_eq!(audio::audio_frame_count(176_000), 1099);
}
