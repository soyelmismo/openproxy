//! Container-level audio duration probing.
//!
//! STT providers bill per hour of audio, so a usage row is only costable once
//! the submitted file's duration is known. Rather than pull a full decoder
//! (`symphonia` costs seconds of build time and hundreds of KB for what is a
//! header walk), this module reads the duration straight out of the container
//! header for the formats that actually reach the endpoint.
//!
//! Everything here is best-effort: an unrecognised or malformed container
//! returns `None` and the caller falls back to the upstream-reported duration.
//! No function here panics on hostile input — every length is bounds-checked.

/// Sniff the container from its magic bytes and return the duration in ms.
///
/// Returns `None` when the format is unknown or the header does not carry
/// enough information to compute a duration (e.g. CBR MP3 without a Xing tag
/// still works, but a truncated file does not).
pub fn probe_duration_ms(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 12 {
        return None;
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 12 && &bytes[8..12] == b"WAVE" {
        return wav_duration_ms(bytes);
    }
    if bytes.starts_with(b"OggS") {
        return ogg_duration_ms(bytes);
    }
    if bytes.starts_with(b"fLaC") {
        return flac_duration_ms(bytes);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return mp4_duration_ms(bytes);
    }
    if bytes.starts_with(b"ID3") || looks_like_mpeg_audio(bytes) {
        return mp3_duration_ms(bytes);
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return webm_duration_ms(bytes);
    }
    None
}

fn be_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn le_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn ms_from_frames(frames: u64, rate: u32) -> Option<u32> {
    if rate == 0 {
        return None;
    }
    let ms = frames.saturating_mul(1000) / u64::from(rate);
    u32::try_from(ms).ok().filter(|m| *m > 0)
}

/// WAV: walk chunks to `fmt ` (byte rate) and `data` (payload length).
fn wav_duration_ms(b: &[u8]) -> Option<u32> {
    let mut off = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut data_len: Option<u32> = None;

    while off + 8 <= b.len() {
        let id = b.get(off..off + 4)?;
        let size = le_u32(b, off + 4)?;
        let body = off + 8;
        match id {
            b"fmt " => byte_rate = le_u32(b, body + 8),
            b"data" => {
                // A streaming WAV may declare 0 or 0xFFFFFFFF; fall back to the
                // bytes actually present.
                let declared = size as usize;
                let available = b.len().saturating_sub(body);
                let effective = if declared == 0 || declared > available {
                    available
                } else {
                    declared
                };
                data_len = u32::try_from(effective).ok();
            }
            _ => {}
        }
        if byte_rate.is_some() && data_len.is_some() {
            break;
        }
        // Chunks are word-aligned.
        let advance = (size as usize).checked_add(8)?;
        let padded = advance.checked_add(advance & 1)?;
        off = off.checked_add(padded)?;
    }

    let rate = byte_rate?;
    let len = data_len?;
    if rate == 0 {
        return None;
    }
    let ms = u64::from(len) * 1000 / u64::from(rate);
    u32::try_from(ms).ok().filter(|m| *m > 0)
}

/// Ogg: read the granule position of the last page and the sample rate from the
/// first page's identification header.
///
/// The granule position of the final page is the total sample count, so this
/// needs the *end* of the stream. We scan backwards for the last `OggS` capture
/// pattern and read its granule.
fn ogg_duration_ms(b: &[u8]) -> Option<u32> {
    let rate = ogg_sample_rate(b)?;

    // Find the last page header within the trailing 64 KiB (max Ogg page size is 65,307 bytes).
    const MAX_OGG_TAIL_SCAN: usize = 65_536;
    let floor = b.len().saturating_sub(MAX_OGG_TAIL_SCAN);
    let mut last: Option<usize> = None;
    let mut i = b.len().saturating_sub(4);
    loop {
        if b.get(i..i + 4)? == b"OggS" {
            last = Some(i);
            break;
        }
        if i <= floor {
            break;
        }
        i -= 1;
    }
    let page = last?;
    let granule = b.get(page + 6..page + 14)?;
    let granule = u64::from_le_bytes([
        granule[0], granule[1], granule[2], granule[3], granule[4], granule[5], granule[6],
        granule[7],
    ]);
    // All-ones means "no packet ends on this page".
    if granule == u64::MAX {
        return None;
    }
    ms_from_frames(granule, rate)
}

/// Ogg identification header: `OggS` page → `\x01vorbis` or `OpusHead`.
fn ogg_sample_rate(b: &[u8]) -> Option<u32> {
    // The first page's payload starts after the 27-byte header plus the segment
    // table (one byte per segment).
    let segments = *b.get(26)? as usize;
    let payload = 27usize.checked_add(segments)?;
    let magic = b.get(payload..payload + 8)?;

    if magic.starts_with(b"OpusHead") {
        // Opus always decodes at 48 kHz regardless of the input rate; granule
        // positions are expressed in 48 kHz samples.
        return Some(48_000);
    }
    if magic.starts_with(b"\x01vorbis") {
        // vorbis id header: version(4) channels(1) rate(4)
        return le_u32(b, payload + 12);
    }
    if magic.starts_with(b"Speex   ") {
        // speex header: rate at offset 36 of the payload
        return le_u32(b, payload + 36);
    }
    None
}

/// FLAC: STREAMINFO carries total samples (20 bits) and the sample rate
/// (20 bits), both packed into the same 8-byte field.
fn flac_duration_ms(b: &[u8]) -> Option<u32> {
    // Layout: `fLaC` (4) + metadata block header (4) + STREAMINFO body.
    // STREAMINFO: min/max blocksize (4), min/max framesize (6), then 8 bytes of
    // rate(20) | channels-1(3) | bps-1(5) | total-samples(36).
    let base = 4 + 4;
    let info = b.get(base + 10..base + 18)?;
    let rate = (u32::from(info[0]) << 12) | (u32::from(info[1]) << 4) | (u32::from(info[2]) >> 4);
    let total = (u64::from(info[3] & 0x0F) << 32)
        | (u64::from(info[4]) << 24)
        | (u64::from(info[5]) << 16)
        | (u64::from(info[6]) << 8)
        | u64::from(info[7]);
    ms_from_frames(total, rate)
}

/// MP4/M4A: read `mvhd` for the movie timescale and duration.
fn mp4_duration_ms(b: &[u8]) -> Option<u32> {
    let mvhd = find_box(b, *b"mvhd", 0, b.len().min(1 << 20))?;
    // `mvhd` box: size(4) type(4) then the full box body.
    //   version(1) flags(3) creation(4) modification(4) timescale(4) duration(4)
    let body = mvhd + 8;
    let version = *b.get(body)?;
    if version == 1 {
        // v1 widens creation/modification/duration to 64 bits.
        let timescale = be_u32(b, body + 20)?;
        let hi = be_u32(b, body + 24)?;
        let lo = be_u32(b, body + 28)?;
        let dur = (u64::from(hi) << 32) | u64::from(lo);
        ms_from_frames(dur, timescale)
    } else {
        let timescale = be_u32(b, body + 12)?;
        let dur = u64::from(be_u32(b, body + 16)?);
        ms_from_frames(dur, timescale)
    }
}

/// Depth-first search for a box type within `[start, end)`.
fn find_box(b: &[u8], kind: [u8; 4], start: usize, end: usize) -> Option<usize> {
    find_box_inner(b, kind, start, end, 0)
}

fn find_box_inner(
    b: &[u8],
    kind: [u8; 4],
    start: usize,
    end: usize,
    depth: usize,
) -> Option<usize> {
    const MAX_MP4_BOX_DEPTH: usize = 16;
    if depth >= MAX_MP4_BOX_DEPTH {
        return None;
    }
    let mut off = start;
    while off + 8 <= end {
        let size = be_u32(b, off)? as usize;
        let ty = b.get(off + 4..off + 8)?;
        if ty == kind.as_slice() {
            return Some(off);
        }
        // Containers we must descend into to reach `mvhd`.
        let is_container = matches!(ty, b"moov" | b"trak" | b"mdia");
        let advance = if size == 0 {
            end - off
        } else if size == 1 {
            // 64-bit size follows the type.
            let hi = be_u32(b, off + 8)? as usize;
            let lo = be_u32(b, off + 12)? as usize;
            (hi << 32) | lo
        } else {
            size
        };
        let header_len = if size == 1 { 16 } else { 8 };
        if advance < header_len {
            return None;
        }
        if is_container {
            let inner_start = off.checked_add(header_len)?;
            let inner_end = off.checked_add(advance)?.min(end);
            if inner_start < inner_end
                && let Some(found) = find_box_inner(b, kind, inner_start, inner_end, depth + 1)
            {
                return Some(found);
            }
        }
        off = off.checked_add(advance)?;
    }
    None
}

/// Read an EBML variable-size integer (VINT) used for element IDs (`preserve_marker = true`)
/// or element data sizes (`preserve_marker = false`).
fn read_ebml_vint(b: &[u8], off: usize, preserve_marker: bool) -> Option<(u64, usize)> {
    let first = *b.get(off)?;
    if first == 0 {
        return None;
    }
    let leading_zeros = first.leading_zeros() as usize;
    let width = leading_zeros + 1;
    if width > 8 || off.checked_add(width)? > b.len() {
        return None;
    }
    let mut val = if preserve_marker {
        u64::from(first)
    } else {
        let mask = u32::try_from(width)
            .ok()
            .and_then(|w| 0xFFu8.checked_shr(w))
            .unwrap_or(0);
        u64::from(first & mask)
    };
    for i in 1..width {
        val = (val << 8) | u64::from(b[off + i]);
    }
    Some((val, width))
}

fn read_ebml_uint(b: &[u8]) -> Option<u64> {
    if b.is_empty() || b.len() > 8 {
        return None;
    }
    let mut val = 0u64;
    for &byte in b {
        val = (val << 8) | u64::from(byte);
    }
    Some(val)
}

fn read_ebml_float(b: &[u8]) -> Option<f64> {
    match b.len() {
        4 => Some(f64::from(f32::from_be_bytes([b[0], b[1], b[2], b[3]]))),
        8 => Some(f64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ])),
        _ => None,
    }
}

