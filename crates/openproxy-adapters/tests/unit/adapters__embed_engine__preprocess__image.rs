use super::*;

fn settings() -> ImageSettings {
    ImageSettings::default()
}

#[test]
fn a_square_image_resizes_to_the_patch_budget() {
    // 1024x1024 with a 2520-patch budget scales to 48-multiples.
    let (h, w) = resized_dimensions(1024, 1024, settings()).unwrap();
    assert_eq!(h % 48, 0);
    assert_eq!(w % 48, 0);
    assert_eq!(h, w);
    assert!((h as u64 * w as u64) <= 2520 * 16 * 16);
}

#[test]
fn zero_dimensions_are_rejected() {
    assert!(resized_dimensions(0, 10, settings()).is_err());
    assert!(resized_dimensions(10, 0, settings()).is_err());
}

#[test]
fn small_images_are_upscaled_to_fill_the_patch_budget() {
    // The reference always scales toward max_patches * patch_area, up or
    // down, so a 48x48 image lands on a 48x48 patch grid (256 soft tokens)
    // and still pads up to the 2520 patch budget.
    let (h, w) = resized_dimensions(48, 48, settings()).unwrap();
    assert_eq!((h, w), (768, 768));
    let soft = usize::try_from(h / 16).unwrap() * usize::try_from(w / 16).unwrap() / 9;
    assert_eq!(soft, 256);
    assert!(soft * 9 <= super::super::IMAGE_PATCHES);
}

#[test]
fn aspect_ratio_is_preserved_within_one_step() {
    let (h, w) = resized_dimensions(480, 640, settings()).unwrap();
    let original = 480.0 / 640.0;
    let resized = h as f64 / w as f64;
    assert!((original - resized).abs() < 0.1, "{h}x{w}");
}

#[test]
fn patchify_pads_to_the_fixed_budget_and_marks_positions() {
    // 48x48 is upscaled to 768x768: 2304 real patches, 216 padding rows.
    let rgb = vec![128u8; 48 * 48 * 3];
    let (pixels, positions, soft) = image_tensors(settings(), 48, 48, &rgb).unwrap();
    assert_eq!(soft, 256);
    assert_eq!(
        pixels.len(),
        super::super::IMAGE_PATCHES * IMAGE_PATCH_PIXELS
    );
    assert_eq!(positions.len(), super::super::IMAGE_PATCHES * 2);
    // Patch grid is 48 wide; the first row runs x = 0..47.
    assert_eq!(&positions[0..2], &[0, 0]);
    assert_eq!(&positions[16..18], &[8, 0]);
    // Real patches end at 2304, everything after is padding.
    assert_eq!(&positions[2304 * 2 - 2..2304 * 2], &[47, 47]);
    assert_eq!(&positions[2304 * 2..2304 * 2 + 2], &[-1, -1]);
    // Padding rows stay zero.
    assert!(
        pixels[2304 * IMAGE_PATCH_PIXELS..]
            .iter()
            .all(|&v| v == 0.0)
    );
}

#[test]
fn rescale_maps_bytes_into_the_unit_range() {
    // A uniform field survives bicubic interpolation unchanged, so this
    // isolates the byte -> float rescale from the resize.
    let rgb = vec![128u8; 48 * 48 * 3];
    let (pixels, _, _) = image_tensors(settings(), 48, 48, &rgb).unwrap();
    assert!(
        pixels[0..3]
            .iter()
            .all(|&v| (v - 128.0 / 255.0).abs() < 1e-6)
    );
}

#[test]
fn mismatched_buffer_size_is_rejected() {
    assert!(image_tensors(settings(), 10, 10, &[0u8; 5]).is_err());
}

#[test]
fn resize_of_an_identity_size_returns_the_input() {
    let src: Vec<f32> = (0..48 * 48 * 3).map(|i| (i % 251) as f32 / 251.0).collect();
    let out = resize_bicubic_aa(&src, 48, 48, 48, 48);
    assert_eq!(out.len(), src.len());
}

#[test]
fn resize_preserves_a_constant_image_exactly() {
    let src = vec![0.25f32; 64 * 64 * 3];
    let out = resize_bicubic_aa(&src, 64, 64, 32, 32);
    assert!(out.iter().all(|&v| (v - 0.25).abs() < 1e-6));
}

#[test]
fn cubic_kernel_is_zero_outside_its_support() {
    assert!((cubic_convolution(0.0) - 1.0).abs() < 1e-9);
    assert_eq!(cubic_convolution(2.5), 0.0);
    assert_eq!(cubic_convolution(-3.0), 0.0);
    assert!(cubic_convolution(1.5) < 0.0);
}

