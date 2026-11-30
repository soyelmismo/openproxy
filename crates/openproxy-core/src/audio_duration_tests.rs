use super::*;

/// Build a minimal PCM WAV header around `data_len` bytes of payload.
fn wav(data_len: usize, rate: u32, channels: u16, bits: u16) -> Vec<u8> {
    let byte_rate = rate * u32::from(channels) * u32::from(bits) / 8;
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes()); // PCM
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&(channels * bits / 8).to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(data_len as u32).to_le_bytes());
    v.resize(v.len() + data_len, 0);
    v
}

#[test]
fn wav_4s_16k_mono_16bit() {
    // 4s * 16000 Hz * 1ch * 2 bytes = 128_000 bytes
    let b = wav(128_000, 16_000, 1, 16);
    assert_eq!(probe_duration_ms(&b), Some(4000));
}

#[test]
fn wav_stereo_44k1() {
    let data = 44_100 * 2 * 2 * 2; // 2 seconds
    let b = wav(data, 44_100, 2, 16);
    assert_eq!(probe_duration_ms(&b), Some(2000));
}

#[test]
fn wav_zero_declared_data_falls_back_to_available() {
    let mut b = wav(0, 16_000, 1, 16);
    // Append 32_000 bytes of payload but leave the `data` size at zero.
    b.resize(b.len() + 32_000, 0);
    assert_eq!(probe_duration_ms(&b), Some(1000));
}

#[test]
fn unknown_container_returns_none() {
    assert_eq!(probe_duration_ms(b"not audio at all, definitely not"), None);
    assert_eq!(probe_duration_ms(b""), None);
    assert_eq!(probe_duration_ms(b"RIFF"), None);
}

#[test]
fn truncated_headers_do_not_panic() {
    // Every prefix of a real WAV must return cleanly.
    let full = wav(4096, 16_000, 1, 16);
    for cut in 0..full.len().min(64) {
        let _ = probe_duration_ms(&full[..cut]);
    }
}

/// Build an Ogg page with the given granule and identification header.
fn ogg_page(granule: u64, ident: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"OggS");
    v.push(0); // version
    v.push(0x02); // header type: BOS
    v.extend_from_slice(&granule.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes()); // serial
    v.extend_from_slice(&0u32.to_le_bytes()); // page seq
    v.extend_from_slice(&0u32.to_le_bytes()); // crc
    v.push(1); // one segment
    v.push(ident.len() as u8);
    v.extend_from_slice(ident);
    v
}

#[test]
fn ogg_opus_uses_48k_granule() {
    // Opus granule is always in 48 kHz samples: 4s => 192_000.
    let ident = {
        let mut v = Vec::new();
        v.extend_from_slice(b"OpusHead");
        v.push(1);
        v.push(2);
        v.extend_from_slice(&312u16.to_le_bytes());
        v.extend_from_slice(&48_000u32.to_le_bytes());
        v
    };
    let mut b = ogg_page(0, &ident);
    b.extend_from_slice(&ogg_page(192_000, &ident));
    assert_eq!(probe_duration_ms(&b), Some(4000));
}

#[test]
fn ogg_vorbis_uses_header_rate() {
    let ident = {
        let mut v = Vec::new();
        v.extend_from_slice(b"\x01vorbis");
        v.extend_from_slice(&0u32.to_le_bytes()); // version
        v.push(2); // channels
        v.extend_from_slice(&44_100u32.to_le_bytes()); // rate
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.push(0);
        v
    };
    let mut b = ogg_page(0, &ident);
    b.extend_from_slice(&ogg_page(88_200, &ident));
    assert_eq!(probe_duration_ms(&b), Some(2000));
}

#[test]
fn ogg_without_granule_is_unknown() {
    let ident = {
        let mut v = Vec::new();
        v.extend_from_slice(b"OpusHead");
        v.extend_from_slice(&[0; 11]);
        v
    };
    let b = ogg_page(u64::MAX, &ident);
    assert_eq!(probe_duration_ms(&b), None);
}