/// WebM / Matroska: walk top-level EBML → Segment (`0x18538067`) → Info (`0x1549A966`)
/// and compute `Duration * TimestampScale / 1_000_000` in milliseconds.
///
/// Note: WebM streams recorded live (e.g. MediaRecorder) often omit `Duration`
/// in the Segment Info; in that case this returns `None` cleanly without panicking.
fn webm_duration_ms(b: &[u8]) -> Option<u32> {
    let scan_limit = b.len().min(1 << 20);
    let mut off = 0usize;

    while off < scan_limit {
        let (id, id_len) = read_ebml_vint(b, off, true)?;
        let (size, sz_len) = read_ebml_vint(b, off + id_len, false)?;
        let body = off.checked_add(id_len)?.checked_add(sz_len)?;

        if id == 0x1853_8067 {
            // Segment container: unknown size (all 1s) is common in streaming WebM.
            let seg_end = if size == (1u64 << (7 * sz_len)) - 1 {
                scan_limit
            } else {
                body.saturating_add(usize::try_from(size).unwrap_or(usize::MAX))
                    .min(scan_limit)
            };
            let mut seg_off = body;
            while seg_off < seg_end {
                let (sub_id, sub_id_len) = read_ebml_vint(b, seg_off, true)?;
                let (sub_size, sub_sz_len) = read_ebml_vint(b, seg_off + sub_id_len, false)?;
                let sub_body = seg_off.checked_add(sub_id_len)?.checked_add(sub_sz_len)?;
                let sub_len = usize::try_from(sub_size).ok()?;
                let sub_end = sub_body.checked_add(sub_len)?.min(seg_end);

                if sub_id == 0x1549_A966 {
                    // Segment Info: default TimestampScale is 1_000_000 ns (1 ms).
                    let mut ts_scale: u64 = 1_000_000;
                    let mut duration_ticks: Option<f64> = None;
                    let mut info_off = sub_body;
                    while info_off < sub_end {
                        let (f_id, f_id_len) = read_ebml_vint(b, info_off, true)?;
                        let (f_size, f_sz_len) = read_ebml_vint(b, info_off + f_id_len, false)?;
                        let f_body = info_off.checked_add(f_id_len)?.checked_add(f_sz_len)?;
                        let f_len = usize::try_from(f_size).ok()?;
                        let f_end = f_body.checked_add(f_len)?;
                        if f_end > sub_end {
                            break;
                        }
                        match f_id {
                            0x002A_D7B1 => {
                                if let Some(scale) = read_ebml_uint(&b[f_body..f_end]) {
                                    ts_scale = scale;
                                }
                            }
                            0x4489 => {
                                duration_ticks = read_ebml_float(&b[f_body..f_end]);
                            }
                            _ => {}
                        }
                        info_off = f_end;
                    }
                    let ticks = duration_ticks?;
                    if !ticks.is_finite() || ticks <= 0.0 || ts_scale == 0 {
                        return None;
                    }
                    let ms = (ticks * (ts_scale as f64) / 1_000_000.0).round();
                    if !ms.is_finite() || ms <= 0.0 || ms > f64::from(u32::MAX) {
                        return None;
                    }
                    return Some(ms as u32).filter(|m| *m > 0);
                }

                if sub_end <= seg_off {
                    break;
                }
                seg_off = sub_end;
            }
            return None;
        }

        let elem_len = usize::try_from(size).ok()?;
        let next = body.checked_add(elem_len)?;
        if next <= off {
            break;
        }
        off = next;
    }
    None
}