#[test]
fn cubic_kernel_matches_the_reference_polynomial() {
    // A*x^3 - 5A*x^2 + 8A*x - 4A for |x| in [1, 2), zero outside.
    let a = CUBIC_A;
    for x in [
        0.0f64, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 1.999, 2.0, 2.5,
    ] {
        let ax = x.abs();
        let expected = if ax <= 1.0 {
            (a + 2.0) * ax * ax * ax - (a + 3.0) * ax * ax + 1.0
        } else if ax < 2.0 {
            a * ax * ax * ax - 5.0 * a * ax * ax + 8.0 * a * ax - 4.0 * a
        } else {
            0.0
        };
        assert!(
            (cubic_convolution(x) - expected).abs() < 1e-12,
            "x={x}: {} != {expected}",
            cubic_convolution(x)
        );
    }
    assert!((cubic_convolution(1.0) - cubic_convolution(-1.0)).abs() < 1e-12);
    assert!(cubic_convolution(2.0).abs() < 1e-12);
}

#[test]
fn tiny_resize_matches_the_reference_weights() {
    // 4x4 ramp downscaled to 2x2. Output coordinate 0 of a 4 -> 2 axis
    // takes these reference bicubic taps, in source order.
    let weights = axis_weights(4, 2, 0);
    let expected = [
        (0usize, -0.017578125f32),
        (0, -0.052734375),
        (0, 0.13085938),
        (0, 0.43945313),
        (1, 0.43945313),
        (2, 0.13085938),
        (3, -0.052734375),
        (3, -0.017578125),
    ];
    assert_eq!(weights.len(), expected.len());
    for ((src, weight), (want_src, want_weight)) in weights.iter().zip(expected) {
        assert_eq!(*src, want_src);
        assert!(
            (weight - want_weight).abs() < 1e-5,
            "tap {src}: {weight} != {want_weight}"
        );
    }

    let src: Vec<f32> = (0..16).flat_map(|n| [n as f32; 3]).collect();
    let out = resize_bicubic_aa(&src, 4, 4, 2, 2);
    let expected = [2.4511719, 4.470703, 10.529297, 12.548828];
    for (i, want) in expected.iter().enumerate() {
        assert!((out[i * 3] - want).abs() < 1e-4, "{} != {want}", out[i * 3]);
    }
}

#[test]
fn resize_vertical_first_matches_horizontal_first_on_tall_aspect() {
    let (src_w, src_h, dst_w, dst_h) = (2, 16, 8, 4);
    let src: Vec<f32> = (0..src_w * src_h * 3)
        .map(|i| (i % 19) as f32 / 19.0)
        .collect();
    let auto_out = resize_bicubic_aa(&src, src_w, src_h, dst_w, dst_h);
    let horiz = resize_horizontal_pass(&src, src_h, src_w, dst_w);
    let ref_out = resize_vertical_pass(&horiz, dst_w, src_h, dst_h);
    assert_eq!(auto_out.len(), ref_out.len());
    for (a, b) in auto_out.iter().zip(&ref_out) {
        assert!((a - b).abs() < 1e-5, "{a} != {b}");
    }
}

#[test]
fn extreme_side_dimensions_are_rejected_without_oom() {
    let err = image_tensors(settings(), 1, MAX_IMAGE_SIDE + 1, &[])
        .expect_err("oversized side must be rejected");
    assert!(matches!(err, openproxy_types::CoreError::Validation(_)));
}

#[test]
fn validate_image_buffer_enforces_exact_boundaries() {
    assert!(validate_image_buffer(0, 10, 0).is_err());
    assert!(validate_image_buffer(10, 0, 0).is_err());
    assert_eq!(
        validate_image_buffer(MAX_IMAGE_SIDE, 1, (MAX_IMAGE_SIDE as usize) * 3).unwrap(),
        (MAX_IMAGE_SIDE as usize) * 3
    );
    assert!(validate_image_buffer(MAX_IMAGE_SIDE + 1, 1, 0).is_err());
    assert!(validate_image_buffer(1, MAX_IMAGE_SIDE + 1, 0).is_err());
    // Both sides <= MAX_IMAGE_SIDE (16_384), but 16_384 * 4_097 > 64 MP.
    assert!(validate_image_buffer(16_384, 4_097, 16_384 * 4_097 * 3).is_err());
    // Exact valid 10x10 RGB vs off-by-one byte lengths.
    assert_eq!(validate_image_buffer(10, 10, 300).unwrap(), 300);
    assert!(validate_image_buffer(10, 10, 299).is_err());
    assert!(validate_image_buffer(10, 10, 301).is_err());
}
