//! Patchification for the vision tower.
//!
//! Ported from `Gemma4ImageProcessor`. The pipeline is: aspect-ratio
//! preserving resize with a bicubic kernel and antialiasing, rescale to
//! [0, 1], split into 16x16x3 patches, build axial `(x, y)` position ids, and
//! pad the batch to a fixed patch budget with position id -1.

use super::{IMAGE_PATCH_PIXELS, ImageSettings};

/// Bicubic kernel coefficient used by the reference resize.
const CUBIC_A: f64 = -0.75;

/// Upper bound on any single image dimension so extreme aspect ratios cannot
/// amplify intermediate resize allocations inside the worker sandbox.
pub const MAX_IMAGE_SIDE: u32 = 16_384;

/// Maximum float count for the intermediate separable resize buffer (256 MiB).
const MAX_RESIZE_INTERMEDIATE_FLOATS: usize = 64 * 1024 * 1024;

fn cubic_convolution(x: f64) -> f64 {
    let ax = x.abs();
    if ax <= 1.0 {
        ((CUBIC_A + 2.0) * ax - (CUBIC_A + 3.0)) * ax * ax + 1.0
    } else if ax < 2.0 {
        // Horner form of A*x^3 - 5A*x^2 + 8A*x - 4A.
        ((CUBIC_A * ax - 5.0 * CUBIC_A) * ax + 8.0 * CUBIC_A) * ax - 4.0 * CUBIC_A
    } else {
        0.0
    }
}

/// Largest `(height, width)` that fit inside the patch budget while staying
/// divisible by `pooling_kernel_size * patch_size`.
///
/// This is the resize target: the image keeps its aspect ratio, and the
/// resulting patch grid always yields a whole number of soft tokens.
pub fn resized_dimensions(
    height: u32,
    width: u32,
    settings: ImageSettings,
) -> Result<(u32, u32), super::CoreError> {
    use super::CoreError;

    let (patch, pooling) = (16u32, 3u32);
    let side_mult = pooling * patch;
    let max_patches = settings.max_soft_tokens * (pooling as usize) * (pooling as usize);

    let (height, width) = (height as u64, width as u64);
    if height == 0 || width == 0 {
        return Err(CoreError::Validation(
            "image dimensions must be non-zero".into(),
        ));
    }
    let total = height * width;
    let target = max_patches as u64 * (patch as u64) * (patch as u64);
    let factor = (target as f64 / total as f64).sqrt();
    let ideal_height = factor * height as f64;
    let ideal_width = factor * width as f64;

    let mut target_height = (ideal_height / side_mult as f64).floor() as u64 * side_mult as u64;
    let mut target_width = (ideal_width / side_mult as f64).floor() as u64 * side_mult as u64;
    if target_height == 0 && target_width == 0 {
        return Err(CoreError::Validation(
            "image is too small to resize to a non-zero patch grid".into(),
        ));
    }
    let max_side = (max_patches / (pooling as usize).pow(2)) as u64 * side_mult as u64;
    if target_height == 0 {
        target_height = side_mult as u64;
        target_width = ((width / height) * side_mult as u64).min(max_side);
    } else if target_width == 0 {
        target_width = side_mult as u64;
        target_height = ((height / width) * side_mult as u64).min(max_side);
    }
    if target_height * target_width > target {
        return Err(CoreError::Validation(format!(
            "resizing {height}x{width} to {target_height}x{target_width} exceeds the patch budget"
        )));
    }
    Ok((target_height as u32, target_width as u32))
}