#[test]
fn flac_streaminfo_duration() {
    let mut b = Vec::new();
    b.extend_from_slice(b"fLaC");
    // STREAMINFO block header: last-block flag + type 0, 24-bit length 34.
    b.push(0x80);
    b.extend_from_slice(&[0, 0, 34]);
    b.extend_from_slice(&[0; 10]); // min/max blocksize + framesize
    // rate 44100 (20 bits) | channels-1 (3 bits) | bps-1 (5 bits) | total (36 bits)
    let rate: u64 = 44_100;
    let channels_m1: u64 = 1;
    let bps_m1: u64 = 15;
    let total: u64 = 88_200; // 2s
    let packed = (rate << 44) | (channels_m1 << 41) | (bps_m1 << 36) | total;
    b.extend_from_slice(&packed.to_be_bytes());
    assert_eq!(probe_duration_ms(&b), Some(2000));
}

#[test]
fn mp3_header_parse_rejects_garbage() {
    assert!(parse_mpeg_header(0).is_none());
    assert!(parse_mpeg_header(0xFFFF_FFFF).is_none());
}

#[test]
fn mp3_cbr_fallback_estimates_duration() {
    // MPEG1 Layer III, 128 kbps, 44.1 kHz => 0xFF 0xFB 0x90 0x00
    let frame = [0xFFu8, 0xFB, 0x90, 0x00];
    let mut b = frame.to_vec();
    // 128 kbps => 16_000 bytes/s. 32_000 bytes => 2s.
    b.resize(32_000, 0);
    let d = probe_duration_ms(&b).unwrap();
    assert!((1900..=2100).contains(&d), "got {d}ms");
}

#[test]
fn mp3_xing_frame_count_wins() {
    // MPEG1 Layer III, 128 kbps, 44.1 kHz, stereo (side info 17 bytes)
    let mut b = Vec::new();
    b.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    b.extend_from_slice(&[0; 17]); // side info
    b.extend_from_slice(b"Xing");
    b.extend_from_slice(&1u32.to_be_bytes()); // flags: frames present
    b.extend_from_slice(&76u32.to_be_bytes()); // 76 frames * 1152 = 87552 samples
    b.resize(16_384, 0);
    // 87552 / 44100 = 1.985s
    let d = probe_duration_ms(&b).unwrap();
    assert!((1900..=2050).contains(&d), "got {d}ms");
}

#[test]
fn mp3_skips_id3v2_tag() {
    let mut b = Vec::new();
    b.extend_from_slice(b"ID3");
    b.extend_from_slice(&[4, 0, 0]); // v2.4, no flags
    // syncsafe size: 100 bytes
    b.extend_from_slice(&[0, 0, 0, 100]);
    b.resize(110, 0);
    b.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    b.resize(b.len() + 16_000, 0);
    let d = probe_duration_ms(&b).unwrap();
    assert!((900..=1100).contains(&d), "got {d}ms");
}

#[test]
fn mp4_mvhd_v0_duration() {
    let mut b = Vec::new();
    // ftyp
    b.extend_from_slice(&16u32.to_be_bytes());
    b.extend_from_slice(b"ftyp");
    b.extend_from_slice(b"M4A ");
    b.extend_from_slice(&0u32.to_be_bytes());
    // moov > mvhd (v0)
    let mvhd_body = {
        let mut m = Vec::new();
        m.push(0); // version 0
        m.extend_from_slice(&[0; 3]); // flags
        m.extend_from_slice(&0u32.to_be_bytes()); // creation
        m.extend_from_slice(&0u32.to_be_bytes()); // modification
        m.extend_from_slice(&1000u32.to_be_bytes()); // timescale
        m.extend_from_slice(&3000u32.to_be_bytes()); // duration => 3s
        m.extend_from_slice(&[0; 80]);
        m
    };
    let mvhd_size = (mvhd_body.len() + 8) as u32;
    let moov_size = mvhd_size + 8;
    b.extend_from_slice(&moov_size.to_be_bytes());
    b.extend_from_slice(b"moov");
    b.extend_from_slice(&mvhd_size.to_be_bytes());
    b.extend_from_slice(b"mvhd");
    b.extend_from_slice(&mvhd_body);
    assert_eq!(probe_duration_ms(&b), Some(3000));
}