/// True when the bytes start with a plausible MPEG audio frame sync.
fn looks_like_mpeg_audio(b: &[u8]) -> bool {
    matches!(b.first(), Some(0xFF)) && b.get(1).is_some_and(|v| v & 0xE0 == 0xE0)
}

/// MP3: prefer a Xing/Info/VBRI frame count, fall back to a CBR byte-rate
/// estimate. ID3v2 tags are skipped before parsing.
fn mp3_duration_ms(b: &[u8]) -> Option<u32> {
    let mut start = 0usize;
    if b.starts_with(b"ID3") {
        // ID3v2 header: 6 bytes of flags/size, then 4 syncsafe size bytes.
        let size = b.get(6..10)?;
        let sz = (usize::from(size[0] & 0x7F) << 21)
            | (usize::from(size[1] & 0x7F) << 14)
            | (usize::from(size[2] & 0x7F) << 7)
            | usize::from(size[3] & 0x7F);
        start = 10usize.checked_add(sz)?;
    }

    let frame = find_mpeg_frame(b, start)?;
    let header = be_u32(b, frame)?;
    let (rate, bitrate, samples_per_frame) = parse_mpeg_header(header)?;

    // Xing/Info sits at a fixed offset after the side information.
    let side_info = if (header >> 19) & 0x3 == 3 { 17 } else { 9 };
    let xing_off = frame + 4 + side_info;
    if let Some(tag) = b.get(xing_off..xing_off + 4)
        && (tag == b"Xing" || tag == b"Info")
    {
        let flags = be_u32(b, xing_off + 4)?;
        if flags & 0x1 != 0 {
            let frames = be_u32(b, xing_off + 8)?;
            let total_samples = u64::from(frames) * u64::from(samples_per_frame);
            return ms_from_frames(total_samples, rate);
        }
    }

    // CBR fallback: bytes after the tag divided by the frame bitrate.
    if bitrate == 0 {
        return None;
    }
    let audio_bytes = b.len().saturating_sub(frame) as u64;
    let ms = audio_bytes.saturating_mul(8) * 1000 / u64::from(bitrate);
    u32::try_from(ms).ok().filter(|m| *m > 0)
}