/// Normalized bicubic weights for one output coordinate along one axis.
///
/// Downscaling widens the kernel support by the scale factor so every
/// contributing source pixel is integrated; out-of-range indices clamp to the
/// edge, matching the reference implementation.
fn axis_weights(in_len: usize, out_len: usize, o: usize) -> Vec<(usize, f32)> {
    let scale = in_len as f64 / out_len as f64;
    let support = if scale > 1.0 { 2.0 * scale } else { 2.0 };
    let center = scale * (o as f64 + 0.5) - 0.5;
    let left = (center - support).ceil() as i64;
    let right = (center + support).floor() as i64;

    let mut weights: Vec<(usize, f64)> = Vec::with_capacity((right - left + 1) as usize);
    let mut sum = 0.0f64;
    for i in left..=right {
        let clamped = i.clamp(0, in_len as i64 - 1) as usize;
        let distance = if scale > 1.0 {
            (i as f64 - center) / scale
        } else {
            i as f64 - center
        };
        let weight = cubic_convolution(distance);
        if weight != 0.0 {
            weights.push((clamped, weight));
            sum += weight;
        }
    }
    if sum == 0.0 {
        // Degenerate kernel: fall back to nearest neighbour.
        let nearest = (center.round() as i64).clamp(0, in_len as i64 - 1) as usize;
        return vec![(nearest, 1.0)];
    }
    let inv = 1.0 / sum;
    weights
        .into_iter()
        .map(|(i, w)| (i, (w * inv) as f32))
        .collect()
}

/// Separable bicubic resize with antialiasing.
///
/// Two explicit passes: columns first, then rows. Each pass keeps its own input
/// and output stride, so no transposition is implied by the indexing.
fn resize_horizontal_pass(src: &[f32], h: usize, src_w: usize, dst_w: usize) -> Vec<f32> {
    const CHANNELS: usize = 3;
    let mut out = vec![0.0f32; h * dst_w * CHANNELS];
    for row in 0..h {
        let src_row = &src[row * src_w * CHANNELS..][..src_w * CHANNELS];
        let dst_row = &mut out[row * dst_w * CHANNELS..][..dst_w * CHANNELS];
        for (col, out_pixel) in dst_row.chunks_exact_mut(CHANNELS).enumerate() {
            for (i, weight) in axis_weights(src_w, dst_w, col) {
                let src_pixel = &src_row[i * CHANNELS..][..CHANNELS];
                for c in 0..CHANNELS {
                    out_pixel[c] += src_pixel[c] * weight;
                }
            }
        }
    }
    out
}

fn resize_vertical_pass(src: &[f32], w: usize, src_h: usize, dst_h: usize) -> Vec<f32> {
    const CHANNELS: usize = 3;
    let mut out = vec![0.0f32; dst_h * w * CHANNELS];
    for row in 0..dst_h {
        let dst_row = &mut out[row * w * CHANNELS..][..w * CHANNELS];
        for (i, weight) in axis_weights(src_h, dst_h, row) {
            let src_row = &src[i * w * CHANNELS..][..w * CHANNELS];
            for (out_pixel, src_pixel) in dst_row
                .chunks_exact_mut(CHANNELS)
                .zip(src_row.chunks_exact(CHANNELS))
            {
                for c in 0..CHANNELS {
                    out_pixel[c] += src_pixel[c] * weight;
                }
            }
        }
    }
    out
}

fn resize_bicubic_aa(
    src: &[f32],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<f32> {
    if dst_h.saturating_mul(src_w) < src_h.saturating_mul(dst_w) {
        let vertical = resize_vertical_pass(src, src_w, src_h, dst_h);
        resize_horizontal_pass(&vertical, dst_h, src_w, dst_w)
    } else {
        let horizontal = resize_horizontal_pass(src, src_h, src_w, dst_w);
        resize_vertical_pass(&horizontal, dst_w, src_h, dst_h)
    }
}

/// Patchify a decoded RGB image.
///
/// Returns `(pixel_values, position_ids, soft_tokens)` where `pixel_values` is
/// row-major `[IMAGE_PATCHES, IMAGE_PATCH_PIXELS]`, `position_ids` is row-major
/// `[IMAGE_PATCHES, 2]` with `-1` on padding, and `soft_tokens` is the number
/// of real patches after 3x3 spatial pooling.
/// Validates RGB8 image dimensions and buffer byte length against the worker
/// pixel and side limits, returning the expected byte length on success.
pub fn validate_image_buffer(
    width: u32,
    height: u32,
    rgb_len: usize,
) -> Result<usize, super::CoreError> {
    use super::CoreError;

    if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err(CoreError::Validation(format!(
            "image dimensions {width}x{height} outside 1..={MAX_IMAGE_SIDE}"
        )));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| CoreError::Validation("image dimensions overflow pixel budget".into()))?;
    if pixels > 64 * 1024 * 1024 {
        return Err(CoreError::Validation(
            "image exceeds the 64 megapixel budget".into(),
        ));
    }
    let expected = usize::try_from(pixels)
        .ok()
        .and_then(|p| p.checked_mul(3))
        .ok_or_else(|| CoreError::Validation("image buffer size overflows address space".into()))?;
    if rgb_len != expected {
        return Err(CoreError::Validation(format!(
            "image buffer holds {rgb_len} bytes, expected {expected} for {width}x{height} RGB"
        )));
    }
    Ok(expected)
}