#[test]
fn mp4_truncated_does_not_panic() {
    let mut b = Vec::new();
    b.extend_from_slice(&16u32.to_be_bytes());
    b.extend_from_slice(b"ftyp");
    b.extend_from_slice(b"M4A ");
    b.extend_from_slice(&0u32.to_be_bytes());
    for cut in 0..b.len() {
        let _ = probe_duration_ms(&b[..cut]);
    }
}

#[test]
fn webm_ebml_info_duration() {
    // Minimal EBML header + Segment + Info with TimestampScale=1_000_000 and Duration=2500.0 (2.5s)
    let mut info = Vec::new();
    // TimestampScale (0x2AD7B1), size 3 (0x83), value 1_000_000 (0x0F4240)
    info.extend_from_slice(&[0x2A, 0xD7, 0xB1, 0x83, 0x0F, 0x42, 0x40]);
    // Duration (0x4489), size 8 (0x88), f64 2500.0
    info.extend_from_slice(&[0x44, 0x89, 0x88]);
    info.extend_from_slice(&2500.0_f64.to_be_bytes());

    let mut segment = Vec::new();
    // Info ID (0x1549A966), size (1-byte VINT)
    segment.extend_from_slice(&[0x15, 0x49, 0xA9, 0x66, 0x80 | (info.len() as u8)]);
    segment.extend_from_slice(&info);

    let mut b = Vec::new();
    // EBML header ID (0x1A45DFA3), size 4 (0x84), 4 dummy bytes
    b.extend_from_slice(&[0x1A, 0x45, 0xDF, 0xA3, 0x84, 0x42, 0x86, 0x81, 0x01]);
    // Segment ID (0x18538067), size (1-byte VINT)
    b.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | (segment.len() as u8)]);
    b.extend_from_slice(&segment);

    assert_eq!(probe_duration_ms(&b), Some(2500));

    // Truncated prefixes must not panic
    for cut in 0..b.len() {
        let _ = probe_duration_ms(&b[..cut]);
    }
}

#[test]
fn webm_ebml_eight_byte_vint_unknown_segment_size() {
    // 8-byte EBML VINT with unknown size (0x01 followed by seven 0xFF bytes):
    // must not panic on shift overflow and must clear the marker bit.
    let unknown_vint = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
    assert_eq!(
        read_ebml_vint(&unknown_vint, 0, false),
        Some((0x00FF_FFFF_FFFF_FFFF, 8))
    );

    // End-to-end WebM with unknown-size Segment (FFmpeg/MediaRecorder layout)
    let mut info = Vec::new();
    info.extend_from_slice(&[0x2A, 0xD7, 0xB1, 0x83, 0x0F, 0x42, 0x40]);
    info.extend_from_slice(&[0x44, 0x89, 0x88]);
    info.extend_from_slice(&2500.0_f64.to_be_bytes());

    let mut b = Vec::new();
    b.extend_from_slice(&[0x1A, 0x45, 0xDF, 0xA3, 0x84, 0x42, 0x86, 0x81, 0x01]);
    // Segment ID (0x18538067) + 8-byte unknown-size VINT
    b.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
    b.extend_from_slice(&unknown_vint);
    // Info ID (0x1549A966) + 1-byte VINT size + Info body
    b.extend_from_slice(&[0x15, 0x49, 0xA9, 0x66, 0x80 | (info.len() as u8)]);
    b.extend_from_slice(&info);

    assert_eq!(probe_duration_ms(&b), Some(2500));
}