/// Scan forward for the first valid MPEG audio frame header (bounded to 256 KiB).
fn find_mpeg_frame(b: &[u8], from: usize) -> Option<usize> {
    const MAX_MPEG_SCAN_BYTES: usize = 256 * 1024;
    let limit = from.saturating_add(MAX_MPEG_SCAN_BYTES).min(b.len());
    let mut i = from;
    while i + 4 <= limit {
        if b[i] == 0xFF
            && b.get(i + 1).is_some_and(|v| v & 0xE0 == 0xE0)
            && let Some(h) = be_u32(b, i)
            && parse_mpeg_header(h).is_some()
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Returns `(sample_rate_hz, bitrate_bps, samples_per_frame)`.
fn parse_mpeg_header(h: u32) -> Option<(u32, u32, u32)> {
    if h >> 21 & 0x7FF != 0x7FF {
        return None;
    }
    let version = (h >> 19) & 0x3; // 0=2.5, 1=reserved, 2=MPEG2, 3=MPEG1
    let layer = (h >> 17) & 0x3; // 1=III, 2=II, 3=I
    let bitrate_idx = (h >> 12) & 0xF;
    let rate_idx = (h >> 10) & 0x3;
    if version == 1 || layer == 0 || bitrate_idx == 0 || bitrate_idx == 0xF || rate_idx == 3 {
        return None;
    }

    let base_rate = [44_100u32, 48_000, 32_000][rate_idx as usize];
    let rate = match version {
        3 => base_rate,     // MPEG1
        2 => base_rate / 2, // MPEG2
        0 => base_rate / 4, // MPEG2.5
        _ => return None,
    };

    // Layer I/II/III bitrate tables, indexed by MPEG1 / MPEG2-2.5.
    let (table1, table2): ([u32; 16], [u32; 16]) = match layer {
        3 => (
            [
                0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0,
            ],
            [
                0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0,
            ],
        ),
        2 => (
            [
                0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0,
            ],
            [
                0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
            ],
        ),
        _ => (
            [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
            ],
            [
                0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
            ],
        ),
    };
    let kbps = if version == 3 {
        table1[bitrate_idx as usize]
    } else {
        table2[bitrate_idx as usize]
    };
    if kbps == 0 {
        return None;
    }

    let samples_per_frame = match layer {
        3 => 384,  // Layer I
        2 => 1152, // Layer II
        _ => {
            if version == 3 {
                1152
            } else {
                576
            }
        } // Layer III
    };

    Some((rate, kbps * 1000, samples_per_frame))
}

#[cfg(test)]
#[path = "../tests/unit/audio_duration_tests.rs"]
mod tests;