pub fn image_tensors(
    settings: ImageSettings,
    width: u32,
    height: u32,
    rgb: &[u8],
) -> Result<(Vec<f32>, Vec<i64>, usize), super::CoreError> {
    use super::CoreError;

    settings.validate()?;
    let expected = validate_image_buffer(width, height, rgb.len())?;
    let (target_height, target_width) = resized_dimensions(height, width, settings)?;
    let intermediate_floats = (height as usize)
        .saturating_mul(target_width as usize)
        .min((target_height as usize).saturating_mul(width as usize))
        .saturating_mul(3);
    if intermediate_floats > MAX_RESIZE_INTERMEDIATE_FLOATS {
        return Err(CoreError::Validation(
            "image resize intermediate buffer exceeds memory budget".into(),
        ));
    }

    // Rescale to [0, 1] and resize, both in f32.
    let mut source = vec![0.0f32; expected];
    for (dst, &byte) in source.iter_mut().zip(rgb) {
        *dst = f32::from(byte) / 255.0;
    }
    let resized = if (target_height, target_width) != (height, width) {
        resize_bicubic_aa(
            &source,
            width as usize,
            height as usize,
            target_width as usize,
            target_height as usize,
        )
    } else {
        source
    };

    let (patch, pooling) = (16usize, 3usize);
    let (h, w) = (target_height as usize, target_width as usize);
    let (patch_height, patch_width) = (h / patch, w / patch);
    let num_patches = patch_height * patch_width;
    let soft_tokens = num_patches / (pooling * pooling);
    if soft_tokens == 0 {
        return Err(CoreError::Validation(
            "image produced no soft tokens after pooling".into(),
        ));
    }

    // The patch budget follows the requested soft token count, not the
    // production default: a caller asking for 70 soft tokens gets 70*9 patches.
    let max_patches = settings.max_soft_tokens * pooling * pooling;
    let mut pixel_values = vec![0.0f32; max_patches * IMAGE_PATCH_PIXELS];
    let mut position_ids = vec![-1i64; max_patches * 2];

    // Patch layout is (row, col, patch_row, patch_col, channel) flattened in
    // that order, so each patch reads its 768 values as
    // [patch_row][patch_col][channel].
    for py in 0..patch_height {
        for px in 0..patch_width {
            let patch_index = py * patch_width + px;
            let base = patch_index * IMAGE_PATCH_PIXELS;
            for ry in 0..patch {
                for rx in 0..patch {
                    let src = ((py * patch + ry) * w + px * patch + rx) * 3;
                    let dst = base + (ry * patch + rx) * 3;
                    pixel_values[dst..dst + 3].copy_from_slice(&resized[src..src + 3]);
                }
            }
            position_ids[patch_index * 2] = px as i64;
            position_ids[patch_index * 2 + 1] = py as i64;
        }
    }

    Ok((pixel_values, position_ids, soft_tokens))
}

#[cfg(test)]
#[path = "../../../../tests/unit/adapters__embed_engine__preprocess__image.rs"]
mod tests;
